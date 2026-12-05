//! Visible-text matching and aligned surgical replacements for multi-region OneNote pages.

use anyhow::{bail, Context, Result};
use scraper::{ElementRef, Html, Node};

use crate::models::{
    OnenoteBlock, OnenoteBlockKind, OnenotePageDetail, OnenotePatchCommand, OnenoteTagKind,
};

use super::compiler_state::markdown_to_onenote_html_fragment;
use super::html_helpers::{
    collapse_html_whitespace, is_html5_void_tag, non_empty_attr, normalize_xhtml_for_html5ever,
};
use super::patch::{
    block_baseline_content, build_replace_title_patch, can_replace_element, find_replace_element,
    normalize_compare_text, page_body, replace_element,
};
use super::render::tag_inline_prefix_md;
use super::xhtml_parser::parse_onenote_page_xhtml;

pub(super) fn is_non_visible_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "head" | "meta" | "title" | "link" | "noscript" | "template"
    )
}

pub(super) fn is_replaced_or_void_break_tag(tag: &str) -> bool {
    (is_html5_void_tag(tag) && !tag.eq_ignore_ascii_case("wbr"))
        || matches!(
            tag,
            "object" | "iframe" | "svg" | "video" | "audio" | "canvas" | "textarea" | "select"
        )
}

pub(super) fn is_block_boundary_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "li"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "blockquote"
            | "pre"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "caption"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "nav"
            | "aside"
            | "figure"
            | "figcaption"
            | "address"
    )
}

pub(super) fn collect_visible_text_segments(el: ElementRef<'_>) -> Vec<(String, bool)> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let in_pre = el.value().name().eq_ignore_ascii_case("pre");
    collect_visible_children(el, in_pre, &mut current, &mut segments);
    if !current.is_empty() {
        segments.push((current, in_pre));
    }
    segments
}

pub(super) fn collect_visible_children(
    parent: ElementRef<'_>,
    in_pre: bool,
    current: &mut String,
    segments: &mut Vec<(String, bool)>,
) {
    for child in parent.children() {
        match child.value() {
            Node::Text(text) => current.push_str(text.text.as_ref()),
            Node::Element(el) => {
                let tag = el.name();
                if is_non_visible_html_tag(tag) {
                    continue;
                }
                if is_replaced_or_void_break_tag(tag) {
                    if !current.is_empty() {
                        segments.push((std::mem::take(current), in_pre));
                    }
                    continue;
                }
                let Some(child_el) = ElementRef::wrap(child) else {
                    continue;
                };
                if is_block_boundary_tag(tag) {
                    if !current.is_empty() {
                        segments.push((std::mem::take(current), in_pre));
                    }
                    let child_pre = in_pre || tag.eq_ignore_ascii_case("pre");
                    let mut child_buf = String::new();
                    collect_visible_children(child_el, child_pre, &mut child_buf, segments);
                    if !child_buf.is_empty() {
                        segments.push((child_buf, child_pre));
                    }
                } else {
                    collect_visible_children(child_el, in_pre, current, segments);
                }
            }
            _ => {}
        }
    }
}

pub(super) fn count_overlapping_matches(haystack: &str, needle: &str) -> usize {
    let Some(first_char) = needle.chars().next() else {
        return 0;
    };
    let step = first_char.len_utf8();
    let mut count = 0usize;
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(needle) {
        count += 1;
        offset += pos + step;
        if offset >= haystack.len() {
            break;
        }
    }
    count
}

pub(super) fn count_visible_matches(el: ElementRef<'_>, needle: &str) -> usize {
    let segments = collect_visible_text_segments(el);
    let mut raw_total = 0usize;
    let mut collapsed_total = 0usize;
    for (segment, preserve_ws) in &segments {
        let raw_hits = count_overlapping_matches(segment, needle);
        raw_total += raw_hits;
        if *preserve_ws {
            collapsed_total += raw_hits;
        } else {
            let collapsed = collapse_html_whitespace(segment);
            collapsed_total += count_overlapping_matches(&collapsed, needle);
        }
    }
    raw_total.max(collapsed_total)
}

pub(super) fn replace_element_text(
    doc: &mut Html,
    target: &str,
    from: &str,
    to: &str,
    check_visible_duplicates: bool,
) -> Result<String> {
    let first_char = from
        .chars()
        .next()
        .context("The text to replace must be nonempty.")?;
    let (el, id) = find_replace_element(doc, target)?;
    if check_visible_duplicates && count_visible_matches(el, from) > 1 {
        bail!("Text to replace is ambiguous in '{target}'. Use a longer exact substring.");
    }
    let root_id = el.id();
    let mut matches = el.descendants().filter_map(|node| {
        let text = node.value().as_text()?;
        if check_visible_duplicates {
            let hidden = node
                .ancestors()
                .take_while(|ancestor| ancestor.id() != root_id)
                .filter_map(|ancestor| ancestor.value().as_element())
                .any(|parent| {
                    let tag = parent.name();
                    is_non_visible_html_tag(tag) || is_replaced_or_void_break_tag(tag)
                });
            if hidden {
                return None;
            }
        }
        let offset = text.find(from)?;
        // Overlapping occurrences are ambiguous too.
        let unique = !text[offset + first_char.len_utf8()..].contains(from);
        Some((node.id(), unique, text.replacen(from, to, 1)))
    });
    let (node_id, unique, updated) = matches.next().with_context(|| {
        format!("Text to replace was not found in a single text node of '{target}'.")
    })?;
    if !unique || matches.next().is_some() {
        bail!("Text to replace is ambiguous in '{target}'. Use a longer exact substring.");
    }
    let mut text_node = doc.tree.get_mut(node_id).expect("text node exists");
    if let Node::Text(text) = text_node.value() {
        text.text = updated.into();
    }
    Ok(id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextNodeMatch {
    None,
    Unique,
    Ambiguous,
}

fn find_single_text_node_match(el: ElementRef<'_>, needle: &str) -> TextNodeMatch {
    let Some(first_char) = needle.chars().next() else {
        return TextNodeMatch::Ambiguous;
    };
    let step = first_char.len_utf8();
    let mut found = false;
    for node in el.descendants() {
        let Some(text) = node.value().as_text() else {
            continue;
        };
        let Some(offset) = text.find(needle) else {
            continue;
        };
        if text[offset + step..].contains(needle) {
            return TextNodeMatch::Ambiguous;
        }
        if found {
            return TextNodeMatch::Ambiguous;
        }
        found = true;
    }
    if found {
        TextNodeMatch::Unique
    } else {
        TextNodeMatch::None
    }
}

pub(super) fn block_markdown_prefix_len(block: &OnenoteBlock, baseline: &str) -> usize {
    let raw_len = match &block.kind {
        OnenoteBlockKind::Heading { level, .. } => {
            let hashes = (*level).clamp(1, 6) as usize;
            let tag_len = block
                .tag
                .as_ref()
                .map(|t| tag_inline_prefix_md(t).len())
                .unwrap_or(0);
            hashes + 1 + tag_len
        }
        OnenoteBlockKind::Paragraph { .. } => match &block.tag {
            Some(OnenoteTagKind::Todo { .. }) => 6,
            Some(other) => tag_inline_prefix_md(other).len(),
            None => 0,
        },
        OnenoteBlockKind::ListItem {
            ordered,
            index,
            depth,
            ..
        } => {
            let indent = (*depth as usize) * 2;
            let marker_len = if *ordered {
                format!("{}.", index.unwrap_or(1)).len()
            } else {
                1
            };
            let tag_len = match &block.tag {
                Some(OnenoteTagKind::Todo { .. }) => 4,
                Some(other) => tag_inline_prefix_md(other).len(),
                None => 0,
            };
            indent + marker_len + 1 + tag_len
        }
        _ => 0,
    };
    let capped = raw_len.min(baseline.len());
    if baseline.is_char_boundary(capped) {
        capped
    } else {
        0
    }
}

enum AlignedTextOutcome {
    NotApplicable,
    Patched(Vec<OnenotePatchCommand>),
    Failed(anyhow::Error),
}

/// Limit implicit layout edits to text changes aligned with the live Markdown
/// blocks. Verify the round trip before emitting any replacements.
fn aligned_text_replacements(
    detail: &OnenotePageDetail,
    doc: &Html,
    markdown: &str,
) -> AlignedTextOutcome {
    let old = normalize_compare_text(&detail.body_markdown);
    let offsets: Vec<usize> = std::iter::once(0)
        .chain(markdown.match_indices('\n').map(|(offset, _)| offset + 1))
        .collect();
    if old.lines().count() != offsets.len() {
        return AlignedTextOutcome::NotApplicable;
    }
    let mut doc = doc.clone();
    let mut remaining = old.as_str();
    let mut line = 0;
    let mut ids = Vec::new();
    for block in &detail.blocks {
        let baseline = block_baseline_content(block);
        if baseline.is_empty() {
            continue;
        }
        let following = remaining.trim_start_matches('\n');
        line += remaining.len() - following.len();
        let Some(rest) = following.strip_prefix(&baseline) else {
            return AlignedTextOutcome::NotApplicable;
        };
        remaining = rest;
        let Some(&start) = offsets.get(line) else {
            return AlignedTextOutcome::NotApplicable;
        };
        line += baseline.bytes().filter(|&b| b == b'\n').count();
        let end = offsets
            .get(line + 1)
            .map_or(markdown.len(), |offset| offset - 1);
        let Some(edited) = markdown.get(start..end) else {
            return AlignedTextOutcome::NotApplicable;
        };
        if edited == baseline {
            continue;
        }
        let Some(target) = block.element_id.as_deref() else {
            return AlignedTextOutcome::NotApplicable;
        };
        let min_start = block_markdown_prefix_len(block, &baseline);
        let (from, to) = {
            let (el, _) = match find_replace_element(&doc, target) {
                Ok(found) => found,
                Err(err) => return AlignedTextOutcome::Failed(err),
            };
            let Some((from, to)) = changed_text_for_element(el, &baseline, edited, min_start)
            else {
                return AlignedTextOutcome::Failed(anyhow::anyhow!(
                    "Cannot uniquely map text edit within a single text node of '{target}'."
                ));
            };
            (from.to_owned(), to.to_owned())
        };
        let id = match replace_element_text(&mut doc, target, &from, &to, false) {
            Ok(id) => id,
            Err(err) => return AlignedTextOutcome::Failed(err),
        };
        if ids.contains(&id) {
            return AlignedTextOutcome::Failed(anyhow::anyhow!(
                "Multiple aligned edits targeted the same element '{id}'."
            ));
        }
        ids.push(id);
    }
    if !remaining.is_empty() || ids.is_empty() {
        return AlignedTextOutcome::NotApplicable;
    }
    if normalize_compare_text(
        &parse_onenote_page_xhtml(detail.summary.clone(), &doc.html()).body_markdown,
    ) != markdown
    {
        return AlignedTextOutcome::Failed(anyhow::anyhow!(
            "Cannot map text edit cleanly without changing element structure."
        ));
    }
    let mut commands = Vec::with_capacity(ids.len());
    for id in &ids {
        let (el, _) = match find_replace_element(&doc, id) {
            Ok(found) => found,
            Err(err) => return AlignedTextOutcome::Failed(err),
        };
        // Replacing an ancestor and its descendant would reuse a stale target.
        if el
            .ancestors()
            .filter_map(ElementRef::wrap)
            .filter_map(|parent| parent.attr("id"))
            .any(|parent| ids.iter().any(|target| target == parent))
        {
            return AlignedTextOutcome::Failed(anyhow::anyhow!(
                "Aligned edits target nested elements around '{id}'."
            ));
        }
        commands.push(replace_element(id, el.html()));
    }
    AlignedTextOutcome::Patched(commands)
}

pub(super) fn changed_text_for_element<'a>(
    el: ElementRef<'_>,
    before: &'a str,
    after: &'a str,
    min_start: usize,
) -> Option<(&'a str, &'a str)> {
    let start = before
        .chars()
        .zip(after.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    if start < min_start {
        return None;
    }
    let tail = before[start..]
        .chars()
        .rev()
        .zip(after[start..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();

    let mut s = start;
    let mut t = tail;
    if s + t < before.len() {
        let initial = &before[s..before.len() - t];
        match find_single_text_node_match(el, initial) {
            TextNodeMatch::Unique => return Some((initial, &after[s..after.len() - t])),
            TextNodeMatch::None => return None,
            TextNodeMatch::Ambiguous => {}
        }
    }

    let mut can_left = s > min_start;
    let mut can_right = t > 0;
    let mut prefer_left = true;
    while can_left || can_right {
        let sides = if (prefer_left && can_left) || !can_right {
            [true, false]
        } else {
            [false, true]
        };
        let mut progressed = false;
        for expand_left in sides {
            if (expand_left && !can_left) || (!expand_left && !can_right) {
                continue;
            }
            let (next_s, next_t) = if expand_left {
                let Some(ch) = before[min_start..s].chars().next_back() else {
                    can_left = false;
                    continue;
                };
                (s - ch.len_utf8(), t)
            } else {
                let Some(ch) = before[before.len() - t..].chars().next() else {
                    can_right = false;
                    continue;
                };
                (s, t - ch.len_utf8())
            };
            let candidate = &before[next_s..before.len() - next_t];
            match find_single_text_node_match(el, candidate) {
                TextNodeMatch::Unique => {
                    return Some((candidate, &after[next_s..after.len() - next_t]));
                }
                TextNodeMatch::Ambiguous => {
                    s = next_s;
                    t = next_t;
                    if expand_left {
                        can_left = s > min_start;
                    } else {
                        can_right = t > 0;
                    }
                    prefer_left = !expand_left;
                    progressed = true;
                    break;
                }
                TextNodeMatch::None => {
                    if expand_left {
                        can_left = false;
                    } else {
                        can_right = false;
                    }
                }
            }
        }
        if !progressed {
            break;
        }
    }
    None
}

/// Replace a changed page body without flattening distinct OneNote regions.
pub fn build_replace_page_body_commands(
    detail: &OnenotePageDetail,
    new_title: Option<&str>,
    new_markdown: &str,
) -> Result<Vec<OnenotePatchCommand>> {
    let mut cmds = Vec::new();
    if let Some(title) = new_title {
        cmds.extend(build_replace_title_patch(detail, title));
    }
    let normalized = normalize_compare_text(new_markdown);
    if normalized == normalize_compare_text(&detail.body_markdown) {
        return Ok(cmds);
    }

    let guidance = "Use read --format blocks to find an element for update --block-id, or append to add content.";
    let doc = Html::parse_document(&normalize_xhtml_for_html5ever(&detail.raw_xhtml));
    match aligned_text_replacements(detail, &doc, &normalized) {
        AlignedTextOutcome::Patched(edits) => {
            cmds.extend(edits);
            return Ok(cmds);
        }
        AlignedTextOutcome::Failed(err) => {
            bail!("{err} {guidance}");
        }
        AlignedTextOutcome::NotApplicable => {}
    }
    let body = page_body(&doc).context("Page XHTML has no body.")?;
    let elements: Vec<_> = body.child_elements().collect();
    let outline = match elements[..] {
        [only] if only.value().name() == "div" && !can_replace_element(only) => Some(only),
        _ => None,
    };
    if has_loose_text(body) || outline.is_some_and(has_loose_text) {
        bail!("The page contains text outside identified elements. {guidance}");
    }
    if elements.len() != 1 && elements.iter().any(|el| el.value().name() == "div") {
        bail!("Cannot map these body changes to individual elements across the page's regions. {guidance}");
    }
    if elements.is_empty() {
        bail!("No replaceable body elements were returned by Graph. {guidance}");
    }
    if let Some(outline) = outline {
        let edits = outline_child_commands(detail, &doc, outline, &normalized)
            .map_err(|err| anyhow::anyhow!("{err} {guidance}"))?;
        cmds.extend(edits);
        return Ok(cmds);
    }
    let fragment = markdown_to_onenote_html_fragment(new_markdown, &[]);
    for (index, el) in elements.into_iter().enumerate() {
        let id = non_empty_attr(el, "id").with_context(|| {
            format!("Graph returned no generated ID for a body element. {guidance}")
        })?;
        find_replace_element(&doc, &id).map_err(|err| anyhow::anyhow!("{err} {guidance}"))?;
        let content = if el.value().name() == "div" {
            let outer = el.html();
            let end_of_opening = outer.len() - "</div>".len() - el.inner_html().len();
            format!("{}{fragment}</div>", &outer[..end_of_opening])
        } else if index == 0 && !fragment.is_empty() {
            fragment.clone()
        } else {
            "<p></p>".to_owned()
        };
        cmds.push(replace_element(&id, content));
    }
    Ok(cmds)
}

fn has_loose_text(el: ElementRef<'_>) -> bool {
    el.children().any(|node| {
        node.value()
            .as_text()
            .is_some_and(|text| !text.trim().is_empty())
    })
}

/// `text` without a leading `block` that ends at a line boundary.
fn strip_leading_block<'a>(text: &'a str, block: &str) -> Option<&'a str> {
    let after = text.trim_start_matches('\n').strip_prefix(block)?;
    (block.is_empty() || after.is_empty() || after.starts_with('\n')).then_some(after)
}

fn strip_trailing_block<'a>(text: &'a str, block: &str) -> Option<&'a str> {
    let before = text.trim_end_matches('\n').strip_suffix(block)?;
    (block.is_empty() || before.is_empty() || before.ends_with('\n')).then_some(before)
}

/// Graph only appends to an absolutely positioned outline, so keep its unchanged
/// leading and trailing children and act on the children between them.
fn outline_child_commands(
    detail: &OnenotePageDetail,
    doc: &Html,
    outline: ElementRef<'_>,
    markdown: &str,
) -> Result<Vec<OnenotePatchCommand>> {
    let children: Vec<_> = outline.child_elements().collect();
    let rendered: Vec<String> = children
        .iter()
        .map(|child| {
            let page = format!("<html><body>{}</body></html>", child.html());
            normalize_compare_text(
                &parse_onenote_page_xhtml(detail.summary.clone(), &page).body_markdown,
            )
        })
        .collect();
    let (mut front, mut back, mut rest) = (0, children.len(), markdown);
    while let Some(after) = rendered
        .get(front)
        .and_then(|old| strip_leading_block(rest, old))
    {
        rest = after;
        front += 1;
    }
    while back > front {
        let Some(before) = strip_trailing_block(rest, &rendered[back - 1]) else {
            break;
        };
        rest = before;
        back -= 1;
    }
    let target = |el: ElementRef<'_>| {
        non_empty_attr(el, "id")
            .or_else(|| non_empty_attr(el, "data-id").map(|id| format!("#{id}")))
            .context("Graph returned no generated ID for a body element.")
    };
    let fragment = markdown_to_onenote_html_fragment(rest.trim_matches('\n'), &[]);
    let changed = &children[front..back];
    if changed.is_empty() {
        if fragment.is_empty() {
            return Ok(Vec::new());
        }
        let (target, action, position) = match (front, back == children.len()) {
            (_, true) => (target(outline)?, "append", None),
            (0, false) => (target(outline)?, "append", Some("before")),
            _ => (target(children[front - 1])?, "insert", None),
        };
        return Ok(vec![OnenotePatchCommand {
            target,
            action: action.to_owned(),
            position: position.map(str::to_owned),
            content: fragment,
        }]);
    }
    // Graph has no delete action: removed children become empty paragraphs.
    changed
        .iter()
        .enumerate()
        .map(|(index, &child)| {
            let (_, id) = find_replace_element(doc, &target(child)?)?;
            let content = if index == 0 && !fragment.is_empty() {
                fragment.clone()
            } else {
                "<p></p>".to_owned()
            };
            Ok(replace_element(&id, content))
        })
        .collect()
}
