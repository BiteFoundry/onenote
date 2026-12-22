use ratatui::{backend::TestBackend, Terminal};
use tokio::sync::{mpsc, watch};

use super::*;
use crate::{
    auth::{AuthManager, StoredTokens},
    config::{AppConfig, ThemePreset},
    graph::GraphClient,
    models::{OnenoteNotebook, OnenotePageSummary, OnenoteScope, OnenoteSection},
    storage::Storage,
    sync::{FocusTarget, SyncController},
    ui::{
        self,
        app::UiMsg,
        composer,
        overlays::{
            context_menu::ContextTarget, html_preview::HtmlPreviewOverlay,
            image_preview::ImagePreviewOverlay,
        },
        theme::Theme,
    },
};

fn make_ui_test_harness() -> (AppState, UiState, mpsc::UnboundedReceiver<SyncCommand>) {
    let cfg = AppConfig::default();
    let tokens = StoredTokens {
        access_token: "tok".to_string(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".to_string(),
        tenant_id: "tid".to_string(),
        user_id: Some("u1".to_string()),
        user_display_name: Some("Tester".to_string()),
        user_email: None,
        auth_mode: "access_token".to_string(),
    };
    let auth = AuthManager::from_tokens(cfg.clone(), tokens);
    let graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = Storage::open_in_memory().unwrap();
    let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
    let (nudge_tx, nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
    let (ui_tx, _ui_rx) = mpsc::unbounded_channel::<UiMsg>();
    let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);

    let mut app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    app.notebooks.push(OnenoteNotebook {
        notebook_key: "me|nb1".to_string(),
        id: "nb1".to_string(),
        scope: OnenoteScope::Me,
        display_name: "Eng".to_string(),
        color: None,
        is_default: true,
        is_shared: false,
        user_role: None,
        created_at: None,
        last_modified_at: None,
        created_by: None,
        web_url: None,
    });
    app.sections.push(OnenoteSection {
        section_key: "me|sec1".to_string(),
        id: "sec1".to_string(),
        scope: OnenoteScope::Me,
        notebook_id: Some("nb1".to_string()),
        notebook_name: Some("Eng".to_string()),
        parent_section_group_id: None,
        parent_section_group_name: None,
        display_name: "Notes".to_string(),
        color: None,
        is_default: true,
        pages_url: None,
        created_at: None,
        last_modified_at: None,
        web_url: None,
    });
    app.pages.push(OnenotePageSummary {
        page_key: "me|p1".to_string(),
        id: "p1".to_string(),
        scope: OnenoteScope::Me,
        section_id: "sec1".to_string(),
        section_name: Some("Notes".to_string()),
        notebook_id: Some("nb1".to_string()),
        notebook_name: Some("Eng".to_string()),
        title: "Page 1".to_string(),
        level: 0,
        order: 0,
        created_at: None,
        last_modified_at: None,
        content_url: None,
        web_url: None,
        preview_text: None,
        has_todo: false,
    });
    app.active_notebook_key = Some("me|nb1".to_string());
    app.active_section_key = Some("me|sec1".to_string());
    app.active_page_key = Some("me|p1".to_string());

    let ui = UiState::from_config(&cfg);
    (app, ui, nudge_rx)
}

#[test]
fn open_url_rejects_local_files_and_network_shares() {
    for url in ["file:///etc/passwd", r"\\evil\share"] {
        let (mut app, mut ui, _) = make_ui_test_harness();
        dispatch(Action::OpenUrl(url.into()), &mut app, &mut ui);
        assert!(ui
            .toasts
            .current()
            .unwrap()
            .message
            .contains("Cannot open URL"));
    }
}

#[test]
fn inline_block_drafts_and_append_acknowledgements_stay_with_their_target() {
    let (mut app, mut ui, _) = make_ui_test_harness();
    let detail = crate::parser::parse_onenote_page_xhtml(
        app.pages[0].clone(),
        r#"<html><body><p id="p:1">First</p><p id="p:2">Second</p><img src="https://example.com/image.png" /></body></html>"#,
    );
    let page = detail.summary.page_key.clone();
    app.page_details.insert(page.clone(), detail.clone());
    app.open_inline_editor(&mut ui, Some(0));
    let ed = ui.inline_editor.take().unwrap();
    let first_key = ed.draft_key();
    app.save_draft(first_key.clone(), ed.page_title, "My first edit".into());
    app.open_inline_editor(&mut ui, Some(1));
    assert_eq!(ui.inline_editor.take().unwrap().composer.text(), "Second");
    app.open_inline_editor(&mut ui, Some(0));
    assert_eq!(
        ui.inline_editor.take().unwrap().composer.text(),
        "My first edit"
    );

    app.open_inline_editor(&mut ui, None);
    let ed = ui.inline_editor.as_mut().unwrap();
    assert!(matches!(
        ed.target,
        crate::ui::inline_editor::InlineEditTarget::Append
    ));
    ed.composer.load_text("Submitted");
    ed.mark_syncing();
    ed.composer.load_text("New edit while saving");
    ed.mark_dirty();
    let append_key = ed.draft_key();
    app.handle_ui_msg(
        &mut ui,
        UiMsg::InlineSaved {
            task_id: 1,
            detail: Box::new(detail),
            draft_key: append_key,
            submitted: "Submitted".into(),
        },
    );
    let ed = ui.inline_editor.unwrap();
    assert!(ed.dirty);
    assert_eq!(ed.composer.text(), "New edit while saving");
    app.clear_drafts_for_page(&page);
    assert!(app.drafts.get_note(&first_key).is_none());
}

/// Page with an image, so the inline editor appends or edits one block instead of the body.
fn open_inline_editor_on_media_page(
    app: &mut AppState,
    ui: &mut UiState,
    block: Option<usize>,
) -> crate::models::OnenotePageDetail {
    let detail = crate::parser::parse_onenote_page_xhtml(
        app.pages[0].clone(),
        r#"<html><body><p id="p:1">First</p><img src="https://example.com/image.png" /></body></html>"#,
    );
    app.page_details
        .insert(detail.summary.page_key.clone(), detail.clone());
    app.open_inline_editor(ui, block);
    detail
}

/// Saves `sent`, then keeps typing `latest` while that save is in flight; returns its task id.
fn save_then_keep_typing(app: &mut AppState, ui: &mut UiState, sent: &str, latest: &str) -> u64 {
    let ed = ui.inline_editor.as_mut().unwrap();
    ed.composer.load_text(sent);
    ed.mark_dirty();
    app.flush_inline_editor(ui, false);
    let ed = ui.inline_editor.as_mut().unwrap();
    ed.composer.load_text(latest);
    ed.mark_dirty();
    ed.save_task.expect("first save is in flight")
}

#[tokio::test]
async fn ctrl_s_during_inline_save_waits_for_it_then_sends_the_rest_once() {
    let (mut app, mut ui, _) = make_ui_test_harness();
    let detail = open_inline_editor_on_media_page(&mut app, &mut ui, None);
    let first = save_then_keep_typing(&mut app, &mut ui, "Submitted", "Submitted and more");
    let draft_key = ui.inline_editor.as_ref().unwrap().draft_key();

    app.flush_inline_editor(&mut ui, false);
    // No second concurrent Graph write: the next task id is still unused.
    let probe = ui.tasks.start("probe");
    assert_eq!(probe, first + 1);
    ui.tasks.finish(probe);

    app.handle_ui_msg(
        &mut ui,
        UiMsg::InlineSaved {
            task_id: first,
            detail: Box::new(detail),
            draft_key,
            submitted: "Submitted".into(),
        },
    );
    let ed = ui.inline_editor.as_ref().unwrap();
    assert_eq!(ed.composer.text(), " and more");
    assert!(ed.saving);
    assert_eq!(ed.save_task, Some(probe + 1));
    assert_eq!(
        ui.tasks.start("probe"),
        probe + 2,
        "exactly one follow-up save"
    );
}

#[tokio::test]
async fn esc_during_inline_save_closes_keeps_latest_draft_and_appends_the_rest_after_success() {
    let (mut app, mut ui, _) = make_ui_test_harness();
    let detail = open_inline_editor_on_media_page(&mut app, &mut ui, None);
    let first = save_then_keep_typing(&mut app, &mut ui, "Submitted", "Submitted and more");
    let draft_key = ui.inline_editor.as_ref().unwrap().draft_key();

    app.flush_inline_editor(&mut ui, true);
    assert!(ui.inline_editor.is_none());
    assert_eq!(
        app.drafts.get_note(&draft_key).unwrap().body,
        "Submitted and more"
    );
    let probe = ui.tasks.start("probe");
    assert_eq!(probe, first + 1);
    ui.tasks.finish(probe);

    app.handle_ui_msg(
        &mut ui,
        UiMsg::InlineSaved {
            task_id: first,
            detail: Box::new(detail),
            draft_key: draft_key.clone(),
            submitted: "Submitted".into(),
        },
    );
    assert_eq!(app.drafts.get_note(&draft_key).unwrap().body, " and more");
    assert_eq!(
        ui.tasks.start("probe"),
        probe + 2,
        "exactly one follow-up save"
    );
}

#[tokio::test]
async fn reopening_during_inline_save_resumes_the_waiting_editor() {
    let (mut app, mut ui, _) = make_ui_test_harness();
    let detail = open_inline_editor_on_media_page(&mut app, &mut ui, None);
    let first = save_then_keep_typing(&mut app, &mut ui, "Submitted", "Submitted and more");
    let draft_key = ui.inline_editor.as_ref().unwrap().draft_key();
    app.flush_inline_editor(&mut ui, true);

    app.open_inline_editor(&mut ui, None);
    let ed = ui.inline_editor.as_ref().unwrap();
    assert!(
        ed.saving && ed.dirty,
        "the editor still waiting on its save comes back"
    );
    assert_eq!(ed.composer.text(), "Submitted and more");

    app.handle_ui_msg(
        &mut ui,
        UiMsg::InlineSaved {
            task_id: first,
            detail: Box::new(detail),
            draft_key,
            submitted: "Submitted".into(),
        },
    );
    let ed = ui.inline_editor.as_ref().unwrap();
    assert_eq!(ed.composer.text(), " and more");
    assert!(ed.saving && ed.next_autosave_deadline().is_none());
    assert_eq!(
        ui.tasks.start("probe"),
        first + 2,
        "the tail is appended once"
    );
}

#[tokio::test]
async fn failed_or_conflicting_inline_save_never_resends_queued_edits() {
    // Ctrl+S queued behind an append that then fails: the editor keeps the newest text.
    let (mut app, mut ui, _) = make_ui_test_harness();
    open_inline_editor_on_media_page(&mut app, &mut ui, None);
    let first = save_then_keep_typing(&mut app, &mut ui, "Submitted", "Submitted and more");
    app.flush_inline_editor(&mut ui, false);
    app.handle_ui_msg(
        &mut ui,
        UiMsg::MutationFailed {
            task_id: first,
            page_key: app.pages[0].page_key.clone(),
            error: "Failed to append content: timeout".into(),
            rollback_detail: None,
        },
    );
    assert_eq!(ui.tasks.start("probe"), first + 1, "no retry after failure");
    let ed = ui.inline_editor.as_ref().unwrap();
    assert_eq!(ed.composer.text(), "Submitted and more");
    assert!(ed.dirty && ed.next_autosave_deadline().is_none());

    // Esc queued behind a block save that then conflicts: the draft keeps the newest text.
    let (mut app, mut ui, _) = make_ui_test_harness();
    let detail = open_inline_editor_on_media_page(&mut app, &mut ui, Some(0));
    let first = save_then_keep_typing(&mut app, &mut ui, "Edited", "Edited twice");
    let ed = ui.inline_editor.as_ref().unwrap();
    let (draft_key, title) = (ed.draft_key(), ed.page_title.clone());
    app.flush_inline_editor(&mut ui, true);
    app.handle_ui_msg(
        &mut ui,
        UiMsg::InlineConflict {
            task_id: first,
            detail: Box::new(detail),
            draft_to_preserve: Some((
                draft_key.clone(),
                crate::config::NoteDraftEntry {
                    title,
                    body: "Edited".into(),
                    base_content: Some("First".into()),
                    ..Default::default()
                },
            )),
            message: "Block changed remotely.".into(),
        },
    );
    assert_eq!(
        ui.tasks.start("probe"),
        first + 1,
        "no retry after conflict"
    );
    assert_eq!(
        app.drafts.get_note(&draft_key).unwrap().body,
        "Edited twice"
    );
}

#[test]
fn enter_browses_pages_and_plain_blocks_until_edit_is_explicit() {
    use crate::ui::app::NarrowPane;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut app, mut ui, _) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    let detail = crate::parser::parse_onenote_page_xhtml(summary, "<p>Read this note</p>");
    app.page_details
        .insert(detail.summary.page_key.clone(), detail);
    ui.focus = Focus::Pages;

    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    for focus in [Focus::Pages, Focus::Canvas] {
        let action = crate::ui::event::key_to_action(enter, focus, &ui.keymap, false).unwrap();
        dispatch(action, &mut app, &mut ui);
        assert_eq!(ui.focus, Focus::Canvas);
        assert_eq!(ui.narrow_pane, NarrowPane::Canvas);
        assert!(ui.inline_editor.is_none());
    }
    for key in ['e', 'i'] {
        let action = crate::ui::event::key_to_action(
            KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE),
            Focus::Canvas,
            &ui.keymap,
            false,
        )
        .unwrap();
        dispatch(action, &mut app, &mut ui);
        assert!(ui.inline_editor.take().is_some());
    }
}

#[test]
fn test_all_header_toolbar_and_status_buttons_register_and_dispatch_clicks() {
    let (mut app, mut ui, mut nudge_rx) = make_ui_test_harness();
    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();

    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    // Every wide-mode button must be registered in HitMap
    let expected_wide_buttons = [
        ButtonId::Refresh,
        ButtonId::DensityToggle,
        ButtonId::Search,
        ButtonId::CommandPalette,
        ButtonId::Settings,
        ButtonId::Help,
        ButtonId::OnenoteNewNotebook,
        ButtonId::OnenoteNewSection,
        ButtonId::OnenoteNewPage,
        ButtonId::OnenoteAppend,
        ButtonId::OnenoteEditBlock,
        ButtonId::OnenoteToggleTodo,
        ButtonId::OnenoteLinks,
        ButtonId::OnenoteToggleHrefs,
        ButtonId::ImagePreview,
        ButtonId::HtmlPreview,
        ButtonId::Attachments,
        ButtonId::OnenoteOpenWeb,
        ButtonId::OnenoteDeletePage,
    ];
    for btn in expected_wide_buttons {
        assert!(
            ui.hitmap.region_of(HitTarget::Button(btn)).is_some(),
            "expected HitTarget::Button({btn:?}) to be registered in HitMap"
        );
    }

    // Clicking DensityToggle flips Cozy <-> Compact
    let initial_density = ui.density;
    let density_rect = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::DensityToggle))
        .unwrap();
    let target = ui.hitmap.hit(density_rect.y, density_rect.x).unwrap();
    dispatch(
        Action::MouseClick {
            target,
            col: density_rect.x,
            row: density_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert_ne!(ui.density, initial_density);

    // Clicking Refresh triggers SyncCommand::RefreshAll
    let refresh_rect = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::Refresh))
        .unwrap();
    let target = ui.hitmap.hit(refresh_rect.y, refresh_rect.x).unwrap();
    dispatch(
        Action::MouseClick {
            target,
            col: refresh_rect.x,
            row: refresh_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(app.syncing);
    assert_eq!(nudge_rx.try_recv().ok(), Some(SyncCommand::RefreshAll));

    // Clicking Attachments opens Attachments overlay
    let att_rect = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::Attachments))
        .unwrap();
    let target = ui.hitmap.hit(att_rect.y, att_rect.x).unwrap();
    dispatch(
        Action::MouseClick {
            target,
            col: att_rect.x,
            row: att_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(matches!(ui.overlays.last(), Some(Overlay::Attachments(_))));

    // Clicking Search while Attachments is open dismisses Attachments and opens Search
    let search_rect = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::Search))
        .unwrap();
    dispatch(
        Action::MouseClick {
            target: HitTarget::Button(ButtonId::Search),
            col: search_rect.x,
            row: search_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(matches!(ui.overlays.last(), Some(Overlay::Search(_))));
    assert_eq!(ui.overlays.len(), 1);
}

#[test]
fn test_narrow_bar_buttons_register_and_switch_focus() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let mut terminal = Terminal::new(TestBackend::new(70, 24)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    for (btn, expected_focus) in [
        (ButtonId::NarrowNotebooks, Focus::Nav),
        (ButtonId::NarrowPages, Focus::Pages),
        (ButtonId::NarrowCanvas, Focus::Canvas),
    ] {
        let rect = ui
            .hitmap
            .region_of(HitTarget::Button(btn))
            .expect("narrow bar button must be registered");
        let hit = ui.hitmap.hit(rect.y, rect.x).unwrap();
        assert_eq!(hit, HitTarget::Button(btn));
        dispatch(
            Action::MouseClick {
                target: hit,
                col: rect.x,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            },
            &mut app,
            &mut ui,
        );
        assert_eq!(ui.focus, expected_focus);
    }
}

#[tokio::test]
async fn test_html_preview_pill_shortcut_native_serving_and_click_outside() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    // Attach a separate ui_rx so we can inspect UiMsg::HtmlServed without launching a real browser
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiMsg>();
    app.ui_tx = ui_tx;

    let summary = app.pages[0].clone();
    let raw_xhtml = r#"<!DOCTYPE html><html><head><title>Spec HTML</title></head><body><p id="out">Init</p><button onclick="document.getElementById('out').textContent='Clicked!'">Run</button></body></html>"#;
    app.page_details.insert(
        summary.page_key.clone(),
        crate::models::OnenotePageDetail {
            summary,
            raw_xhtml: raw_xhtml.to_string(),
            body_markdown: "Init".to_string(),
            body_plain: "Init".to_string(),
            blocks: Vec::new(),
            resources: Vec::new(),
            primary_div_id: None,
            synced_at: None,
        },
    );

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    // 1. Clicking [H: HTML] pill opens Overlay::HtmlPreview
    let html_btn = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::HtmlPreview))
        .expect("expected [H: HTML] pill in HitMap");
    dispatch(
        Action::MouseClick {
            target: HitTarget::Button(ButtonId::HtmlPreview),
            col: html_btn.x,
            row: html_btn.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(matches!(ui.overlays.last(), Some(Overlay::HtmlPreview(_))));

    // Redraw with HtmlPreview open
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    // 2. Clicking the HTML <button onclick> inside OverlayBody mutates DOM via QuickJS-NG
    let (btn_col, btn_row) = {
        let Some(Overlay::HtmlPreview(ref mut ov)) = ui.overlays.last_mut() else {
            panic!("expected HtmlPreview");
        };
        let theme = ui.theme.to_html_theme();
        let width = ov.content_rect.width;
        let ctrl = ov.session.render(width, &theme, false).controls[0].clone();
        (
            ov.content_rect.x + ctrl.col_start + 1,
            ov.content_rect.y + ctrl.line as u16,
        )
    };
    let hit = ui.hitmap.hit(btn_row, btn_col).unwrap();
    assert_eq!(hit, HitTarget::OverlayBody);
    dispatch(
        Action::MouseClick {
            target: hit,
            col: btn_col,
            row: btn_row,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    let screen: String = (0..34)
        .flat_map(|y| (0..120).map(move |x| buf[(x, y)].symbol().to_string()))
        .collect();
    assert!(
        screen.contains("Clicked!"),
        "expected QuickJS onclick result on screen"
    );

    // 3. Pressing 'o' triggers native Axum serving via NativeHtmlServer::serve_html
    dispatch(Action::Input('o'), &mut app, &mut ui);
    let served_url = match tokio::time::timeout(std::time::Duration::from_secs(3), ui_rx.recv())
        .await
        .expect("timed out waiting for UiMsg::HtmlServed")
    {
        Some(UiMsg::HtmlServed { url }) => url,
        other => panic!("expected UiMsg::HtmlServed, got {other:?}"),
    };
    assert!(served_url.starts_with("http://127.0.0.1:"));

    // Verify live HTTP 200 text/html response from NativeHtmlServer
    let without_scheme = served_url.strip_prefix("http://").unwrap();
    let (host_port, path) = without_scheme.split_once('/').unwrap();
    let mut stream = tokio::net::TcpStream::connect(host_port).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let req = format!("GET /{path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).await.unwrap();
    assert!(resp.starts_with("HTTP/1.1 200 OK"));
    assert!(resp
        .to_ascii_lowercase()
        .contains("content-type: text/html; charset=utf-8"));
    assert!(resp.contains("Spec HTML"));

    // 4. Clicking outside modal (OverlayBackdrop at (0,0)) closes HtmlPreview
    let backdrop_hit = ui.hitmap.hit(0, 0).unwrap();
    assert_eq!(backdrop_hit, HitTarget::OverlayBackdrop);
    dispatch(
        Action::MouseClick {
            target: backdrop_hit,
            col: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());

    // 5. Key shortcut 'H' reopens HtmlPreview
    let key_h = ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('H'),
        ratatui::crossterm::event::KeyModifiers::SHIFT,
    );
    let act = crate::ui::event::key_to_action(key_h, Focus::Canvas, &ui.keymap, false);
    assert_eq!(act, Some(Action::OpenHtmlPreview));
    dispatch(act.unwrap(), &mut app, &mut ui);
    assert!(matches!(ui.overlays.last(), Some(Overlay::HtmlPreview(_))));

    app.html_server.shutdown();
}

#[test]
fn test_html_resource_routing_in_attachments_and_image_preview_sniff() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    app.page_details.insert(
        summary.page_key.clone(),
        crate::models::OnenotePageDetail {
            summary,
            raw_xhtml: "<html><body><p>Page</p></body></html>".to_string(),
            body_markdown: "Page".to_string(),
            body_plain: "Page".to_string(),
            blocks: Vec::new(),
            resources: vec![
                crate::models::OnenoteResource {
                    element_id: Some("obj:1".to_string()),
                    resource_url: "https://example.com/report.html".to_string(),
                    fullres_url: None,
                    mime_type: "text/html".to_string(),
                    file_name: Some("report.html".to_string()),
                    is_image: false,
                    alt_text: None,
                },
                crate::models::OnenoteResource {
                    element_id: Some("obj:2".to_string()),
                    resource_url: "https://example.com/widget.htm".to_string(),
                    fullres_url: None,
                    mime_type: "application/octet-stream".to_string(),
                    file_name: Some("widget.htm".to_string()),
                    is_image: false,
                    alt_text: None,
                },
                crate::models::OnenoteResource {
                    element_id: Some("img:3".to_string()),
                    resource_url: "https://example.com/photo.png".to_string(),
                    fullres_url: None,
                    mime_type: "image/png".to_string(),
                    file_name: Some("photo.png".to_string()),
                    is_image: true,
                    alt_text: None,
                },
            ],
            primary_div_id: None,
            synced_at: None,
        },
    );

    // 1. Attachments overlay detects .html and .htm resources and routes Enter/v to OpenHtmlResource (NOT ImagePreview)
    let mut tray = crate::ui::overlays::attachments::AttachmentsState::default();
    let active_detail = app.active_page_detail();
    assert_eq!(
        tray.handle(&Action::Input('v'), active_detail),
        OverlayOutcome::CloseAndDispatch(Action::OpenHtmlResource(0))
    );
    assert_eq!(
        tray.handle(&Action::Activate, active_detail),
        OverlayOutcome::CloseAndDispatch(Action::OpenHtmlResource(0))
    );
    tray.select(1);
    assert_eq!(
        tray.handle(&Action::Input('v'), active_detail),
        OverlayOutcome::CloseAndDispatch(Action::OpenHtmlResource(1))
    );
    tray.select(2);
    for action in [Action::Activate, Action::Input('v')] {
        assert_eq!(
            tray.handle(&action, active_detail),
            OverlayOutcome::CloseAndDispatch(Action::OpenImagePreviewAt(2))
        );
    }
    assert_eq!(
        tray.handle(&Action::Input('d'), active_detail),
        OverlayOutcome::CloseAndDispatch(Action::DownloadResource(2))
    );

    // 2. LoadPreviewImage byte sniffer detects HTML masquerading as image/png and routes to Overlay::HtmlPreview
    let fake_png_html = b"<!DOCTYPE html><html><body><h1>Login Required</h1></body></html>";
    let sniffed = crate::ui::app::sniff_preview_bytes_as_html(
        Some("image/png"),
        Some("photo.png"),
        fake_png_html,
    );
    assert!(sniffed.is_some());

    // Real PNG is NOT routed to HTML
    let real_png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    assert!(crate::ui::app::sniff_preview_bytes_as_html(
        Some("image/png"),
        Some("photo.png"),
        real_png
    )
    .is_none());

    // Simulate ImagePreview open -> stale key ignored, matching key swaps ImagePreview for HtmlPreview
    let detail = app.active_page_detail().unwrap();
    let img_ov = ImagePreviewOverlay::from_onenote_page(detail, Some(2)).unwrap();
    let expected_key = img_ov
        .current_cache_key(ui.term_width, ui.term_height, ui.graphics_caps)
        .unwrap();
    ui.overlays.push(Overlay::ImagePreview(img_ov));
    app.inflight_images.insert("hd:stale".to_string());
    app.handle_ui_msg(
        &mut ui,
        UiMsg::ImageRoutedToHtml {
            cache_key: "hd:stale".to_string(),
            title: "stale.html".to_string(),
            html: "<p>stale</p>".to_string(),
        },
    );
    assert!(!app.inflight_images.contains("hd:stale"));
    assert!(matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))));

    app.inflight_images.insert(expected_key.clone());
    app.handle_ui_msg(
        &mut ui,
        UiMsg::ImageRoutedToHtml {
            cache_key: expected_key.clone(),
            title: "photo.png".to_string(),
            html: sniffed.unwrap(),
        },
    );
    assert!(!app.inflight_images.contains(&expected_key));
    assert_eq!(ui.overlays.len(), 1);
    assert!(matches!(ui.overlays.last(), Some(Overlay::HtmlPreview(_))));
}

#[tokio::test]
async fn test_markdown_resource_preview_routing_and_raw_toggle() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    let page_key = summary.page_key.clone();
    app.page_details.insert(
        page_key.clone(),
        crate::models::OnenotePageDetail {
            summary,
            raw_xhtml: "<html><body><p>Page</p></body></html>".to_string(),
            body_markdown: "Page".to_string(),
            body_plain: "Page".to_string(),
            blocks: vec![crate::models::OnenoteBlock {
                element_id: Some("obj:md0".to_string()),
                tag: None,
                raw_html: None,
                kind: crate::models::OnenoteBlockKind::Attachment {
                    resource_index: 0,
                    name: "README.md".to_string(),
                    mime_type: "text/markdown".to_string(),
                    src: "https://example.com/README.md".to_string(),
                },
            }],
            resources: vec![
                crate::models::OnenoteResource {
                    element_id: Some("obj:md0".to_string()),
                    resource_url: "https://example.com/README.md".to_string(),
                    fullres_url: None,
                    mime_type: "text/markdown".to_string(),
                    file_name: Some("README.md".to_string()),
                    is_image: false,
                    alt_text: None,
                },
                crate::models::OnenoteResource {
                    element_id: Some("obj:md1".to_string()),
                    resource_url: "https://example.com/NOTES.md".to_string(),
                    fullres_url: None,
                    mime_type: "application/octet-stream".to_string(),
                    file_name: Some("NOTES.md".to_string()),
                    is_image: false,
                    alt_text: None,
                },
            ],
            primary_div_id: None,
            synced_at: None,
        },
    );

    // 1. Both text/markdown and application/octet-stream (.md) show [MD] badge
    let rows =
        crate::ui::overlays::attachments::rows_from_onenote_page(app.active_page_detail().unwrap());
    assert_eq!(rows.len(), 2);
    assert!(rows[0].is_markdown);
    assert!(rows[0].label().starts_with("[MD] README.md"));
    assert!(rows[1].is_markdown);
    assert!(rows[1].label().starts_with("[MD] NOTES.md"));

    // 2. Enter / v / H in attachments tray dispatch OpenHtmlResource (NOT DownloadResource)
    let mut tray = crate::ui::overlays::attachments::AttachmentsState::default();
    let active_detail = app.active_page_detail();
    assert_eq!(
        tray.handle(&Action::Activate, active_detail),
        OverlayOutcome::CloseAndDispatch(Action::OpenHtmlResource(0))
    );
    assert_eq!(
        tray.handle(&Action::Input('v'), active_detail),
        OverlayOutcome::CloseAndDispatch(Action::OpenHtmlResource(0))
    );
    assert_eq!(
        tray.handle(&Action::Input('H'), active_detail),
        OverlayOutcome::CloseAndDispatch(Action::OpenHtmlResource(0))
    );
    tray.select(1);
    assert_eq!(
        tray.handle(&Action::Activate, active_detail),
        OverlayOutcome::CloseAndDispatch(Action::OpenHtmlResource(1))
    );

    // 3. Clicking resource chip dispatches OpenHtmlResource (starts HTML/MD load task, not download)
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenoteResource(0),
            col: 4,
            row: 4,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(
        ui.tasks
            .first_running()
            .is_some_and(|t| t.label.contains("Loading Markdown 'README.md'")),
        "expected resource chip click to trigger Markdown preview load"
    );

    // 4. Delivering UiMsg::HtmlResourceLoaded opens Overlay::HtmlPreview with SourceKind::Markdown
    let md_payload = "# Title\n\n**bold** | [link](https://example.com)".to_string();
    app.handle_ui_msg(
        &mut ui,
        UiMsg::HtmlResourceLoaded {
            task_id: 1,
            seq: 1,
            page_key,
            title: "README.md".to_string(),
            mime_type: Some("application/octet-stream".to_string()),
            html: md_payload,
        },
    );
    let html_theme = ui.theme.to_html_theme();
    {
        let Some(Overlay::HtmlPreview(ref mut preview)) = ui.overlays.last_mut() else {
            panic!("expected Overlay::HtmlPreview to open for .md resource");
        };
        assert_eq!(
            preview.session.source_kind(),
            bitefoundry_html::SourceKind::Markdown
        );
        assert!(!preview.session.js_active);

        // Rendered mode: 0 raw `**` and 0 raw HTML tags, contains rendered text
        let rendered_text: String = preview
            .session
            .render(80, &html_theme, false)
            .lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_text.contains("Title"), "{rendered_text}");
        assert!(rendered_text.contains("bold"), "{rendered_text}");
        assert!(
            !rendered_text.contains("**"),
            "raw ** leaked:\n{rendered_text}"
        );
        assert!(
            !rendered_text.contains("<h1>"),
            "raw <h1> leaked:\n{rendered_text}"
        );

        // serve_html() compiles Markdown into standalone HTML document for `o`
        let served = preview.serve_html();
        assert!(served.contains("<!DOCTYPE html>"), "{served}");
        assert!(served.contains("<strong>bold</strong>"), "{served}");
    }

    // Pressing `r` toggles Raw Markdown mode showing raw `# Title`
    dispatch(Action::Input('r'), &mut app, &mut ui);
    let Some(Overlay::HtmlPreview(ref mut preview)) = ui.overlays.last_mut() else {
        panic!("expected Overlay::HtmlPreview to stay open after `r`");
    };
    assert!(preview.session.raw_mode);
    let raw_text: String = preview
        .session
        .render(80, &html_theme, false)
        .lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        raw_text.contains("# Title"),
        "expected raw '# Title':\n{raw_text}"
    );
    assert!(
        raw_text.contains("**bold**"),
        "expected raw '**bold**':\n{raw_text}"
    );
}

#[test]
fn test_stacked_confirm_backdrop_click_does_not_quit_or_lose_form_draft() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();

    // Open CreatePage form and enter unsaved draft text
    dispatch(
        Action::OpenOnenoteCreatePage { level: 0 },
        &mut app,
        &mut ui,
    );
    if let Some(Overlay::OnenoteForm(ref mut form)) = ui.overlays.last_mut() {
        form.title = "Important Draft".to_string();
        form.body = "Do not lose this body".to_string();
    }
    // Stack Quit ConfirmDialog on top of OnenoteForm
    dispatch(Action::QuitConfirm, &mut app, &mut ui);
    assert_eq!(ui.overlays.len(), 2);

    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    // Right-click while modal is open must be blocked (no ContextMenu pushed)
    let rclick = ratatui::crossterm::event::MouseEvent {
        kind: ratatui::crossterm::event::MouseEventKind::Down(
            ratatui::crossterm::event::MouseButton::Right,
        ),
        column: 5,
        row: 5,
        modifiers: ratatui::crossterm::event::KeyModifiers::NONE,
    };
    if let Some(act) = crate::ui::event::mouse_to_action(rclick, &ui.hitmap) {
        assert!(!dispatch(act, &mut app, &mut ui));
    }
    assert_eq!(ui.overlays.len(), 2);
    assert!(matches!(ui.overlays.last(), Some(Overlay::Confirm(_))));

    // Clicking outside ConfirmDialog hits OverlayBackdrop, closes ONLY ConfirmDialog, does NOT quit
    let hit = ui.hitmap.hit(0, 0).expect("backdrop must cover (0,0)");
    assert_eq!(hit, HitTarget::OverlayBackdrop);
    let quit = dispatch(
        Action::MouseClick {
            target: hit,
            col: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(!quit, "backdrop click must never trigger Quit");
    assert_eq!(ui.overlays.len(), 1);
    match ui.overlays.last() {
        Some(Overlay::OnenoteForm(form)) => {
            assert_eq!(form.title, "Important Draft");
            assert_eq!(form.body, "Do not lose this body");
        }
        other => panic!("expected OnenoteForm preserved underneath, got {other:?}"),
    }

    // Redraw with only OnenoteForm open -> clicking outside closes form and stashes draft cleanly
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let form_backdrop = ui.hitmap.hit(0, 0).unwrap();
    assert_eq!(form_backdrop, HitTarget::OverlayBackdrop);
    dispatch(
        Action::MouseClick {
            target: form_backdrop,
            col: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());
    let stashed = app
        .drafts
        .get_note("create:me|sec1")
        .expect("backdrop close of OnenoteForm must stash draft");
    assert_eq!(stashed.title, "Important Draft");
    assert_eq!(stashed.body, "Do not lose this body");
}

#[test]
fn test_onenote_form_field_clicks_focus_without_submit_or_newline_and_cancel_and_scroll() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();

    dispatch(
        Action::OpenOnenoteCreatePage { level: 0 },
        &mut app,
        &mut ui,
    );
    if let Some(Overlay::OnenoteForm(ref mut form)) = ui.overlays.last_mut() {
        form.title = "My Note".to_string();
        form.body = (1..=30)
            .map(|i| format!("Line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        form.field = 2; // buttons
    }

    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    // Modal registers OverlayBody, FormSubmit, FormCancel
    assert!(ui.hitmap.region_of(HitTarget::OverlayBody).is_some());
    let submit_rect = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::FormSubmit))
        .expect("FormSubmit button must be registered");
    let cancel_rect = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::FormCancel))
        .expect("FormCancel button must be registered");
    assert!(cancel_rect.x > submit_rect.x);

    // Click title field (index 0): focuses field 0, does NOT jump focus or submit
    let title_rect = ui
        .hitmap
        .region_of(HitTarget::OverlayItem { index: 0 })
        .unwrap();
    dispatch(
        Action::MouseClick {
            target: HitTarget::OverlayItem { index: 0 },
            col: title_rect.x,
            row: title_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    let Some(Overlay::OnenoteForm(form)) = ui.overlays.last() else {
        panic!("form must stay open on title click");
    };
    assert_eq!(form.field, 0);

    // Click body field (index 1): focuses field 1, does NOT append '\n'
    let body_before = form.body.clone();
    let body_rect = ui
        .hitmap
        .region_of(HitTarget::OverlayItem { index: 1 })
        .unwrap();
    dispatch(
        Action::MouseClick {
            target: HitTarget::OverlayItem { index: 1 },
            col: body_rect.x,
            row: body_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    let Some(Overlay::OnenoteForm(form)) = ui.overlays.last() else {
        panic!("form must stay open on body click");
    };
    assert_eq!(form.field, 1);
    assert_eq!(
        form.body, body_before,
        "clicking body field must not insert newline"
    );

    // Wheel scroll up moves body_scroll up
    let scroll_at_bottom = form.body_scroll;
    assert!(
        scroll_at_bottom > 0,
        "30-line body must have positive bottom scroll"
    );
    dispatch(
        Action::MouseScroll {
            delta: -3,
            column: body_rect.x,
            row: body_rect.y,
        },
        &mut app,
        &mut ui,
    );
    let Some(Overlay::OnenoteForm(form)) = ui.overlays.last() else {
        panic!("form must stay open on wheel scroll");
    };
    assert!(form.body_scroll < scroll_at_bottom);
    assert!(!form.follow_body_bottom);

    // Click Cancel button -> closes form and stashes draft cleanly
    dispatch(
        Action::MouseClick {
            target: HitTarget::Button(ButtonId::FormCancel),
            col: cancel_rect.x,
            row: cancel_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());
    assert_eq!(
        app.drafts
            .get_note("create:me|sec1")
            .map(|d| d.title.as_str()),
        Some("My Note")
    );
}

#[test]
fn test_right_click_selects_clicked_page_before_opening_context_menu() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    app.pages.push(OnenotePageSummary {
        page_key: "me|p2".to_string(),
        id: "p2".to_string(),
        scope: OnenoteScope::Me,
        section_id: "sec1".to_string(),
        section_name: Some("Notes".to_string()),
        notebook_id: Some("nb1".to_string()),
        notebook_name: Some("Eng".to_string()),
        title: "Page 2".to_string(),
        level: 0,
        order: 1,
        created_at: None,
        last_modified_at: None,
        content_url: None,
        web_url: None,
        preview_text: None,
        has_todo: false,
    });
    assert_eq!(app.active_page_key.as_deref(), Some("me|p1"));

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    let p2_rect = ui
        .hitmap
        .region_of(HitTarget::OnenotePageItem(1))
        .expect("second page row must be registered");
    let rclick = ratatui::crossterm::event::MouseEvent {
        kind: ratatui::crossterm::event::MouseEventKind::Down(
            ratatui::crossterm::event::MouseButton::Right,
        ),
        column: p2_rect.x + 1,
        row: p2_rect.y,
        modifiers: ratatui::crossterm::event::KeyModifiers::NONE,
    };
    let act = crate::ui::event::mouse_to_action(rclick, &ui.hitmap).unwrap();
    dispatch(act, &mut app, &mut ui);

    assert_eq!(
        app.active_page_key.as_deref(),
        Some("me|p2"),
        "right-click must select the clicked page before opening context menu"
    );
    assert_eq!(ui.focus, Focus::Pages);
    match ui.overlays.last() {
        Some(Overlay::ContextMenu(menu)) => {
            assert_eq!(menu.context, ContextTarget::PageItem);
        }
        other => panic!("expected PageItem ContextMenu, got {other:?}"),
    }

    // Redraw with ContextMenu open, then right-click on NavRow(0) -> replaces ContextMenu
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let nav_rect = ui
        .hitmap
        .region_of(HitTarget::NavRow(0))
        .expect("nav row must remain underneath backdrop");
    let rclick_nav = ratatui::crossterm::event::MouseEvent {
        kind: ratatui::crossterm::event::MouseEventKind::Down(
            ratatui::crossterm::event::MouseButton::Right,
        ),
        column: nav_rect.x + 1,
        row: nav_rect.y,
        modifiers: ratatui::crossterm::event::KeyModifiers::NONE,
    };
    let act_nav = crate::ui::event::mouse_to_action(rclick_nav, &ui.hitmap).unwrap();
    dispatch(act_nav, &mut app, &mut ui);
    assert_eq!(ui.overlays.len(), 1);
    assert_eq!(ui.focus, Focus::Nav);
    match ui.overlays.last() {
        Some(Overlay::ContextMenu(menu)) => {
            assert_eq!(menu.context, ContextTarget::Global);
        }
        other => panic!("expected Global ContextMenu replacement, got {other:?}"),
    }
}

#[test]
fn test_section_ribbon_overflow_cues_group_prefix_and_wheel_scroll() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    app.sections.clear();
    for i in 0..12 {
        app.sections.push(OnenoteSection {
            section_key: format!("me|sec{i}"),
            id: format!("sec{i}"),
            scope: OnenoteScope::Me,
            notebook_id: Some("nb1".to_string()),
            notebook_name: Some("Eng".to_string()),
            parent_section_group_id: (i == 1).then(|| "sg1".to_string()),
            parent_section_group_name: (i == 1).then(|| "Archive".to_string()),
            display_name: format!("Section {i:02}"),
            color: None,
            is_default: i == 0,
            pages_url: None,
            created_at: None,
            last_modified_at: None,
            web_url: None,
        });
    }
    assert_eq!(
        app.sections[1].group_qualified_name(),
        "Archive / Section 01"
    );
    assert_eq!(app.sections[2].group_qualified_name(), "Section 02");
    app.active_section_key = Some("me|sec0".to_string());

    // Renders the frame and returns the ribbon row text.
    let draw = |app: &mut AppState, ui: &mut UiState| -> (String, u16) {
        let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
        terminal
            .draw(|frame| {
                ui::draw(frame, app, ui);
            })
            .unwrap();
        let row = ui
            .hitmap
            .regions()
            .find(|(_, t)| matches!(t, HitTarget::OnenoteSectionTab(_)))
            .map(|(r, _)| r.y)
            .expect("ribbon tabs must be registered");
        let buf = terminal.backend().buffer();
        (
            (0..120)
                .map(|x| buf[(x, row)].symbol().to_string())
                .collect(),
            row,
        )
    };

    // First tab active: tabs overflow to the right only.
    let (row_text, row) = draw(&mut app, &mut ui);
    assert!(
        row_text.contains("[ ▌Archive / Section 01 ]"),
        "group prefix missing: {row_text:?}"
    );
    assert!(
        row_text.contains('›'),
        "right overflow cue missing: {row_text:?}"
    );
    assert!(
        !row_text.contains('‹'),
        "no tab is hidden on the left: {row_text:?}"
    );
    let right_cue_col = (0..120u16)
        .find(|&x| ui.hitmap.hit(row, x).is_some() && row_text.chars().nth(x as usize) == Some('›'))
        .expect("right cue must be clickable");
    let Some(HitTarget::OnenoteSectionOverflow(first_hidden)) = ui.hitmap.hit(row, right_cue_col)
    else {
        panic!("right cue must act as the first hidden tab overflow cue");
    };
    assert!(
        !row_text.contains(&format!("Section {first_hidden:02}")),
        "the cue's tab must be hidden: {row_text:?}"
    );

    // Wheel over a ribbon tab steps the active section, not the canvas.
    let tab0 = ui
        .hitmap
        .region_of(HitTarget::OnenoteSectionTab(0))
        .unwrap();
    ui.onenote_scroll = 0;
    dispatch(
        Action::MouseScroll {
            delta: 3,
            column: tab0.x + 1,
            row: tab0.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(app.active_section_key.as_deref(), Some("me|sec1"));
    assert_eq!(
        ui.onenote_scroll, 0,
        "ribbon wheel must not scroll the Note Canvas"
    );

    // Last tab active: the ribbon scrolls so it shows, with a left cue only.
    app.active_section_key = Some("me|sec11".to_string());
    let (row_text, _) = draw(&mut app, &mut ui);
    assert!(
        row_text.contains("[ ▌Section 11 ]"),
        "active tab must stay visible: {row_text:?}"
    );
    assert!(
        row_text.contains('‹'),
        "left overflow cue missing: {row_text:?}"
    );
    assert!(
        !row_text.contains('›'),
        "no tab is hidden on the right: {row_text:?}"
    );
    let last = ui
        .hitmap
        .region_of(HitTarget::OnenoteSectionTab(11))
        .unwrap();
    dispatch(
        Action::MouseScroll {
            delta: -1,
            column: last.x + 1,
            row: last.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(app.active_section_key.as_deref(), Some("me|sec10"));
}

#[test]
fn test_section_ribbon_hitmap_exact_alignment_with_multiple_tabs() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    app.sections.clear();
    for (i, name) in ["Alpha", "Beta", "Gamma", "Delta"].iter().enumerate() {
        app.sections.push(OnenoteSection {
            section_key: format!("me|sec{i}"),
            id: format!("sec{i}"),
            scope: OnenoteScope::Me,
            notebook_id: Some("nb1".to_string()),
            notebook_name: Some("Eng".to_string()),
            parent_section_group_id: None,
            parent_section_group_name: None,
            display_name: (*name).to_string(),
            color: None,
            is_default: i == 0,
            pages_url: None,
            created_at: None,
            last_modified_at: None,
            web_url: None,
        });
    }
    app.active_section_key = Some("me|sec0".to_string());

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    let tab0 = ui
        .hitmap
        .region_of(HitTarget::OnenoteSectionTab(0))
        .unwrap();
    let buf = terminal.backend().buffer();
    let row_text: String = (0..120)
        .map(|x| buf[(x, tab0.y)].symbol().to_string())
        .collect();

    for (i, name) in ["Alpha", "Beta", "Gamma", "Delta"].iter().enumerate() {
        let rect = ui
            .hitmap
            .region_of(HitTarget::OnenoteSectionTab(i))
            .expect("section tab must be registered");
        let rendered_slice: String = (rect.x..rect.right())
            .map(|x| buf[(x, rect.y)].symbol().to_string())
            .collect();
        assert_eq!(
            rendered_slice,
            format!("[ ▌{name} ]"),
            "tab {i} hitmap must match exact rendered cells (row: {row_text:?})"
        );
    }

    let add_rect = ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::OnenoteNewSection))
        .expect("[+Section S] must be registered");
    let add_slice: String = (add_rect.x..add_rect.right())
        .map(|x| buf[(x, add_rect.y)].symbol().to_string())
        .collect();
    assert_eq!(
        add_slice, "[+Section S]",
        "[+Section S] hitmap must align with zero drift"
    );
}

#[test]
fn test_select_section_updates_active_notebook_key_and_survives_hierarchy_refresh() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let nb2 = OnenoteNotebook {
        notebook_key: "me|nb2".to_string(),
        id: "nb2".to_string(),
        scope: OnenoteScope::Me,
        display_name: "Personal".to_string(),
        color: None,
        is_default: false,
        is_shared: false,
        user_role: None,
        created_at: None,
        last_modified_at: None,
        created_by: None,
        web_url: None,
    };
    let sec2 = OnenoteSection {
        section_key: "me|sec2".to_string(),
        id: "sec2".to_string(),
        scope: OnenoteScope::Me,
        notebook_id: Some("nb2".to_string()),
        notebook_name: Some("Personal".to_string()),
        parent_section_group_id: None,
        parent_section_group_name: None,
        display_name: "Journal".to_string(),
        color: None,
        is_default: false,
        pages_url: None,
        created_at: None,
        last_modified_at: None,
        web_url: None,
    };
    app.notebooks.push(nb2);
    app.sections.push(sec2);
    app.storage
        .upsert_onenote_notebooks(&app.notebooks)
        .unwrap();
    app.storage.upsert_onenote_sections(&app.sections).unwrap();

    dispatch(
        Action::SelectSection("me|sec2".to_string()),
        &mut app,
        &mut ui,
    );
    assert_eq!(app.active_notebook_key.as_deref(), Some("me|nb2"));
    assert_eq!(app.active_section_key.as_deref(), Some("me|sec2"));

    // Subsequent hierarchy update must NOT clobber active_section_key back to nb1/sec1
    let nbs = app.notebooks.clone();
    let secs = app.sections.clone();
    app.handle_core_event(
        &mut ui,
        crate::models::CoreEvent::OnenoteHierarchyUpdated {
            notebooks: nbs,
            section_groups: Vec::new(),
            sections: secs,
        },
    );
    assert_eq!(app.active_notebook_key.as_deref(), Some("me|nb2"));
    assert_eq!(app.active_section_key.as_deref(), Some("me|sec2"));
}

#[test]
fn test_search_overlay_clears_stale_hits_allows_refresh_and_palette_slash_prefill() {
    let (mut app, mut ui, mut nudge_rx) = make_ui_test_harness();
    app.storage
        .upsert_onenote_notebooks(&app.notebooks)
        .unwrap();
    app.storage.upsert_onenote_sections(&app.sections).unwrap();
    app.storage.upsert_onenote_pages(&app.pages).unwrap();

    // Seed stale search result
    app.search_results.push(crate::models::OnenoteSearchHit {
        page_key: "me|p1".to_string(),
        page_id: "p1".to_string(),
        scope: OnenoteScope::Me,
        notebook_name: Some("Eng".to_string()),
        section_id: "sec1".to_string(),
        section_name: Some("Notes".to_string()),
        title: "Stale Hit".to_string(),
        last_modified_at: None,
        snippet: "stale".to_string(),
        web_url: None,
    });

    // Opening fresh SearchOverlay clears stale results and Enter does NOT jump
    dispatch(Action::OpenSearch, &mut app, &mut ui);
    assert!(app.search_results.is_empty());
    dispatch(Action::Activate, &mut app, &mut ui);
    assert!(
        matches!(ui.overlays.last(), Some(Overlay::Search(_))),
        "Enter on empty search query must not jump to stale hit"
    );

    // Ctrl+R / RefreshAll works inside SearchOverlay
    dispatch(Action::RefreshAll, &mut app, &mut ui);
    assert_eq!(nudge_rx.try_recv().ok(), Some(SyncCommand::RefreshAll));
    assert!(matches!(ui.overlays.last(), Some(Overlay::Search(_))));
    dispatch(Action::CloseOverlay, &mut app, &mut ui);

    // CommandPalette `/Page` opens SearchOverlay prefilled with `Page` and runs search
    dispatch(
        Action::OpenOverlay(OverlayKind::CommandPalette),
        &mut app,
        &mut ui,
    );
    for ch in "/Page".chars() {
        dispatch(Action::Input(ch), &mut app, &mut ui);
    }
    dispatch(Action::Activate, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(Overlay::Search(s)) => assert_eq!(s.query, "Page"),
        other => panic!("expected prefilled SearchOverlay, got {other:?}"),
    }
    assert_eq!(app.search_results.len(), 1);
    assert_eq!(app.search_results[0].page_key, "me|p1");
}

#[test]
fn test_pane_hover_scroll_focus_keys_html_close_pill_and_mutation_hygiene() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    app.pages.push(OnenotePageSummary {
        page_key: "me|p2".to_string(),
        id: "p2".to_string(),
        scope: OnenoteScope::Me,
        section_id: "sec1".to_string(),
        section_name: Some("Notes".to_string()),
        notebook_id: Some("nb1".to_string()),
        notebook_name: Some("Eng".to_string()),
        title: "Page 2".to_string(),
        level: 0,
        order: 1,
        created_at: None,
        last_modified_at: None,
        content_url: None,
        web_url: None,
        preview_text: None,
        has_todo: false,
    });

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    // Hover-scroll over empty space in Pages pane selects next page instead of scrolling canvas
    let pages_pane = ui
        .hitmap
        .region_of(HitTarget::PanePages)
        .expect("PanePages container must be registered");
    let empty_y = pages_pane.bottom().saturating_sub(2);
    assert_eq!(
        ui.hitmap.hit(empty_y, pages_pane.x + 1),
        Some(HitTarget::PanePages)
    );
    dispatch(
        Action::MouseScroll {
            delta: 3,
            column: pages_pane.x + 1,
            row: empty_y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(app.active_page_key.as_deref(), Some("me|p2"));
    assert_eq!(ui.onenote_scroll, 0);

    // ScrollTop / ScrollBottom respect Focus::Pages
    ui.focus = Focus::Pages;
    dispatch(Action::ScrollTop, &mut app, &mut ui);
    assert_eq!(app.active_page_key.as_deref(), Some("me|p1"));
    dispatch(Action::ScrollBottom, &mut app, &mut ui);
    assert_eq!(app.active_page_key.as_deref(), Some("me|p2"));

    // HtmlPreview `[✕ Esc]` closes immediately even while editing `<input>`
    let mut html_ov = HtmlPreviewOverlay::new(
        Some("Form".into()),
        r#"<input type="text" name="q" value="abc" />"#.into(),
    );
    html_ov.handle(&Action::Tab, &ui);
    html_ov.handle(&Action::Activate, &ui);
    assert!(html_ov.accepts_text(), "should be editing input");
    ui.overlays.push(Overlay::HtmlPreview(Box::new(html_ov)));
    dispatch(
        Action::MouseClick {
            target: HitTarget::Button(ButtonId::ConfirmCancel),
            col: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(
        ui.overlays.is_empty(),
        "[✕ Esc] must close HtmlPreview immediately even while editing <input>"
    );

    // PageMutated for ToggleTodo (submitted: None) must NOT clear append draft
    app.drafts.set_note(
        "append:me|p2",
        crate::config::NoteDraftEntry {
            title: String::new(),
            body: "Keep my append draft".to_string(),
            base_content: None,
            ..Default::default()
        },
    );
    let detail_p2 = crate::parser::parse_onenote_page_xhtml(
        app.pages[1].clone(),
        "<html><body><p>Body</p></body></html>",
    );
    app.handle_ui_msg(
        &mut ui,
        UiMsg::PageMutated {
            task_id: 1,
            detail: Box::new(detail_p2),
            message: "Marked to-do completed".to_string(),
            submitted: None,
        },
    );
    assert!(
        app.drafts.get_note("append:me|p2").is_some(),
        "ToggleTodo PageMutated must preserve append draft"
    );

    // PageDeleted resets scroll/selection, clears drafts, and evicts image_cache
    ui.onenote_scroll = 15;
    ui.onenote_selected_block = 4;
    let png = composer::encode_rgba_to_png(2, 2, vec![255; 16]).unwrap();
    let rendered = crate::img_preview::decode_and_render_halfblocks(&png, 4, 2, (0, 0, 0)).unwrap();
    app.image_cache
        .insert("thumb:me|p2:0:32:12".to_string(), rendered);
    app.handle_ui_msg(
        &mut ui,
        UiMsg::PageDeleted {
            task_id: 2,
            page_key: "me|p2".to_string(),
        },
    );
    assert_eq!(ui.onenote_scroll, 0);
    assert_eq!(ui.onenote_selected_block, 0);
    assert!(!app.image_cache.contains_key("thumb:me|p2:0:32:12"));
    assert!(app.drafts.get_note("append:me|p2").is_none());
}

#[test]
fn test_theme_picker_live_preview_filter_confirm_esc_revert_and_cli_override() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    ui.theme_preset = ThemePreset::Dark;
    ui.theme_name = None;
    ui.cli_theme_override = None;
    ui.theme = Theme::midnight_dark();
    let original_theme = ui.theme.clone();

    // Push deterministic builtin-only ThemePicker pre-selected to midnight-dark
    let catalog = bitefoundry_theme::discover_themes(&[]);
    ui.theme_before_picker = Some(original_theme.clone());
    ui.overlays.push(Overlay::theme_picker(
        bitefoundry_theme::ThemePickerState::new(catalog, "midnight-dark"),
    ));
    assert!(ui.accepts_text_input());

    // Live preview on `j` (down -> obsidian-dark)
    dispatch(Action::Input('j'), &mut app, &mut ui);
    assert_eq!(
        ui.theme.accent,
        bitefoundry_theme::obsidian_dark().accent,
        "j should live-preview obsidian-dark"
    );
    assert_eq!(ui.theme_name, None, "preview must not persist config");

    // Live preview on `k` (up -> midnight-dark)
    dispatch(Action::Input('k'), &mut app, &mut ui);
    assert_eq!(ui.theme.accent, bitefoundry_theme::midnight_dark().accent);

    // Live preview via `/` filter -> "nord", then Esc clears filter first without closing
    dispatch(Action::Input('/'), &mut app, &mut ui);
    for ch in "nord".chars() {
        dispatch(Action::Input(ch), &mut app, &mut ui);
    }
    assert_eq!(ui.theme.accent, bitefoundry_theme::nord().accent);
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));

    // First Esc clears filter, keeping picker open
    dispatch(Action::CloseOverlay, &mut app, &mut ui);
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));

    // Move down to preview another theme, then second Esc reverts cleanly without saving
    dispatch(Action::MoveDown, &mut app, &mut ui);
    assert_ne!(ui.theme, original_theme);
    dispatch(Action::CloseOverlay, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    assert_eq!(
        ui.theme, original_theme,
        "Esc must revert to exact original theme"
    );
    assert_eq!(ui.theme_name, None);
    assert_eq!(app.config.theme_name, None);

    // Re-open via Settings row 6 (`Color theme`) -> Enter opens ThemePicker on top of Settings
    dispatch(
        Action::OpenOverlay(OverlayKind::Settings),
        &mut app,
        &mut ui,
    );
    if let Some(Overlay::Settings(ref mut s)) = ui.overlays.last_mut() {
        s.select(6);
    }
    dispatch(Action::Activate, &mut app, &mut ui);
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));

    // Filter to "nord" and press Enter to confirm & persist
    dispatch(Action::Input('/'), &mut app, &mut ui);
    for ch in "nord".chars() {
        dispatch(Action::Input(ch), &mut app, &mut ui);
    }
    dispatch(Action::Activate, &mut app, &mut ui);
    assert!(matches!(ui.overlays.last(), Some(Overlay::Settings(_))));
    assert_eq!(ui.theme_name.as_deref(), Some("nord"));
    assert_eq!(app.config.theme_name.as_deref(), Some("nord"));
    assert_eq!(ui.theme.accent, bitefoundry_theme::nord().accent);
    assert_eq!(ui.theme_display_label(), "Nord");
    assert!(
        ui.toasts
            .current()
            .is_some_and(|t| t.message == "Theme saved: Nord"),
        "confirm should emit Theme saved toast"
    );

    // CLI `--theme` override applies in-session without persisting on unrelated config save
    let cfg_with_saved = app.config.clone();
    let mut session_ui = UiState::from_config_with_theme_override_with_env(
        &cfg_with_saved,
        Some("dracula"),
        false,
        bitefoundry_theme::TerminalColorTier::TrueColor,
    );
    assert_eq!(session_ui.theme.accent, bitefoundry_theme::dracula().accent);
    assert_eq!(session_ui.theme_name.as_deref(), Some("nord"));
    assert_eq!(session_ui.cli_theme_override.as_deref(), Some("dracula"));
    dispatch(Action::ToggleDensity, &mut app, &mut session_ui);
    assert_eq!(
        app.config.theme_name.as_deref(),
        Some("nord"),
        "unrelated setting save must not overwrite config with CLI --theme override"
    );
}

fn make_long_page_detail(
    summary: OnenotePageSummary,
    line_count: usize,
) -> crate::models::OnenotePageDetail {
    let mut md = String::new();
    let mut blocks = Vec::new();
    for i in 1..=line_count {
        if i > 1 {
            md.push('\n');
        }
        let text = format!("Line {i:02}: OneNote mouse parity verification body text");
        md.push_str(&text);
        blocks.push(crate::models::OnenoteBlock {
            element_id: Some(format!("p:{i}")),
            tag: None,
            raw_html: Some(format!("<p id=\"p:{i}\">{text}</p>")),
            kind: crate::models::OnenoteBlockKind::Paragraph {
                spans: vec![crate::models::RichSpan::plain(text)],
            },
        });
    }
    crate::models::OnenotePageDetail {
        summary,
        raw_xhtml: format!(
            "<html><body><div id=\"div:main\">{}</div></body></html>",
            md
        ),
        body_markdown: md.clone(),
        body_plain: md,
        blocks,
        resources: Vec::new(),
        primary_div_id: Some("div:main".to_string()),
        synced_at: None,
    }
}

#[test]
fn test_inline_editor_wheel_scroll_moves_editor_not_background_canvas() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    app.page_details
        .insert(summary.page_key.clone(), make_long_page_detail(summary, 60));

    app.open_inline_editor(&mut ui, None);
    assert!(ui.inline_editor.is_some());
    ui.inline_editor
        .as_mut()
        .unwrap()
        .composer
        .set_cursor_byte(0);
    assert_eq!(ui.onenote_scroll, 0);

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    let ed_area = ui.inline_editor.as_ref().unwrap().last_editor_area;
    assert!(ed_area.width > 10 && ed_area.height > 5);
    assert_eq!(ui.inline_editor.as_ref().unwrap().scroll_offset, 0);

    // Wheel down over inline editor scrolls inline_editor, NOT background ui.onenote_scroll
    let col = ed_area.x + 4;
    let row = ed_area.y + 2;
    dispatch(
        Action::MouseScroll {
            delta: 6,
            column: col,
            row,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.inline_editor.as_ref().unwrap().scroll_offset, 6);
    assert_eq!(
        ui.onenote_scroll, 0,
        "background onenote_scroll must stay untouched while scrolling inline editor"
    );

    // Redrawing preserves manual wheel scroll instead of snapping back to cursor row 0
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    assert_eq!(ui.inline_editor.as_ref().unwrap().scroll_offset, 6);
    assert_eq!(ui.onenote_scroll, 0);

    // Wheel up moves inline editor back up
    dispatch(
        Action::MouseScroll {
            delta: -3,
            column: col,
            row,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.inline_editor.as_ref().unwrap().scroll_offset, 3);
    assert_eq!(ui.onenote_scroll, 0);
}

#[test]
fn test_theme_picker_mouse_hover_filter_preview_confirm_and_outside_cancel() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    ui.theme = Theme::midnight_dark();
    let original = ui.theme.clone();

    let catalog = bitefoundry_theme::discover_themes(&[]);
    ui.theme_before_picker = Some(original.clone());
    ui.overlays.push(Overlay::theme_picker(
        bitefoundry_theme::ThemePickerState::new(catalog.clone(), "midnight-dark"),
    ));

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    assert!(!ui.theme_picker_layout.row_rects.is_empty());

    // Hover a non-selected row
    let (hover_idx, hover_rect) = ui.theme_picker_layout.row_rects[4];
    dispatch(
        Action::MouseMove {
            col: hover_rect.x + 2,
            row: hover_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.theme_picker_hover, Some(hover_idx));

    // Clicking filter bar activates filter typing
    let filter = ui.theme_picker_layout.filter_area;
    dispatch(
        Action::MouseClick {
            target: HitTarget::OverlayBody,
            col: filter.x + 1,
            row: filter.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    if let Some(Overlay::ThemePicker(ref picker)) = ui.overlays.last() {
        assert!(picker.filter_active);
    } else {
        panic!("expected ThemePicker to remain open");
    }

    // Single-clicking a different theme row live-previews it
    let (target_idx, target_rect) = ui.theme_picker_layout.row_rects[3];
    dispatch(
        Action::MouseClick {
            target: HitTarget::OverlayBody,
            col: target_rect.x + 2,
            row: target_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));
    if let Some(Overlay::ThemePicker(ref picker)) = ui.overlays.last() {
        assert_eq!(picker.selected, target_idx);
        let expected_accent = picker.selected_entry().unwrap().tokens.accent;
        assert_eq!(ui.theme.accent, expected_accent);
    }

    // Clicking outside the modal cancels and reverts to original theme
    dispatch(
        Action::MouseClick {
            target: HitTarget::OverlayBackdrop,
            col: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());
    assert_eq!(ui.theme, original);
    assert_eq!(ui.theme_picker_hover, None);

    // Reopen, single-click a row to preview, then click same row again to confirm
    ui.theme_before_picker = Some(original);
    ui.overlays.push(Overlay::theme_picker(
        bitefoundry_theme::ThemePickerState::new(catalog, "midnight-dark"),
    ));
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let (_, row_rect) = ui.theme_picker_layout.row_rects[5];
    let expected_id = if let Some(Overlay::ThemePicker(ref p)) = ui.overlays.last() {
        p.entries[p.filtered[5]].id.clone()
    } else {
        unreachable!()
    };
    dispatch(
        Action::MouseClick {
            target: HitTarget::OverlayBody,
            col: row_rect.x + 2,
            row: row_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))));
    // Second click on already-selected row confirms & saves
    dispatch(
        Action::MouseClick {
            target: HitTarget::OverlayBody,
            col: row_rect.x + 2,
            row: row_rect.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.overlays.is_empty());
    assert_eq!(ui.theme_name.as_deref(), Some(expected_id.as_str()));
}

#[tokio::test]
async fn test_image_preview_toolbar_pills_mouse_controls() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    let detail = crate::models::OnenotePageDetail {
        summary: summary.clone(),
        raw_xhtml: String::new(),
        body_markdown: String::new(),
        body_plain: String::new(),
        blocks: Vec::new(),
        resources: vec![
            crate::models::OnenoteResource {
                element_id: Some("img:1".to_string()),
                resource_url: "https://example.com/a.png".to_string(),
                fullres_url: None,
                mime_type: "image/png".to_string(),
                file_name: Some("a.png".to_string()),
                is_image: true,
                alt_text: None,
            },
            crate::models::OnenoteResource {
                element_id: Some("img:2".to_string()),
                resource_url: "https://example.com/b.png".to_string(),
                fullres_url: None,
                mime_type: "image/png".to_string(),
                file_name: Some("b.png".to_string()),
                is_image: true,
                alt_text: None,
            },
        ],
        primary_div_id: None,
        synced_at: None,
    };
    let preview = ImagePreviewOverlay::from_onenote_page(&detail, Some(0)).unwrap();
    ui.overlays.push(Overlay::ImagePreview(preview));

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    for btn in [
        ButtonId::ImagePrev,
        ButtonId::ImageNext,
        ButtonId::ImageZoomOut,
        ButtonId::ImageZoomIn,
        ButtonId::ImageFit,
        ButtonId::ImageProtocol,
    ] {
        assert!(
            ui.hitmap.region_of(HitTarget::Button(btn)).is_some(),
            "expected ImagePreview toolbar pill {btn:?}"
        );
    }

    let click_btn = |btn: ButtonId, app: &mut AppState, ui: &mut UiState| {
        let r = ui.hitmap.region_of(HitTarget::Button(btn)).unwrap();
        dispatch(
            Action::MouseClick {
                target: HitTarget::Button(btn),
                col: r.x,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            },
            app,
            ui,
        );
    };

    click_btn(ButtonId::ImageNext, &mut app, &mut ui);
    let Some(Overlay::ImagePreview(ref ov)) = ui.overlays.last() else {
        panic!("ImagePreview should stay open");
    };
    assert_eq!(ov.index, 1);

    click_btn(ButtonId::ImagePrev, &mut app, &mut ui);
    let Some(Overlay::ImagePreview(ref ov)) = ui.overlays.last() else {
        panic!("ImagePreview should stay open");
    };
    assert_eq!(ov.index, 0);

    click_btn(ButtonId::ImageZoomIn, &mut app, &mut ui);
    let Some(Overlay::ImagePreview(ref ov)) = ui.overlays.last() else {
        panic!("ImagePreview should stay open");
    };
    assert_eq!(ov.zoom_pct, 125);

    click_btn(ButtonId::ImageZoomOut, &mut app, &mut ui);
    let Some(Overlay::ImagePreview(ref ov)) = ui.overlays.last() else {
        panic!("ImagePreview should stay open");
    };
    assert_eq!(ov.zoom_pct, 100);

    click_btn(ButtonId::ImageZoomIn, &mut app, &mut ui);
    click_btn(ButtonId::ImageFit, &mut app, &mut ui);
    let Some(Overlay::ImagePreview(ref ov)) = ui.overlays.last() else {
        panic!("ImagePreview should stay open");
    };
    assert_eq!(ov.zoom_pct, 100);

    let prev_proto = ui.graphics_caps.protocol;
    click_btn(ButtonId::ImageProtocol, &mut app, &mut ui);
    assert_ne!(ui.graphics_caps.protocol, prev_proto);
    assert!(matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))));
}

#[test]
fn test_drag_selection_persists_until_explicit_copy_or_clear() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent};
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    app.page_details
        .insert(summary.page_key.clone(), make_long_page_detail(summary, 10));

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    let mut redraw = |app: &mut AppState, ui: &mut UiState| {
        terminal
            .draw(|frame| {
                ui::draw(frame, app, ui);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    };
    redraw(&mut app, &mut ui);

    let block_rect = ui
        .hitmap
        .region_of(HitTarget::OnenoteBlock(0))
        .expect("expected OnenoteBlock(0) in hitmap");
    let select = |app: &mut AppState, ui: &mut UiState| {
        dispatch(
            Action::MouseClick {
                target: HitTarget::OnenoteBlock(0),
                col: block_rect.x + 2,
                row: block_rect.y,
                modifiers: KeyModifiers::NONE,
            },
            app,
            ui,
        );
        dispatch(
            Action::MouseDrag {
                col: block_rect.x + 15,
                row: block_rect.y,
            },
            app,
            ui,
        );
    };

    // Down arms a pending selection without opening the inline editor; drag activates it.
    ui.clicks.reset();
    select(&mut app, &mut ui);
    assert!(ui.inline_editor.is_none());
    assert!(ui.drag_selection.is_active());
    let buf = redraw(&mut app, &mut ui);
    assert!(
        buf[(block_rect.x + 5, block_rect.y)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "active drag selection must apply REVERSED highlight"
    );

    // Release commits a persistent selection: highlight stays, nothing is copied yet.
    dispatch(
        Action::MouseUp {
            col: block_rect.x + 15,
            row: block_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.has_selection());
    assert!(ui.pending_osc52.is_none(), "mouse-up must not auto-copy");
    let buf = redraw(&mut app, &mut ui);
    assert!(buf[(block_rect.x + 5, block_rect.y)]
        .modifier
        .contains(ratatui::style::Modifier::REVERSED));

    // Ctrl+C copies (clipboard + OSC 52 + toast) and does not quit.
    let ctrl_c = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &mut ui,
    );
    assert_eq!(ctrl_c, Some(Action::CopyDragSelection));
    assert!(!dispatch(ctrl_c.unwrap(), &mut app, &mut ui));
    let osc = ui
        .pending_osc52
        .take()
        .expect("expected OSC 52 clipboard sequence");
    assert!(osc.contains("]52;c;"));
    assert!(
        ui.toasts
            .current()
            .is_some_and(|t| t.message.starts_with("Copied selection (")),
        "expected Copied selection toast"
    );
    assert!(ui.drag_selection.has_selection());
    assert_eq!(
        ui.drag_selection.selected_text().as_deref(),
        Some("Line 01: OneNo")
    );

    // `y` copies in read mode without starting the `y` leader.
    let y = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(y, Some(Action::CopyDragSelection));
    dispatch(y.unwrap(), &mut app, &mut ui);
    assert!(ui.pending_osc52.take().is_some());
    assert!(ui.leader.is_none());

    // Esc clears the selection and is consumed (no overlay/editor side effects).
    let esc = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(esc, Some(Action::ClearDragSelection));
    dispatch(esc.unwrap(), &mut app, &mut ui);
    assert!(!ui.drag_selection.has_selection());
    let buf = redraw(&mut app, &mut ui);
    assert!(!buf[(block_rect.x + 5, block_rect.y)]
        .modifier
        .contains(ratatui::style::Modifier::REVERSED));
    // Without a selection, `y` is the normal leader again.
    assert_eq!(
        crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
            &mut ui,
        ),
        Some(Action::BeginLeader('y'))
    );

    // A new click clears a committed selection.
    ui.clicks.reset();
    select(&mut app, &mut ui);
    dispatch(
        Action::MouseUp {
            col: block_rect.x + 15,
            row: block_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.has_selection());
    ui.clicks.reset();
    dispatch(
        Action::MouseClick {
            target: HitTarget::Button(ButtonId::OnenoteToggleHrefs),
            col: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.drag_selection.has_selection());
}

#[test]
fn test_drag_selection_edge_scroll_copies_offscreen_rows() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent};
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    let title = summary.title.clone();
    app.page_details
        .insert(summary.page_key.clone(), make_long_page_detail(summary, 60));

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    let mut redraw = |app: &mut AppState, ui: &mut UiState| {
        terminal
            .draw(|frame| {
                ui::draw(frame, app, ui);
            })
            .unwrap();
    };
    redraw(&mut app, &mut ui);
    let pane = ui.pane_canvas_rect;
    assert_eq!(ui.onenote_scroll, 0);

    ui.clicks.reset();
    dispatch(
        Action::MouseClick {
            target: HitTarget::PaneCanvas,
            col: pane.x,
            row: pane.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    dispatch(
        Action::MouseDrag {
            col: pane.x + 10,
            row: pane.y + 3,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_active());
    redraw(&mut app, &mut ui);

    // Dragging past the bottom edge auto-scrolls the canvas one row per drag event.
    for _ in 0..5 {
        dispatch(
            Action::MouseDrag {
                col: pane.x + 10,
                row: pane.bottom(),
            },
            &mut app,
            &mut ui,
        );
        redraw(&mut app, &mut ui);
    }
    assert_eq!(ui.onenote_scroll, 5);

    dispatch(
        Action::MouseUp {
            col: pane.x + 10,
            row: pane.bottom() - 1,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.has_selection());

    // The selection still covers the title row that scrolled offscreen.
    let text = ui.drag_selection.selected_text().expect("selected text");
    let rows: Vec<&str> = text.split('\n').collect();
    assert_eq!(rows.len(), usize::from(pane.height) + 5);
    assert!(
        rows[0].contains(&title),
        "offscreen title row missing: {text}"
    );

    let ctrl_c = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &mut ui,
    );
    dispatch(ctrl_c.unwrap(), &mut app, &mut ui);
    assert!(ui.pending_osc52.is_some());
}

#[test]
fn test_click_tracker_double_click_blocks_pages_and_450ms_window() {
    use std::time::{Duration, Instant};

    // Deterministic 450ms ClickTracker boundary check
    let mut tracker = bitefoundry_tui_mouse::ClickTracker::new();
    let t0 = Instant::now();
    let p = ratatui::layout::Position::new(10, 5);
    assert_eq!(
        tracker.record_at(p, t0),
        bitefoundry_tui_mouse::ClickKind::Single
    );
    assert_eq!(
        tracker.record_at(p, t0 + Duration::from_millis(450)),
        bitefoundry_tui_mouse::ClickKind::Double
    );
    assert_eq!(
        tracker.record_at(p, t0 + Duration::from_millis(901)),
        bitefoundry_tui_mouse::ClickKind::Single
    );

    // Double-clicking a canvas block opens inline editor while single-click only selects
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    app.page_details
        .insert(summary.page_key.clone(), make_long_page_detail(summary, 5));

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    let blk = ui.hitmap.region_of(HitTarget::OnenoteBlock(1)).unwrap();
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenoteBlock(1),
            col: blk.x + 2,
            row: blk.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.onenote_selected_block, 1);
    assert!(ui.inline_editor.is_none());

    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenoteBlock(1),
            col: blk.x + 2,
            row: blk.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.inline_editor.is_some());
}

#[test]
fn test_pane_divider_drag_scrollbar_and_alt_m_mouse_capture_toggle() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    app.page_details
        .insert(summary.page_key.clone(), make_long_page_detail(summary, 60));

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    // 1. NavRail divider drag resize + clamp
    let nav_div = ui
        .hitmap
        .region_of(HitTarget::PaneDivider(
            crate::ui::hitmap::DividerId::NavRail,
        ))
        .expect("expected NavRail PaneDivider in hitmap");
    dispatch(
        Action::MouseClick {
            target: HitTarget::PaneDivider(crate::ui::hitmap::DividerId::NavRail),
            col: nav_div.x + 1,
            row: nav_div.y + 2,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.divider_drag.is_dragging());
    dispatch(
        Action::MouseDrag {
            col: nav_div.x + 11,
            row: nav_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.nav_rail_width, Some(36));
    dispatch(
        Action::MouseDrag {
            col: 119,
            row: nav_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.nav_rail_width, Some(60));
    dispatch(
        Action::MouseUp {
            col: 119,
            row: nav_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.divider_drag.is_dragging());
    assert_eq!(ui.nav_rail_width, Some(60));

    // 2. PageList divider registered & draggable
    let page_div = ui
        .hitmap
        .region_of(HitTarget::PaneDivider(
            crate::ui::hitmap::DividerId::PageList,
        ))
        .expect("expected PageList PaneDivider in hitmap");
    dispatch(
        Action::MouseClick {
            target: HitTarget::PaneDivider(crate::ui::hitmap::DividerId::PageList),
            col: page_div.x + 1,
            row: page_div.y + 2,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    dispatch(
        Action::MouseDrag {
            col: page_div.x + 6,
            row: page_div.y + 2,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.page_list_width.is_some());
    dispatch(
        Action::MouseUp {
            col: page_div.x + 6,
            row: page_div.y + 2,
        },
        &mut app,
        &mut ui,
    );

    // 3. Main canvas scrollbar click (PageDown) & thumb drag
    let sb_target = ui
        .hitmap
        .regions()
        .find_map(|(_, t)| match *t {
            HitTarget::Scrollbar {
                id: crate::ui::hitmap::ScrollbarId::Canvas,
                geom,
            } => Some(geom),
            _ => None,
        })
        .expect("expected Canvas Scrollbar hit target for 60-line page");
    assert!(sb_target.is_scrollable());
    let below_thumb = sb_target.track.bottom().saturating_sub(1);
    dispatch(
        Action::MouseClick {
            target: HitTarget::Scrollbar {
                id: crate::ui::hitmap::ScrollbarId::Canvas,
                geom: sb_target,
            },
            col: sb_target.track.x,
            row: below_thumb,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.onenote_scroll > 0);

    // Grab thumb & drag to bottom
    dispatch(
        Action::MouseClick {
            target: HitTarget::Scrollbar {
                id: crate::ui::hitmap::ScrollbarId::Canvas,
                geom: sb_target,
            },
            col: sb_target.track.x,
            row: sb_target.thumb_top,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.scrollbar_drag.is_dragging());
    dispatch(
        Action::MouseDrag {
            col: sb_target.track.x,
            row: sb_target.track.bottom(),
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(ui.onenote_scroll, sb_target.max_scroll());
    dispatch(
        Action::MouseUp {
            col: sb_target.track.x,
            row: sb_target.track.bottom(),
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.scrollbar_drag.is_dragging());

    // 4. Alt+M toggles mouse capture & requests terminal sync
    let alt_m = ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('m'),
        ratatui::crossterm::event::KeyModifiers::ALT,
    );
    assert_eq!(
        crate::ui::event::key_to_action(alt_m, Focus::Canvas, &ui.keymap, true),
        Some(Action::ToggleMouseCapture)
    );
    assert!(ui.hover.capture_enabled);
    dispatch(Action::ToggleMouseCapture, &mut app, &mut ui);
    assert!(!ui.hover.capture_enabled);
    assert!(ui.mouse_capture_sync_needed);
    dispatch(Action::ToggleMouseCapture, &mut app, &mut ui);
    assert!(ui.hover.capture_enabled);
}

fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn wave_s2_pane_zoom_korean_ime_esc_unzoom_and_text_input_guard() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut app, mut ui, _rx) = make_ui_test_harness();
    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();

    // Unzoomed baseline draws nav pane + page list + canvas
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    assert_eq!(ui.zoomed_pane, None);
    assert!(ui.pane_nav_rect.width > 0);
    assert!(ui.pane_pages_rect.width > 0);
    let baseline_canvas_w = ui.pane_canvas_rect.width;

    // `z` toggles zoom on active canvas pane
    let act_z = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(act_z, Some(Action::ToggleZoom));
    dispatch(act_z.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, Some(Focus::Canvas));
    assert_eq!(ui.focus, Focus::Canvas);

    // Zoomed render expands canvas full-width, hides nav/pages, shows ZOOM badge & [z] Unzoom button
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    assert_eq!(ui.pane_nav_rect.width, 0);
    assert_eq!(ui.pane_pages_rect.width, 0);
    assert!(ui.pane_canvas_rect.width > baseline_canvas_w);
    let zoomed_text = buffer_text(&terminal);
    assert!(zoomed_text.contains("ZOOM"), "text:\n{zoomed_text}");
    let unzoom_hint = if ui.theme.supports_tonal_surfaces() {
        "z Unzoom"
    } else {
        "[z] Unzoom"
    };
    assert!(zoomed_text.contains(unzoom_hint), "text:\n{zoomed_text}");
    assert!(ui
        .hitmap
        .region_of(HitTarget::Button(ButtonId::ZoomToggle))
        .is_some());

    // `Esc` unzooms when no overlay/leader/editor is active
    let act_esc = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(act_esc, Some(Action::CloseOverlay));
    dispatch(act_esc.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, None);

    // Korean 2-beolsik `ㅋ` and `Shift+ㅋ` (`Z`) toggle zoom cleanly
    let act_ko = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅋ'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(act_ko, Some(Action::ToggleZoom));
    dispatch(act_ko.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, Some(Focus::Canvas));

    let act_ko_shift = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅋ'), KeyModifiers::SHIFT),
        &mut ui,
    );
    assert_eq!(act_ko_shift, Some(Action::ToggleZoom));
    dispatch(act_ko_shift.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, None);

    // Typing `z` or `ㅋ` inside Search overlay or inline editor MUST NOT toggle zoom
    dispatch(Action::OpenSearch, &mut app, &mut ui);
    assert!(ui.accepts_text_input());
    let in_search = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(in_search, Some(Action::Input('z')));
    dispatch(in_search.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.zoomed_pane, None);
    dispatch(Action::CloseOverlay, &mut app, &mut ui);
}

#[test]
fn wave_s2_list_focus_preview_scroll_and_korean_ime() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut app, mut ui, _rx) = make_ui_test_harness();
    ui.pane_canvas_rect = ratatui::layout::Rect::new(40, 2, 70, 24);

    for list_focus in [Focus::Nav, Focus::Pages] {
        ui.focus = list_focus;
        ui.onenote_scroll = 0;

        // Shift+J (+3 lines) without changing focus
        let j_down = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT),
            &mut ui,
        );
        assert_eq!(j_down, Some(Action::PreviewScrollDown));
        dispatch(j_down.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.focus, list_focus);
        assert_eq!(ui.onenote_scroll, 3);

        // Korean Shift+ㅓ -> Shift+J (+3 lines)
        let ko_j = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('ㅓ'), KeyModifiers::SHIFT),
            &mut ui,
        );
        assert_eq!(ko_j, Some(Action::PreviewScrollDown));
        dispatch(ko_j.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.focus, list_focus);
        assert_eq!(ui.onenote_scroll, 6);

        // Ctrl+D (+half-page = 12)
        let ctrl_d = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            &mut ui,
        );
        assert_eq!(ctrl_d, Some(Action::PreviewScrollHalfPageDown));
        dispatch(ctrl_d.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.focus, list_focus);
        assert_eq!(ui.onenote_scroll, 18);

        // Korean Ctrl+ㅇ -> Ctrl+D (+half-page = 12)
        let ko_ctrl_d = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('ㅇ'), KeyModifiers::CONTROL),
            &mut ui,
        );
        assert_eq!(ko_ctrl_d, Some(Action::PreviewScrollHalfPageDown));
        dispatch(ko_ctrl_d.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.onenote_scroll, 30);

        // Shift+K (-3 lines) and Korean Shift+ㅏ (-3 lines)
        let k_up = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT),
            &mut ui,
        );
        assert_eq!(k_up, Some(Action::PreviewScrollUp));
        dispatch(k_up.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.onenote_scroll, 27);

        let ko_k = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('ㅏ'), KeyModifiers::SHIFT),
            &mut ui,
        );
        assert_eq!(ko_k, Some(Action::PreviewScrollUp));
        dispatch(ko_k.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.onenote_scroll, 24);

        // Ctrl+U (-half-page = 12) and Korean Ctrl+ㅕ (-half-page = 12)
        let ctrl_u = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            &mut ui,
        );
        assert_eq!(ctrl_u, Some(Action::PreviewScrollHalfPageUp));
        dispatch(ctrl_u.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.onenote_scroll, 12);

        let ko_ctrl_u = crate::ui::event::resolve_key_with_leader(
            KeyEvent::new(KeyCode::Char('ㅕ'), KeyModifiers::CONTROL),
            &mut ui,
        );
        assert_eq!(ko_ctrl_u, Some(Action::PreviewScrollHalfPageUp));
        dispatch(ko_ctrl_u.unwrap(), &mut app, &mut ui);
        assert_eq!(ui.onenote_scroll, 0);
        assert_eq!(ui.focus, list_focus);
    }

    // In Focus::Canvas, Ctrl+D still toggles density as before
    ui.focus = Focus::Canvas;
    let canvas_ctrl_d = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        &mut ui,
    );
    assert_eq!(canvas_ctrl_d, Some(Action::ToggleDensity));
}

#[test]
fn wave_s2_which_key_leaders_g_and_y_with_korean_ime_and_popup_render() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut app, mut ui, _rx) = make_ui_test_harness();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

    // `g` opens Go leader & renders docked `which-key` popup
    let g_press = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(g_press, Some(Action::BeginLeader('g')));
    dispatch(g_press.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.leader.map(|l| l.leader), Some('g'));

    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let popup_text = buffer_text(&terminal);
    assert!(popup_text.contains("g · Go"), "text:\n{popup_text}");
    assert!(
        popup_text.contains("Go to Notebooks sidebar"),
        "text:\n{popup_text}"
    );
    let esc_hint = if ui.theme.supports_tonal_surfaces() {
        "Esc Cancel"
    } else {
        "[Esc] Cancel"
    };
    assert!(popup_text.contains(esc_hint), "text:\n{popup_text}");

    // `gn` focuses Notebooks sidebar and clears leader
    let n_chord = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(n_chord, Some(Action::LeaderChord('n')));
    dispatch(n_chord.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.leader, None);
    assert_eq!(ui.focus, Focus::Nav);

    // Korean `ㅎ` (`g`) + `ㅔ` (`p`) focuses Pages
    let ko_g = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅎ'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(ko_g, Some(Action::BeginLeader('g')));
    dispatch(ko_g.unwrap(), &mut app, &mut ui);
    let ko_p = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅔ'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(ko_p, Some(Action::LeaderChord('p')));
    dispatch(ko_p.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.focus, Focus::Pages);

    // `gr` focuses Reader/Canvas
    dispatch(Action::BeginLeader('g'), &mut app, &mut ui);
    dispatch(Action::LeaderChord('r'), &mut app, &mut ui);
    assert_eq!(ui.focus, Focus::Canvas);

    // `gg` jumps to top of canvas
    ui.onenote_scroll = 25;
    dispatch(Action::BeginLeader('g'), &mut app, &mut ui);
    dispatch(Action::LeaderChord('g'), &mut app, &mut ui);
    assert_eq!(ui.onenote_scroll, 0);

    // `y` opens Yank leader & renders `y · Yank` popup; `Esc` cancels cleanly
    let y_press = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(y_press, Some(Action::BeginLeader('y')));
    dispatch(y_press.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.leader.map(|l| l.leader), Some('y'));

    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let yank_text = buffer_text(&terminal);
    assert!(yank_text.contains("y · Yank"), "text:\n{yank_text}");
    assert!(
        yank_text.contains("Copy web link / URL"),
        "text:\n{yank_text}"
    );
    assert!(yank_text.contains("Copy page ID"), "text:\n{yank_text}");

    let esc_cancel = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut ui,
    );
    assert_eq!(esc_cancel, Some(Action::CancelLeader));
    dispatch(esc_cancel.unwrap(), &mut app, &mut ui);
    assert_eq!(ui.leader, None);

    // Registry SSOT resolves all `y` chords cleanly (`ym`, `yy`, `yl`, `yi`)
    let scope = OnenoteActionScope::Canvas;
    assert_eq!(
        ONENOTE_ACTIONS.resolve_leader_chord('y', 'm', scope),
        Some(OnenoteActionId::YankMarkdown)
    );
    assert_eq!(
        ONENOTE_ACTIONS.resolve_leader_chord('y', 'y', scope),
        Some(OnenoteActionId::YankMarkdownQuick)
    );
    assert_eq!(
        ONENOTE_ACTIONS.resolve_leader_chord('y', 'l', scope),
        Some(OnenoteActionId::YankWebLink)
    );
    assert_eq!(
        ONENOTE_ACTIONS.resolve_leader_chord('y', 'i', scope),
        Some(OnenoteActionId::YankPageId)
    );
}

#[test]
fn wave_s2_destructive_delete_confirm_enforces_shift_y_and_korean_shift_yo() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut app, mut ui, _rx) = make_ui_test_harness();

    // Opening delete confirmation pushes a DestructiveUppercaseY confirm modal with blast radius
    dispatch(Action::ConfirmDeleteOnenotePage, &mut app, &mut ui);
    match ui.overlays.last() {
        Some(Overlay::Confirm(dialog)) => {
            assert_eq!(
                dialog.spec.friction,
                bitefoundry_tui_chrome::ConfirmFriction::DestructiveUppercaseY
            );
            assert!(dialog.spec.blast_radius.iter().any(|(k, _)| k == "Page"));
            assert!(dialog.spec.blast_radius.iter().any(|(k, _)| k == "Section"));
        }
        other => panic!("expected destructive Confirm overlay, got {other:?}"),
    }

    // Enter, lowercase `y`, and unshifted Korean `ㅛ` MUST NOT close or confirm
    for ignored in [
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('ㅛ'), KeyModifiers::NONE),
    ] {
        let act = crate::ui::event::resolve_key_with_leader(ignored, &mut ui).unwrap();
        dispatch(act, &mut app, &mut ui);
        assert!(
            matches!(ui.overlays.last(), Some(Overlay::Confirm(_))),
            "destructive confirm must remain open after {ignored:?}"
        );
    }

    // Esc cancels cleanly
    let esc = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut ui,
    )
    .unwrap();
    dispatch(esc, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());

    // Re-open with a safe action to verify Korean Shift+ㅛ confirms through full event routing
    ui.overlays.push(Overlay::confirm_destructive(
        "Delete OneNote Page",
        "Permanent action",
        vec![("Page".to_string(), "Page 1".to_string())],
        Some(Action::ShowToast("confirmed".to_string())),
    ));
    let ko_shift_yo = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Char('ㅛ'), KeyModifiers::SHIFT),
        &mut ui,
    );
    assert_eq!(ko_shift_yo, Some(Action::Input('Y')));
    dispatch(ko_shift_yo.unwrap(), &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    assert_eq!(
        ui.toasts.current().map(|t| t.message.as_str()),
        Some("confirmed")
    );
}

#[test]
fn delete_page_confirm_keeps_its_target_when_another_page_becomes_active() {
    let (mut app, mut ui, _rx) = make_ui_test_harness();
    dispatch(Action::ConfirmDeleteOnenotePage, &mut app, &mut ui);

    // A page created in the background becomes active while the confirm is open.
    let mut created = app.pages[0].clone();
    created.page_key = "me|p-new".to_string();
    created.id = "p-new".to_string();
    let preview = crate::parser::parse_onenote_page_xhtml(created.clone(), "<p>New</p>");
    let task_id = ui.tasks.start("Creating page");
    app.handle_ui_msg(
        &mut ui,
        UiMsg::PageCreated {
            submitted: Default::default(),
            task_id,
            section_key: "me|sec1".to_string(),
            page: created,
            preview_detail: Box::new(preview),
        },
    );
    assert_eq!(app.active_page_key.as_deref(), Some("me|p-new"));

    let Some(Overlay::Confirm(dialog)) = ui.overlays.last_mut() else {
        panic!("delete confirm must stay open");
    };
    assert_eq!(
        dialog.handle(&Action::Input('Y')),
        crate::ui::overlays::OverlayOutcome::CloseAndDispatch(Action::DeleteOnenotePage {
            page_key: "me|p1".to_string(),
        })
    );
}

#[test]
fn wave_s2_color_tiers_and_ascii_icons_render_cleanly() {
    let (mut app, mut ui, _rx) = make_ui_test_harness();
    ui.icons = bitefoundry_tui_chrome::ASCII_ICONS;
    ui.zoomed_pane = Some(Focus::Canvas);
    app.syncing = true;

    let presets = [
        ThemePreset::Dark,
        ThemePreset::Ansi256,
        ThemePreset::Ansi16,
        ThemePreset::NoColor,
    ];
    for preset in presets {
        ui.theme_preset = preset;
        ui.theme = Theme::detect(preset);
        let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
        terminal
            .draw(|frame| {
                ui::draw(frame, &mut app, &mut ui);
            })
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(
            text.contains("[Z] ZOOM"),
            "ASCII zoom icon missing for {preset:?}:\n{text}"
        );
        assert!(
            text.contains("[z] Unzoom"),
            "Unzoom hint missing for {preset:?}:\n{text}"
        );
        assert!(
            text.contains(" | "),
            "ASCII status separator missing for {preset:?}:\n{text}"
        );
        assert!(
            !text.contains('📓') && !text.contains('⤢') && !text.contains('⠋'),
            "Unicode chrome leaked in ASCII mode for {preset:?}:\n{text}"
        );
    }
}

#[test]
fn wave_dd_page_to_section_drag_validation_move_copy_and_cancellation() {
    use crate::ui::app::{should_delete_source_after_copy, OnenoteDragPayload};
    use bitefoundry_tui_mouse::DropPosition;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};

    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    app.sections.push(OnenoteSection {
        section_key: "me|sec2".to_string(),
        id: "sec2".to_string(),
        scope: OnenoteScope::Me,
        notebook_id: Some("nb1".to_string()),
        notebook_name: Some("Eng".to_string()),
        parent_section_group_id: None,
        parent_section_group_name: None,
        display_name: "Archive".to_string(),
        color: None,
        is_default: false,
        pages_url: None,
        created_at: None,
        last_modified_at: None,
        web_url: None,
    });
    app.sections.push(OnenoteSection {
        section_key: "site:s1|sec_site".to_string(),
        id: "sec_site".to_string(),
        scope: OnenoteScope::Site {
            site_id: "s1".to_string(),
            site_name: Some("Site".to_string()),
        },
        notebook_id: Some("nb1".to_string()),
        notebook_name: Some("Eng".to_string()),
        parent_section_group_id: None,
        parent_section_group_name: None,
        display_name: "SiteSec".to_string(),
        color: None,
        is_default: false,
        pages_url: None,
        created_at: None,
        last_modified_at: None,
        web_url: None,
    });
    app.notebooks[0].scope = OnenoteScope::Me;

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();

    let page0 = ui
        .hitmap
        .region_of(HitTarget::OnenotePageItem(0))
        .expect("page 0 must be registered in wide mode");
    let tab0 = ui
        .hitmap
        .region_of(HitTarget::OnenoteSectionTab(0))
        .expect("section tab 0 must be registered");
    let tab1 = ui
        .hitmap
        .region_of(HitTarget::OnenoteSectionTab(1))
        .expect("section tab 1 must be registered");

    // 1. Plain Down on OnenotePageItem arms item_drag (NOT drag_selection) with copy_only = false.
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenotePageItem(0),
            col: page0.x + 2,
            row: page0.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_pending());
    assert!(!ui.drag_selection.is_pending() && !ui.drag_selection.is_active());
    assert_eq!(
        ui.item_drag.pending_or_active_payload(),
        Some(&OnenoteDragPayload {
            page_key: "me|p1".to_string(),
            page_id: "p1".to_string(),
            title: "Page 1".to_string(),
            source_section_key: "me|sec1".to_string(),
            copy_only: false,
        })
    );

    // 2. Dragging over SAME section tab produces invalid feedback ("Already in section").
    dispatch(
        Action::MouseDrag {
            col: tab0.x + 2,
            row: tab0.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    let fb_same = ui
        .item_drag
        .active_feedback()
        .expect("expected invalid feedback on same section");
    assert!(!fb_same.valid);
    assert_eq!(fb_same.label, "Already in section");

    // 3. Dragging over DIFFERENT valid section tab produces valid Into feedback ("Archive").
    dispatch(
        Action::MouseDrag {
            col: tab1.x + 2,
            row: tab1.y,
        },
        &mut app,
        &mut ui,
    );
    let fb_valid = ui
        .item_drag
        .active_feedback()
        .expect("expected valid feedback on Archive section");
    assert!(fb_valid.valid);
    assert_eq!(fb_valid.label, "Archive");
    assert!(matches!(
        &fb_valid.position,
        DropPosition::Into(dest) if dest.section_key == "me|sec2" && dest.section_name == "Archive"
    ));

    // Render with active drag: floating ghost renders cleanly above workspace panes.
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let frame_str = buffer_text(&terminal);
    assert!(
        frame_str.contains("Page 1") && frame_str.contains("Archive"),
        "expected drag ghost on screen:\n{frame_str}"
    );

    // 4. Esc cancels active drag cleanly.
    let esc = crate::ui::event::resolve_key_with_leader(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &mut ui,
    )
    .unwrap();
    dispatch(esc, &mut app, &mut ui);
    assert!(ui.item_drag.is_idle(), "Esc must cancel active item drag");

    // 5. Ctrl+Down sets copy_only = true and feedback label "Copy → Archive".
    ui.clicks.reset();
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenotePageItem(0),
            col: page0.x + 2,
            row: page0.y,
            modifiers: KeyModifiers::CONTROL,
        },
        &mut app,
        &mut ui,
    );
    assert_eq!(
        ui.item_drag
            .pending_or_active_payload()
            .map(|p| p.copy_only),
        Some(true)
    );
    dispatch(
        Action::MouseDrag {
            col: tab1.x + 2,
            row: tab1.y,
        },
        &mut app,
        &mut ui,
    );
    let fb_copy = ui.item_drag.active_feedback().unwrap();
    assert!(fb_copy.valid);
    assert_eq!(fb_copy.label, "Copy → Archive");

    // Right-click cancels active drag without pushing a ContextMenu.
    dispatch(
        Action::MouseRightClick {
            col: tab1.x + 2,
            row: tab1.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.overlays.is_empty());

    // 6. Opening an overlay cancels an active drag.
    ui.clicks.reset();
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenotePageItem(0),
            col: page0.x + 2,
            row: page0.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    dispatch(
        Action::MouseDrag {
            col: tab1.x + 2,
            row: tab1.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    dispatch(Action::OpenOverlay(OverlayKind::Help), &mut app, &mut ui);
    assert!(ui.item_drag.is_idle(), "opening overlay must cancel drag");
    ui.overlays.clear();

    // 7. Site-scoped section rejects drop with "Site scope copy unsupported by Graph".
    let site_nb = OnenoteNotebook {
        notebook_key: "site:s1|nb_site".to_string(),
        id: "nb_site".to_string(),
        scope: OnenoteScope::Site {
            site_id: "s1".to_string(),
            site_name: Some("Site".to_string()),
        },
        display_name: "SiteNB".to_string(),
        color: None,
        is_default: false,
        is_shared: true,
        user_role: None,
        created_at: None,
        last_modified_at: None,
        created_by: None,
        web_url: None,
    };
    app.notebooks.push(site_nb);
    app.sections.push(OnenoteSection {
        section_key: "site:s1|sec_site_a".to_string(),
        id: "sec_site_a".to_string(),
        scope: OnenoteScope::Site {
            site_id: "s1".to_string(),
            site_name: Some("Site".to_string()),
        },
        notebook_id: Some("nb_site".to_string()),
        notebook_name: Some("SiteNB".to_string()),
        parent_section_group_id: None,
        parent_section_group_name: None,
        display_name: "SiteA".to_string(),
        color: None,
        is_default: true,
        pages_url: None,
        created_at: None,
        last_modified_at: None,
        web_url: None,
    });
    app.sections.push(OnenoteSection {
        section_key: "site:s1|sec_site_b".to_string(),
        id: "sec_site_b".to_string(),
        scope: OnenoteScope::Site {
            site_id: "s1".to_string(),
            site_name: Some("Site".to_string()),
        },
        notebook_id: Some("nb_site".to_string()),
        notebook_name: Some("SiteNB".to_string()),
        parent_section_group_id: None,
        parent_section_group_name: None,
        display_name: "SiteB".to_string(),
        color: None,
        is_default: false,
        pages_url: None,
        created_at: None,
        last_modified_at: None,
        web_url: None,
    });
    app.active_notebook_key = Some("site:s1|nb_site".to_string());
    app.active_section_key = Some("site:s1|sec_site_a".to_string());
    app.pages = vec![OnenotePageSummary {
        page_key: "site:s1|ps1".to_string(),
        id: "ps1".to_string(),
        scope: OnenoteScope::Site {
            site_id: "s1".to_string(),
            site_name: Some("Site".to_string()),
        },
        section_id: "sec_site_a".to_string(),
        section_name: Some("SiteA".to_string()),
        notebook_id: Some("nb_site".to_string()),
        notebook_name: Some("SiteNB".to_string()),
        title: "Site Page".to_string(),
        level: 0,
        order: 0,
        created_at: None,
        last_modified_at: None,
        content_url: None,
        web_url: None,
        preview_text: None,
        has_todo: false,
    }];
    app.active_page_key = Some("site:s1|ps1".to_string());
    terminal
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let sp0 = ui.hitmap.region_of(HitTarget::OnenotePageItem(0)).unwrap();
    let stab1 = ui
        .hitmap
        .region_of(HitTarget::OnenoteSectionTab(1))
        .unwrap();
    ui.clicks.reset();
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenotePageItem(0),
            col: sp0.x + 2,
            row: sp0.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    dispatch(
        Action::MouseDrag {
            col: stab1.x + 2,
            row: stab1.y,
        },
        &mut app,
        &mut ui,
    );
    let fb_site = ui.item_drag.active_feedback().unwrap();
    assert!(!fb_site.valid);
    assert_eq!(fb_site.label, "Site scope copy unsupported by Graph");
    // Releasing on invalid Site target cancels without starting any task.
    dispatch(
        Action::MouseUp {
            col: stab1.x + 2,
            row: stab1.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.tasks.first_running().is_none());

    // 8. Pure invariant matrix for verified-copy-before-delete rule.
    use crate::graph::copy::{CopyPageOutcome, CopyPageStatus};
    let mk_outcome =
        |ok: bool, status: CopyPageStatus, new_page_key: Option<&str>| CopyPageOutcome {
            ok,
            status,
            source_page_id: "p1".to_string(),
            source_page_key: "me|p1".to_string(),
            destination_section_id: "sec2".to_string(),
            destination_section_key: "me|sec2".to_string(),
            operation_id: "op1".to_string(),
            operation_url: "https://graph.microsoft.com/v1.0/me/onenote/operations/op1".to_string(),
            new_page_id: new_page_key.map(|_| "p_new".to_string()),
            new_page_key: new_page_key.map(str::to_string),
            error: None,
        };
    let verified = mk_outcome(true, CopyPageStatus::Completed, Some("me|p_new"));
    assert!(should_delete_source_after_copy(false, &verified));
    assert!(!should_delete_source_after_copy(true, &verified));
    assert!(!should_delete_source_after_copy(
        false,
        &mk_outcome(false, CopyPageStatus::Completed, Some("me|p_new"))
    ));
    assert!(!should_delete_source_after_copy(
        false,
        &mk_outcome(true, CopyPageStatus::Completed, None)
    ));
    assert!(!should_delete_source_after_copy(
        false,
        &mk_outcome(false, CopyPageStatus::Pending, None)
    ));
    assert!(!should_delete_source_after_copy(
        false,
        &mk_outcome(false, CopyPageStatus::Failed, None)
    ));
    assert!(!should_delete_source_after_copy(
        false,
        &mk_outcome(false, CopyPageStatus::VerificationFailed, None)
    ));
    assert!(!should_delete_source_after_copy(
        false,
        &mk_outcome(false, CopyPageStatus::StatusUnavailable, None)
    ));
}

#[test]
fn wave_dd_overflow_cue_and_narrow_page_step_exclusion_plus_alt_drag_and_canvas_selection() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    app.sections.clear();
    for i in 0..12 {
        app.sections.push(OnenoteSection {
            section_key: format!("me|sec{i}"),
            id: format!("sec{i}"),
            scope: OnenoteScope::Me,
            notebook_id: Some("nb1".to_string()),
            notebook_name: Some("Eng".to_string()),
            parent_section_group_id: None,
            parent_section_group_name: None,
            display_name: format!("Section {i:02}"),
            color: None,
            is_default: i == 0,
            pages_url: None,
            created_at: None,
            last_modified_at: None,
            web_url: None,
        });
    }
    app.active_section_key = Some("me|sec0".to_string());
    app.pages[0].section_id = "sec0".to_string();
    app.pages.push(OnenotePageSummary {
        page_key: "me|p2".to_string(),
        id: "p2".to_string(),
        scope: OnenoteScope::Me,
        section_id: "sec0".to_string(),
        section_name: Some("Section 00".to_string()),
        notebook_id: Some("nb1".to_string()),
        notebook_name: Some("Eng".to_string()),
        title: "Page 2".to_string(),
        level: 0,
        order: 1,
        created_at: None,
        last_modified_at: None,
        content_url: None,
        web_url: None,
        preview_text: None,
        has_todo: false,
    });
    let summary = app.pages[0].clone();
    app.page_details
        .insert(summary.page_key.clone(), make_long_page_detail(summary, 5));

    // 1. Wide mode: dragging a page over ribbon overflow cue `›` MUST NOT register drop feedback.
    let mut wide_term = Terminal::new(TestBackend::new(120, 34)).unwrap();
    wide_term
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let page0 = ui.hitmap.region_of(HitTarget::OnenotePageItem(0)).unwrap();
    let overflow_rect = ui
        .hitmap
        .regions()
        .find_map(|(r, t)| matches!(t, HitTarget::OnenoteSectionOverflow(_)).then_some(*r))
        .expect("expected ribbon overflow cue OnenoteSectionOverflow");
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenotePageItem(0),
            col: page0.x + 1,
            row: page0.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    dispatch(
        Action::MouseDrag {
            col: overflow_rect.x,
            row: overflow_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_active());
    assert!(
        ui.item_drag.active_feedback().is_none(),
        "ribbon overflow cue must NEVER be treated as a drop-target section"
    );
    dispatch(
        Action::MouseUp {
            col: overflow_rect.x,
            row: overflow_rect.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.tasks.first_running().is_none());

    // 2. Alt+Down on OnenotePageItem preserves DragSelectionState instead of starting item_drag.
    ui.clicks.reset();
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenotePageItem(0),
            col: page0.x + 1,
            row: page0.y,
            modifiers: KeyModifiers::ALT,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle(), "Alt+Down must not start item drag");
    assert!(
        ui.drag_selection.is_pending(),
        "Alt+Down must arm text drag selection"
    );
    dispatch(
        Action::MouseDrag {
            col: page0.x + 8,
            row: page0.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_active());
    dispatch(
        Action::MouseUp {
            col: page0.x + 8,
            row: page0.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.drag_selection.is_active());

    // 3. Note Canvas text selection remains completely unaffected.
    let blk = ui.hitmap.region_of(HitTarget::OnenoteBlock(0)).unwrap();
    ui.clicks.reset();
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenoteBlock(0),
            col: blk.x + 1,
            row: blk.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.item_drag.is_idle());
    assert!(ui.drag_selection.is_pending());
    dispatch(
        Action::MouseDrag {
            col: blk.x + 10,
            row: blk.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(ui.drag_selection.is_active());
    dispatch(
        Action::MouseUp {
            col: blk.x + 10,
            row: blk.y,
        },
        &mut app,
        &mut ui,
    );
    assert!(!ui.drag_selection.is_active());

    // 4. Narrow mode (< 76 cols): compact [◀] / [▶] buttons use OnenotePageStep and NEVER start drags.
    ui.narrow_pane = crate::ui::app::NarrowPane::Canvas;
    let mut narrow_term = Terminal::new(TestBackend::new(70, 24)).unwrap();
    narrow_term
        .draw(|frame| {
            ui::draw(frame, &mut app, &mut ui);
        })
        .unwrap();
    let rendered: String = narrow_term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    let (prev, next) = if ui.icons.is_ascii() {
        ("[<]", "[>]")
    } else {
        ("[◀]", "[▶]")
    };
    assert!(rendered.contains(prev) && rendered.contains(next));
    let step_hit = ui
        .hitmap
        .regions()
        .find_map(|(r, t)| match *t {
            HitTarget::OnenotePageStep(idx) => Some((*r, idx)),
            _ => None,
        })
        .expect("narrow compact page bar must register OnenotePageStep");
    assert!(
        ui.hitmap.region_of(HitTarget::OnenotePageItem(0)).is_none(),
        "narrow compact bar must not register draggable OnenotePageItem"
    );
    dispatch(
        Action::MouseClick {
            target: HitTarget::OnenotePageStep(step_hit.1),
            col: step_hit.0.x,
            row: step_hit.0.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut app,
        &mut ui,
    );
    assert!(
        ui.item_drag.is_idle(),
        "clicking narrow [◀]/[▶] button must NEVER start page drag"
    );
    assert_eq!(app.active_page_key.as_deref(), Some("me|p2"));
}

#[test]
fn wave_dd_ui_msg_moved_and_copied_update_state_and_toasts() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let tid_copy = ui.tasks.start("Copying");
    app.handle_ui_msg(
        &mut ui,
        UiMsg::PageCopiedOrMoved {
            task_id: tid_copy,
            source_page_key: "me|p1".to_string(),
            source_section_key: "me|sec1".to_string(),
            dest_section_key: "me|sec2".to_string(),
            dest_section_name: "Archive".to_string(),
            new_page_key: "me|p1_copy".to_string(),
            title: "Page 1".to_string(),
            copy_only: true,
        },
    );
    assert_eq!(
        ui.toasts.current().map(|t| t.message.as_str()),
        Some("Copied \"Page 1\" → Archive")
    );
    assert_eq!(app.pages.len(), 1, "copy must keep source page in list");

    let tid_move = ui.tasks.start("Moving");
    app.handle_ui_msg(
        &mut ui,
        UiMsg::PageCopiedOrMoved {
            task_id: tid_move,
            source_page_key: "me|p1".to_string(),
            source_section_key: "me|sec1".to_string(),
            dest_section_key: "me|sec2".to_string(),
            dest_section_name: "Archive".to_string(),
            new_page_key: "me|p1_moved".to_string(),
            title: "Page 1".to_string(),
            copy_only: false,
        },
    );
    assert_eq!(
        ui.toasts.current().map(|t| t.message.as_str()),
        Some("Moved \"Page 1\" → Archive")
    );
    assert!(
        app.pages.is_empty(),
        "move must remove source page from active source section list"
    );
}

#[tokio::test]
async fn image_preview_prunes_unreachable_hd_renders_on_switch_zoom_and_close() {
    let (mut app, mut ui, _nudge_rx) = make_ui_test_harness();
    let summary = app.pages[0].clone();
    let image = |n: u8| crate::models::OnenoteResource {
        element_id: Some(format!("img:{n}")),
        resource_url: format!("https://example.com/{n}.png"),
        fullres_url: None,
        mime_type: "image/png".to_string(),
        file_name: Some(format!("{n}.png")),
        is_image: true,
        alt_text: None,
    };
    let detail = crate::models::OnenotePageDetail {
        summary: summary.clone(),
        raw_xhtml: String::new(),
        body_markdown: String::new(),
        body_plain: String::new(),
        blocks: Vec::new(),
        resources: vec![image(1), image(2)],
        primary_div_id: None,
        synced_at: None,
    };
    let png = composer::encode_rgba_to_png(2, 2, vec![255; 16]).unwrap();
    let img = crate::img_preview::decode_and_render_halfblocks(&png, 4, 2, (0, 0, 0)).unwrap();
    let thumb = format!("thumb:{}:0:4x2", summary.page_key);
    app.image_cache.insert(thumb.clone(), img.clone());
    ui.overlays.push(Overlay::ImagePreview(
        ImagePreviewOverlay::from_onenote_page(&detail, Some(0)).unwrap(),
    ));
    let current_key = |ui: &UiState| match ui.overlays.last() {
        Some(Overlay::ImagePreview(p)) => p
            .current_cache_key(ui.term_width, ui.term_height, ui.graphics_caps)
            .unwrap(),
        _ => panic!("image preview should be open"),
    };

    for action in [Action::Input(']'), Action::Input('+')] {
        let before = current_key(&ui);
        app.image_cache.insert(before.clone(), img.clone());
        dispatch(action, &mut app, &mut ui);
        assert_ne!(current_key(&ui), before);
        assert!(!app.image_cache.contains_key(&before));
        assert!(app.image_cache.contains_key(&thumb));
    }

    app.image_cache.insert(current_key(&ui), img.clone());
    dispatch(Action::CloseOverlay, &mut app, &mut ui);
    assert!(ui.overlays.is_empty());
    assert!(app.image_cache.keys().all(|k| !k.starts_with("hd:")));
    assert!(app.image_cache.contains_key(&thumb));
}
