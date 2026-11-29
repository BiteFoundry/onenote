//! Pure UI text-truncation and list-viewport chrome helpers (zero `ui::app` dependencies).

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Truncates `s` to fit within `max_w` terminal display columns, appending `'…'` when truncated.
pub fn truncate_width(s: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    if s.width() <= max_w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    let budget = max_w.saturating_sub(1);
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > budget {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

/// Computes the vertical scroll offset so `selected` stays visible inside a viewport of `height` rows.
pub fn selection_offset(selected: usize, height: usize, total: usize) -> usize {
    if height == 0 || total <= height {
        return 0;
    }
    if selected < height {
        0
    } else {
        (selected + 1).saturating_sub(height).min(total - height)
    }
}
