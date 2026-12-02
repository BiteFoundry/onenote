//! XHTML normalization, CSS style extraction, `data-tag` parsing, and `RichSpan` helpers.

use std::borrow::Cow;

use scraper::{ElementRef, Node};

use crate::models::{OnenoteTagKind, RichSpan, TextStyleFlags};

pub(super) fn normalize_xhtml_for_html5ever(raw: &str) -> Cow<'_, str> {
    let bytes = raw.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut last_copied = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &raw[i..];
        let marker = if rest.starts_with("<!--") {
            Some(("<!--", "-->"))
        } else if rest.starts_with("<![CDATA[") {
            Some(("<![CDATA[", "]]>"))
        } else {
            None
        };
        if let Some((opening, closing)) = marker {
            let start = i + opening.len();
            if let Some(end) = raw[start..].find(closing) {
                i = start + end + closing.len();
            } else {
                out.push_str(&raw[last_copied..i]);
                last_copied = start;
                i = start;
            }
            continue;
        }
        if i + 1 < bytes.len() && matches!(bytes[i + 1], b'/' | b'!' | b'?') {
            i += 2;
            continue;
        }

        let name_start = i + 1;
        if name_start >= bytes.len() || !bytes[name_start].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let mut p = name_start;
        while p < bytes.len()
            && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'-' || bytes[p] == b':')
        {
            p += 1;
        }
        let tag_name = &raw[name_start..p];

        while p < bytes.len() {
            if bytes[p] == b'"' || bytes[p] == b'\'' {
                let q = bytes[p];
                p += 1;
                while p < bytes.len() && bytes[p] != q {
                    p += 1;
                }
                if p < bytes.len() {
                    p += 1;
                }
            } else if bytes[p] == b'/' && p + 1 < bytes.len() && bytes[p + 1] == b'>' {
                if !is_html5_void_tag(tag_name) {
                    if out.is_empty() {
                        out.reserve(raw.len() + 64);
                    }
                    let head = raw[last_copied..p].trim_end_matches(' ');
                    out.push_str(head);
                    out.push('>');
                    out.push_str("</");
                    out.push_str(tag_name);
                    out.push('>');
                    last_copied = p + 2;
                }
                p += 2;
                break;
            } else if bytes[p] == b'>' {
                p += 1;
                break;
            } else if bytes[p] == b'<' {
                break;
            } else {
                p += 1;
            }
        }
        i = p;
    }

    if last_copied == 0 {
        Cow::Borrowed(raw)
    } else {
        out.push_str(&raw[last_copied..]);
        Cow::Owned(out)
    }
}

pub(super) fn is_html5_void_tag(tag_name: &str) -> bool {
    const VOID_TAGS: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "keygen", "link", "meta",
        "param", "source", "track", "wbr",
    ];
    VOID_TAGS
        .iter()
        .any(|&void_tag| tag_name.eq_ignore_ascii_case(void_tag))
}

pub(super) fn parse_data_tag(attr: Option<&str>) -> Option<OnenoteTagKind> {
    let raw = attr?.trim();
    if raw.is_empty() {
        return None;
    }

    let parts: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }

    // Give `to-do` priority when comma-separated tags exist so checkbox toggling works reliably.
    for part in &parts {
        if part.eq_ignore_ascii_case("to-do:completed") {
            return Some(OnenoteTagKind::Todo { completed: true });
        }
        if part.eq_ignore_ascii_case("to-do") {
            return Some(OnenoteTagKind::Todo { completed: false });
        }
    }

    let first = parts[0];
    if first.eq_ignore_ascii_case("important") {
        Some(OnenoteTagKind::Important)
    } else if first.eq_ignore_ascii_case("question") {
        Some(OnenoteTagKind::Question)
    } else if first.eq_ignore_ascii_case("critical") {
        Some(OnenoteTagKind::Critical)
    } else if first.eq_ignore_ascii_case("highlight") {
        Some(OnenoteTagKind::Highlight)
    } else if first.eq_ignore_ascii_case("idea") {
        Some(OnenoteTagKind::Idea)
    } else {
        Some(OnenoteTagKind::Custom(first.to_string()))
    }
}

pub(super) fn is_ignored_noise_tag(tag_name: &str) -> bool {
    matches!(
        tag_name,
        "head"
            | "title"
            | "meta"
            | "script"
            | "style"
            | "link"
            | "noscript"
            | "template"
            | "xml"
            | "o:p"
            | "svg"
            | "canvas"
    )
}

pub(super) fn has_display_none(el: &scraper::node::Element) -> bool {
    if el.attr("hidden").is_some() {
        return true;
    }
    let Some(raw) = el.attr("style") else {
        return false;
    };
    for decl in raw.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("display") {
            let val = v.trim().to_ascii_lowercase();
            let val = val.strip_suffix("!important").unwrap_or(&val).trim();
            if val == "none" {
                return true;
            }
        }
    }
    false
}

pub(super) fn apply_css_style(base: &TextStyleFlags, style_attr: Option<&str>) -> TextStyleFlags {
    let mut next = base.clone();
    let Some(raw) = style_attr else {
        return next;
    };

    for decl in raw.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        let prop = k.trim().to_ascii_lowercase();
        let val = v.trim().to_ascii_lowercase();
        match prop.as_str() {
            "font-weight" => {
                if val.contains("bold") || matches!(val.as_str(), "700" | "800" | "900") {
                    next.bold = true;
                } else if matches!(val.as_str(), "normal" | "400") {
                    next.bold = false;
                }
            }
            "font-style" => {
                if val.contains("italic") || val.contains("oblique") {
                    next.italic = true;
                } else if val == "normal" {
                    next.italic = false;
                }
            }
            "text-decoration" | "text-decoration-line" => {
                if val == "none" {
                    next.underline = false;
                    next.strike = false;
                } else {
                    if val.contains("underline") {
                        next.underline = true;
                    }
                    if val.contains("line-through") {
                        next.strike = true;
                    }
                }
            }
            "font-family" if is_monospace_font_value(&val) => {
                next.code = true;
            }
            _ => {}
        }
    }

    next
}

pub(super) fn is_monospace_style(style_attr: Option<&str>) -> bool {
    let Some(raw) = style_attr else {
        return false;
    };
    for decl in raw.split(';') {
        if let Some((k, v)) = decl.split_once(':') {
            if k.trim().eq_ignore_ascii_case("font-family")
                && is_monospace_font_value(&v.trim().to_ascii_lowercase())
            {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_monospace_font_value(lower_val: &str) -> bool {
    const MONO_FAMILIES: &[&str] = &[
        "consolas",
        "monospace",
        "courier",
        "menlo",
        "monaco",
        "fira code",
        "jetbrains mono",
        "source code pro",
        "cascadia",
    ];
    MONO_FAMILIES.iter().any(|f| lower_val.contains(f))
}

pub(super) fn is_all_bold_header_row(cells: &[Vec<RichSpan>]) -> bool {
    if cells.is_empty() {
        return false;
    }
    let mut has_non_empty = false;
    for cell in cells {
        for sp in cell {
            if !sp.text.trim().is_empty() {
                has_non_empty = true;
                if !sp.style.bold {
                    return false;
                }
            }
        }
    }
    has_non_empty
}

pub(super) fn detect_code_lang(el_ref: ElementRef<'_>) -> Option<String> {
    let el = el_ref.value();
    if let Some(lang) = el
        .attr("data-lang")
        .or_else(|| el.attr("lang"))
        .and_then(non_empty_str)
    {
        return Some(lang);
    }
    if let Some(lang) = lang_from_class(el.attr("class")) {
        return Some(lang);
    }
    for child in el_ref.children() {
        if let Node::Element(child_el) = child.value() {
            if child_el.name() == "code" {
                if let Some(lang) = child_el
                    .attr("data-lang")
                    .or_else(|| child_el.attr("lang"))
                    .and_then(non_empty_str)
                {
                    return Some(lang);
                }
                if let Some(lang) = lang_from_class(child_el.attr("class")) {
                    return Some(lang);
                }
            }
        }
    }
    None
}

pub(super) fn lang_from_class(class_attr: Option<&str>) -> Option<String> {
    let classes = class_attr?;
    for cls in classes.split_whitespace() {
        if let Some(rest) = cls
            .strip_prefix("language-")
            .or_else(|| cls.strip_prefix("lang-"))
        {
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

pub(super) fn parse_dimension_px(attr: Option<&str>) -> Option<u32> {
    let s = attr?.trim();
    if s.is_empty() {
        return None;
    }
    let stripped = s.strip_suffix("px").unwrap_or(s).trim();
    if let Ok(v) = stripped.parse::<u32>() {
        return Some(v);
    }
    if let Ok(f) = stripped.parse::<f64>() {
        if f >= 0.0 {
            return Some(f.round() as u32);
        }
    }
    None
}

pub(super) fn non_empty_attr(el_ref: ElementRef<'_>, name: &str) -> Option<String> {
    el_ref.value().attr(name).and_then(non_empty_str)
}

pub(super) fn non_empty_str(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

pub(super) fn collect_raw_text(el_ref: ElementRef<'_>) -> String {
    let mut out = String::new();
    collect_raw_text_inner(el_ref, &mut out);
    out
}

pub(super) fn collect_raw_text_inner(el_ref: ElementRef<'_>, out: &mut String) {
    for child in el_ref.children() {
        match child.value() {
            Node::Text(t) => out.push_str(t.text.as_ref()),
            Node::Element(el) => {
                if el.name() == "br" {
                    out.push('\n');
                } else if let Some(child_el) = ElementRef::wrap(child) {
                    collect_raw_text_inner(child_el, out);
                    if matches!(el.name(), "p" | "div") && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn collapse_html_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_ws = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

pub(super) fn push_inline_text(spans: &mut Vec<RichSpan>, raw: &str, style: &TextStyleFlags) {
    let collapsed = collapse_html_whitespace(raw);
    if collapsed.is_empty() {
        return;
    }
    let prev_ends_ws = spans.is_empty()
        || spans
            .last()
            .map(|s| s.text.ends_with('\n') || s.text.ends_with(' '))
            .unwrap_or(false);

    let to_push = if collapsed == " " && prev_ends_ws {
        return;
    } else if prev_ends_ws {
        collapsed.trim_start().to_string()
    } else {
        collapsed
    };

    if !to_push.is_empty() {
        push_raw_span(spans, &to_push, style);
    }
}

pub(super) fn push_raw_span(spans: &mut Vec<RichSpan>, text: &str, style: &TextStyleFlags) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if &last.style == style {
            last.text.push_str(text);
            return;
        }
    }
    spans.push(RichSpan {
        text: text.to_string(),
        style: style.clone(),
    });
}

pub(super) fn spans_are_blank(spans: &[RichSpan]) -> bool {
    spans.iter().all(|s| s.text.trim().is_empty())
}

pub(super) fn trim_spans(mut spans: Vec<RichSpan>) -> Vec<RichSpan> {
    while let Some(first) = spans.first_mut() {
        let trimmed = first.text.trim_start_matches([' ', '\t', '\n', '\r']);
        if trimmed.is_empty() {
            spans.remove(0);
        } else {
            first.text = trimmed.to_string();
            break;
        }
    }
    while let Some(last) = spans.last_mut() {
        let trimmed = last.text.trim_end_matches([' ', '\t', '\n', '\r']);
        if trimmed.is_empty() {
            spans.pop();
        } else {
            last.text = trimmed.to_string();
            break;
        }
    }
    spans
}
