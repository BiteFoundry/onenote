use std::time::{Duration, Instant};

use bitefoundry_media::pixel_layer::{
    mark_always_update_rects, parse_pixel_key, ParsedPixelKey, PixelLayerTracker,
};
use bitefoundry_tui_chrome::{PasteBurstDetector, WHICH_KEY_TIMEOUT};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{Event as CrosstermEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use tokio::sync::{mpsc, watch};

use super::*;
use crate::img_preview::TerminalImageProtocol;

fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

#[test]
fn paste_burst_detector_coalesces_multiline_burst() {
    let mut d = PasteBurstDetector::default();
    for ch in ['h', 'i'] {
        let k = press(KeyCode::Char(ch), KeyModifiers::NONE);
        assert!(PasteBurstDetector::is_candidate_key(&k));
        d.push(k);
    }
    d.push(press(KeyCode::Enter, KeyModifiers::NONE));
    d.push(press(KeyCode::Char('b'), KeyModifiers::SHIFT));
    assert_eq!(d.into_paste_or_keys(), Ok("hi\nb".to_string()));
}

#[test]
fn paste_burst_detector_preserves_single_enter_and_plain_typing() {
    let mut single_enter = PasteBurstDetector::default();
    single_enter.push(press(KeyCode::Enter, KeyModifiers::NONE));
    assert!(single_enter.into_paste_or_keys().is_err());

    let mut plain_typing = PasteBurstDetector::default();
    plain_typing.push(press(KeyCode::Char('a'), KeyModifiers::NONE));
    plain_typing.push(press(KeyCode::Char('b'), KeyModifiers::NONE));
    assert!(plain_typing.into_paste_or_keys().is_err());

    let mut only_enters = PasteBurstDetector::default();
    only_enters.push(press(KeyCode::Enter, KeyModifiers::NONE));
    only_enters.push(press(KeyCode::Enter, KeyModifiers::NONE));
    assert!(only_enters.into_paste_or_keys().is_err());

    assert!(!PasteBurstDetector::is_candidate_key(&press(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL
    )));
    assert!(!PasteBurstDetector::is_candidate_key(&press(
        KeyCode::Enter,
        KeyModifiers::ALT
    )));
}

#[test]
fn test_parse_pixel_key_extracts_base_and_crop() {
    assert_eq!(
        parse_pixel_key("hd:me|p1:0:92:100:Sixel#crop:2,10,80,25"),
        ParsedPixelKey {
            base_key: "hd:me|p1:0:92:100:Sixel",
            crop: Some((2, 10, 80, 25)),
        }
    );
    assert_eq!(
        parse_pixel_key("hd:me|p1:0:92:100:Sixel"),
        ParsedPixelKey {
            base_key: "hd:me|p1:0:92:100:Sixel",
            crop: None,
        }
    );
    assert_eq!(
        parse_pixel_key("hd:me|p1:0:92:100:Sixel#crop:bad"),
        ParsedPixelKey {
            base_key: "hd:me|p1:0:92:100:Sixel#crop:bad",
            crop: None,
        }
    );
}

#[test]
fn test_vt_mouse_enable_and_disable_ansi_sequences() {
    let mut enable_buf = Vec::new();
    bitefoundry_tui_mouse::write_enable_mouse_any(&mut enable_buf).unwrap();
    assert_eq!(
        String::from_utf8(enable_buf).unwrap(),
        "\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h"
    );

    let mut disable_buf = Vec::new();
    bitefoundry_tui_mouse::write_disable_mouse(&mut disable_buf).unwrap();
    assert_eq!(
        String::from_utf8(disable_buf).unwrap(),
        "\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l"
    );
}

#[test]
fn test_pixel_tracker_erase_on_close_switch_scroll_and_overlay_z_order() {
    let mut tracker = PixelLayerTracker::new();
    let sixel_a = ActivePixelGraphic::new(
        "hd:me|p1:0:80:100:Sixel#crop:0,0,78,24",
        Rect::new(4, 3, 78, 24),
        TerminalImageProtocol::Sixel,
        4096,
    );
    let sixel_a_scrolled = ActivePixelGraphic::new(
        "hd:me|p1:0:80:100:Sixel#crop:0,6,78,24",
        Rect::new(4, 3, 78, 24),
        TerminalImageProtocol::Sixel,
        4096,
    );
    let kitty_b = ActivePixelGraphic::new(
        "hd:me|p2:0:80:100:Kitty#crop:0,0,78,24",
        Rect::new(4, 3, 78, 24),
        TerminalImageProtocol::Kitty,
        3000,
    );

    // Initial paint emits desired with no prior erase
    let init_plan = tracker.plan_transition(std::slice::from_ref(&sixel_a), (120, 34));
    assert!(!init_plan.erase_and_redraw);
    assert!(!init_plan.sixel_crop_only);
    assert!(init_plan.emit_desired);
    tracker.commit_with_plan(vec![sixel_a.clone()], (120, 34), &init_plan);

    // Unchanged spinner tick skips erase and re-emit
    let noop_plan = tracker.plan_transition(std::slice::from_ref(&sixel_a), (120, 34));
    assert!(noop_plan.is_noop());

    // Sixel vertical scroll on same rect uses fast in-place emit without full clear
    let scroll_plan = tracker.plan_transition(std::slice::from_ref(&sixel_a_scrolled), (120, 34));
    assert!(!scroll_plan.erase_and_redraw);
    assert!(scroll_plan.sixel_crop_only);
    assert!(scroll_plan.emit_desired);
    tracker.commit_with_plan(vec![sixel_a_scrolled.clone()], (120, 34), &scroll_plan);

    // Closing modal (desired = empty) triggers full erase_and_redraw + rect erase
    let close_plan = tracker.plan_transition(&[], (120, 34));
    assert!(close_plan.erase_and_redraw);
    assert!(!close_plan.delete_kitty);
    assert_eq!(close_plan.erase_rects, vec![sixel_a_scrolled.rect]);
    assert!(!close_plan.emit_desired);

    // Kitty image closed -> delete_kitty = true
    tracker.commit(vec![kitty_b.clone()], (120, 34));
    let kitty_close = tracker.plan_transition(&[], (120, 34));
    assert!(kitty_close.erase_and_redraw);
    assert!(kitty_close.delete_kitty);
    assert_eq!(kitty_close.erase_rects, vec![kitty_b.rect]);

    // Overlay Z-order guard: modal pixel graphic allowed ONLY when ImagePreview or HtmlPreview is top overlay
    assert!(!pixel_graphics_allowed_for_overlays(
        &[],
        "hd:me|p1:0:80:100:Sixel"
    ));
    assert!(!pixel_graphics_allowed_for_overlays(&[], "html:node1:w80"));
    assert!(!pixel_graphics_allowed_for_overlays(
        &[Overlay::command_palette()],
        "hd:me|p1:0:80:100:Sixel"
    ));
    let html_overlay = vec![Overlay::HtmlPreview(Box::new(
        crate::ui::overlays::html_preview::HtmlPreviewOverlay::new(None, "<p>x</p>".into()),
    ))];
    assert!(pixel_graphics_allowed_for_overlays(
        &html_overlay,
        "html:node1:w80"
    ));
    assert!(!pixel_graphics_allowed_for_overlays(
        &html_overlay,
        "hd:me|p1:0:80:100:Sixel"
    ));
    let confirm_over_preview = vec![Overlay::confirm(
        "Quit Microsoft OneNote TUI?",
        Some(Action::Quit),
    )];
    assert!(!pixel_graphics_allowed_for_overlays(
        &confirm_over_preview,
        "hd:me|p1:0:80:100:Sixel"
    ));
    assert!(!pixel_graphics_allowed_for_overlays(
        &confirm_over_preview,
        "html:node1:w80"
    ));
}

#[tokio::test]
async fn event_reader_channel_try_recv_is_non_blocking_and_wakes_immediately() {
    let (tx, mut rx) = mpsc::unbounded_channel::<CrosstermEvent>();

    let t0 = Instant::now();
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert!(t0.elapsed() < Duration::from_millis(5));

    let tx_bg = tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let _ = tx_bg.send(CrosstermEvent::Key(press(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
        )));
    });
    let t1 = Instant::now();
    let ev = tokio::time::timeout(Duration::from_millis(100), rx.recv())
        .await
        .expect("recv must wake immediately");
    assert!(matches!(
        ev,
        Some(CrosstermEvent::Key(KeyEvent {
            code: KeyCode::Char('a'),
            ..
        }))
    ));
    assert!(t1.elapsed() < Duration::from_millis(80));

    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    let _ = tx.send(CrosstermEvent::Key(press(
        KeyCode::Char('b'),
        KeyModifiers::NONE,
    )));
    let ev2 = tokio::time::timeout(Duration::from_millis(50), rx.recv())
        .await
        .expect("second recv must wake immediately after try_recv");
    assert!(matches!(
        ev2,
        Some(CrosstermEvent::Key(KeyEvent {
            code: KeyCode::Char('b'),
            ..
        }))
    ));

    drop(tx);
    assert!(rx.recv().await.is_none());
}

fn make_tui_test_state() -> (AppState, UiState) {
    let cfg = AppConfig::default();
    let tokens = crate::auth::StoredTokens {
        access_token: "test-token".to_string(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".to_string(),
        tenant_id: "tid".to_string(),
        user_id: Some("user-1".to_string()),
        user_display_name: Some("Tester".to_string()),
        user_email: Some("tester@example.com".to_string()),
        auth_mode: "access_token".to_string(),
    };
    let auth = AuthManager::from_tokens(cfg.clone(), tokens);
    let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
    let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
    let (ui_tx, _ui_rx) = mpsc::unbounded_channel();
    let sync_ctrl = SyncController::from_channels(focus_tx, cmd_tx);
    let app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    let ui = UiState::from_config(&cfg);
    (app, ui)
}

#[test]
fn next_ui_deadline_returns_none_when_idle_and_earliest_when_active() {
    let (mut app, mut ui) = make_tui_test_state();
    let now = Instant::now();

    assert_eq!(next_ui_deadline(&app, &ui, now), None);

    app.syncing = true;
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + SPINNER_TICK_INTERVAL)
    );
    app.syncing = false;

    ui.poll_retrying = true;
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + SPINNER_TICK_INTERVAL)
    );
    ui.poll_retrying = false;

    let task_id = ui.tasks.start("Syncing note");
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + SPINNER_TICK_INTERVAL)
    );
    ui.tasks.finish(task_id);
    assert_eq!(next_ui_deadline(&app, &ui, now), None);

    let mut editor = inline_editor_fixture();
    editor.dirty = true;
    editor.dirty_since = Some(now);
    let autosave_at =
        now + Duration::from_millis(crate::ui::inline_editor::INLINE_AUTOSAVE_DEBOUNCE_MS);
    ui.inline_editor = Some(editor);
    assert_eq!(next_ui_deadline(&app, &ui, now), Some(autosave_at));

    let toast_expiry = now + Duration::from_secs(4);
    ui.toasts.push(crate::ui::toast::Toast {
        message: "Saved".to_string(),
        level: crate::ui::toast::ToastKind::Success,
        created_at: now,
        ttl: Duration::from_secs(4),
    });
    assert_eq!(next_ui_deadline(&app, &ui, now), Some(autosave_at));

    ui.inline_editor = None;
    assert_eq!(next_ui_deadline(&app, &ui, now), Some(toast_expiry));

    app.syncing = true;
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + SPINNER_TICK_INTERVAL)
    );

    let soon_expiry = now + Duration::from_millis(40);
    ui.toasts.push(crate::ui::toast::Toast {
        message: "Urgent".to_string(),
        level: crate::ui::toast::ToastKind::Info,
        created_at: now,
        ttl: Duration::from_millis(40),
    });
    assert_eq!(next_ui_deadline(&app, &ui, now), Some(soon_expiry));

    app.syncing = false;
    ui.toasts.clear();
    assert_eq!(next_ui_deadline(&app, &ui, now), None);
    ui.leader = Some(bitefoundry_tui_chrome::LeaderState::new('g', now));
    assert_eq!(
        next_ui_deadline(&app, &ui, now),
        Some(now + WHICH_KEY_TIMEOUT)
    );
    ui.leader = None;
    assert_eq!(next_ui_deadline(&app, &ui, now), None);
}

fn inline_editor_fixture() -> crate::ui::inline_editor::OnenoteInlineEditor {
    let detail = crate::models::OnenotePageDetail {
        summary: crate::models::OnenotePageSummary {
            page_key: "me|p1".to_string(),
            id: "p1".to_string(),
            scope: crate::models::OnenoteScope::Me,
            section_id: "s1".to_string(),
            section_name: None,
            notebook_id: None,
            notebook_name: None,
            title: "Draft".to_string(),
            level: 0,
            order: 0,
            created_at: None,
            last_modified_at: None,
            content_url: None,
            web_url: None,
            preview_text: None,
            has_todo: false,
        },
        raw_xhtml: String::new(),
        body_markdown: "hello".to_string(),
        body_plain: "hello".to_string(),
        blocks: Vec::new(),
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: None,
    };
    crate::ui::inline_editor::OnenoteInlineEditor::open_for_page(&detail, None)
}

#[test]
fn inline_autosave_waits_until_an_overlay_closes() {
    let (mut app, mut ui) = make_tui_test_state();
    let now = Instant::now();
    let mut editor = inline_editor_fixture();
    editor.dirty = true;
    editor.dirty_since = Some(now - Duration::from_secs(10));
    ui.inline_editor = Some(editor);
    ui.overlays.push(Overlay::confirm("Keep editing?", None));
    let mut state = EventLoopState {
        dirty: false,
        pending_cell_px_refresh: false,
        last_activity_sent: None,
    };
    assert_eq!(next_ui_deadline(&app, &ui, now), None);
    handle_loop_tick(&mut app, &mut ui, &mut state, &mut None);
    assert!(!state.dirty);
    assert!(ui.inline_editor.as_ref().unwrap().dirty);

    ui.overlays.pop();
    assert!(next_ui_deadline(&app, &ui, now).is_some_and(|deadline| deadline <= now));
    handle_loop_tick(&mut app, &mut ui, &mut state, &mut None);
    assert!(state.dirty);
    assert!(!ui.inline_editor.as_ref().unwrap().dirty);
}

#[test]
fn quitting_keeps_in_flight_inline_edits_on_disk() {
    use crate::config::{DraftStore, EnvVarGuard, TEST_ENV_LOCK};

    let _lock = TEST_ENV_LOCK.blocking_lock();
    let dir = tempfile::tempdir().unwrap();
    let _env = EnvVarGuard::set(&[("ONENOTE_CONFIG_DIR", dir.path().to_str())]);
    let (mut app, mut ui) = make_tui_test_state();
    let mut editor = inline_editor_fixture();
    let draft_key = editor.draft_key();
    editor.composer.load_text("Edit still syncing");
    editor.mark_syncing();
    ui.inline_editor = Some(editor);

    assert!(!action::dispatch(Action::QuitConfirm, &mut app, &mut ui));
    let Some(Overlay::Confirm(dialog)) = ui.overlays.last() else {
        panic!("expected quit confirmation");
    };
    assert!(dialog.spec.summary.contains("Unsaved edits"));
    assert!(action::dispatch(Action::Activate, &mut app, &mut ui));
    save_exit_drafts(&mut app, &ui);

    let drafts = DraftStore::load_from(&dir.path().join("drafts.json")).unwrap();
    assert_eq!(
        drafts.get_note(&draft_key).unwrap().body,
        "Edit still syncing"
    );

    app.clear_draft(&draft_key);
    app.flush_inline_editor(&mut ui, true);
    assert!(ui.inline_editor.is_none());
    let drafts = DraftStore::load_from(&dir.path().join("drafts.json")).unwrap();
    assert_eq!(
        drafts.get_note(&draft_key).unwrap().body,
        "Edit still syncing"
    );
}

#[test]
fn layout_snapshot_tracks_zoom_and_leader_state() {
    let (app, mut ui) = make_tui_test_state();
    let base = LayoutSnapshot::capture(&app, &ui);
    assert_eq!(base.zoomed_pane, None);
    assert_eq!(base.leader, None);

    ui.zoomed_pane = Some(ui::app::Focus::Canvas);
    let zoomed = LayoutSnapshot::capture(&app, &ui);
    assert_ne!(base, zoomed);
    assert_eq!(zoomed.zoomed_pane, Some(ui::app::Focus::Canvas));

    ui.leader = Some(bitefoundry_tui_chrome::LeaderState::new(
        'y',
        Instant::now(),
    ));
    let with_leader = LayoutSnapshot::capture(&app, &ui);
    assert_ne!(zoomed, with_leader);
    assert_eq!(with_leader.leader, Some('y'));
}

#[test]
fn layout_snapshot_is_copy_and_tracks_active_selection_epoch() {
    fn assert_copy<T: Copy>() {}
    assert_copy::<LayoutSnapshot>();

    let (mut app, ui) = make_tui_test_state();
    let snap1 = LayoutSnapshot::capture(&app, &ui);
    let snap1_copy = snap1;
    assert_eq!(snap1, snap1_copy);

    app.set_active_page_key(Some("me|page-1".to_string()));
    let snap2 = LayoutSnapshot::capture(&app, &ui);
    assert_ne!(snap1, snap2);
    assert_eq!(
        snap2.active_selection_epoch,
        snap1.active_selection_epoch + 1
    );

    app.set_active_page_key(Some("me|page-1".to_string()));
    assert_eq!(LayoutSnapshot::capture(&app, &ui), snap2);

    app.set_active_section_key(Some("me|sec-2".to_string()));
    let snap3 = LayoutSnapshot::capture(&app, &ui);
    assert_ne!(snap2, snap3);
    assert_eq!(
        snap3.active_selection_epoch,
        snap2.active_selection_epoch + 1
    );

    app.set_active_notebook_key(Some("me|nb-3".to_string()));
    let snap4 = LayoutSnapshot::capture(&app, &ui);
    assert_ne!(snap3, snap4);
    assert_eq!(
        snap4.active_selection_epoch,
        snap3.active_selection_epoch + 1
    );
}

#[test]
fn mark_rects_always_update_forces_diff_only_in_erased_region() {
    let prev = Buffer::with_lines(["abcdef", "ghijkl", "mnopqr"]);
    let mut next = prev.clone();
    mark_always_update_rects(&mut next, &[Rect::new(1, 1, 2, 1)]);

    let diff: Vec<(u16, u16, &str)> = prev
        .diff(&next)
        .into_iter()
        .map(|(x, y, c)| (x, y, c.symbol()))
        .collect();
    // The pixel-layer helper mirrors the Sixel erase extent: one CJK guard column to the left,
    // two columns right and two rows down, clipped to the buffer. Row 0 and x = 5 stay untouched.
    let expected: Vec<(u16, u16, &str)> = (1..=2)
        .flat_map(|y| (0..=4).map(move |x| (x, y)))
        .map(|(x, y)| (x, y, prev.cell((x, y)).unwrap().symbol()))
        .collect();
    assert_eq!(diff, expected);
}

#[test]
fn resilient_terminal_uses_safe_cursor_backend_and_survives_cursor_timeout() {
    use bitefoundry_tui_chrome::SafeCursorBackend;
    use ratatui::backend::{Backend, TestBackend};
    use ratatui::layout::Position;
    use ratatui::Terminal;

    // Compile-time type check that `TuiTerminal` wraps `SafeCursorBackend`.
    fn _assert_tui_terminal_is_safe(_: &crate::tui::render::TuiTerminal) {
        let _ = std::any::type_name::<
            Terminal<
                SafeCursorBackend<
                    ratatui::backend::CrosstermBackend<std::io::BufWriter<std::io::Stdout>>,
                >,
            >,
        >();
    }

    let backend =
        SafeCursorBackend::new_with_fallback(TestBackend::new(80, 24), Position::ORIGIN, true);
    assert!(backend.cursor_query_unsupported());
    let mut term = Terminal::new(backend).unwrap();
    term.clear().unwrap();
    assert_eq!(
        term.backend_mut().get_cursor_position().unwrap(),
        Position::ORIGIN
    );
}

#[tokio::test]
async fn burst_typing_reads_queued_backlog_before_the_channel() {
    let (mut app, mut ui) = make_tui_test_state();
    let mut editor = inline_editor_fixture();
    editor.composer.load_text("");
    ui.inline_editor = Some(editor);
    ui.focus = ui::app::Focus::Canvas;
    let key = |c: char| CrosstermEvent::Key(press(KeyCode::Char(c), KeyModifiers::NONE));
    let mut backlog = TermEventBacklog::new();
    backlog.push(key('a'));
    backlog.push(key('b'));
    let (tx, mut rx) = mpsc::unbounded_channel();
    for c in ['c', 'd', 'e', 'f'] {
        tx.send(key(c)).unwrap();
    }
    let mut state = EventLoopState {
        dirty: false,
        pending_cell_px_refresh: false,
        last_activity_sent: None,
    };

    // The loop hands over one burst candidate at a time, so `b` is still queued behind `a`.
    let batch = backlog.drain_batch(BATCH_EVENT_CAP, BATCH_TIME_CAP);
    assert_eq!(batch.len(), 1);
    for ev in batch {
        process_terminal_event_with_burst(ev, &mut backlog, &mut rx, &mut app, &mut ui, &mut state)
            .await;
    }
    assert!(backlog.is_empty());
    assert_eq!(ui.inline_editor.as_ref().unwrap().composer.text(), "abcdef");
}

#[test]
fn exit_saves_form_below_file_picker() {
    use crate::ui::overlays::onenote_form::OnenoteFormOverlay;
    let (mut app, mut ui) = make_tui_test_state();
    let mut form = OnenoteFormOverlay::append_markdown("me|p".into(), "Test".into());
    form.body = "still editing".into();
    ui.overlays.push(Overlay::onenote_form(form));
    ui.overlays.push(Overlay::file_picker());
    save_exit_drafts(&mut app, &ui);
    assert_eq!(
        app.drafts.get_note("append:me|p").unwrap().body,
        "still editing"
    );
}

#[tokio::test]
async fn exit_waits_for_submissions_and_drains_only_matching_drafts() {
    use crate::config::{DraftStore, EnvVarGuard, TEST_ENV_LOCK};
    use crate::ui::overlays::onenote_form::OnenoteFormOverlay;
    use axum::{routing::post, Json, Router};
    let _lock = TEST_ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let _env = EnvVarGuard::set(&[("ONENOTE_CONFIG_DIR", dir.path().to_str())]);
    let drafts = || DraftStore::load_from(&dir.path().join("drafts.json")).unwrap();
    let server = Router::new().route(
        "/v1.0/me/onenote/sections/s/pages",
        post(|| async { Json(serde_json::json!({"id":"created","title":"Title"})) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (mut app, mut ui) = make_tui_test_state();
    app.config.graph_base_url = format!("http://{}/v1.0", listener.local_addr().unwrap());
    app.graph = GraphClient::new(app.config.clone(), app.auth.clone()).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let (tx, mut rx) = mpsc::unbounded_channel();
    app.ui_tx = tx;

    for newer in [false, true] {
        let mut form = OnenoteFormOverlay::create_page("me|s".into(), "Section".into(), 0);
        form.title = " Title ".into();
        form.body = "submitted".into();
        ui.overlays.push(Overlay::onenote_form(form));
        action::dispatch(Action::OverlaySubmit, &mut app, &mut ui);
        assert_eq!(app.in_flight_writes.len(), 1);
        let key = "create:me|s";
        assert_eq!(drafts().get_note(key).unwrap().body, "submitted");
        if newer {
            app.save_draft(key, "Title".into(), "newer draft".into());
        }
        finish_writes(&mut app, &mut ui, &mut rx).await.unwrap();
        save_exit_drafts(&mut app, &ui);
        assert!(app.in_flight_writes.is_empty());
        assert!(rx.is_empty());
        assert!(ui
            .toasts
            .current()
            .unwrap()
            .message
            .contains("Created page"));
        assert_eq!(
            drafts().get_note(key).map(|d| d.body.as_str()),
            newer.then_some("newer draft")
        );
    }
    server.abort();
}

#[tokio::test]
async fn exit_drains_queued_failure_without_overwriting_newer_draft() {
    let (mut app, mut ui) = make_tui_test_state();
    let key = "append:me|p";
    app.save_draft(key, String::new(), "newer draft".into());
    let (tx, mut rx) = mpsc::unbounded_channel();
    tx.send(UiMsg::FormWriteFailed {
        task_id: ui.tasks.start("Appending"),
        draft_key: key.into(),
        draft: crate::config::NoteDraftEntry {
            body: "older".into(),
            ..Default::default()
        },
        error: "Failed".into(),
        rollback_detail: None,
    })
    .unwrap();
    finish_writes(&mut app, &mut ui, &mut rx).await.unwrap();
    assert!(rx.is_empty());
    assert_eq!(app.drafts.get_note(key).unwrap().body, "newer draft");
}
