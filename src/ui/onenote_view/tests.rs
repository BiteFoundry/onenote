use super::cache::{BlockRenderCache, BLOCK_RENDER_CACHE, RENDERED_CANVAS_BLOCKS};
use super::*;
use crate::models::{OnenoteResource, OnenoteScope};
use crate::{
    models::{
        OnenoteBlock, OnenoteBlockKind, OnenotePageDetail, OnenotePageSummary, OnenoteTagKind,
        RichSpan,
    },
    ui::{
        app::{AppState, UiState},
        hitmap::{HitMap, HitTarget},
        theme::Theme,
    },
};
use ratatui::layout::Rect;
use std::collections::HashMap;

fn sample_summary(title: &str, level: i32, has_todo: bool) -> OnenotePageSummary {
    OnenotePageSummary {
        page_key: format!("me|p-{title}"),
        id: format!("p-{title}"),
        scope: OnenoteScope::Me,
        section_id: "sec-1".to_string(),
        section_name: Some("Meeting Notes".to_string()),
        notebook_id: Some("nb-1".to_string()),
        notebook_name: Some("Engineering".to_string()),
        title: title.to_string(),
        level,
        order: 0,
        created_at: Some("2026-11-15T09:00:00Z".to_string()),
        last_modified_at: Some("2026-11-15T14:20:00Z".to_string()),
        content_url: None,
        web_url: Some("https://onedrive.live.com/onenote".to_string()),
        preview_text: None,
        has_todo,
    }
}

#[test]
fn subpage_indentation_formats_levels_authentically() {
    let p0 = sample_summary("Root Page", 0, false);
    let p0_todo = sample_summary("Todo Page", 0, true);
    let p1 = sample_summary("Sub Page", 1, false);
    let p2 = sample_summary("Nested Page", 2, false);

    assert_eq!(format_page_row_label(&p0), ("• ", "Root Page".to_string()));
    assert_eq!(
        format_page_row_label(&p0_todo),
        ("☐ ", "Todo Page".to_string())
    );
    assert_eq!(
        format_page_row_label(&p1),
        ("  └─ ", "Sub Page".to_string())
    );
    assert_eq!(
        format_page_row_label(&p2),
        ("    └─ ", "Nested Page".to_string())
    );
}

#[test]
fn unicode_box_table_renders_headers_and_rows_cleanly() {
    let headers = vec![
        vec![RichSpan::plain("Service")],
        vec![RichSpan::plain("Status")],
    ];
    let rows = vec![
        vec![
            vec![RichSpan::plain("Teams")],
            vec![RichSpan::plain("Healthy")],
        ],
        vec![
            vec![RichSpan::plain("OneNote")],
            vec![RichSpan::plain("Deployed")],
        ],
    ];
    let rendered = render_unicode_table(&headers, &rows, false, &Theme::default(), 60);
    let plain: String = rendered
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");

    assert!(plain.contains('┌') && plain.contains('┬') && plain.contains('┐'));
    assert!(plain.contains("Service") && plain.contains("OneNote") && plain.contains("Deployed"));
    assert!(plain.contains('├') && plain.contains('┼') && plain.contains('┤'));
    assert!(plain.contains('└') && plain.contains('┴') && plain.contains('┘'));
}

#[test]
fn note_canvas_renders_tags_todo_hit_targets_code_and_resources() {
    let detail = OnenotePageDetail {
        summary: sample_summary("v0.1.0 Release Notes", 0, true),
        raw_xhtml: String::new(),
        body_markdown: String::new(),
        body_plain: String::new(),
        blocks: vec![
            OnenoteBlock {
                element_id: Some("h1:1".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::Heading {
                    level: 1,
                    spans: vec![RichSpan::plain("Key Goals")],
                },
            },
            OnenoteBlock {
                element_id: Some("p:2".to_string()),
                tag: Some(OnenoteTagKind::Todo { completed: false }),
                raw_html: None,
                kind: OnenoteBlockKind::Paragraph {
                    spans: vec![RichSpan::plain("Complete OneNote TUI")],
                },
            },
            OnenoteBlock {
                element_id: Some("p:3".to_string()),
                tag: Some(OnenoteTagKind::Todo { completed: true }),
                raw_html: None,
                kind: OnenoteBlockKind::Paragraph {
                    spans: vec![RichSpan::plain("Verify XHTML parser")],
                },
            },
            OnenoteBlock {
                element_id: Some("pre:4".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::CodeBlock {
                    lang: Some("rust".to_string()),
                    code: "let ok = true;".to_string(),
                },
            },
            OnenoteBlock {
                element_id: Some("img:5".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::Image {
                    resource_index: 0,
                    src: "https://graph.microsoft.com/v1.0/me/onenote/resources/r1/content"
                        .to_string(),
                    alt: Some("Architecture".to_string()),
                    width: Some(800),
                    height: Some(600),
                },
            },
        ],
        resources: vec![OnenoteResource {
            element_id: Some("img:5".to_string()),
            resource_url: "https://graph.microsoft.com/v1.0/me/onenote/resources/r1/content"
                .to_string(),
            fullres_url: None,
            mime_type: "image/png".to_string(),
            file_name: Some("arch.png".to_string()),
            is_image: true,
            alt_text: Some("Architecture".to_string()),
        }],
        primary_div_id: Some("div:main".to_string()),
        synced_at: None,
    };

    let (lines, ranges) =
        build_page_canvas_lines(&detail, Some(1), &HashMap::new(), &Theme::default(), 80);
    assert_eq!(ranges.len(), 5);

    let all_text: String = lines
        .iter()
        .map(|r| {
            r.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_text.contains("v0.1.0 Release Notes"));
    assert!(all_text.contains("☐ Complete OneNote TUI"));
    assert!(all_text.contains("☑ Verify XHTML parser"));
    assert!(all_text.contains("─ rust "));
    assert!(all_text.contains("[IMG #1"));

    // Verify block #1 has inline HitTarget::OnenoteTodoToggle(1)
    let has_todo_hit = lines.iter().any(|r| {
        r.inline_hits
            .iter()
            .any(|&(_, _, t)| t == HitTarget::OnenoteTodoToggle(1))
    });
    assert!(has_todo_hit);

    assert_eq!(
        block_to_markdown(&detail.blocks[1]),
        "- [ ] Complete OneNote TUI"
    );
    assert_eq!(
        block_to_markdown(&detail.blocks[2]),
        "- [x] Verify XHTML parser"
    );
}

#[test]
fn fallback_markdown_and_outbound_underscore_callout() {
    // 1. Plain-text fallback when blocks is empty renders Markdown via bitefoundry_html::markdown
    let detail = OnenotePageDetail {
        summary: sample_summary("Fallback Page", 0, false),
        raw_xhtml: String::new(),
        body_markdown: String::new(),
        body_plain: "# H1\n**bold**".to_string(),
        blocks: Vec::new(),
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: None,
    };

    let (lines, ranges) =
        build_page_canvas_lines(&detail, None, &HashMap::new(), &Theme::default(), 80);
    assert!(ranges.is_empty());
    // Skip the 3 header lines (page title `Fallback Page`, metadata, divider) to inspect body
    let body_text: String = lines
        .iter()
        .skip(3)
        .map(|r| {
            r.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        body_text.contains("H1"),
        "expected H1 in fallback:\n{body_text}"
    );
    assert!(
        body_text.contains("bold"),
        "expected bold in fallback:\n{body_text}"
    );
    assert!(
        !body_text.contains("# "),
        "raw '#' leaked in fallback:\n{body_text}"
    );
    assert!(
        !body_text.contains("**"),
        "raw '**' leaked in fallback:\n{body_text}"
    );

    // 2. Outbound Markdown -> OneNote XHTML via pulldown-cmark:
    //    underscore _italic_ / __bold__, backslash escapes, and GFM Callout (> [!note])
    let outbound_md = "_italic_ __bold__ \\*escaped\\*\n\n> [!note]\n> Callout body text\n\n> [!warning] Inline warning";
    let xhtml = crate::parser::markdown_to_onenote_html_fragment(outbound_md, &[]);
    assert!(
        xhtml.contains("<em>italic</em>"),
        "expected <em>italic</em>, got: {xhtml}"
    );
    assert!(
        xhtml.contains("<strong>bold</strong>"),
        "expected <strong>bold</strong>, got: {xhtml}"
    );
    assert!(
        xhtml.contains("*escaped*") && !xhtml.contains("\\*escaped"),
        "expected backslash escape resolved, got: {xhtml}"
    );
    assert!(
        xhtml.contains(r#"data-callout="note""#)
            && xhtml.contains("border-left:4px solid")
            && xhtml.contains("<strong>NOTE</strong>")
            && xhtml.contains("Callout body text"),
        "expected styled GFM note callout, got: {xhtml}"
    );
    assert!(
        xhtml.contains(r#"data-callout="warning""#)
            && xhtml.contains("<strong>WARNING</strong>")
            && xhtml.contains("Inline warning"),
        "expected styled GFM warning callout, got: {xhtml}"
    );
}

#[test]
fn heading_90_char_korean_and_embedded_newline_wraps_losslessly_at_width_50() {
    let part1 = "가나다라마바사아자차카타파하가나다라마바사아자차카타파하가나다라마바사아자차카타파하가나다라마바사";
    let part2 = "둘째줄한글제목내용가나다라마바사아자차카타파하끝토큰마무리테스트긴제목표시확인완료추가검증문구";
    let full_heading = format!("{part1}\n{part2}");
    assert!(
        full_heading.chars().count() >= 90,
        "heading must be >= 90 chars, got {}",
        full_heading.chars().count()
    );

    let detail = OnenotePageDetail {
        summary: sample_summary("Heading Wrap Test", 0, false),
        raw_xhtml: String::new(),
        body_markdown: String::new(),
        body_plain: String::new(),
        blocks: vec![OnenoteBlock {
            element_id: Some("h1:1".to_string()),
            tag: None,
            raw_html: None,
            kind: OnenoteBlockKind::Heading {
                level: 1,
                spans: vec![RichSpan::plain(full_heading.clone())],
            },
        }],
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: None,
    };

    let width = 50usize;
    let (lines, ranges) =
        build_page_canvas_lines(&detail, None, &HashMap::new(), &Theme::default(), width);
    let &(start, end) = ranges.get(&0).expect("heading block range missing");
    let block_lines = &lines[start..end];

    for (idx, rl) in block_lines.iter().enumerate() {
        assert!(
            rl.line.width() <= width,
            "heading line {idx} exceeded width {width}: {} ({:?})",
            rl.line.width(),
            rl.line
        );
    }

    // Exclude underline rule (`═`) and trailing blank separator line.
    let text_lines: Vec<String> = block_lines
        .iter()
        .map(|rl| {
            rl.line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .filter(|s| !s.trim().is_empty() && !s.contains('═'))
        .collect();

    assert!(
        text_lines.len() >= 4,
        "expected multi-line wrapped heading at width=50, got {} lines: {:?}",
        text_lines.len(),
        text_lines
    );

    // Embedded `\n` must start `part2` on a distinct line after `part1`.
    let part2_line_idx = text_lines
        .iter()
        .position(|l| l.contains("둘째줄한글"))
        .expect("second paragraph after embedded newline missing");
    assert!(
        part2_line_idx > 0,
        "embedded newline must place second part on a subsequent line: {:?}",
        text_lines
    );
    assert!(
        !text_lines[part2_line_idx].contains("카타파하둘째줄"),
        "embedded newline must not be flattened into a single line: {:?}",
        text_lines
    );

    // Lossless character check across all wrapped heading lines.
    let stripped: String = text_lines
        .iter()
        .enumerate()
        .map(|(i, s)| {
            if i == 0 {
                s.strip_prefix("  # ").unwrap_or(s)
            } else {
                s.strip_prefix("    ").unwrap_or(s)
            }
        })
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let expected: String = full_heading
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert_eq!(stripped, expected, "heading text must wrap losslessly");
}

#[test]
fn wide_6_col_table_with_8_line_cell_preserves_all_lines_and_width_invariant() {
    let headers: Vec<Vec<RichSpan>> = (1..=6)
        .map(|c| vec![RichSpan::plain(format!("C{c}"))])
        .collect();
    let eight_line_cell = (1..=8)
        .map(|n| format!("L{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let rows = vec![vec![
        vec![RichSpan::plain("A1")],
        vec![RichSpan::plain(eight_line_cell)],
        vec![RichSpan::plain("A3")],
        vec![RichSpan::plain("A4")],
        vec![RichSpan::plain("A5")],
        vec![RichSpan::plain("END6")],
    ]];

    let width = 60usize;
    let rendered = render_unicode_table(&headers, &rows, false, &Theme::default(), width);
    assert!(!rendered.is_empty());

    for (idx, line) in rendered.iter().enumerate() {
        assert!(
            line.width() <= width,
            "6-col table line {idx} exceeded width {width}: {} ({:?})",
            line.width(),
            line
        );
    }

    let plain: String = rendered
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");

    // All 6 columns (headers + cells) must be preserved without right-column clipping.
    for tok in [
        "C1", "C2", "C3", "C4", "C5", "C6", "A1", "A3", "A4", "A5", "END6",
    ] {
        assert!(
            plain.contains(tok),
            "missing 6-col table token '{tok}' at width={width}:\n{plain}"
        );
    }

    // Lines 5-8 of the 8-line cell must ALL survive (old `.take(4)` silently dropped them).
    for n in 1..=8 {
        let marker = format!("L{n}");
        assert!(
            plain.contains(&marker),
            "cell line '{marker}' was truncated in 8-line cell:\n{plain}"
        );
    }

    // Also check the full canvas integration (with 2-col selection gutter) keeps `line.width() <= 60`.
    let detail = OnenotePageDetail {
        summary: sample_summary("Wide Table", 0, false),
        raw_xhtml: String::new(),
        body_markdown: String::new(),
        body_plain: String::new(),
        blocks: vec![OnenoteBlock {
            element_id: Some("tbl:1".to_string()),
            tag: None,
            raw_html: None,
            kind: OnenoteBlockKind::Table { headers, rows },
        }],
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: None,
    };
    let (canvas_lines, _) =
        build_page_canvas_lines(&detail, Some(0), &HashMap::new(), &Theme::default(), width);
    for (idx, rl) in canvas_lines.iter().enumerate() {
        assert!(
            rl.line.width() <= width,
            "canvas table line {idx} exceeded width {width}: {} ({:?})",
            rl.line.width(),
            rl.line
        );
    }
}

#[test]
fn deep_list_chips_code_quote_and_empty_state_satisfy_width_invariant() {
    let detail = OnenotePageDetail {
        summary: sample_summary("Invariants", 0, false),
        raw_xhtml: String::new(),
        body_markdown: String::new(),
        body_plain: String::new(),
        blocks: vec![
            OnenoteBlock {
                element_id: Some("li:1".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::ListItem {
                    ordered: true,
                    index: Some(12),
                    depth: 6,
                    spans: vec![RichSpan::plain(
                        "깊은중첩리스트항목텍스트가좁은폭에서도절대우측경계를넘지않고전량표시된다",
                    )],
                },
            },
            OnenoteBlock {
                element_id: Some("q:2".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::Quote {
                    spans: vec![RichSpan::plain("인용문첫줄\n인용문둘째줄긴내용확인테스트")],
                },
            },
            OnenoteBlock {
                element_id: Some("pre:3".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::CodeBlock {
                    lang: Some("rust".to_string()),
                    code: "\tlet very_long_identifier_name = \"한글코드문자열테스트\";".to_string(),
                },
            },
            OnenoteBlock {
                element_id: Some("img:4".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::Image {
                    resource_index: 0,
                    src: "https://example.com/img.png".to_string(),
                    alt: Some("아주긴이미지대체텍스트설명문구확인용".to_string()),
                    width: Some(1920),
                    height: Some(1080),
                },
            },
            OnenoteBlock {
                element_id: Some("att:5".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::Attachment {
                    resource_index: 1,
                    src: "https://example.com/report.md".to_string(),
                    name: "quarterly_architecture_review_2026_final_v3.md".to_string(),
                    mime_type: "text/markdown".to_string(),
                },
            },
        ],
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: None,
    };

    for width in [24usize, 36, 50] {
        let (lines, ranges) =
            build_page_canvas_lines(&detail, Some(0), &HashMap::new(), &Theme::default(), width);
        for (idx, rl) in lines.iter().enumerate() {
            assert!(
                rl.line.width() <= width,
                "width={width} line {idx} overflowed: {} > {width} ({:?})",
                rl.line.width(),
                rl.line
            );
        }

        // Image and Attachment chips must wrap into multiple rows at narrow width
        // AND preserve `HitTarget::OnenoteResource` on every wrapped row.
        for &(blk_idx, res_idx) in &[(3usize, 0usize), (4usize, 1usize)] {
            let &(start, end) = ranges.get(&blk_idx).unwrap();
            let chip_rows: Vec<&RenderedLine> = lines[start..end]
                .iter()
                .filter(|rl| {
                    !rl.line
                        .spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                        .trim()
                        .is_empty()
                })
                .collect();
            assert!(
                chip_rows.len() >= 2 || width >= 50,
                "expected wrapped chip rows at width={width} for block {blk_idx}"
            );
            for row in chip_rows {
                assert!(
                    row.inline_hits
                        .iter()
                        .any(|&(_, _, t)| t == HitTarget::OnenoteResource(res_idx)),
                    "wrapped chip row missing HitTarget::OnenoteResource({res_idx}) at width={width}"
                );
            }
        }
    }

    // Empty-state prompt must wrap cleanly within width.
    let empty_detail = OnenotePageDetail {
        summary: sample_summary("Empty", 0, false),
        raw_xhtml: String::new(),
        body_markdown: String::new(),
        body_plain: String::new(),
        blocks: Vec::new(),
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: None,
    };
    let (empty_lines, _) =
        build_page_canvas_lines(&empty_detail, None, &HashMap::new(), &Theme::default(), 28);
    for (idx, rl) in empty_lines.iter().enumerate() {
        assert!(
            rl.line.width() <= 28,
            "empty page line {idx} overflowed width 28: {}",
            rl.line.width()
        );
    }
}

#[test]
fn incremental_canvas_cache_skips_rebuilds_on_hover_scroll_search_and_reuses_unchanged_blocks() {
    use ratatui::{backend::TestBackend, Terminal};

    BLOCK_RENDER_CACHE.with_borrow_mut(BlockRenderCache::clear);
    RENDERED_CANVAS_BLOCKS.with(|c| c.set(0));

    let cfg = crate::config::AppConfig::default();
    let tokens = crate::auth::StoredTokens {
        access_token: "test-token".to_string(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".to_string(),
        tenant_id: "tid".to_string(),
        user_id: Some("u1".to_string()),
        user_display_name: Some("Tester".to_string()),
        user_email: Some("tester@example.com".to_string()),
        auth_mode: "access_token".to_string(),
    };
    let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tokens);
    let graph = crate::graph::GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let storage = crate::storage::Storage::open_in_memory().unwrap();
    let (focus_tx, _focus_rx) = tokio::sync::watch::channel(crate::sync::FocusTarget::default());
    let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ui_tx, _ui_rx) = tokio::sync::mpsc::unbounded_channel();
    let sync_ctrl = crate::sync::SyncController::from_channels(focus_tx, cmd_tx);
    let mut app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
    let mut ui = UiState::from_config(&cfg);

    let page_key = "me|p-cache".to_string();
    let blocks: Vec<OnenoteBlock> = (0..12)
        .map(|i| OnenoteBlock {
            element_id: Some(format!("p:{i}")),
            tag: if i == 1 {
                Some(OnenoteTagKind::Todo { completed: false })
            } else {
                None
            },
            raw_html: None,
            kind: OnenoteBlockKind::Paragraph {
                spans: vec![RichSpan::plain(format!(
                    "Block {i} body content for cache test"
                ))],
            },
        })
        .collect();
    let detail = OnenotePageDetail {
        summary: OnenotePageSummary {
            page_key: page_key.clone(),
            ..sample_summary("Cache Test Page", 0, true)
        },
        raw_xhtml: "<p>test</p>".to_string(),
        body_markdown: String::new(),
        body_plain: String::new(),
        blocks,
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: Some("2026-11-20T00:00:00Z".to_string()),
    };
    app.page_details.insert(page_key.clone(), detail);
    app.set_active_page_key(Some(page_key.clone()));

    let area = Rect::new(0, 0, 80, 14);
    let theme = ui.theme.clone();
    let mut term = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();

    // 1. Initial draw renders all 12 unselected blocks + 1 visible selected block (0) = 13.
    let mut hitmap = HitMap::new();
    term.draw(|f| {
        draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
    })
    .unwrap();
    assert_eq!(RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get), 13);
    let initial_segments_ptr = ui
        .onenote_canvas_cache
        .as_ref()
        .unwrap()
        .stream
        .segments()
        .as_ptr();

    // Verify cell-for-cell equivalence against direct `build_page_canvas_lines` output.
    let (direct_lines, _) = build_page_canvas_lines(
        app.active_page_detail().unwrap(),
        Some(0),
        &HashMap::new(),
        &theme,
        (area.width - 2) as usize,
    );
    let mut direct_term = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    let mut direct_hitmap = HitMap::new();
    direct_term
        .draw(|f| {
            let inner = Rect::new(1, 0, area.width - 2, area.height);
            render_scrolled_lines(
                f,
                inner,
                &direct_lines,
                0,
                area.height as usize,
                &mut direct_hitmap,
            );
        })
        .unwrap();
    let cached_buf = term.backend().buffer();
    let direct_buf = direct_term.backend().buffer();
    for y in 0..area.height {
        for x in 1..(area.width - 1) {
            assert_eq!(
                cached_buf[(x, y)],
                direct_buf[(x, y)],
                "cell mismatch at ({x}, {y})"
            );
        }
    }

    // 2. Hover, scroll, and search query changes cause ZERO cache invalidations & ZERO block renders.
    RENDERED_CANVAS_BLOCKS.with(|c| c.set(0));
    ui.hover.set_coords(10, 5);
    ui.onenote_scroll = 2;
    app.search_query = "Block 1".to_string();
    term.draw(|f| {
        draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
    })
    .unwrap();
    assert_eq!(RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get), 0);
    assert!(std::ptr::eq(
        initial_segments_ptr,
        ui.onenote_canvas_cache
            .as_ref()
            .unwrap()
            .stream
            .segments()
            .as_ptr(),
    ));

    // 3. Moving selection to block 1 keeps `CanvasRenderCache` intact (0 page rebuilds) and renders only 1 selected block.
    ui.onenote_selected_block = 1;
    term.draw(|f| {
        draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
    })
    .unwrap();
    assert_eq!(RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get), 1);
    assert!(std::ptr::eq(
        initial_segments_ptr,
        ui.onenote_canvas_cache
            .as_ref()
            .unwrap()
            .stream
            .segments()
            .as_ptr(),
    ));

    // Moving selection back to block 0 is a 100% BlockRenderCache hit (0 renders).
    RENDERED_CANVAS_BLOCKS.with(|c| c.set(0));
    ui.onenote_selected_block = 0;
    term.draw(|f| {
        draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
    })
    .unwrap();
    assert_eq!(RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get), 0);

    // 4. Editing a single block (e.g., toggling todo on block 1) re-renders ONLY that 1 block out of 12!
    RENDERED_CANVAS_BLOCKS.with(|c| c.set(0));
    if let Some(d) = app.page_details.get_mut(&page_key) {
        d.blocks[1].tag = Some(OnenoteTagKind::Todo { completed: true });
    }
    app.bump_canvas_gen();
    term.draw(|f| {
        draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
    })
    .unwrap();
    assert_eq!(
        RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get),
        1,
        "mutating 1 block must reuse the other 11 cached blocks"
    );
}

#[test]
fn heading_blocks_render_without_raw_hash_prefixes() {
    let blocks: Vec<OnenoteBlock> = (1..=6)
        .map(|level| OnenoteBlock {
            element_id: None,
            tag: None,
            raw_html: None,
            kind: OnenoteBlockKind::Heading {
                level,
                spans: vec![RichSpan::plain(format!("Heading level {level}"))],
            },
        })
        .collect();
    let detail = OnenotePageDetail {
        summary: sample_summary("Headings", 0, false),
        raw_xhtml: String::new(),
        body_markdown: String::new(),
        body_plain: String::new(),
        blocks,
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: None,
    };
    let (lines, ranges) =
        build_page_canvas_lines(&detail, None, &HashMap::new(), &Theme::default(), 80);
    let title_row: String = lines[0]
        .line
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(
        title_row.trim_end(),
        "Headings",
        "page title must not carry a raw '#'"
    );
    for idx in 0..6 {
        let &(start, end) = ranges.get(&idx).expect("heading block range");
        let text: Vec<String> = lines[start..end]
            .iter()
            .map(|r| r.line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let joined = text.join("\n");
        assert!(
            joined.contains(&format!("Heading level {}", idx + 1)),
            "missing heading text:\n{joined}"
        );
        for prefix in ["# ", "## ", "### ", "#### ", "##### ", "###### "] {
            assert!(
                !joined.contains(prefix),
                "raw {prefix:?} prefix leaked in H{}:\n{joined}",
                idx + 1
            );
        }
        // H1/H2 keep their rule underline as the hierarchy cue.
        match idx {
            0 => assert!(joined.contains('═'), "H1 rule missing:\n{joined}"),
            1 => assert!(joined.contains('─'), "H2 rule missing:\n{joined}"),
            _ => {}
        }
    }
}
