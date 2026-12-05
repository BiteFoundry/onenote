use super::*;
use crate::models::{OnenotePageSummary, OnenoteScope};
use crate::ui::{
    action::Action,
    hitmap::{ButtonId, HitMap, HitTarget},
    theme::Theme,
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{backend::TestBackend, Terminal};
use unicode_width::UnicodeWidthStr;

fn sample_detail(xhtml: &str) -> OnenotePageDetail {
    let summary = OnenotePageSummary {
        page_key: "me|p-1".to_string(),
        id: "p-1".to_string(),
        scope: OnenoteScope::Me,
        section_id: "sec-1".to_string(),
        section_name: Some("Notes".to_string()),
        notebook_id: Some("nb-1".to_string()),
        notebook_name: Some("Personal".to_string()),
        title: "Daily Note".to_string(),
        level: 0,
        order: 0,
        created_at: None,
        last_modified_at: None,
        content_url: None,
        web_url: None,
        preview_text: None,
        has_todo: false,
    };
    parser::parse_onenote_page_xhtml(summary, xhtml)
}

fn buffer_row_text(term: &Terminal<TestBackend>, y: u16, width: u16) -> String {
    let buf = term.backend().buffer();
    let mut out = String::new();
    let mut x = 0u16;
    while x < width {
        let sym = buf[(x, y)].symbol();
        out.push_str(sym);
        let step = UnicodeWidthStr::width(sym).max(1) as u16;
        x = x.saturating_add(step);
    }
    out.trim_end().to_string()
}

#[test]
fn inline_editor_supports_korean_typing_cursor_navigation_undo_and_hardware_cursor() {
    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>Daily Note</title></head><body><div id="div:{1}"><p id="p:{1}">First line</p><p id="p:{2}">Second line</p></div></body></html>"#,
    );
    let mut editor = OnenoteInlineEditor::open_for_page(&detail, Some(0));
    assert!(matches!(editor.target, InlineEditTarget::PageBody { .. }));
    assert_eq!(editor.mode, EditorMode::Rendered);
    assert!(!editor.dirty);

    // Type Korean + ASCII directly with full cursor movement & undo
    editor.handle_action(&Action::InsertNewline);
    editor.handle_action(&Action::Paste("한글 메모 테스트".to_string()));
    assert!(editor.dirty);
    assert!(editor.composer.text().contains("한글 메모 테스트"));

    editor.handle_action(&Action::CursorLeft);
    editor.handle_action(&Action::Backspace);
    assert!(editor.composer.text().contains("한글 메모 테트"));

    editor.handle_action(&Action::Undo);
    assert!(editor.composer.text().contains("한글 메모 테스트"));

    // Draw returns concrete hardware cursor coordinates inside editor area for IME anchoring
    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    let theme = Theme::default();
    let mut hitmap = HitMap::default();
    let mut cursor = None;
    term.draw(|f| {
        let area = f.area();
        cursor = editor.draw(f, area, &theme, &mut hitmap);
    })
    .unwrap();
    let (cx, cy) = cursor.expect("inline editor must return hardware cursor for IME");
    assert!(cy >= editor.last_editor_area.y && cy < editor.last_editor_area.bottom());
    assert!(cx >= editor.last_editor_area.x && cx < editor.last_editor_area.right());
}

#[test]
fn inline_editor_falls_back_to_block_edit_when_page_has_images() {
    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>With Image</title></head><body><div id="div:{1}"><p id="p:{1}">Caption text</p><img src="https://graph.microsoft.com/v1.0/me/onenote/resources/r1/$value" alt="shot" /></div></body></html>"#,
    );
    assert!(!detail.resources.is_empty());
    let editor = OnenoteInlineEditor::open_for_page(&detail, Some(0));
    assert!(matches!(
        editor.target,
        InlineEditTarget::Block {
            ref element_id,
            block_index: 0,
            ..
        } if element_id == "p:{1}"
    ));
    assert_eq!(editor.composer.text(), "Caption text");
}

#[test]
fn live_preview_hides_delimiters_on_inactive_lines_and_tracks_exact_cjk_cursor_on_active_line() {
    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>Live Preview</title></head><body><div id="div:{1}"><p id="p:{1}">Init</p></div></body></html>"#,
    );
    let mut editor = OnenoteInlineEditor::open_for_page(&detail, None);
    editor.mode = EditorMode::LivePreview;
    assert_eq!(editor.mode, EditorMode::LivePreview);

    let md = [
        "# Heading One",
        "- [ ] Open task with **bold** and *italic*",
        "- [x] Done task with ~~old~~ and `code`",
        "- Bullet item with [OneNote](https://onenote.com)",
        "> Quoted wisdom",
        "---",
        "```rust",
        "let x = **not_bold**;",
        "```",
        "## 한글 active **라인**",
    ]
    .join("\n");
    editor.composer.load_text(&md);
    // Cursor is at end of the last line ("## 한글 active **라인**").
    let active_line_str = "## 한글 active **라인**";
    let expected_cursor_col = UnicodeWidthStr::width(active_line_str) as u16;

    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    let theme = Theme::default();
    let mut hitmap = HitMap::default();
    let mut cursor = None;
    term.draw(|f| {
        cursor = editor.draw(f, f.area(), &theme, &mut hitmap);
    })
    .unwrap();

    let y0 = editor.last_editor_area.y;
    // Row 0: `# Heading One` -> rendered without `# `
    let row0 = buffer_row_text(&term, y0, 80);
    assert_eq!(row0, "Heading One");
    assert!(!row0.contains('#'));

    // Row 1: `- [ ] Open task with **bold** and *italic*` -> `☐ `, no `**` / `*`
    let row1 = buffer_row_text(&term, y0 + 1, 80);
    assert!(
        row1.starts_with("☐ Open task with bold and italic"),
        "row1={row1:?}"
    );
    assert!(!row1.contains("- [ ]") && !row1.contains("**") && !row1.contains('*'));

    // Row 2: `- [x] Done task with ~~old~~ and \`code\`` -> `☑ `, no `~~` / `` ` ``
    let row2 = buffer_row_text(&term, y0 + 2, 80);
    assert!(
        row2.starts_with("☑ Done task with old and code"),
        "row2={row2:?}"
    );
    assert!(!row2.contains("~~") && !row2.contains('`'));

    // Row 3: Bullet list & link `[OneNote](https://onenote.com)` -> `• ` + underlined label, no URL
    let row3 = buffer_row_text(&term, y0 + 3, 80);
    assert_eq!(row3, "• Bullet item with OneNote");
    assert!(!row3.contains("https://"));

    // Row 4: Blockquote `> Quoted wisdom` -> `┃ Quoted wisdom`
    let row4 = buffer_row_text(&term, y0 + 4, 80);
    assert_eq!(row4, "┃ Quoted wisdom");

    // Row 5: Horizontal rule `---` -> `────...`
    let row5 = buffer_row_text(&term, y0 + 5, 80);
    assert!(row5.starts_with("──────────"), "row5={row5:?}");
    assert!(!row5.contains("---"));

    // Row 6..8: Fenced code block -> subtle marker + literal code (NOT stripping `**`)
    let row6 = buffer_row_text(&term, y0 + 6, 80);
    assert!(
        row6.contains("rust") && !row6.contains("```"),
        "row6={row6:?}"
    );
    let row7 = buffer_row_text(&term, y0 + 7, 80);
    assert!(row7.contains("let x = **not_bold**;"), "row7={row7:?}");
    let row8 = buffer_row_text(&term, y0 + 8, 80);
    assert!(
        row8.starts_with('─') && !row8.contains("```"),
        "row8={row8:?}"
    );

    // Row 9 (ACTIVE line): exposes raw Markdown `## 한글 active **라인**`!
    let row9 = buffer_row_text(&term, y0 + 9, 80);
    assert_eq!(row9, active_line_str);

    // Exact hardware cursor `(cx, cy)` accounts for ASCII + Korean wide chars!
    let (cx, cy) = cursor.expect("active line must return exact hardware cursor");
    assert_eq!(cy, y0 + 9);
    assert_eq!(cx, editor.last_editor_area.x + expected_cursor_col);

    // Move cursor left across `**` and `인` (3 chars from end) -> check exact CJK column shift
    editor.handle_action(&Action::CursorLeft); // before final `*`
    editor.handle_action(&Action::CursorLeft); // before first `*`
    editor.handle_action(&Action::CursorLeft); // before `인` (width 2)
    let prefix_before_cursor = "## 한글 active **라";
    let expected_mid_col = UnicodeWidthStr::width(prefix_before_cursor) as u16;
    term.draw(|f| {
        cursor = editor.draw(f, f.area(), &theme, &mut hitmap);
    })
    .unwrap();
    let (cx2, cy2) = cursor.unwrap();
    assert_eq!(cy2, y0 + 9);
    assert_eq!(cx2, editor.last_editor_area.x + expected_mid_col);
}

#[test]
fn clicking_inactive_rendered_line_moves_cursor_expands_it_and_collapses_previous_line() {
    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>Click Test</title></head><body><div id="div:{1}"><p id="p:{1}">Init</p></div></body></html>"#,
    );
    let mut editor = OnenoteInlineEditor::open_for_page(&detail, None);
    editor.mode = EditorMode::LivePreview;
    editor
        .composer
        .load_text("# Title **Bold**\n- [ ] Task 한글\nLast **active** line");
    // Cursor starts on line 2 ("Last **active** line").

    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    let theme = Theme::default();
    let mut hitmap = HitMap::default();
    term.draw(|f| {
        editor.draw(f, f.area(), &theme, &mut hitmap);
    })
    .unwrap();

    let y0 = editor.last_editor_area.y;
    let x0 = editor.last_editor_area.x;
    // Before click: line 0 is rendered ("Title Bold"), line 2 is raw ("Last **active** line")
    assert_eq!(buffer_row_text(&term, y0, 80), "Title Bold");
    assert_eq!(buffer_row_text(&term, y0 + 2, 80), "Last **active** line");

    // Click on `B` in rendered "Title Bold" (visual col 6 on row y0)
    assert!(editor.handle_click(x0 + 6, y0));
    // Cursor should land right on 'B' inside `# Title **Bold**` (byte offset 10)
    assert_eq!(
        &editor.composer.text()[editor.composer.cursor()..editor.composer.cursor() + 4],
        "Bold"
    );

    // Redraw: line 0 is now expanded to raw `# Title **Bold**`, line 2 collapsed to `Last active line`!
    let mut cursor = None;
    term.draw(|f| {
        cursor = editor.draw(f, f.area(), &theme, &mut hitmap);
    })
    .unwrap();
    assert_eq!(buffer_row_text(&term, y0, 80), "# Title **Bold**");
    assert_eq!(buffer_row_text(&term, y0 + 2, 80), "Last active line");
    let (cx, cy) = cursor.unwrap();
    assert_eq!(cy, y0);
    assert_eq!(cx, x0 + 10); // `# Title **` has display width 10

    // Now click on `한` in rendered `☐ Task 한글` (col 7 = "☐ Task " width 7) on row y0 + 1
    assert!(editor.handle_click(x0 + 7, y0 + 1));
    assert!(editor.composer.text()[editor.composer.cursor()..].starts_with("한글"));

    term.draw(|f| {
        editor.draw(f, f.area(), &theme, &mut hitmap);
    })
    .unwrap();
    // Line 0 collapsed back to rendered, line 1 expanded to raw `- [ ] Task 한글`
    assert_eq!(buffer_row_text(&term, y0, 80), "Title Bold");
    assert_eq!(buffer_row_text(&term, y0 + 1, 80), "- [ ] Task 한글");
}

#[test]
fn ctrl_m_and_mode_pill_cycle_rendered_live_preview_and_source() {
    let keymap = crate::ui::keymap::KeyMap;
    let ctrl_m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL);
    let action =
        crate::ui::event::key_to_action(ctrl_m, crate::ui::app::Focus::Canvas, &keymap, true);
    assert_eq!(action, Some(Action::InlineToggleMode));

    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>Mode Test</title></head><body><div id="div:{1}"><p id="p:{1}">Init</p></div></body></html>"#,
    );
    let mut editor = OnenoteInlineEditor::open_for_page(&detail, None);
    editor.composer.load_text("# Heading\nSecond **line**");
    assert_eq!(editor.mode, EditorMode::Rendered);

    let mut term = Terminal::new(TestBackend::new(80, 16)).unwrap();
    let theme = Theme::default();
    let mut hitmap = HitMap::default();
    term.draw(|f| {
        editor.draw(f, f.area(), &theme, &mut hitmap);
    })
    .unwrap();

    let y0 = editor.last_editor_area.y;
    // 1) Rendered (default): `[Render]` pill registered, BOTH inactive & active lines rendered
    let header_render = buffer_row_text(&term, 0, 80);
    assert!(
        header_render.contains("[Render]"),
        "header={header_render:?}"
    );
    assert!(
        hitmap
            .region_of(HitTarget::Button(ButtonId::InlineToggleMode))
            .is_some(),
        "[Render] pill must register ButtonId::InlineToggleMode in HitMap"
    );
    assert_eq!(buffer_row_text(&term, y0, 80), "Heading");
    assert_eq!(buffer_row_text(&term, y0 + 1, 80), "Second line");

    // 2) Toggle via Ctrl+M -> LivePreview: `[Live]` pill, inactive rendered, active raw
    assert_eq!(
        editor.handle_action(&action.unwrap()),
        InlineEditEvent::ModeChanged
    );
    assert_eq!(editor.mode, EditorMode::LivePreview);

    hitmap.clear();
    term.draw(|f| {
        editor.draw(f, f.area(), &theme, &mut hitmap);
    })
    .unwrap();
    let header_live = buffer_row_text(&term, 0, 80);
    assert!(
        header_live.contains("[Live]"),
        "header_live={header_live:?}"
    );
    assert_eq!(buffer_row_text(&term, y0, 80), "Heading");
    assert_eq!(buffer_row_text(&term, y0 + 1, 80), "Second **line**");

    // 3) Toggle via Ctrl+M -> Source: `[Src]` pill, all lines raw
    assert_eq!(
        editor.handle_action(&Action::InlineToggleMode),
        InlineEditEvent::ModeChanged
    );
    assert_eq!(editor.mode, EditorMode::Source);

    hitmap.clear();
    term.draw(|f| {
        editor.draw(f, f.area(), &theme, &mut hitmap);
    })
    .unwrap();
    let header_src = buffer_row_text(&term, 0, 80);
    assert!(header_src.contains("[Src]"), "header_src={header_src:?}");
    assert_eq!(buffer_row_text(&term, y0, 80), "# Heading");
    assert_eq!(buffer_row_text(&term, y0 + 1, 80), "Second **line**");

    // 4) Toggle back -> Rendered
    editor.handle_action(&Action::InlineToggleMode);
    assert_eq!(editor.mode, EditorMode::Rendered);
}

#[test]
fn live_preview_handles_soft_wrapping_for_cjk_active_cursor_and_inactive_clicks() {
    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>Wrap Test</title></head><body><div id="div:{1}"><p id="p:{1}">Init</p></div></body></html>"#,
    );
    let mut editor = OnenoteInlineEditor::open_for_page(&detail, None);
    editor.mode = EditorMode::LivePreview;
    // Width = 20 cols:
    // Line 0 (inactive): "# 가나다라마바사아자차카타" -> rendered "가나다라마바사아자차카타" (24 cols) -> wraps to 2 rows (10 chars = 20 cols on row 0, 2 chars = 4 cols on row 1)
    // Line 1 (active):   "**한글** soft wrap 테스트" -> 25 cols -> wraps onto row 2 (20 cols) and row 3 (5 cols)
    editor
        .composer
        .load_text("# 가나다라마바사아자차카타\n**한글** soft wrap 테스트");

    let mut term = Terminal::new(TestBackend::new(20, 12)).unwrap();
    let theme = Theme::default();
    let mut hitmap = HitMap::default();
    let mut cursor = None;
    term.draw(|f| {
        cursor = editor.draw(f, f.area(), &theme, &mut hitmap);
    })
    .unwrap();

    let y0 = editor.last_editor_area.y;
    let x0 = editor.last_editor_area.x;
    // Row 0 & 1: wrapped inactive heading (no `# `)
    let r0 = buffer_row_text(&term, y0, 20);
    let r1 = buffer_row_text(&term, y0 + 1, 20);
    assert_eq!(r0, "가나다라마바사아자차");
    assert_eq!(r1, "카타");

    // Row 2 & 3: wrapped active raw Markdown line (`**한글** soft wrap ` = 19 cols, `테` wraps)
    let r2 = buffer_row_text(&term, y0 + 2, 20);
    let r3 = buffer_row_text(&term, y0 + 3, 20);
    assert_eq!(r2, "**한글** soft wrap");
    assert_eq!(r3, "테스트");
    let (cx, cy) = cursor.unwrap();
    assert_eq!(cy, y0 + 3);
    assert_eq!(cx, x0 + UnicodeWidthStr::width("테스트") as u16);

    // Clicking on '타' on wrapped row 1 (col 2) moves cursor into line 0 right at '타'
    assert!(editor.handle_click(x0 + 2, y0 + 1));
    assert!(
        editor.composer.text()[editor.composer.cursor()..].starts_with("타"),
        "cursor should land on '타', got {:?}",
        &editor.composer.text()[editor.composer.cursor()..]
    );
}

#[test]
fn rendered_mode_keeps_active_line_rendered_with_exact_ascii_and_cjk_cursor_projection() {
    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>Rendered Cursor</title></head><body><div id="div:{1}"><p id="p:{1}">Init</p></div></body></html>"#,
    );
    let mut editor = OnenoteInlineEditor::open_for_page(&detail, None);
    assert_eq!(editor.mode, EditorMode::Rendered);

    let md = [
        "## 한글 active **라인**",
        "- [ ] Task **한글**",
        "- Bullet item",
        "> Quoted text",
    ]
    .join("\n");
    editor.composer.load_text(&md);

    let mut term = Terminal::new(TestBackend::new(80, 16)).unwrap();
    let theme = Theme::default();
    let mut hitmap = HitMap::default();
    let draw_cursor = |term: &mut Terminal<TestBackend>,
                       ed: &mut OnenoteInlineEditor,
                       hitmap: &mut HitMap|
     -> (u16, u16) {
        let mut cursor = None;
        term.draw(|f| {
            cursor = ed.draw(f, f.area(), &theme, hitmap);
        })
        .unwrap();
        cursor.expect("rendered editor must return hardware cursor")
    };

    // Move cursor to end of line 0 ("## 한글 active **라인**")
    let line0_end = "## 한글 active **라인**".len();
    editor.composer.set_cursor_byte(line0_end);
    let (cx, cy) = draw_cursor(&mut term, &mut editor, &mut hitmap);
    let y0 = editor.last_editor_area.y;
    let x0 = editor.last_editor_area.x;

    // Active line 0 stays fully rendered (no `## ` or `**`)
    let row0 = buffer_row_text(&term, y0, 80);
    assert_eq!(row0, "한글 active 라인");
    assert!(!row0.contains('#') && !row0.contains('*'));
    assert_eq!(cy, y0);
    assert_eq!(cx, x0 + UnicodeWidthStr::width("한글 active 라인") as u16);

    // Cursor positioned on `인` inside `**라인**` projects cleanly past hidden `## ` and `**`
    let in_byte = md.find('인').unwrap();
    editor.composer.set_cursor_byte(in_byte);
    let (cx_in, cy_in) = draw_cursor(&mut term, &mut editor, &mut hitmap);
    assert_eq!(cy_in, y0);
    assert_eq!(cx_in, x0 + UnicodeWidthStr::width("한글 active 라") as u16);

    // Cursor placed before/inside leading `# ` prefix projects to col 0 (heading start)
    editor.composer.set_cursor_byte(0);
    let (cx_h0, cy_h0) = draw_cursor(&mut term, &mut editor, &mut hitmap);
    assert_eq!((cx_h0, cy_h0), (x0, y0));
    editor.composer.set_cursor_byte(1);
    let (cx_h1, cy_h1) = draw_cursor(&mut term, &mut editor, &mut hitmap);
    assert_eq!((cx_h1, cy_h1), (x0, y0));

    // Cursor inside leading `- [ ] ` prefix on line 1 projects right after `☐ ` (col 2)
    let line1_start = line0_end + 1;
    editor.composer.set_cursor_byte(line1_start);
    let (cx_t0, cy_t0) = draw_cursor(&mut term, &mut editor, &mut hitmap);
    assert_eq!(buffer_row_text(&term, y0 + 1, 80), "☐ Task 한글");
    assert_eq!(cy_t0, y0 + 1);
    assert_eq!(cx_t0, x0 + UnicodeWidthStr::width("☐ ") as u16);

    // Typing when cursor was on leading prefix inserts into task content, preserving `- [ ] `
    editor.handle_action(&Action::Input('!'));
    assert!(
        editor.composer.text().contains("\n- [ ] !Task **한글**\n"),
        "text={:?}",
        editor.composer.text()
    );

    // Click on `한` in rendered `☐ !Task 한글` (col = width("☐ !Task ") = 8)
    let _ = draw_cursor(&mut term, &mut editor, &mut hitmap);
    assert!(editor.handle_click(x0 + 8, y0 + 1));
    assert!(editor.composer.text()[editor.composer.cursor()..].starts_with("한글"));
    let (cx_click, cy_click) = draw_cursor(&mut term, &mut editor, &mut hitmap);
    assert_eq!((cx_click, cy_click), (x0 + 8, y0 + 1));

    // Soft-wrap with CJK + hidden delimiters on active line
    editor.composer.load_text("# **가나다라마바사아자차카타**");
    let mut narrow = Terminal::new(TestBackend::new(20, 10)).unwrap();
    let mut narrow_cursor = None;
    narrow
        .draw(|f| {
            narrow_cursor = editor.draw(f, f.area(), &theme, &mut hitmap);
        })
        .unwrap();
    let ny0 = editor.last_editor_area.y;
    let nx0 = editor.last_editor_area.x;
    assert_eq!(buffer_row_text(&narrow, ny0, 20), "가나다라마바사아자차");
    assert_eq!(buffer_row_text(&narrow, ny0 + 1, 20), "카타");
    let (ncx, ncy) = narrow_cursor.unwrap();
    assert_eq!(ncy, ny0 + 1);
    assert_eq!(ncx, nx0 + UnicodeWidthStr::width("카타") as u16);
}

#[test]
fn rendered_mode_cursor_left_and_right_skip_hidden_delimiters_and_prefixes() {
    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>Nav Test</title></head><body><div id="div:{1}"><p id="p:{1}">Init</p></div></body></html>"#,
    );
    let mut editor = OnenoteInlineEditor::open_for_page(&detail, None);
    assert_eq!(editor.mode, EditorMode::Rendered);

    editor
        .composer
        .load_text("Hi **bold** ~~no~~ `x`\n## Heading");

    let mut term = Terminal::new(TestBackend::new(80, 12)).unwrap();
    let theme = Theme::default();
    let mut hitmap = HitMap::default();
    let mut vis_cursor = |ed: &mut OnenoteInlineEditor| -> (u16, u16) {
        let mut cur = None;
        term.draw(|f| {
            cur = ed.draw(f, f.area(), &theme, &mut hitmap);
        })
        .unwrap();
        cur.unwrap()
    };

    // CursorHome on `## Heading` lands on `H` (right after `## `)
    editor.handle_action(&Action::CursorHome);
    assert!(editor.composer.text()[editor.composer.cursor()..].starts_with("Heading"));
    let (hx, hy) = vis_cursor(&mut editor);
    assert_eq!(hx, editor.last_editor_area.x);
    assert_eq!(hy, editor.last_editor_area.y + 1);

    // CursorLeft from content start of `## Heading` steps directly to end of previous line
    editor.handle_action(&Action::CursorLeft);
    let line0_end = "Hi **bold** ~~no~~ `x`".len();
    assert_eq!(editor.composer.cursor(), line0_end);

    // CursorRight from end of line 0 steps directly onto `H` of `## Heading`
    editor.handle_action(&Action::CursorRight);
    assert!(editor.composer.text()[editor.composer.cursor()..].starts_with("Heading"));

    // Walk right across line 0 (`Hi bold no x`): every single CursorRight MUST advance cx
    editor.composer.set_cursor_byte(0);
    let expected_rendered = "Hi bold no x";
    let mut prev_cx = vis_cursor(&mut editor).0;
    assert_eq!(prev_cx, editor.last_editor_area.x);
    for step in 1..=expected_rendered.chars().count() {
        editor.handle_action(&Action::CursorRight);
        let (cx, cy) = vis_cursor(&mut editor);
        assert_eq!(cy, editor.last_editor_area.y);
        assert!(
            cx > prev_cx,
            "step {step}: CursorRight must visibly advance cursor past hidden delimiters (prev={prev_cx}, now={cx}, byte={})",
            editor.composer.cursor()
        );
        prev_cx = cx;
    }
    assert_eq!(
        prev_cx,
        editor.last_editor_area.x + expected_rendered.len() as u16
    );

    // Walk left back across line 0: every single CursorLeft MUST decrease cx
    for step in 1..=expected_rendered.chars().count() {
        editor.handle_action(&Action::CursorLeft);
        let (cx, cy) = vis_cursor(&mut editor);
        assert_eq!(cy, editor.last_editor_area.y);
        assert!(
            cx < prev_cx,
            "step {step}: CursorLeft must visibly move cursor left past hidden delimiters (prev={prev_cx}, now={cx}, byte={})",
            editor.composer.cursor()
        );
        prev_cx = cx;
    }
    assert_eq!(prev_cx, editor.last_editor_area.x);
    assert_eq!(editor.composer.cursor(), 0);
}

#[test]
fn rendered_mode_backspace_unwraps_prefixes_and_cleans_up_orphan_delimiters() {
    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>Edit Test</title></head><body><div id="div:{1}"><p id="p:{1}">Init</p></div></body></html>"#,
    );
    let mut editor = OnenoteInlineEditor::open_for_page(&detail, None);
    assert_eq!(editor.mode, EditorMode::Rendered);

    // 1) Backspace unwraps `## ` heading prefix in 1 keypress
    editor.composer.load_text("## Title");
    editor.handle_action(&Action::CursorHome);
    editor.handle_action(&Action::Backspace);
    assert_eq!(editor.composer.text(), "Title");
    assert_eq!(editor.composer.cursor(), 0);
    // Undo restores the prefix cleanly
    editor.handle_action(&Action::Undo);
    assert_eq!(editor.composer.text(), "## Title");

    // 2) Backspace unwraps `- [ ] ` task prefix in 1 keypress
    editor.composer.load_text("- [ ] Task");
    editor.handle_action(&Action::CursorHome);
    editor.handle_action(&Action::Backspace);
    assert_eq!(editor.composer.text(), "Task");
    assert_eq!(editor.composer.cursor(), 0);

    // 3) Backspace unwraps `- ` bullet prefix and `> ` quote prefix in 1 keypress
    editor.composer.load_text("- Item");
    editor.handle_action(&Action::CursorHome);
    editor.handle_action(&Action::Backspace);
    assert_eq!(editor.composer.text(), "Item");

    editor.composer.load_text("> Quote");
    editor.handle_action(&Action::CursorHome);
    editor.handle_action(&Action::Backspace);
    assert_eq!(editor.composer.text(), "Quote");

    // 4) Deleting bold text cleans up empty `****` (both from end and from inside)
    editor.composer.load_text("Say **hi**!");
    // Place cursor right after `i` inside `**hi**`
    let after_i = "Say **hi".len();
    editor.composer.set_cursor_byte(after_i);
    editor.handle_action(&Action::Backspace); // removes `i` -> `Say **h**!`
    assert_eq!(editor.composer.text(), "Say **h**!");
    editor.handle_action(&Action::Backspace); // removes `h` + empty `****` -> `Say !`
    assert_eq!(editor.composer.text(), "Say !");

    // Also works when cursor is at end of `**a**` (after closing `**`)
    editor.composer.load_text("Keep **a**");
    editor.handle_action(&Action::Backspace);
    assert_eq!(editor.composer.text(), "Keep ");

    // Also works with Delete key and cleans up `~~` and `` ` ``
    editor.composer.load_text("~~x~~ `y`");
    editor.composer.set_cursor_byte(2); // on `x`
    editor.handle_action(&Action::Delete);
    assert_eq!(editor.composer.text(), " `y`");
    editor.composer.set_cursor_byte(2); // on `y`
    editor.handle_action(&Action::Delete);
    assert_eq!(editor.composer.text(), " ");
}

#[test]
fn layout_cache_follows_cursor_moves_and_rebuilds_on_edits_and_live_preview_line_changes() {
    use std::rc::Rc;

    let detail = sample_detail(
        r#"<!DOCTYPE html><html><head><title>Daily Note</title></head><body><div id="div:{1}"><p id="p:{1}">First line</p><p id="p:{2}">Second line</p></div></body></html>"#,
    );
    let mut editor = OnenoteInlineEditor::open_for_page(&detail, None);
    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    let theme = Theme::default();
    let mut hitmap = HitMap::default();
    let mut draw = |ed: &mut OnenoteInlineEditor| {
        let mut cursor = None;
        term.draw(|f| {
            let area = f.area();
            cursor = ed.draw(f, area, &theme, &mut hitmap);
        })
        .unwrap();
        let layout = Rc::clone(&ed.layout_cache.as_ref().unwrap().1);
        (cursor.unwrap(), layout)
    };

    let (c0, l0) = draw(&mut editor);
    editor.handle_action(&Action::CursorLeft);
    let (c1, l1) = draw(&mut editor);
    assert!(Rc::ptr_eq(&l0, &l1), "cursor moves reuse the cached layout");
    assert_eq!(
        (c1.0 + 1, c1.1),
        c0,
        "hardware cursor still follows the move"
    );

    editor.handle_action(&Action::Input('x'));
    let (c2, l2) = draw(&mut editor);
    assert!(!Rc::ptr_eq(&l1, &l2), "text edits rebuild the layout");
    assert_eq!(c2, c0);

    editor.toggle_mode();
    assert_eq!(editor.mode, EditorMode::LivePreview);
    let (_, l3) = draw(&mut editor);
    editor.handle_action(&Action::CursorLeft);
    let (_, l4) = draw(&mut editor);
    assert!(Rc::ptr_eq(&l3, &l4));
    editor.handle_action(&Action::CursorUp);
    let (_, l5) = draw(&mut editor);
    assert!(
        !Rc::ptr_eq(&l4, &l5),
        "LivePreview rebuilds when the raw active line changes"
    );
}
