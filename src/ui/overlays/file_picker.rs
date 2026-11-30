//! Interactive File Picker Overlay (`Ctrl+F` in OneNote Editor): browse local directories and
//! files to attach to a OneNote page, with type-to-filter, Backspace parent navigation, and
//! `z` key directory jumping via `zoxide query -l`, rendered via `bitefoundry_tui_chrome::modals`.

use std::path::{Path, PathBuf};
use std::process::Command;

use bitefoundry_tui_chrome::modals::{
    parse_zoxide_output as chrome_parse_zoxide_output, render_file_picker_modal,
    FilePickerEntry as ChromeEntry, FilePickerMode as ChromeMode, FilePickerState,
};
use ratatui::{layout::Rect, Frame};

use crate::ui::{
    action::Action,
    app::UiState,
    hitmap::{HitMap, HitTarget},
    overlays::OverlayOutcome,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePickerEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilePickerMode {
    Browse,
    ZoxideJump,
}

#[derive(Debug, Clone)]
pub struct FilePickerOverlay {
    pub current_dir: PathBuf,
    pub entries: Vec<FilePickerEntry>,
    pub filter: String,
    pub selected: usize,
    pub mode: FilePickerMode,
    pub zoxide_dirs: Vec<PathBuf>,
    pub zoxide_query: String,
    pub zoxide_selected: usize,
    pub status: Option<String>,
    pub error: Option<String>,
}

impl Default for FilePickerOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl FilePickerOverlay {
    pub fn new() -> Self {
        let start_dir = std::env::current_dir()
            .ok()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::new_in_dir(start_dir)
    }

    pub fn new_in_dir(dir: PathBuf) -> Self {
        let mut picker = Self {
            current_dir: dir.clone(),
            entries: Vec::new(),
            filter: String::new(),
            selected: 0,
            mode: FilePickerMode::Browse,
            zoxide_dirs: Vec::new(),
            zoxide_query: String::new(),
            zoxide_selected: 0,
            status: None,
            error: None,
        };
        picker.load_dir(dir);
        picker
    }

    pub fn load_dir(&mut self, dir: PathBuf) {
        self.error = None;
        self.status = None;
        match read_dir_entries(&dir) {
            Ok(entries) => {
                self.current_dir = dir;
                self.entries = entries;
                self.filter.clear();
                self.selected = 0;
            }
            Err(err) => {
                self.error = Some(format!("Cannot open {}: {err}", dir.display()));
            }
        }
    }

    pub fn filtered_entries(&self) -> Vec<&FilePickerEntry> {
        let q = self.filter.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.entries.iter().collect();
        }
        self.entries
            .iter()
            .filter(|e| e.name.to_ascii_lowercase().contains(&q))
            .collect()
    }

    pub fn filtered_zoxide_dirs(&self) -> Vec<&PathBuf> {
        let q = self.zoxide_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.zoxide_dirs.iter().collect();
        }
        self.zoxide_dirs
            .iter()
            .filter(|p| p.to_string_lossy().to_ascii_lowercase().contains(&q))
            .collect()
    }

    pub fn enter_zoxide_with_dirs(&mut self, dirs: Vec<PathBuf>) {
        if dirs.is_empty() {
            self.status = Some("zoxide returned no directories".to_string());
            return;
        }
        self.zoxide_dirs = dirs;
        self.zoxide_query.clear();
        self.zoxide_selected = 0;
        self.mode = FilePickerMode::ZoxideJump;
        self.status = None;
        self.error = None;
    }

    pub fn select(&mut self, index: usize) {
        match self.mode {
            FilePickerMode::Browse => {
                let len = self.filtered_entries().len();
                if index < len {
                    self.selected = index;
                }
            }
            FilePickerMode::ZoxideJump => {
                let len = self.filtered_zoxide_dirs().len();
                if index < len {
                    self.zoxide_selected = index;
                }
            }
        }
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        match self.mode {
            FilePickerMode::Browse => self.handle_browse(action),
            FilePickerMode::ZoxideJump => self.handle_zoxide(action),
        }
    }

    fn handle_browse(&mut self, action: &Action) -> OverlayOutcome {
        match action {
            Action::CloseOverlay => OverlayOutcome::Close,
            Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
            Action::MoveUp | Action::CursorUp => {
                let len = self.filtered_entries().len();
                if len > 0 {
                    let cur = self.selected.min(len - 1);
                    self.selected = (cur + len - 1) % len;
                }
                OverlayOutcome::Handled
            }
            Action::MoveDown | Action::CursorDown => {
                let len = self.filtered_entries().len();
                if len > 0 {
                    let cur = self.selected.min(len - 1);
                    self.selected = (cur + 1) % len;
                }
                OverlayOutcome::Handled
            }
            Action::CursorHome | Action::ScrollTop => {
                self.selected = 0;
                OverlayOutcome::Handled
            }
            Action::CursorEnd | Action::ScrollBottom => {
                let len = self.filtered_entries().len();
                self.selected = len.saturating_sub(1);
                OverlayOutcome::Handled
            }
            Action::Backspace => {
                if !self.filter.is_empty() {
                    self.filter.pop();
                    self.selected = 0;
                } else if let Some(parent) = self.current_dir.parent().map(Path::to_path_buf) {
                    if parent != self.current_dir {
                        self.load_dir(parent);
                    }
                }
                OverlayOutcome::Handled
            }
            Action::Activate | Action::OverlaySubmit => {
                let chosen = {
                    let items = self.filtered_entries();
                    let idx = self.selected.min(items.len().saturating_sub(1));
                    items.get(idx).cloned().cloned()
                };
                if let Some(entry) = chosen {
                    if entry.is_dir {
                        self.load_dir(entry.path);
                        OverlayOutcome::Handled
                    } else {
                        OverlayOutcome::CloseAndDispatch(Action::AttachFormFile(entry.path))
                    }
                } else {
                    OverlayOutcome::Handled
                }
            }
            Action::Input('z') if self.filter.is_empty() => {
                match query_zoxide_dirs() {
                    Ok(dirs) if !dirs.is_empty() => self.enter_zoxide_with_dirs(dirs),
                    Ok(_) => {
                        self.status = Some("zoxide has no recorded directories yet".to_string());
                    }
                    Err(msg) => {
                        self.status = Some(msg);
                    }
                }
                OverlayOutcome::Handled
            }
            Action::Input(ch) => {
                self.filter.push(*ch);
                self.selected = 0;
                self.status = None;
                self.error = None;
                OverlayOutcome::Handled
            }
            Action::Paste(text) => {
                self.filter.push_str(&text.replace(['\r', '\n'], ""));
                self.selected = 0;
                self.status = None;
                self.error = None;
                OverlayOutcome::Handled
            }
            _ => OverlayOutcome::Handled,
        }
    }

    fn handle_zoxide(&mut self, action: &Action) -> OverlayOutcome {
        match action {
            Action::CloseOverlay => {
                self.mode = FilePickerMode::Browse;
                self.zoxide_query.clear();
                OverlayOutcome::Handled
            }
            Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
            Action::MoveUp | Action::CursorUp => {
                let len = self.filtered_zoxide_dirs().len();
                if len > 0 {
                    let cur = self.zoxide_selected.min(len - 1);
                    self.zoxide_selected = (cur + len - 1) % len;
                }
                OverlayOutcome::Handled
            }
            Action::MoveDown | Action::CursorDown => {
                let len = self.filtered_zoxide_dirs().len();
                if len > 0 {
                    let cur = self.zoxide_selected.min(len - 1);
                    self.zoxide_selected = (cur + 1) % len;
                }
                OverlayOutcome::Handled
            }
            Action::Backspace => {
                if !self.zoxide_query.is_empty() {
                    self.zoxide_query.pop();
                    self.zoxide_selected = 0;
                } else {
                    self.mode = FilePickerMode::Browse;
                }
                OverlayOutcome::Handled
            }
            Action::Input(ch) => {
                self.zoxide_query.push(*ch);
                self.zoxide_selected = 0;
                OverlayOutcome::Handled
            }
            Action::Paste(text) => {
                self.zoxide_query.push_str(&text.replace(['\r', '\n'], ""));
                self.zoxide_selected = 0;
                OverlayOutcome::Handled
            }
            Action::Activate | Action::OverlaySubmit => {
                let chosen = {
                    let items = self.filtered_zoxide_dirs();
                    let idx = self.zoxide_selected.min(items.len().saturating_sub(1));
                    items.get(idx).cloned().cloned()
                };
                self.mode = FilePickerMode::Browse;
                self.zoxide_query.clear();
                if let Some(dir) = chosen {
                    self.load_dir(dir);
                }
                OverlayOutcome::Handled
            }
            _ => OverlayOutcome::Handled,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        hitmap.add(area, HitTarget::OverlayBackdrop);
        let status = self
            .error
            .as_ref()
            .map(|e| format!("Error: {e}"))
            .or_else(|| self.status.clone());
        let state = FilePickerState {
            current_dir: self.current_dir.clone(),
            entries: self
                .entries
                .iter()
                .map(|e| ChromeEntry {
                    name: e.name.clone(),
                    path: e.path.clone(),
                    is_dir: e.is_dir,
                    size: (!e.is_dir).then_some(e.size_bytes),
                })
                .collect(),
            filter: self.filter.clone(),
            selected: self.selected,
            mode: match self.mode {
                FilePickerMode::Browse => ChromeMode::Browse,
                FilePickerMode::ZoxideJump => ChromeMode::ZoxideJump,
            },
            zoxide_dirs: self.zoxide_dirs.clone(),
            zoxide_filter: self.zoxide_query.clone(),
            zoxide_selected: self.zoxide_selected,
            status,
            enable_zoxide: true,
        };

        let rect = render_file_picker_modal(frame.buffer_mut(), area, &state, &ui.theme.styles);
        if rect.width < 4 || rect.height < 3 {
            return;
        }
        hitmap.add(rect, HitTarget::OverlayBody);

        let inner_w = rect.width.saturating_sub(2);
        let inner_h = rect.height.saturating_sub(2);
        if inner_w == 0 || inner_h < 2 {
            return;
        }
        let list_y = if state.mode == ChromeMode::Browse && inner_h >= 3 {
            rect.y + 3
        } else {
            rect.y + 2
        };
        let inner_bottom = rect.y + 1 + inner_h;
        let has_status = state.status.is_some() && inner_bottom > list_y + 1;
        let visible = usize::from(
            inner_bottom
                .saturating_sub(u16::from(has_status))
                .saturating_sub(list_y),
        );
        if visible == 0 {
            return;
        }

        let (total, sel) = match self.mode {
            FilePickerMode::Browse => (self.filtered_entries().len(), self.selected),
            FilePickerMode::ZoxideJump => (self.filtered_zoxide_dirs().len(), self.zoxide_selected),
        };
        if total == 0 {
            return;
        }
        let skip = bitefoundry_tui_chrome::selection_offset(sel.min(total - 1), total, visible, 0);
        for (row_idx, idx) in (0..total).skip(skip).take(visible).enumerate() {
            hitmap.add_line(
                rect.x + 1,
                list_y + row_idx as u16,
                inner_w,
                HitTarget::OverlayItem { index: idx },
            );
        }
    }
}

fn read_dir_entries(dir: &Path) -> std::io::Result<Vec<FilePickerEntry>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let meta = entry.metadata().ok();
        let is_dir = meta.as_ref().map_or(path.is_dir(), |m| m.is_dir());
        let size_bytes = if is_dir {
            0
        } else {
            meta.as_ref().map_or(0, |m| m.len())
        };
        entries.push(FilePickerEntry {
            name,
            path,
            is_dir,
            size_bytes,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
    Ok(entries)
}

/// Parses newline-delimited output from `zoxide query -l` into existing directory paths.
pub fn parse_zoxide_output(stdout: &str) -> Vec<PathBuf> {
    chrome_parse_zoxide_output(stdout)
        .into_iter()
        .filter(|p| p.is_dir())
        .collect()
}

fn query_zoxide_dirs() -> Result<Vec<PathBuf>, String> {
    match Command::new("zoxide").args(["query", "-l"]).output() {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            Ok(parse_zoxide_output(&stdout))
        }
        Ok(_) => Err("zoxide query returned an error".to_string()),
        Err(_) => Err("zoxide is not installed in PATH".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browse_filter_descend_parent_and_select_file() {
        let root = tempfile::tempdir().unwrap();
        let sub = root.path().join("docs");
        std::fs::create_dir(&sub).unwrap();
        let report = sub.join("quarterly.pdf");
        std::fs::write(&report, b"%PDF-1.4 sample").unwrap();
        let notes = root.path().join("notes.txt");
        std::fs::write(&notes, b"hello").unwrap();

        let mut picker = FilePickerOverlay::new_in_dir(root.path().to_path_buf());
        assert_eq!(picker.entries.len(), 2);
        assert!(picker.entries[0].is_dir);
        assert_eq!(picker.entries[0].name, "docs");
        assert_eq!(picker.entries[1].name, "notes.txt");

        assert_eq!(picker.handle(&Action::Activate), OverlayOutcome::Handled);
        assert_eq!(picker.current_dir, sub);
        assert_eq!(picker.entries.len(), 1);
        assert_eq!(picker.entries[0].name, "quarterly.pdf");

        assert_eq!(picker.handle(&Action::Backspace), OverlayOutcome::Handled);
        assert_eq!(picker.current_dir, root.path());

        picker.handle(&Action::Input('n'));
        picker.handle(&Action::Input('o'));
        assert_eq!(picker.filtered_entries().len(), 1);
        assert_eq!(
            picker.handle(&Action::Activate),
            OverlayOutcome::CloseAndDispatch(Action::AttachFormFile(notes))
        );
    }

    #[test]
    fn zoxide_parser_and_jump_mode() {
        let root = tempfile::tempdir().unwrap();
        let alpha = root.path().join("alpha");
        let beta = root.path().join("beta");
        std::fs::create_dir(&alpha).unwrap();
        std::fs::create_dir(&beta).unwrap();

        let fake_stdout = format!(
            "{}\n{}\n/nonexistent/path/that/cannot/exist\n",
            alpha.display(),
            beta.display()
        );
        let parsed = parse_zoxide_output(&fake_stdout);
        assert_eq!(parsed, vec![alpha.clone(), beta.clone()]);

        let mut picker = FilePickerOverlay::new_in_dir(root.path().to_path_buf());
        picker.enter_zoxide_with_dirs(parsed);
        assert_eq!(picker.mode, FilePickerMode::ZoxideJump);

        for ch in "beta".chars() {
            picker.handle(&Action::Input(ch));
        }
        assert_eq!(picker.filtered_zoxide_dirs().len(), 1);
        assert_eq!(picker.handle(&Action::Activate), OverlayOutcome::Handled);
        assert_eq!(picker.mode, FilePickerMode::Browse);
        assert_eq!(picker.current_dir, beta);
    }
}
