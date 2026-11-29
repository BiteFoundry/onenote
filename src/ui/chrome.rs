//! Pure UI text-truncation and list-viewport chrome helpers (zero `ui::app` dependencies).

pub use bitefoundry_tui_chrome::truncate_width;

/// Computes the vertical scroll offset so `selected` stays visible inside a viewport of `height` rows.
pub fn selection_offset(selected: usize, height: usize, total: usize) -> usize {
    bitefoundry_tui_chrome::selection_offset(selected, total, height, 0)
}
