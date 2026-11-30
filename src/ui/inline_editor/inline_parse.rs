use ratatui::style::{Modifier, Style};

use crate::ui::theme::Theme;

use super::{
    markdown::{
        build_logical_line_glyphs, is_closing_fence, is_horizontal_rule, parse_blockquote,
        parse_bullet_item, parse_heading, parse_opening_fence, parse_ordered_item, parse_task_item,
        push_raw_slice, push_synthetic_str, FenceLineKind,
    },
    render::{logical_line_ranges, Glyph},
};

pub(super) fn is_escapable_punctuation(b: u8) -> bool {
    matches!(
        b,
        b'\\' | b'`' | b'*' | b'_' | b'~' | b'[' | b']' | b'(' | b')' | b'#' | b'>' | b'-' | b'!'
    )
}

fn prev_char_is_word(s: &str, idx: usize) -> bool {
    s[..idx]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_alphanumeric())
}

fn next_char_is_word(s: &str, idx: usize) -> bool {
    s[idx..].chars().next().is_some_and(|c| c.is_alphanumeric())
}

fn find_closing_delim(
    s: &str,
    start: usize,
    delim: &str,
    require_word_boundary: bool,
) -> Option<usize> {
    let bytes = s.as_bytes();
    let dlen = delim.len();
    let dbytes = delim.as_bytes();
    let mut i = start;
    while i + dlen <= bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' && delim != "`" {
            // Skip inline code span while searching for closing formatting delimiter.
            if let Some(close_bt) = s[i + 1..].find('`') {
                i = i + 1 + close_bt + 1;
                continue;
            }
        }
        if &bytes[i..i + dlen] == dbytes {
            // Ensure inner content is non-empty and doesn't end with whitespace.
            if i > start {
                let before_ws = s[start..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
                let boundary_ok = !require_word_boundary || !next_char_is_word(s, i + dlen);
                // For single `*` or `_`, avoid matching inside `**` or `__`.
                let single_ok = if dlen == 1 {
                    let prev_same = bytes.get(i.wrapping_sub(1)) == Some(&dbytes[0]);
                    let next_same = bytes.get(i + 1) == Some(&dbytes[0]);
                    !prev_same && !next_same
                } else {
                    true
                };
                if !before_ws && boundary_ok && single_ok {
                    return Some(i);
                }
            }
        }
        let ch = s[i..].chars().next()?;
        i += ch.len_utf8();
    }
    None
}

/// Parses `[label](url)` or `![alt](url)` starting at byte `start` in `s`.
/// Returns `(is_image, label_start, label_end, url_start, url_end, total_end)`.
fn parse_inline_link(s: &str, start: usize) -> Option<(bool, usize, usize, usize, usize, usize)> {
    let bytes = s.as_bytes();
    let (is_image, bracket_pos) = if s[start..].starts_with("![") {
        (true, start + 1)
    } else if s[start..].starts_with('[') {
        (false, start)
    } else {
        return None;
    };

    let label_start = bracket_pos + 1;
    let mut i = label_start;
    let mut depth = 0usize;
    let mut label_end = None;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            depth += 1;
        } else if bytes[i] == b']' {
            if depth == 0 {
                label_end = Some(i);
                break;
            }
            depth -= 1;
        }
        i += 1;
    }
    let label_end = label_end?;
    if label_end == label_start {
        return None;
    }
    if bytes.get(label_end + 1) != Some(&b'(') {
        return None;
    }

    let url_start = label_end + 2;
    let mut j = url_start;
    let mut pdepth = 0usize;
    let mut url_end = None;
    while j < bytes.len() {
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] == b'(' {
            pdepth += 1;
        } else if bytes[j] == b')' {
            if pdepth == 0 {
                url_end = Some(j);
                break;
            }
            pdepth -= 1;
        }
        j += 1;
    }
    let url_end = url_end?;
    Some((
        is_image,
        label_start,
        label_end,
        url_start,
        url_end,
        url_end + 1,
    ))
}

#[allow(clippy::too_many_arguments)]
fn try_parse_delimited_span(
    s: &str,
    i: usize,
    delim: &str,
    word_boundary: bool,
    base_offset: usize,
    inner_style: Style,
    delim_style: Style,
    theme: &Theme,
    hide_delimiters: bool,
    out: &mut Vec<Glyph>,
) -> Option<usize> {
    let dlen = delim.len();
    if !s[i..].starts_with(delim) {
        return None;
    }
    if word_boundary && prev_char_is_word(s, i) {
        return None;
    }
    if !s[i + dlen..]
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace())
    {
        return None;
    }
    let close_idx = find_closing_delim(s, i + dlen, delim, word_boundary)?;
    if !hide_delimiters {
        push_raw_slice(&s[i..i + dlen], base_offset + i, delim_style, out);
    }
    parse_inline_markdown(
        &s[i + dlen..close_idx],
        base_offset + i + dlen,
        inner_style,
        theme,
        hide_delimiters,
        out,
    );
    if !hide_delimiters {
        push_raw_slice(
            &s[close_idx..close_idx + dlen],
            base_offset + close_idx,
            delim_style,
            out,
        );
    }
    Some(close_idx + dlen)
}

pub(super) fn parse_inline_markdown(
    s: &str,
    base_offset: usize,
    base_style: Style,
    theme: &Theme,
    hide_delimiters: bool,
    out: &mut Vec<Glyph>,
) {
    let bytes = s.as_bytes();
    let delim_style = theme.muted_style();
    let mut i = 0usize;

    while i < bytes.len() {
        // 1. Backslash escape
        if bytes[i] == b'\\' && i + 1 < bytes.len() && is_escapable_punctuation(bytes[i + 1]) {
            if !hide_delimiters {
                out.push(Glyph::from_source_char('\\', delim_style, base_offset + i));
            }
            let escaped = bytes[i + 1] as char;
            out.push(Glyph::from_source_char(
                escaped,
                base_style,
                base_offset + i + 1,
            ));
            i += 2;
            continue;
        }

        // 2. Inline code `` `...` ``
        if bytes[i] == b'`' {
            if let Some(close_rel) = s[i + 1..].find('`') {
                if close_rel > 0 {
                    let close_idx = i + 1 + close_rel;
                    let mut code_style = theme.code_style();
                    if base_style.add_modifier.contains(Modifier::CROSSED_OUT) {
                        code_style = code_style.add_modifier(Modifier::CROSSED_OUT);
                    }
                    if !hide_delimiters {
                        out.push(Glyph::from_source_char('`', delim_style, base_offset + i));
                    }
                    push_raw_slice(&s[i + 1..close_idx], base_offset + i + 1, code_style, out);
                    if !hide_delimiters {
                        out.push(Glyph::from_source_char(
                            '`',
                            delim_style,
                            base_offset + close_idx,
                        ));
                    }
                    i = close_idx + 1;
                    continue;
                }
            }
        }

        // 3. Links `[label](url)` and Images `![alt](url)`
        if bytes[i] == b'[' || (bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[')) {
            if let Some((is_image, l_start, l_end, u_start, u_end, total_end)) =
                parse_inline_link(s, i)
            {
                let link_style = if is_image {
                    Style::default()
                        .fg(theme.unread)
                        .add_modifier(Modifier::BOLD)
                } else {
                    base_style
                        .fg(theme.accent)
                        .add_modifier(Modifier::UNDERLINED)
                };
                if hide_delimiters {
                    if is_image {
                        push_synthetic_str("◈ ", link_style, base_offset + i, out);
                    }
                    parse_inline_markdown(
                        &s[l_start..l_end],
                        base_offset + l_start,
                        link_style,
                        theme,
                        true,
                        out,
                    );
                } else {
                    push_raw_slice(&s[i..l_start], base_offset + i, delim_style, out);
                    parse_inline_markdown(
                        &s[l_start..l_end],
                        base_offset + l_start,
                        link_style,
                        theme,
                        false,
                        out,
                    );
                    push_raw_slice(&s[l_end..u_start], base_offset + l_end, delim_style, out);
                    push_raw_slice(&s[u_start..u_end], base_offset + u_start, delim_style, out);
                    push_raw_slice(&s[u_end..total_end], base_offset + u_end, delim_style, out);
                }
                i = total_end;
                continue;
            }
        }

        // 4-9. Delimited inline formatting (`***`, `**`, `__`, `~~`, `*`, `_`)
        let delim_rules: [(&str, Option<&str>, bool, Modifier); 6] = [
            ("***", None, false, Modifier::BOLD | Modifier::ITALIC),
            ("**", Some("***"), false, Modifier::BOLD),
            ("__", None, true, Modifier::BOLD),
            ("~~", None, false, Modifier::CROSSED_OUT),
            ("*", Some("**"), false, Modifier::ITALIC),
            ("_", Some("__"), true, Modifier::ITALIC),
        ];
        let mut matched_next = None;
        for (delim, disallow_prefix, word_boundary, modifier) in delim_rules {
            if disallow_prefix.is_some_and(|p| s[i..].starts_with(p)) {
                continue;
            }
            if let Some(next_i) = try_parse_delimited_span(
                s,
                i,
                delim,
                word_boundary,
                base_offset,
                base_style.add_modifier(modifier),
                delim_style,
                theme,
                hide_delimiters,
                out,
            ) {
                matched_next = Some(next_i);
                break;
            }
        }
        if let Some(next_i) = matched_next {
            i = next_i;
            continue;
        }

        // 10. Literal character
        let Some(ch) = s[i..].chars().next() else {
            break;
        };
        out.push(Glyph::from_source_char(ch, base_style, base_offset + i));
        i += ch.len_utf8();
    }
}

// ---------------------------------------------------------------------------
// WYSIWYG Rendered Mode Navigation & Editing Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(super) struct LineContext<'a> {
    pub(super) line_idx: usize,
    pub(super) line_start: usize,
    pub(super) line_end: usize,
    pub(super) raw: &'a str,
    pub(super) fence_kind: FenceLineKind<'a>,
}

pub(super) fn all_line_contexts(text: &str) -> Vec<LineContext<'_>> {
    let ranges = logical_line_ranges(text);
    let mut out = Vec::with_capacity(ranges.len());
    let mut fence_state: Option<(char, usize)> = None;
    for (line_idx, (line_start, line_end)) in ranges.into_iter().enumerate() {
        let raw = &text[line_start..line_end];
        let fence_kind = if let Some((fch, flen)) = fence_state {
            if is_closing_fence(raw, fch, flen) {
                fence_state = None;
                FenceLineKind::Close
            } else {
                FenceLineKind::Body
            }
        } else if let Some((fch, flen, lang)) = parse_opening_fence(raw) {
            fence_state = Some((fch, flen));
            FenceLineKind::Open(lang)
        } else {
            FenceLineKind::None
        };
        out.push(LineContext {
            line_idx,
            line_start,
            line_end,
            raw,
            fence_kind,
        });
    }
    out
}

pub(super) fn line_context_for_cursor<'a>(
    contexts: &'a [LineContext<'a>],
    cursor: usize,
) -> &'a LineContext<'a> {
    for ctx in contexts {
        if cursor >= ctx.line_start && cursor <= ctx.line_end {
            return ctx;
        }
    }
    contexts.last().expect("logical_line_ranges is never empty")
}

/// Returns `(delete_start_rel, content_start_rel)` for a logical line whose leading Markdown
/// block prefix (`# `..`###### `, `- [ ] `, `- [x] `, `- `, `* `, `+ `, `> `) is hidden/replaced
/// in `Rendered` mode. Matches the exact priority of `build_logical_line_glyphs`.
pub(super) fn rendered_block_prefix(
    raw: &str,
    fence_kind: FenceLineKind<'_>,
) -> Option<(usize, usize)> {
    if !matches!(fence_kind, FenceLineKind::None) || is_horizontal_rule(raw) {
        return None;
    }
    if let Some((_, content_rel)) = parse_heading(raw) {
        return Some((0, content_rel));
    }
    if let Some((indent, _, content_rel)) = parse_task_item(raw) {
        return Some((indent, content_rel));
    }
    if let Some((indent, content_rel)) = parse_bullet_item(raw) {
        return Some((indent, content_rel));
    }
    if parse_ordered_item(raw).is_some() {
        return None;
    }
    if let Some((_, content_rel)) = parse_blockquote(raw) {
        return Some((0, content_rel));
    }
    None
}

pub(super) fn rendered_line_content_glyphs(ctx: &LineContext<'_>) -> Vec<Glyph> {
    let theme = Theme::default();
    let mut glyphs = Vec::with_capacity(ctx.raw.len());
    let mut cont_prefix = Vec::new();
    build_logical_line_glyphs(
        ctx.raw,
        ctx.line_start,
        80,
        ctx.fence_kind,
        true,
        &theme,
        &mut glyphs,
        &mut cont_prefix,
    );
    let min_byte = rendered_block_prefix(ctx.raw, ctx.fence_kind)
        .map(|(_, content_rel)| ctx.line_start + content_rel)
        .unwrap_or(ctx.line_start);
    glyphs
        .into_iter()
        .filter(|g| !g.synthetic && g.src_byte >= min_byte)
        .collect()
}

/// Ordered byte offsets for every visible cursor stop on a rendered line (each non-synthetic
/// content glyph plus `ctx.line_end`).
pub(super) fn rendered_line_stops(ctx: &LineContext<'_>) -> Vec<usize> {
    let mut stops: Vec<usize> = rendered_line_content_glyphs(ctx)
        .into_iter()
        .map(|g| g.src_byte)
        .collect();
    stops.push(ctx.line_end);
    stops
}

/// Expands `[del_start..del_end]` on a logical line (`line_start..line_end`) to also remove any
/// empty orphan inline delimiter pair (`***...***`, `**...**`, `__...__`, `~~...~~`, `` `...` ``,
/// `*...*`, `_..._`) that would be left directly surrounding the cursor after deleting the range.
pub(super) fn expand_orphan_inline_delimiters(
    text: &str,
    line_start: usize,
    line_end: usize,
    mut del_start: usize,
    mut del_end: usize,
) -> (usize, usize) {
    let line = &text[line_start..line_end];
    let bytes = line.as_bytes();
    let delims: &[(&str, bool)] = &[
        ("***", false),
        ("**", false),
        ("__", true),
        ("~~", false),
        ("`", false),
        ("*", false),
        ("_", true),
    ];

    loop {
        let rel_start = del_start - line_start;
        let rel_end = del_end - line_start;
        let before = &line[..rel_start];
        let after = &line[rel_end..];
        let mut expanded = false;

        for &(delim, word_boundary) in delims {
            let dlen = delim.len();
            if !before.ends_with(delim) || !after.starts_with(delim) {
                continue;
            }
            // Skip escaped opening delimiter (`\*`, `\~`, etc.).
            if rel_start > dlen && bytes[rel_start - dlen - 1] == b'\\' {
                continue;
            }
            // For single `*` or `_`, avoid partially stripping a `**` or `__` run.
            if dlen == 1 {
                let b = delim.as_bytes()[0];
                let prev_same = rel_start > 1 && bytes[rel_start - 2] == b;
                let next_same = rel_end + 1 < bytes.len() && bytes[rel_end + 1] == b;
                if prev_same || next_same {
                    continue;
                }
            }
            if word_boundary
                && (prev_char_is_word(line, rel_start - dlen)
                    || next_char_is_word(line, rel_end + dlen))
            {
                continue;
            }
            del_start -= dlen;
            del_end += dlen;
            expanded = true;
            break;
        }

        if !expanded {
            break;
        }
    }

    (del_start, del_end)
}
