use unicode_width::UnicodeWidthStr;

use crate::{
    models::InlineImageUpload,
    ui::{action::Action, app::UiState, composer, hitmap::HitMap, overlays::OverlayOutcome},
};

use super::*;

#[test]
fn create_notebook_and_section_validate_and_dispatch() {
    let mut nb_form = OnenoteFormOverlay::create_notebook();
    assert_eq!(
        nb_form.handle(&Action::OverlaySubmit),
        OverlayOutcome::Handled
    );
    assert!(nb_form.error.is_some());

    nb_form.handle(&Action::Paste("Architecture Notes".to_string()));
    assert_eq!(
        nb_form.handle(&Action::Activate),
        OverlayOutcome::CloseAndDispatch(Action::OnenoteCreateNotebook {
            name: "Architecture Notes".to_string(),
        })
    );

    let mut sec_form =
        OnenoteFormOverlay::create_section("me|nb-1".to_string(), "My Notebook".to_string());
    sec_form.handle(&Action::Paste("Meeting Notes".to_string()));
    assert_eq!(
        sec_form.handle(&Action::OverlaySubmit),
        OverlayOutcome::CloseAndDispatch(Action::OnenoteCreateSection {
            notebook_key: "me|nb-1".to_string(),
            name: "Meeting Notes".to_string(),
        })
    );
}

#[test]
fn create_page_with_markdown_and_inline_image() {
    let mut page_form =
        OnenoteFormOverlay::create_page("me|sec-1".to_string(), "Meeting Notes".to_string(), 0);
    page_form.handle(&Action::Paste("Sprint Retro".to_string()));
    page_form.handle(&Action::Tab);
    page_form.handle(&Action::Paste("- [ ] Review action items".to_string()));
    page_form.handle(&Action::Activate); // inserts newline in multiline body
    page_form.handle(&Action::Paste("- [x] Release completed".to_string()));

    let png = composer::encode_rgba_to_png(2, 2, vec![255; 16]).unwrap();
    page_form.stage_inline_image(png.clone(), "image/png", Some("clip.png".to_string()));

    assert_eq!(
        page_form.handle(&Action::OverlaySubmit),
        OverlayOutcome::CloseAndDispatch(Action::OnenoteCreatePage {
            section_key: "me|sec-1".to_string(),
            title: "Sprint Retro".to_string(),
            markdown_body: "- [ ] Review action items\n- [x] Release completed".to_string(),
            inline_images: vec![InlineImageUpload {
                temp_id: "1".to_string(),
                mime_type: "image/png".to_string(),
                bytes: png,
                file_name: Some("clip.png".to_string()),
            }],
            level: 0,
        })
    );
}

#[test]
fn edit_block_prefills_and_submits_surgical_patch() {
    let mut edit = OnenoteFormOverlay::edit_block(
        "me|page-1".to_string(),
        "Weekly Tasks".to_string(),
        "p:{123}{40}".to_string(),
        2,
        "- [ ] Previous task".to_string(),
    );
    edit.body = "- [ ] Updated task".to_string();
    assert_eq!(
        edit.handle(&Action::OverlaySubmit),
        OverlayOutcome::CloseAndDispatch(Action::OnenoteEditBlockSubmit {
            page_key: "me|page-1".to_string(),
            element_id: "p:{123}{40}".to_string(),
            markdown: "- [ ] Updated task".to_string(),
            base_content: "- [ ] Previous task".to_string(),
        })
    );
}

#[test]
fn onenote_form_long_title_and_body_show_tail_chars_and_cursor() {
    use ratatui::{backend::TestBackend, Terminal};

    let render_to_string = |form: &mut OnenoteFormOverlay| -> String {
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let ui = UiState::new();
        let mut hitmap = HitMap::default();
        terminal
            .draw(|f| {
                let area = f.area();
                form.draw(f, area, &ui, &mut hitmap);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                let step = UnicodeWidthStr::width(sym).max(1) as u16;
                x = x.saturating_add(step);
            }
            out.push('\n');
        }
        out
    };

    let title_120 = format!("{}{}", "A".repeat(110), "TITLE_TAIL");
    assert_eq!(title_120.chars().count(), 120);
    let body_150 = format!("{}{}", "B".repeat(140), "BODY_END99");
    assert_eq!(body_150.chars().count(), 150);

    // 1. CreatePage with title focused (field == 0): 120-char title shows tail + cursor `▏`,
    //    and wrapped 150-char body also shows its tail chars.
    let mut form = OnenoteFormOverlay::create_page("me|sec-1".to_string(), "Notes".to_string(), 0);
    form.title = title_120.clone();
    form.body = body_150.clone();
    form.field = 0;

    let screen_title = render_to_string(&mut form);
    assert!(
        screen_title.contains("TITLE_TAIL▏"),
        "120-char title must show tail and cursor `▏`:\n{screen_title}"
    );
    assert!(
        screen_title.contains("BODY_END99"),
        "150-char wrapped body must show tail chars:\n{screen_title}"
    );

    // 2. CreatePage with body focused (field == 1): 150-char body wraps and shows tail + cursor `▏`,
    //    and unfocused 120-char title still keeps tail visible.
    form.field = 1;
    let screen_body = render_to_string(&mut form);
    assert!(
        screen_body.contains("BODY_END99▏"),
        "150-char body must wrap and show tail + cursor `▏`:\n{screen_body}"
    );
    assert!(
        screen_body.contains("TITLE_TAIL"),
        "unfocused 120-char title must keep tail visible:\n{screen_body}"
    );

    // 3. CreateNotebook single-line input with 120-char Korean + ASCII name shows tail + cursor `▏`.
    let mut nb_form = OnenoteFormOverlay::create_notebook();
    nb_form.title = format!("{}노트끝Z", "한글노트북이름테스트".repeat(12));
    let screen_nb = render_to_string(&mut nb_form);
    assert!(
        screen_nb.contains("노트끝Z▏"),
        "CreateNotebook single-line input must show tail + cursor `▏`:\n{screen_nb}"
    );
}
