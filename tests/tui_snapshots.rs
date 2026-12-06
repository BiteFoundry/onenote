//! Deterministic Ratatui `TestBackend` snapshot tests for `onenote-cli`.
//!
//! Uses `insta` to lock rendered TUI frames across responsive layouts (`120x36`,
//! `80x24`, `72x24`), inline href display, all three in-place WYSIWYG inline
//! editor modes (`Rendered`, `LivePreview`, `Source`), and core modal overlays
//! (New Page Form, FTS5 Search, Settings, Confirm, Help).
//!
//! All fixtures use fixed virtual POSIX paths, in-memory SQLite storage, explicit
//! dark theme, disabled live graphics probing, empty drafts/toasts, and deterministic
//! timestamps so snapshots match byte-for-byte on Windows, macOS, and Linux CI.

use std::path::PathBuf;

use onenote_cli::{
    auth::{AuthManager, StoredTokens},
    config::{AppConfig, DensityMode, DraftStore, ThemePreset},
    graph::GraphClient,
    img_preview::{TerminalGraphicsCaps, TerminalImageProtocol},
    models::{OnenoteNotebook, OnenotePageSummary, OnenoteScope, OnenoteSection, UserProfile},
    parser::parse_onenote_page_xhtml,
    storage::Storage,
    sync::{FocusTarget, SyncCommand, SyncController},
    ui::{
        self,
        action::Action,
        app::{AppState, Focus, NarrowPane, UiMsg, UiState},
        inline_editor::EditorMode,
        overlays::{
            confirm::ConfirmDialog, onenote_form::OnenoteFormOverlay, search::SearchOverlay,
            settings::SettingsState, HelpOverlay, Overlay,
        },
        theme::Theme,
    },
};
use ratatui::{
    backend::TestBackend,
    buffer::{Buffer, CellDiffOption},
    Terminal,
};
use tokio::sync::{mpsc, watch};

/// Converts a Ratatui [`Buffer`] into a deterministic, human-readable UTF-8 string
/// suitable for `insta::assert_snapshot!`.
///
/// Each row is extracted cell-by-cell (skipping continuation cells of double-width
/// glyphs), trailing spaces are trimmed per line, and rows are joined with `\n`.
fn buffer_to_snapshot_string(buf: &Buffer) -> String {
    let area = buf.area;
    let mut lines = Vec::with_capacity(area.height as usize);
    for y in area.top()..area.bottom() {
        let mut row = String::with_capacity(area.width as usize);
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell((x, y)) {
                if cell.diff_option == CellDiffOption::Skip {
                    continue;
                }
                let sym = cell.symbol();
                if sym.is_empty() {
                    row.push(' ');
                } else {
                    row.push_str(sym);
                }
            }
        }
        lines.push(row.trim_end_matches(' ').to_string());
    }
    lines.join("\n")
}

/// Renders a single frame of the full TUI into a `TestBackend` of size `width x height`
/// and returns its deterministic text snapshot representation.
fn render_snapshot(app: &mut AppState, ui: &mut UiState, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create test terminal");
    terminal
        .draw(|frame| {
            let _ = ui::draw(frame, app, ui);
        })
        .expect("draw test frame");
    buffer_to_snapshot_string(terminal.backend().buffer())
}

/// Replaces the host-dependent `Config file` value inside the Settings modal with a
/// fixed POSIX path while preserving exact box border alignment across operating systems.
fn scrub_settings_config_path(rendered: &str) -> String {
    const LABEL: &str = " Config file                 ";
    const REPLACEMENT: &str = "/config/onenote-cli/config.toml";

    rendered
        .lines()
        .map(|line| {
            let Some(label_idx) = line.find(LABEL) else {
                return line.to_string();
            };
            let value_start = label_idx + LABEL.len();
            let rest = &line[value_start..];
            let Some(border_rel) = rest.find('│') else {
                return line.to_string();
            };
            let slot_width = rest[..border_rel].chars().count();
            let mut scrubbed_val = REPLACEMENT.to_string();
            if scrubbed_val.chars().count() > slot_width {
                scrubbed_val = scrubbed_val.chars().take(slot_width).collect();
            } else {
                let pad = slot_width.saturating_sub(scrubbed_val.chars().count());
                scrubbed_val.extend(std::iter::repeat_n(' ', pad));
            }
            format!(
                "{}{}{}",
                &line[..value_start],
                scrubbed_val,
                &rest[border_rel..]
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct SnapshotFixture {
    app: AppState,
    ui: UiState,
}

impl SnapshotFixture {
    fn new() -> Self {
        let cfg = AppConfig {
            theme: ThemePreset::Dark,
            density: DensityMode::Cozy,
            show_nav_rail: true,
            inline_images: false,
            show_inline_hrefs: false,
            notify: true,
            download_dir: "/downloads/onenote".to_string(),
            ..AppConfig::default()
        };

        let dummy_tokens = StoredTokens {
            access_token: "snapshot-token".to_string(),
            refresh_token: None,
            expires_at: 2_000_000_000,
            client_id: "snapshot-client".to_string(),
            tenant_id: "acme-corp".to_string(),
            user_id: Some("usr-alex-chen".to_string()),
            user_display_name: Some("Alex Chen".to_string()),
            user_email: Some("alex.chen@acme.example".to_string()),
            auth_mode: "snapshot".to_string(),
        };

        let auth = AuthManager::from_tokens(cfg.clone(), dummy_tokens);
        let graph = GraphClient::new(cfg.clone(), auth.clone()).expect("graph client");
        let storage = Storage::open_in_memory().expect("in-memory sqlite");
        let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
        let (nudge_tx, _nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
        let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);
        let (ui_tx, _ui_rx) = mpsc::unbounded_channel::<UiMsg>();

        let mut app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
        app.download_dir = PathBuf::from("/downloads/onenote");
        app.drafts = DraftStore::default();
        app.profile = Some(UserProfile {
            id: "usr-alex-chen".to_string(),
            display_name: "Alex Chen".to_string(),
            email: Some("alex.chen@acme.example".to_string()),
            job_title: Some("Staff Systems Engineer".to_string()),
            department: Some("Platform Engineering".to_string()),
        });
        app.syncing = false;
        app.sync_summary = "Synced · FTS5 ready".to_string();

        let team_scope = OnenoteScope::Group {
            group_id: "grp-eng".to_string(),
            group_name: Some("Acme Engineering".to_string()),
        };
        let ops_scope = OnenoteScope::Site {
            site_id: "site-sre".to_string(),
            site_name: Some("SRE Hub".to_string()),
        };

        let notebooks = vec![
            OnenoteNotebook {
                notebook_key: "me|nb-eng".to_string(),
                id: "nb-eng".to_string(),
                scope: OnenoteScope::Me,
                display_name: "Acme Engineering".to_string(),
                color: Some("#7719AA".to_string()),
                is_default: true,
                is_shared: false,
                user_role: Some("Owner".to_string()),
                created_at: Some("2026-01-12T09:00:00Z".to_string()),
                last_modified_at: Some("2026-11-19T16:40:00Z".to_string()),
                created_by: Some("Alex Chen".to_string()),
                web_url: Some("https://acme.example/onenote/acme-engineering".to_string()),
            },
            OnenoteNotebook {
                notebook_key: "group:grp-eng|nb-platform".to_string(),
                id: "nb-platform".to_string(),
                scope: team_scope.clone(),
                display_name: "Core Specs".to_string(),
                color: Some("#388BFD".to_string()),
                is_default: false,
                is_shared: true,
                user_role: Some("Contributor".to_string()),
                created_at: Some("2026-03-04T11:20:00Z".to_string()),
                last_modified_at: Some("2026-11-18T14:10:00Z".to_string()),
                created_by: Some("Maya Patel".to_string()),
                web_url: Some("https://acme.example/onenote/platform-specs".to_string()),
            },
            OnenoteNotebook {
                notebook_key: "site:site-sre|nb-runbooks".to_string(),
                id: "nb-runbooks".to_string(),
                scope: ops_scope.clone(),
                display_name: "SRE Ops".to_string(),
                color: Some("#3FB950".to_string()),
                is_default: false,
                is_shared: true,
                user_role: Some("Contributor".to_string()),
                created_at: Some("2026-05-20T08:00:00Z".to_string()),
                last_modified_at: Some("2026-11-17T21:15:00Z".to_string()),
                created_by: Some("Jordan Lee".to_string()),
                web_url: Some("https://acme.example/onenote/incident-runbooks".to_string()),
            },
            OnenoteNotebook {
                notebook_key: "me|nb-personal".to_string(),
                id: "nb-personal".to_string(),
                scope: OnenoteScope::Me,
                display_name: "1:1 & Notes".to_string(),
                color: Some("#D29922".to_string()),
                is_default: false,
                is_shared: false,
                user_role: Some("Owner".to_string()),
                created_at: Some("2026-02-01T10:00:00Z".to_string()),
                last_modified_at: Some("2026-11-19T11:05:00Z".to_string()),
                created_by: Some("Alex Chen".to_string()),
                web_url: Some("https://acme.example/onenote/scratchpad".to_string()),
            },
        ];

        let sections = vec![
            OnenoteSection {
                section_key: "me|sec-arch".to_string(),
                id: "sec-arch".to_string(),
                scope: OnenoteScope::Me,
                notebook_id: Some("nb-eng".to_string()),
                notebook_name: Some("Acme Engineering".to_string()),
                parent_section_group_id: None,
                parent_section_group_name: None,
                display_name: "Architecture".to_string(),
                color: Some("#A371F7".to_string()),
                is_default: true,
                pages_url: None,
                created_at: None,
                last_modified_at: Some("2026-11-19T16:40:00Z".to_string()),
                web_url: None,
            },
            OnenoteSection {
                section_key: "me|sec-release".to_string(),
                id: "sec-release".to_string(),
                scope: OnenoteScope::Me,
                notebook_id: Some("nb-eng".to_string()),
                notebook_name: Some("Acme Engineering".to_string()),
                parent_section_group_id: None,
                parent_section_group_name: None,
                display_name: "Release Ops".to_string(),
                color: Some("#388BFD".to_string()),
                is_default: false,
                pages_url: None,
                created_at: None,
                last_modified_at: Some("2026-11-18T17:20:00Z".to_string()),
                web_url: None,
            },
            OnenoteSection {
                section_key: "me|sec-sprint".to_string(),
                id: "sec-sprint".to_string(),
                scope: OnenoteScope::Me,
                notebook_id: Some("nb-eng".to_string()),
                notebook_name: Some("Acme Engineering".to_string()),
                parent_section_group_id: None,
                parent_section_group_name: None,
                display_name: "Sprint 42".to_string(),
                color: Some("#3FB950".to_string()),
                is_default: false,
                pages_url: None,
                created_at: None,
                last_modified_at: Some("2026-11-19T09:10:00Z".to_string()),
                web_url: None,
            },
            OnenoteSection {
                section_key: "me|sec-adrs".to_string(),
                id: "sec-adrs".to_string(),
                scope: OnenoteScope::Me,
                notebook_id: Some("nb-eng".to_string()),
                notebook_name: Some("Acme Engineering".to_string()),
                parent_section_group_id: None,
                parent_section_group_name: None,
                display_name: "ADRs".to_string(),
                color: Some("#D29922".to_string()),
                is_default: false,
                pages_url: None,
                created_at: None,
                last_modified_at: Some("2026-11-15T14:00:00Z".to_string()),
                web_url: None,
            },
            OnenoteSection {
                section_key: "group:grp-eng|sec-api".to_string(),
                id: "sec-api".to_string(),
                scope: team_scope,
                notebook_id: Some("nb-platform".to_string()),
                notebook_name: Some("Core Specs".to_string()),
                parent_section_group_id: None,
                parent_section_group_name: None,
                display_name: "Graph API v2".to_string(),
                color: Some("#39C5CF".to_string()),
                is_default: true,
                pages_url: None,
                created_at: None,
                last_modified_at: None,
                web_url: None,
            },
            OnenoteSection {
                section_key: "site:site-sre|sec-oncall".to_string(),
                id: "sec-oncall".to_string(),
                scope: ops_scope,
                notebook_id: Some("nb-runbooks".to_string()),
                notebook_name: Some("SRE Ops".to_string()),
                parent_section_group_id: None,
                parent_section_group_name: None,
                display_name: "On-Call Playbooks".to_string(),
                color: Some("#F85149".to_string()),
                is_default: true,
                pages_url: None,
                created_at: None,
                last_modified_at: None,
                web_url: None,
            },
        ];

        let page1_summary = OnenotePageSummary {
            page_key: "me|page-rfc".to_string(),
            id: "page-rfc".to_string(),
            scope: OnenoteScope::Me,
            section_id: "sec-arch".to_string(),
            section_name: Some("Architecture".to_string()),
            notebook_id: Some("nb-eng".to_string()),
            notebook_name: Some("Acme Engineering".to_string()),
            title: "Q4 Architecture RFC".to_string(),
            level: 0,
            order: 0,
            created_at: Some("2026-11-14T10:00:00Z".to_string()),
            last_modified_at: Some("2026-11-19T16:40:00Z".to_string()),
            content_url: None,
            web_url: Some("https://acme.example/onenote/pages/q4-platform-rfc".to_string()),
            preview_text: Some(
                "Edge cache topology, WAL replication, and rollout checklist".to_string(),
            ),
            has_todo: true,
        };

        let page2_summary = OnenotePageSummary {
            page_key: "me|page-migration".to_string(),
            id: "page-migration".to_string(),
            scope: OnenoteScope::Me,
            section_id: "sec-arch".to_string(),
            section_name: Some("Architecture".to_string()),
            notebook_id: Some("nb-eng".to_string()),
            notebook_name: Some("Acme Engineering".to_string()),
            title: "Migration Cutover".to_string(),
            level: 1,
            order: 1,
            created_at: Some("2026-11-16T09:15:00Z".to_string()),
            last_modified_at: Some("2026-11-19T15:12:00Z".to_string()),
            content_url: None,
            web_url: Some("https://acme.example/onenote/pages/migration-plan".to_string()),
            preview_text: Some(
                "Dual-write shadow verification and canary cutover steps".to_string(),
            ),
            has_todo: true,
        };

        let page3_summary = OnenotePageSummary {
            page_key: "me|page-bench".to_string(),
            id: "page-bench".to_string(),
            scope: OnenoteScope::Me,
            section_id: "sec-arch".to_string(),
            section_name: Some("Architecture".to_string()),
            notebook_id: Some("nb-eng".to_string()),
            notebook_name: Some("Acme Engineering".to_string()),
            title: "FTS5 Benchmarks".to_string(),
            level: 1,
            order: 2,
            created_at: Some("2026-11-17T11:00:00Z".to_string()),
            last_modified_at: Some("2026-11-18T19:05:00Z".to_string()),
            content_url: None,
            web_url: Some("https://acme.example/onenote/pages/fts5-benchmarks".to_string()),
            preview_text: Some(
                "Sub-2ms trigram search latency across 50k cached pages".to_string(),
            ),
            has_todo: false,
        };

        let page4_summary = OnenotePageSummary {
            page_key: "me|page-canary".to_string(),
            id: "page-canary".to_string(),
            scope: OnenoteScope::Me,
            section_id: "sec-arch".to_string(),
            section_name: Some("Architecture".to_string()),
            notebook_id: Some("nb-eng".to_string()),
            notebook_name: Some("Acme Engineering".to_string()),
            title: "Canary Guardrails".to_string(),
            level: 2,
            order: 3,
            created_at: Some("2026-11-17T14:00:00Z".to_string()),
            last_modified_at: Some("2026-11-18T16:30:00Z".to_string()),
            content_url: None,
            web_url: Some("https://acme.example/onenote/pages/canary-rollback".to_string()),
            preview_text: Some("Automated p99 latency abort thresholds for canary".to_string()),
            has_todo: true,
        };

        let page5_summary = OnenotePageSummary {
            page_key: "me|page-sync".to_string(),
            id: "page-sync".to_string(),
            scope: OnenoteScope::Me,
            section_id: "sec-arch".to_string(),
            section_name: Some("Architecture".to_string()),
            notebook_id: Some("nb-eng".to_string()),
            notebook_name: Some("Acme Engineering".to_string()),
            title: "IPC Sync Protocol".to_string(),
            level: 0,
            order: 4,
            created_at: Some("2026-11-10T08:45:00Z".to_string()),
            last_modified_at: Some("2026-11-16T18:22:00Z".to_string()),
            content_url: None,
            web_url: Some("https://acme.example/onenote/pages/ipc-daemon".to_string()),
            preview_text: Some("Two-lane adaptive polling & local socket broadcast".to_string()),
            has_todo: false,
        };

        let page1_html = r#"<html><body><div id="div:{rfc-main}">
            <h2 id="h2:overview">1. Topology Overview</h2>
            <p id="p:intro" data-tag="important">Target: cut p99 read latency below <b>15ms</b> using local SQLite WAL + <a href="https://docs.acme.example/rfc-412">RFC-412 Spec</a> and <a href="https://metrics.acme.example/edge-cache">Live Dashboard</a>.</p>
            <p id="p:todo1" data-tag="to-do:completed">Benchmark WAL 4-reader pool under 64 agents</p>
            <p id="p:todo2" data-tag="to-do">Enable surgical data-id PATCH for checklist toggles</p>
            <p id="p:todo3" data-tag="to-do">Publish OpenAPI 3.1 to <a href="https://api.acme.example/openapi">Developer Portal</a></p>
            <table id="tbl:slo">
                <tr><th>Component</th><th>p50</th><th>p99</th><th>Status</th></tr>
                <tr><td>SQLite FTS5</td><td>1.1ms</td><td>3.8ms</td><td>Verified</td></tr>
                <tr><td>Graph Delta Sync</td><td>42ms</td><td>118ms</td><td>Canary</td></tr>
            </table>
            <pre id="pre:cfg"><code class="language-toml">[sync]
active_poll_ms = 10000
wal_readers = 4</code></pre>
        </div></body></html>"#;

        let page2_html = r#"<html><body><div id="div:{mig-main}">
            <h2 id="h2:cutover">Canary Cutover Sequence</h2>
            <p id="p:mig-summary">Coordinate rollout with SRE via <a href="https://runbooks.acme.example/cutover-v4">Cutover Runbook</a>, verify schema diff in <a href="https://git.acme.example/platform/pr/842">PR #842</a>, and track alerts on <a href="https://status.acme.example/incidents">Status Board</a>.</p>
            <p id="p:m1" data-tag="to-do:completed">Snapshot production metadata &amp; validate checksums</p>
            <p id="p:m2" data-tag="to-do:completed">Replay 24h shadow writes against staging cluster</p>
            <p id="p:m3" data-tag="to-do">Promote US-East canary to 25% traffic &amp; inspect SLOs</p>
            <p id="p:m4" data-tag="to-do">Flip global read alias after 60m zero-error window</p>
            <blockquote id="q:note">Rollback stays a single DNS/feature-flag revert for 72 hours post-cutover.</blockquote>
        </div></body></html>"#;

        let page1_detail = parse_onenote_page_xhtml(page1_summary.clone(), page1_html);
        let page2_detail = parse_onenote_page_xhtml(page2_summary.clone(), page2_html);

        let pages = vec![
            page1_summary,
            page2_summary,
            page3_summary,
            page4_summary,
            page5_summary,
        ];

        app.storage
            .upsert_onenote_notebooks(&notebooks)
            .expect("upsert notebooks");
        app.storage
            .upsert_onenote_sections(&sections)
            .expect("upsert sections");
        app.storage
            .upsert_onenote_pages(&pages)
            .expect("upsert pages");
        app.storage
            .upsert_onenote_page_detail(&page1_detail)
            .expect("upsert page1");
        app.storage
            .upsert_onenote_page_detail(&page2_detail)
            .expect("upsert page2");

        app.notebooks = notebooks;
        app.sections = sections;
        app.pages = pages;
        app.page_details
            .insert(page1_detail.summary.page_key.clone(), page1_detail);
        app.page_details
            .insert(page2_detail.summary.page_key.clone(), page2_detail);
        app.active_notebook_key = Some("me|nb-eng".to_string());
        app.active_section_key = Some("me|sec-arch".to_string());
        app.active_page_key = Some("me|page-rfc".to_string());

        let mut ui = UiState::from_config(&cfg);
        ui.focus = Focus::Canvas;
        ui.narrow_pane = NarrowPane::Canvas;
        ui.theme_preset = ThemePreset::Dark;
        ui.theme = Theme::midnight_dark();
        ui.icons = bitefoundry_tui_chrome::UNICODE_ICONS;
        ui.graphics_caps = TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Kitty,
            ..TerminalGraphicsCaps::default()
        };
        ui.onenote_selected_block = 3;
        ui.onenote_scroll = 0;
        ui.spinner_tick = 0;
        ui.toasts.clear();

        Self { app, ui }
    }
}

#[test]
fn snapshot_three_pane_canvas_120x36() {
    let mut fx = SnapshotFixture::new();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_medium_layout_80x24() {
    let mut fx = SnapshotFixture::new();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 80, 24);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_narrow_canvas_72x24() {
    let mut fx = SnapshotFixture::new();
    fx.ui.narrow_pane = NarrowPane::Canvas;
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 72, 24);
    insta::assert_snapshot!(rendered);
}

#[test]
fn narrow_status_and_editor_header_keep_left_text_visible() {
    let mut fx = SnapshotFixture::new();
    fx.ui.narrow_pane = NarrowPane::Canvas;
    fx.ui.zoomed_pane = Some(Focus::Canvas);
    fx.ui.hover.capture_enabled = false;
    fx.ui.info("A long status message fits here");
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 60, 20);
    assert!(rendered
        .lines()
        .last()
        .unwrap()
        .contains("A long status message fits here"));

    fx.app.open_inline_editor(&mut fx.ui, None);
    let editor = fx.ui.inline_editor.as_mut().unwrap();
    editor.mark_syncing();
    editor.composer.set_cursor_byte(0);
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 60, 20);
    assert!(rendered.contains("Direct Edit"));
    assert!(rendered.contains("Syncing... · Ln 1, Col 1"));
}

#[test]
fn snapshot_canvas_inline_hrefs_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.ui.show_inline_hrefs = true;
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_inline_editor_rendered_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.app.open_inline_editor(&mut fx.ui, None);
    if let Some(ed) = fx.ui.inline_editor.as_mut() {
        ed.mode = EditorMode::Rendered;
        ed.composer.set_cursor_byte(0);
    }
    fx.ui.toasts.clear();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_inline_editor_live_preview_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.app.open_inline_editor(&mut fx.ui, None);
    if let Some(ed) = fx.ui.inline_editor.as_mut() {
        ed.mode = EditorMode::LivePreview;
        ed.composer.set_cursor_byte(0);
    }
    fx.ui.toasts.clear();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_inline_editor_source_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.app.open_inline_editor(&mut fx.ui, None);
    if let Some(ed) = fx.ui.inline_editor.as_mut() {
        ed.mode = EditorMode::Source;
        ed.composer.set_cursor_byte(0);
    }
    fx.ui.toasts.clear();
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_new_page_form_120x36() {
    let mut fx = SnapshotFixture::new();
    let mut form =
        OnenoteFormOverlay::create_page("me|sec-arch".to_string(), "Architecture".to_string(), 0);
    form.title = "Incident 2026-11 Postmortem".to_string();
    form.body = "## Summary\nEdge cache failback completed in 14s with zero dropped requests.\n\n## Action Items\n- [x] Verify WAL checkpoint latency across replicas\n- [ ] Add automated synthetic probe for Graph delta sync".to_string();
    form.field = 1;
    fx.ui.overlays.push(Overlay::onenote_form(form));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_search_120x36() {
    let mut fx = SnapshotFixture::new();
    let query = "canary".to_string();
    fx.app.search_query = query.clone();
    fx.app.search_results = fx
        .app
        .storage
        .search_onenote_pages(&query, None, 20)
        .expect("fts5 search");
    let mut search = SearchOverlay::with_query(query);
    search.selected = 0;
    fx.ui.overlays.push(Overlay::Search(search));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_settings_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.ui
        .overlays
        .push(Overlay::Settings(SettingsState { selected: 4 }));
    let rendered = scrub_settings_config_path(&render_snapshot(&mut fx.app, &mut fx.ui, 120, 36));
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_confirm_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.ui.overlays.push(Overlay::Confirm(ConfirmDialog::new(
        "Delete page \"Q4 Architecture RFC\" from Architecture? This cannot be undone.",
        Some(Action::DeleteOnenotePage {
            page_key: "me|p1".to_string(),
        }),
    )));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_help_120x36() {
    let mut fx = SnapshotFixture::new();
    fx.ui.overlays.push(Overlay::Help(HelpOverlay::default()));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}

#[test]
fn snapshot_overlay_theme_picker_120x36() {
    let mut fx = SnapshotFixture::new();
    let catalog = bitefoundry_theme::discover_themes(&[]);
    let picker = bitefoundry_theme::ThemePickerState::new(catalog, "midnight-dark");
    fx.ui.overlays.push(Overlay::theme_picker(picker));
    let rendered = render_snapshot(&mut fx.app, &mut fx.ui, 120, 36);
    insta::assert_snapshot!(rendered);
}
