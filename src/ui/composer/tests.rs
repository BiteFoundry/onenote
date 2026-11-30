use super::io::{parse_editor_command, resolve_editor_invocation};
use super::*;

fn composer_with(text: &str) -> ComposerState {
    let mut composer = ComposerState::new();
    composer.insert_str(text);
    composer
}

#[test]
fn insert_and_backspace_utf8() {
    let mut composer = ComposerState::new();
    composer.insert_char('é');
    composer.insert_char('a');
    assert_eq!(composer.text(), "éa");
    composer.backspace();
    assert_eq!(composer.text(), "é");
    composer.backspace();
    assert_eq!(composer.text(), "");
    composer.backspace();
}

#[test]
fn cursor_moves_across_utf8_lines() {
    let mut composer = composer_with("ab\néα");
    assert_eq!(composer.cursor(), 7);
    composer.move_left(false);
    assert_eq!(composer.cursor(), 5);
    composer.move_home(false);
    assert_eq!(composer.cursor(), 3);
    composer.move_up(false);
    assert_eq!(composer.cursor(), 0);
    composer.move_end(false);
    assert_eq!(composer.cursor(), 2);
    composer.move_down(false);
    assert_eq!(composer.cursor(), 7);
}

#[test]
fn undo_redo_and_selection_work() {
    let mut composer = composer_with("hello");
    composer.select_all();
    assert_eq!(composer.selected_text(), Some("hello"));
    composer.insert_char('X');
    assert_eq!(composer.text(), "X");
    assert!(composer.undo());
    assert_eq!(composer.text(), "hello");
    assert!(composer.redo());
    assert_eq!(composer.text(), "X");
}

#[test]
fn stage_inline_image_makes_composer_non_empty() {
    let mut composer = ComposerState::new();
    assert!(composer.is_empty());
    let png = encode_rgba_to_png(2, 2, vec![255; 16]).unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    let cid = composer.stage_inline_image(png, "image/png", Some("clip.png".into()));
    assert!(!composer.is_empty());
    assert_eq!(composer.pending_images.len(), 1);
    assert!(cid.contains("onenote-cli"));
    assert_eq!(
        encode_rgba_to_png(0, 2, vec![]),
        Err("Clipboard has 0x0 image data".to_string())
    );

    let dir = tempfile::tempdir().unwrap();
    let (path, saved_bytes) =
        save_clipboard_rgba_to_temp_png(dir.path(), 1_732_000_000_123, 2, 2, vec![255; 16])
            .unwrap();
    assert_eq!(
        path.file_name().and_then(|n| n.to_str()),
        Some("onenote-pasted-1732000000123.png")
    );
    assert!(path.is_file());
    assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
    assert!(saved_bytes.starts_with(b"\x89PNG"));
}

#[test]
fn text_layout_wrap_boundary_places_cursor_on_next_row() {
    let (lines, row, col) = text_layout("abcdeX", 5, 5);
    assert_eq!(lines, vec![(0, 5), (5, 6)]);
    assert_eq!((row, col), (1, 0));

    let (_, tab_row, tab_col) = text_layout("\ta", 10, 1);
    assert_eq!((tab_row, tab_col), (0, 4));

    let (win, ccol) = slice_display_window("0123456789ABCDEF", 16, 8);
    assert_eq!(win.len(), 7);
    assert!(ccol < 8);

    assert_eq!(
        parse_editor_command(r#""C:\Program Files\Sublime Text\subl.exe" -w"#),
        vec![r"C:\Program Files\Sublime Text\subl.exe", "-w"]
    );
}

#[test]
fn resolve_editor_invocation_expands_leading_tilde() {
    let (plain_prog, plain_args) = resolve_editor_invocation("nvim -u NONE");
    assert_eq!(plain_prog, std::path::PathBuf::from("nvim"));
    assert_eq!(plain_args, vec!["-u", "NONE"]);

    let (other_user_prog, _) = resolve_editor_invocation("~other/bin/ed");
    assert_eq!(other_user_prog, std::path::PathBuf::from("~other/bin/ed"));

    if let Some(home) = dirs::home_dir() {
        let (prog, args) = resolve_editor_invocation("~/bin/my-editor --wait");
        assert_eq!(prog, home.join("bin/my-editor"));
        assert_eq!(args, vec!["--wait"]);

        let (quoted_prog, quoted_args) =
            resolve_editor_invocation(r#""~/My Editors/code" -w --new-window"#);
        assert_eq!(quoted_prog, home.join("My Editors/code"));
        assert_eq!(quoted_args, vec!["-w", "--new-window"]);
    }
}
