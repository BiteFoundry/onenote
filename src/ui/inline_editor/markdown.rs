use ratatui::style::{Modifier, Style};

use crate::ui::{composer, theme::Theme};

use super::{inline_parse::parse_inline_markdown, render::Glyph};

#[derive(Debug, Clone, Copy)]
pub(super) enum FenceLineKind<'a> {
    None,
    Open(&'a str),
    Body,
    Close,
}

pub(super) fn parse_opening_fence(raw: &str) -> Option<(char, usize, &str)> {
    let trimmed = raw.trim_start_matches(' ');
    let indent = raw.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let rest = &trimmed[count..];
    if first == '`' && rest.contains('`') {
        return None;
    }
    Some((first, count, rest.trim()))
}

pub(super) fn is_closing_fence(raw: &str, fence_char: char, min_len: usize) -> bool {
    let trimmed = raw.trim_start_matches(' ');
    let indent = raw.len() - trimmed.len();
    if indent > 3 {
        return false;
    }
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

pub(super) fn is_horizontal_rule(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() < 3 {
        return false;
    }
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') {
            if let Some(m) = marker {
                if m != ch {
                    return false;
                }
            } else {
                marker = Some(ch);
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

/// Returns `(heading_level, content_start_byte_rel)` for `# `..`###### `.
pub(super) fn parse_heading(raw: &str) -> Option<(usize, usize)> {
    let trimmed = raw.trim_start_matches(' ');
    let indent = raw.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let after = &trimmed[hashes..];
    if after.starts_with(' ') && !after[1..].trim().is_empty() {
        Some((hashes, indent + hashes + 1))
    } else {
        None
    }
}

/// Returns `(indent_bytes, checked, content_start_byte_rel)` for `- [ ] ` / `- [x] ` / `* [ ] ` / `+ [x] `.
pub(super) fn parse_task_item(raw: &str) -> Option<(usize, bool, usize)> {
    let trimmed = raw.trim_start_matches(' ');
    let indent = raw.len() - trimmed.len();
    let mut bytes = trimmed.as_bytes().iter();
    let bullet = *bytes.next()?;
    if !matches!(bullet, b'-' | b'*' | b'+') {
        return None;
    }
    if *bytes.next()? != b' ' {
        return None;
    }
    if *bytes.next()? != b'[' {
        return None;
    }
    let state = *bytes.next()?;
    let checked = match state {
        b' ' => false,
        b'x' | b'X' => true,
        _ => return None,
    };
    if *bytes.next()? != b']' {
        return None;
    }
    match bytes.next() {
        Some(b' ') => Some((indent, checked, indent + 6)),
        None => Some((indent, checked, indent + 5)),
        _ => None,
    }
}

/// Returns `(indent_bytes, content_start_byte_rel)` for `- ` / `* ` / `+ `.
pub(super) fn parse_bullet_item(raw: &str) -> Option<(usize, usize)> {
    let trimmed = raw.trim_start_matches(' ');
    let indent = raw.len() - trimmed.len();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'-' | b'*' | b'+') && bytes[1] == b' ' {
        Some((indent, indent + 2))
    } else {
        None
    }
}

/// Returns `(indent_bytes, marker_end_byte_rel)` for `1. ` / `2) `.
pub(super) fn parse_ordered_item(raw: &str) -> Option<(usize, usize)> {
    let trimmed = raw.trim_start_matches(' ');
    let indent = raw.len() - trimmed.len();
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 6 {
        return None;
    }
    let rest = &trimmed[digits..];
    if rest.starts_with(". ") || rest.starts_with(") ") {
        Some((indent, indent + digits + 2))
    } else {
        None
    }
}

/// Returns `(quote_depth, content_start_byte_rel)` for `> ` / `>> `.
pub(super) fn parse_blockquote(raw: &str) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    while i < bytes.len() {
        let mut spaces = 0usize;
        while i + spaces < bytes.len() && bytes[i + spaces] == b' ' && spaces < 3 {
            spaces += 1;
        }
        if i + spaces < bytes.len() && bytes[i + spaces] == b'>' {
            i += spaces + 1;
            depth += 1;
            if i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
        } else {
            break;
        }
    }
    if depth > 0 {
        Some((depth, i))
    } else {
        None
    }
}

pub(super) fn push_raw_slice(s: &str, base_offset: usize, style: Style, out: &mut Vec<Glyph>) {
    for (rel, ch) in s.char_indices() {
        out.push(Glyph::from_source_char(ch, style, base_offset + rel));
    }
}

pub(super) fn push_synthetic_str(s: &str, style: Style, src_byte: usize, out: &mut Vec<Glyph>) {
    for ch in s.chars() {
        out.push(Glyph::synthetic(ch, style, src_byte));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_logical_line_glyphs(
    raw: &str,
    line_start: usize,
    width: usize,
    fence_kind: FenceLineKind<'_>,
    hide_delimiters: bool,
    theme: &Theme,
    out: &mut Vec<Glyph>,
    cont_prefix: &mut Vec<Glyph>,
) {
    let base_style = Style::default().fg(theme.fg_primary);
    let accent_marker = Style::default()
        .fg(theme.unread)
        .add_modifier(Modifier::BOLD);

    // 1. Fenced code block lines
    match fence_kind {
        FenceLineKind::Open(lang) => {
            if hide_delimiters {
                let label = if lang.is_empty() {
                    "─── code ───".to_string()
                } else {
                    format!("─── {lang} ───")
                };
                let shown = composer::truncate_display(&label, width);
                push_synthetic_str(&shown, theme.muted_style(), line_start, out);
            } else {
                push_raw_slice(
                    raw,
                    line_start,
                    theme.muted_style().add_modifier(Modifier::ITALIC),
                    out,
                );
            }
            return;
        }
        FenceLineKind::Close => {
            if hide_delimiters {
                let rule = "─".repeat(width.clamp(1, 12));
                push_synthetic_str(&rule, theme.muted_style(), line_start, out);
            } else {
                push_raw_slice(
                    raw,
                    line_start,
                    theme.muted_style().add_modifier(Modifier::ITALIC),
                    out,
                );
            }
            return;
        }
        FenceLineKind::Body => {
            let code_style = theme.code_style();
            if hide_delimiters && width > 2 {
                let bar_style = if theme.no_color {
                    theme.muted_style()
                } else {
                    theme.muted_style().bg(theme.bg_code)
                };
                push_synthetic_str("▏ ", bar_style, line_start, out);
                cont_prefix.push(Glyph::synthetic('▏', bar_style, line_start));
                cont_prefix.push(Glyph::synthetic(' ', bar_style, line_start));
            }
            push_raw_slice(raw, line_start, code_style, out);
            return;
        }
        FenceLineKind::None => {}
    }

    // 2. Horizontal rule (`---`, `***`, `___`)
    if is_horizontal_rule(raw) {
        if hide_delimiters {
            let rule = "─".repeat(width.clamp(1, 48));
            push_synthetic_str(&rule, theme.muted_style(), line_start, out);
        } else {
            push_raw_slice(raw, line_start, theme.muted_style(), out);
        }
        return;
    }

    // 3. Heading (`#`–`######`)
    if let Some((level, content_rel)) = parse_heading(raw) {
        let heading_color = match level {
            1 => theme.unread,
            2 => theme.accent,
            3 => theme.accent_soft,
            _ => theme.fg_primary,
        };
        let heading_style = Style::default()
            .fg(heading_color)
            .add_modifier(Modifier::BOLD);
        if !hide_delimiters {
            push_raw_slice(
                &raw[..content_rel],
                line_start,
                theme.muted_style().add_modifier(Modifier::BOLD),
                out,
            );
        }
        parse_inline_markdown(
            &raw[content_rel..],
            line_start + content_rel,
            heading_style,
            theme,
            hide_delimiters,
            out,
        );
        return;
    }

    // 4. Task checkboxes (`- [ ] ` / `- [x] ` / `* [ ] ` / `+ [x] `)
    if let Some((indent, checked, content_rel)) = parse_task_item(raw) {
        let task_text_style = if checked {
            theme.muted_style().add_modifier(Modifier::CROSSED_OUT)
        } else {
            base_style
        };
        let box_style = if checked {
            Style::default()
                .fg(theme.success)
                .add_modifier(Modifier::BOLD)
        } else {
            accent_marker
        };
        if hide_delimiters {
            push_raw_slice(&raw[..indent], line_start, base_style, out);
            let box_ch = if checked { '☑' } else { '☐' };
            out.push(Glyph::synthetic(box_ch, box_style, line_start + indent));
            out.push(Glyph::synthetic(' ', base_style, line_start + content_rel));
        } else {
            push_raw_slice(&raw[..indent], line_start, base_style, out);
            push_raw_slice(
                &raw[indent..content_rel],
                line_start + indent,
                box_style,
                out,
            );
        }
        parse_inline_markdown(
            &raw[content_rel..],
            line_start + content_rel,
            task_text_style,
            theme,
            hide_delimiters,
            out,
        );
        return;
    }

    // 5. Bullet lists (`- ` / `* ` / `+ `)
    if let Some((indent, content_rel)) = parse_bullet_item(raw) {
        if hide_delimiters {
            push_raw_slice(&raw[..indent], line_start, base_style, out);
            out.push(Glyph::synthetic('•', accent_marker, line_start + indent));
            out.push(Glyph::synthetic(' ', base_style, line_start + content_rel));
        } else {
            push_raw_slice(&raw[..indent], line_start, base_style, out);
            push_raw_slice(
                &raw[indent..content_rel],
                line_start + indent,
                accent_marker,
                out,
            );
        }
        parse_inline_markdown(
            &raw[content_rel..],
            line_start + content_rel,
            base_style,
            theme,
            hide_delimiters,
            out,
        );
        return;
    }

    // 6. Ordered lists (`1. `, `2. `)
    if let Some((indent, content_rel)) = parse_ordered_item(raw) {
        push_raw_slice(&raw[..indent], line_start, base_style, out);
        push_raw_slice(
            &raw[indent..content_rel],
            line_start + indent,
            accent_marker,
            out,
        );
        parse_inline_markdown(
            &raw[content_rel..],
            line_start + content_rel,
            base_style,
            theme,
            hide_delimiters,
            out,
        );
        return;
    }

    // 7. Blockquotes (`> `)
    if let Some((depth, content_rel)) = parse_blockquote(raw) {
        let quote_style = theme.quote_style();
        if hide_delimiters {
            for _ in 0..depth {
                out.push(Glyph::synthetic('┃', accent_marker, line_start));
                out.push(Glyph::synthetic(' ', quote_style, line_start + content_rel));
                cont_prefix.push(Glyph::synthetic('┃', accent_marker, line_start));
                cont_prefix.push(Glyph::synthetic(' ', quote_style, line_start));
            }
        } else {
            push_raw_slice(&raw[..content_rel], line_start, accent_marker, out);
        }
        parse_inline_markdown(
            &raw[content_rel..],
            line_start + content_rel,
            quote_style,
            theme,
            hide_delimiters,
            out,
        );
        return;
    }

    // 8. Standard paragraph line with inline Markdown
    parse_inline_markdown(raw, line_start, base_style, theme, hide_delimiters, out);
}
