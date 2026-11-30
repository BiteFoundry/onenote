//! Opening-tag `data-tag` parser/rewriter and XML entity unescaping for surgical to-do/tag updates.

use std::borrow::Cow;

use crate::models::{OnenoteBlock, OnenoteBlockKind, OnenoteTagKind};

use super::compiler_state::{escape_xml, escape_xml_attr};
use super::html_helpers::{is_html5_void_tag, parse_data_tag};
use super::render::spans_to_onenote_xhtml;

pub(super) enum TagRewriteMode<'a> {
    ToggleTodo { completed: bool },
    Set(Option<&'a OnenoteTagKind>),
}

struct OpeningAttrSpan {
    ws_start: usize,
    name_start: usize,
    name_end: usize,
    attr_end: usize,
    raw_value: Option<String>,
}

struct ParsedOpeningTag {
    name_start: usize,
    name_end: usize,
    tag_end: usize,
    self_closing: bool,
    attrs: Vec<OpeningAttrSpan>,
}

fn parse_opening_tag_at(raw: &str, lt_idx: usize) -> Option<ParsedOpeningTag> {
    let bytes = raw.as_bytes();
    if lt_idx >= bytes.len() || bytes[lt_idx] != b'<' {
        return None;
    }
    let mut pos = lt_idx + 1;
    if pos >= bytes.len() || !bytes[pos].is_ascii_alphabetic() {
        return None;
    }
    let name_start = pos;
    while pos < bytes.len()
        && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'-' || bytes[pos] == b':')
    {
        pos += 1;
    }
    let name_end = pos;

    let mut attrs = Vec::new();
    let (tag_end, self_closing) = loop {
        let ws_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            return None;
        }
        if bytes[pos] == b'>' {
            break (pos + 1, false);
        }
        if bytes[pos] == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'>' {
            break (pos + 2, true);
        }

        let attr_name_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'=' | b'>' | b'/')
        {
            pos += 1;
        }
        if pos == attr_name_start {
            return None;
        }
        let attr_name_end = pos;

        let mut temp = pos;
        while temp < bytes.len() && bytes[temp].is_ascii_whitespace() {
            temp += 1;
        }

        let (attr_end, raw_value) = if temp < bytes.len() && bytes[temp] == b'=' {
            pos = temp + 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                return None;
            }
            if bytes[pos] == b'"' || bytes[pos] == b'\'' {
                let quote = bytes[pos];
                pos += 1;
                let val_start = pos;
                while pos < bytes.len() && bytes[pos] != quote {
                    pos += 1;
                }
                if pos >= bytes.len() {
                    return None;
                }
                let val = unescape_basic_xml_entities(&raw[val_start..pos]).into_owned();
                pos += 1;
                (pos, Some(val))
            } else {
                let val_start = pos;
                while pos < bytes.len()
                    && !bytes[pos].is_ascii_whitespace()
                    && bytes[pos] != b'>'
                    && !(bytes[pos] == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'>')
                {
                    pos += 1;
                }
                let val = unescape_basic_xml_entities(&raw[val_start..pos]).into_owned();
                (pos, Some(val))
            }
        } else {
            (attr_name_end, None)
        };

        attrs.push(OpeningAttrSpan {
            ws_start,
            name_start: attr_name_start,
            name_end: attr_name_end,
            attr_end,
            raw_value,
        });
    };

    Some(ParsedOpeningTag {
        name_start,
        name_end,
        tag_end,
        self_closing,
        attrs,
    })
}

pub(super) fn toggle_todo_tag_list(prev: &str, completed: bool) -> String {
    let todo_token = if completed {
        "to-do:completed"
    } else {
        "to-do"
    };
    let mut updated_parts = Vec::new();
    let mut replaced_todo = false;
    for part in prev.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if part.eq_ignore_ascii_case("to-do") || part.eq_ignore_ascii_case("to-do:completed") {
            if !replaced_todo {
                updated_parts.push(todo_token.to_string());
                replaced_todo = true;
            }
        } else {
            updated_parts.push(part.to_string());
        }
    }
    if !replaced_todo {
        updated_parts.insert(0, todo_token.to_string());
    }
    updated_parts.join(",")
}

/// Rewrites the to-do `data-tag` on `raw`. When `raw` is a `<li>` whose `data-tag`
/// was emitted by Graph on a direct child `<span>` or `<p>` (without a `data-tag` on `<li>`),
/// moves the updated `data-tag` onto the `<li>` opening tag (Graph's input HTML contract)
/// and removes the stale `data-tag` from that direct child.
pub(super) fn rewrite_todo_raw_html(raw: &str, completed: bool) -> Option<String> {
    let lt_idx = raw.find('<')?;
    if !raw[..lt_idx].trim().is_empty() {
        return None;
    }
    let root = parse_opening_tag_at(raw, lt_idx)?;
    let root_has_data_tag = root
        .attrs
        .iter()
        .any(|a| raw[a.name_start..a.name_end].eq_ignore_ascii_case("data-tag"));
    if root_has_data_tag || !raw[root.name_start..root.name_end].eq_ignore_ascii_case("li") {
        return rewrite_opening_tag_data_tag(raw, TagRewriteMode::ToggleTodo { completed });
    }

    let bytes = raw.as_bytes();
    let mut pos = root.tag_end;
    let mut depth: usize = 0;
    while pos < bytes.len() {
        let Some(rel_lt) = raw[pos..].find('<') else {
            break;
        };
        let tag_start = pos + rel_lt;
        if raw[tag_start..].starts_with("<!--") {
            if let Some(end_c) = raw[tag_start + 4..].find("-->") {
                pos = tag_start + 4 + end_c + 3;
                continue;
            } else {
                break;
            }
        }
        if raw[tag_start..].starts_with("</") {
            let Some(rel_gt) = raw[tag_start + 2..].find('>') else {
                break;
            };
            if depth == 0 {
                break;
            }
            depth -= 1;
            pos = tag_start + 2 + rel_gt + 1;
            continue;
        }
        if let Some(child_tag) = parse_opening_tag_at(raw, tag_start) {
            let child_name = &raw[child_tag.name_start..child_tag.name_end];
            if depth == 0
                && (child_name.eq_ignore_ascii_case("span") || child_name.eq_ignore_ascii_case("p"))
            {
                if let Some(dt_attr) = child_tag
                    .attrs
                    .iter()
                    .find(|a| raw[a.name_start..a.name_end].eq_ignore_ascii_case("data-tag"))
                {
                    let prev_val = dt_attr.raw_value.as_deref().unwrap_or("");
                    if parse_data_tag(Some(prev_val)).is_some_and(|t| t.is_todo()) {
                        let desired_val = toggle_todo_tag_list(prev_val, completed);
                        let stripped_child_open = rewrite_opening_tag_data_tag(
                            &raw[tag_start..child_tag.tag_end],
                            TagRewriteMode::Set(None),
                        )?;
                        let spliced = format!(
                            "{}{}{}",
                            &raw[..tag_start],
                            stripped_child_open,
                            &raw[child_tag.tag_end..]
                        );
                        let desired_tag = OnenoteTagKind::Custom(desired_val);
                        return rewrite_opening_tag_data_tag(
                            &spliced,
                            TagRewriteMode::Set(Some(&desired_tag)),
                        );
                    }
                }
            }
            if !child_tag.self_closing && !is_html5_void_tag(child_name) {
                depth += 1;
            }
            pos = child_tag.tag_end;
        } else {
            pos = tag_start + 1;
        }
    }

    rewrite_opening_tag_data_tag(raw, TagRewriteMode::ToggleTodo { completed })
}

pub(super) fn rewrite_opening_tag_data_tag(raw: &str, mode: TagRewriteMode<'_>) -> Option<String> {
    let lt_idx = raw.find('<')?;
    if !raw[..lt_idx].trim().is_empty() {
        return None;
    }

    let bytes = raw.as_bytes();
    let mut pos = lt_idx + 1;
    if pos >= bytes.len() || !bytes[pos].is_ascii_alphabetic() {
        return None;
    }
    while pos < bytes.len()
        && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'-' || bytes[pos] == b':')
    {
        pos += 1;
    }

    let mut attrs = Vec::new();
    let close_bracket_start;

    loop {
        let ws_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            return None;
        }
        if bytes[pos] == b'>' {
            close_bracket_start = pos;
            break;
        }
        if bytes[pos] == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'>' {
            close_bracket_start = pos;
            break;
        }

        let name_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'=' | b'>' | b'/')
        {
            pos += 1;
        }
        if pos == name_start {
            return None;
        }
        let name_end = pos;

        let mut temp = pos;
        while temp < bytes.len() && bytes[temp].is_ascii_whitespace() {
            temp += 1;
        }

        let (attr_end, raw_value) = if temp < bytes.len() && bytes[temp] == b'=' {
            pos = temp + 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                return None;
            }
            if bytes[pos] == b'"' || bytes[pos] == b'\'' {
                let quote = bytes[pos];
                pos += 1;
                let val_start = pos;
                while pos < bytes.len() && bytes[pos] != quote {
                    pos += 1;
                }
                if pos >= bytes.len() {
                    return None;
                }
                let val = unescape_basic_xml_entities(&raw[val_start..pos]).into_owned();
                pos += 1;
                (pos, Some(val))
            } else {
                let val_start = pos;
                while pos < bytes.len()
                    && !bytes[pos].is_ascii_whitespace()
                    && bytes[pos] != b'>'
                    && !(bytes[pos] == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'>')
                {
                    pos += 1;
                }
                let val = unescape_basic_xml_entities(&raw[val_start..pos]).into_owned();
                (pos, Some(val))
            }
        } else {
            (name_end, None)
        };

        attrs.push(OpeningAttrSpan {
            ws_start,
            name_start,
            name_end,
            attr_end,
            raw_value,
        });
    }

    let existing = attrs
        .iter()
        .find(|a| raw[a.name_start..a.name_end].eq_ignore_ascii_case("data-tag"));

    let desired_val: Option<String> = match mode {
        TagRewriteMode::ToggleTodo { completed } => {
            let todo_token = if completed {
                "to-do:completed"
            } else {
                "to-do"
            };
            if let Some(attr) = existing {
                let prev = attr.raw_value.as_deref().unwrap_or("");
                let mut updated_parts = Vec::new();
                let mut replaced_todo = false;
                for part in prev.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if part.eq_ignore_ascii_case("to-do")
                        || part.eq_ignore_ascii_case("to-do:completed")
                    {
                        if !replaced_todo {
                            updated_parts.push(todo_token.to_string());
                            replaced_todo = true;
                        }
                    } else {
                        updated_parts.push(part.to_string());
                    }
                }
                if !replaced_todo {
                    updated_parts.insert(0, todo_token.to_string());
                }
                Some(updated_parts.join(","))
            } else {
                Some(todo_token.to_string())
            }
        }
        TagRewriteMode::Set(Some(kind)) => Some(kind.data_tag_value()),
        TagRewriteMode::Set(None) => None,
    };

    match (existing, desired_val) {
        (Some(attr), Some(val)) => Some(format!(
            "{}=\"{}\"{}",
            &raw[..attr.name_end],
            escape_xml_attr(&val),
            &raw[attr.attr_end..]
        )),
        (Some(attr), None) => Some(format!(
            "{}{}",
            &raw[..attr.ws_start],
            &raw[attr.attr_end..]
        )),
        (None, Some(val)) => {
            if close_bracket_start > 0 && bytes[close_bracket_start - 1].is_ascii_whitespace() {
                Some(format!(
                    "{}data-tag=\"{}\" {}",
                    &raw[..close_bracket_start],
                    escape_xml_attr(&val),
                    &raw[close_bracket_start..]
                ))
            } else {
                Some(format!(
                    "{} data-tag=\"{}\"{}",
                    &raw[..close_bracket_start],
                    escape_xml_attr(&val),
                    &raw[close_bracket_start..]
                ))
            }
        }
        (None, None) => Some(raw.to_string()),
    }
}

pub(super) fn unescape_basic_xml_entities(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let Some(first_amp) = bytes.iter().position(|&b| b == b'&') else {
        return Cow::Borrowed(input);
    };
    let mut out = String::with_capacity(input.len());
    out.push_str(&input[..first_amp]);
    let mut i = first_amp;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let rest = &input[i..];
            if rest.starts_with("&quot;") {
                out.push('"');
                i += 6;
                continue;
            }
            if rest.starts_with("&#39;") {
                out.push('\'');
                i += 5;
                continue;
            }
            if rest.starts_with("&apos;") {
                out.push('\'');
                i += 6;
                continue;
            }
            if rest.starts_with("&lt;") {
                out.push('<');
                i += 4;
                continue;
            }
            if rest.starts_with("&gt;") {
                out.push('>');
                i += 4;
                continue;
            }
            if rest.starts_with("&amp;") {
                out.push('&');
                i += 5;
                continue;
            }
            out.push('&');
            i += 1;
        } else {
            let next_amp = bytes[i..]
                .iter()
                .position(|&b| b == b'&')
                .map_or(bytes.len(), |rel| i + rel);
            out.push_str(&input[i..next_amp]);
            i = next_amp;
        }
    }
    Cow::Owned(out)
}

pub(super) fn reconstruct_block_xhtml_with_tag(
    block: &OnenoteBlock,
    target_id: &str,
    tag: Option<&OnenoteTagKind>,
) -> String {
    let id_attr = escape_xml_attr(target_id);
    let tag_attr = match tag {
        Some(k) => format!(" data-tag=\"{}\"", escape_xml_attr(&k.data_tag_value())),
        None => String::new(),
    };

    match &block.kind {
        OnenoteBlockKind::Heading { level, spans } => {
            let lvl = (*level).clamp(1, 6);
            format!(
                "<h{lvl} id=\"{id_attr}\"{tag_attr}>{}</h{lvl}>",
                spans_to_onenote_xhtml(spans)
            )
        }
        OnenoteBlockKind::ListItem { spans, .. } => {
            format!(
                "<li id=\"{id_attr}\"{tag_attr}>{}</li>",
                spans_to_onenote_xhtml(spans)
            )
        }
        OnenoteBlockKind::Quote { spans } => {
            format!(
                "<blockquote id=\"{id_attr}\"{tag_attr}>{}</blockquote>",
                spans_to_onenote_xhtml(spans)
            )
        }
        OnenoteBlockKind::Paragraph { spans } => {
            format!(
                "<p id=\"{id_attr}\"{tag_attr}>{}</p>",
                spans_to_onenote_xhtml(spans)
            )
        }
        OnenoteBlockKind::CodeBlock { code, .. } => {
            format!(
                "<pre id=\"{id_attr}\"{tag_attr}><code>{}</code></pre>",
                escape_xml(code)
            )
        }
        _ => format!("<p id=\"{id_attr}\"{tag_attr}></p>"),
    }
}
