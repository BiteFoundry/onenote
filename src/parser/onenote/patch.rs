//! Surgical Graph `PATCH` command builders for to-do toggles, tags, appends, and block replacements.

use anyhow::{bail, Context, Result};
use scraper::{ElementRef, Html};

use crate::models::{
    InlineImageUpload, OnenoteBlock, OnenotePageDetail, OnenotePatchCommand, OnenoteTagKind,
};

use super::compiler_state::{
    build_multipart_payload, escape_xml, markdown_to_onenote_html_fragment,
};
use super::html_helpers::{non_empty_attr, normalize_xhtml_for_html5ever, parse_data_tag};
use super::render::{onenote_blocks_to_markdown, onenote_blocks_to_plain};
use super::tag_rewrite::{
    reconstruct_block_xhtml_with_tag, rewrite_opening_tag_data_tag, rewrite_todo_raw_html,
    TagRewriteMode,
};
use super::text_align::replace_element_text;
use super::xhtml_parser::BODY_SELECTOR;

/// Toggles an existing `OnenoteTagKind::Todo` block between unchecked (`to-do`) and
/// completed (`to-do:completed`), preserving all inner links/styles in `raw_html`.
/// Returns `None` if `block.element_id` is absent or `block.tag` is not a `Todo`.
pub fn build_toggle_todo_patch(block: &OnenoteBlock) -> Option<(OnenotePatchCommand, bool)> {
    let Some(OnenoteTagKind::Todo { completed }) = block.tag else {
        return None;
    };
    Some((build_todo_state_patch(block, !completed)?, !completed))
}

/// Set the to-do state while preserving other note tags and inline markup.
pub fn build_todo_state_patch(
    block: &OnenoteBlock,
    completed: bool,
) -> Option<OnenotePatchCommand> {
    let target_id = block.element_id.as_deref()?.trim();
    if target_id.is_empty() || !block.tag.as_ref().is_some_and(OnenoteTagKind::is_todo) {
        return None;
    }

    let updated_html = block
        .raw_html
        .as_deref()
        .and_then(|raw| rewrite_todo_raw_html(raw, completed))
        .unwrap_or_else(|| {
            reconstruct_block_xhtml_with_tag(
                block,
                target_id,
                Some(&OnenoteTagKind::Todo { completed }),
            )
        });

    Some(OnenotePatchCommand {
        target: target_id.to_string(),
        action: "replace".to_string(),
        position: None,
        content: updated_html,
    })
}

/// Sets or clears any `OnenoteTagKind` on a block that has a valid `element_id`,
/// surgically updating `data-tag` on `raw_html` when available.
pub fn build_set_tag_patch(
    block: &OnenoteBlock,
    new_tag: Option<OnenoteTagKind>,
) -> Option<OnenotePatchCommand> {
    let target_id = block.element_id.as_deref()?.trim();
    if target_id.is_empty() {
        return None;
    }

    let updated_html = block
        .raw_html
        .as_deref()
        .and_then(|raw| rewrite_opening_tag_data_tag(raw, TagRewriteMode::Set(new_tag.as_ref())))
        .unwrap_or_else(|| reconstruct_block_xhtml_with_tag(block, target_id, new_tag.as_ref()));

    Some(OnenotePatchCommand {
        target: target_id.to_string(),
        action: "replace".to_string(),
        position: None,
        content: updated_html,
    })
}

/// Builds `(body_bytes, content_type)` to append Markdown (+ optional inline images)
/// to `primary_div_id` (falling back to `"body"` when absent) via `PATCH .../pages/{id}/content`.
pub fn build_append_markdown_payload(
    primary_div_id: Option<&str>,
    markdown: &str,
    inline_images: &[InlineImageUpload],
) -> (Vec<u8>, String) {
    let target = primary_div_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("body");
    let html = markdown_to_onenote_html_fragment(markdown, inline_images);
    let content = if html.is_empty() {
        "<p></p>".to_string()
    } else {
        html
    };

    let cmd = OnenotePatchCommand {
        target: target.to_string(),
        action: "append".to_string(),
        position: None,
        content,
    };
    let json_bytes = serde_json::to_vec(&vec![cmd]).unwrap_or_default();

    if inline_images.is_empty() {
        (json_bytes, "application/json".to_string())
    } else {
        build_multipart_payload("Commands", "application/json", &json_bytes, inline_images)
    }
}

/// Finds a parsed block on a page by its Graph `element_id` (ignoring any leading `#`).
pub fn find_block_by_element_id<'a>(
    detail: &'a OnenotePageDetail,
    element_id: &str,
) -> Option<&'a OnenoteBlock> {
    let clean = element_id.trim().trim_start_matches('#');
    if clean.is_empty() {
        return None;
    }
    detail.blocks.iter().find(|b| {
        b.element_id
            .as_deref()
            .is_some_and(|eid| eid.trim().trim_start_matches('#') == clean)
    })
}

/// Finds a to-do block by `element_id`, also resolving an enclosing `<li>` ID when
/// a replaceable child `<p>` carries the `data-tag`, or a child `<span>`/`<p>` ID when
/// the enclosing `<li>` is the Graph-replaceable target.
pub fn find_todo_block_by_element_id<'a>(
    detail: &'a OnenotePageDetail,
    element_id: &str,
) -> Option<&'a OnenoteBlock> {
    if let Some(blk) = find_block_by_element_id(detail, element_id) {
        return Some(blk);
    }
    let clean = element_id.trim().trim_start_matches('#');
    if clean.is_empty() {
        return None;
    }
    let doc = Html::parse_document(&normalize_xhtml_for_html5ever(&detail.raw_xhtml));
    let body = page_body(&doc)?;
    let el = body
        .descendent_elements()
        .find(|e| non_empty_attr(*e, "id").as_deref() == Some(clean))?;
    if el.value().name() == "li" {
        for child in el.children().filter_map(ElementRef::wrap) {
            if matches!(child.value().name(), "span" | "p")
                && parse_data_tag(child.value().attr("data-tag")).is_some()
            {
                if let Some(child_id) = non_empty_attr(child, "id") {
                    if let Some(blk) = find_block_by_element_id(detail, &child_id) {
                        return Some(blk);
                    }
                }
            }
        }
    } else if matches!(el.value().name(), "span" | "p")
        && parse_data_tag(el.value().attr("data-tag")).is_some()
    {
        if let Some(parent_li) = el.parent().and_then(ElementRef::wrap) {
            if parent_li.value().name() == "li" {
                if let Some(li_id) = non_empty_attr(parent_li, "id") {
                    if let Some(blk) = find_block_by_element_id(detail, &li_id) {
                        return Some(blk);
                    }
                }
            }
        }
    }
    None
}

pub(super) fn normalize_compare_text(input: &str) -> String {
    input.replace("\r\n", "\n").trim().to_string()
}

/// Canonical baseline string for comparing a block before surgical replacement.
pub fn block_baseline_content(block: &OnenoteBlock) -> String {
    onenote_blocks_to_markdown(std::slice::from_ref(block))
}

/// Checks whether a live `OnenoteBlock` still matches an edit-start baseline string
/// (accepts Markdown, plain text, or raw outer XHTML captured from a previous read).
pub fn block_matches_expected(block: &OnenoteBlock, expected: &str) -> bool {
    let exp = normalize_compare_text(expected);
    let md = normalize_compare_text(&onenote_blocks_to_markdown(std::slice::from_ref(block)));
    if md == exp {
        return true;
    }
    let plain = normalize_compare_text(&onenote_blocks_to_plain(std::slice::from_ref(block)));
    if plain == exp {
        return true;
    }
    if let Some(raw) = block.raw_html.as_deref() {
        if normalize_compare_text(raw) == exp {
            return true;
        }
    }
    false
}

/// Compares two parsed snapshots of the same block to determine whether its content or tag changed.
pub fn blocks_have_same_content(a: &OnenoteBlock, b: &OnenoteBlock) -> bool {
    a.tag == b.tag && a.kind == b.kind
}

/// Builds a surgical `replace` `OnenotePatchCommand` for a single `target_element_id`.
pub fn build_replace_block_patch(target_element_id: &str, markdown: &str) -> OnenotePatchCommand {
    let html = markdown_to_onenote_html_fragment(markdown, &[]);
    let content = if html.is_empty() {
        "<p></p>".to_string()
    } else {
        html
    };
    OnenotePatchCommand {
        target: target_element_id.trim().to_string(),
        action: "replace".to_string(),
        position: None,
        content,
    }
}

/// Build a title replacement when the supplied title differs from the live title.
pub fn build_replace_title_patch(
    detail: &OnenotePageDetail,
    title: &str,
) -> Option<OnenotePatchCommand> {
    let title = title.trim();
    if title.is_empty() || title == detail.summary.title {
        return None;
    }
    Some(replace_element("title", escape_xml(title)))
}

pub(super) fn replace_element(target: &str, content: String) -> OnenotePatchCommand {
    OnenotePatchCommand {
        target: target.to_owned(),
        action: "replace".to_owned(),
        position: None,
        content,
    }
}

pub(super) fn page_body(doc: &Html) -> Option<ElementRef<'_>> {
    doc.select(&BODY_SELECTOR).next()
}

pub(super) fn can_replace_element(el: ElementRef<'_>) -> bool {
    match el.value().name() {
        "div" => !el.attr("style").is_some_and(|style| {
            style.split(';').any(|declaration| {
                declaration.split_once(':').is_some_and(|(name, value)| {
                    name.trim().eq_ignore_ascii_case("position")
                        && value.trim().to_ascii_lowercase().starts_with("absolute")
                })
            })
        }),
        "img" | "object" => el
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|p| p.value().name() == "div"),
        "p" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ol" | "ul" | "table" => true,
        _ => false,
    }
}

pub(super) fn find_replace_element<'a>(
    doc: &'a Html,
    target: &str,
) -> Result<(ElementRef<'a>, String)> {
    let target = target.trim();
    let body = page_body(doc).context("Page XHTML has no body.")?;
    let mut matches = body.descendent_elements().filter(|el| {
        if let Some(id) = target.strip_prefix('#') {
            el.attr("data-id") == Some(id) || el.attr("id") == Some(id)
        } else {
            el.attr("id") == Some(target)
        }
    });
    let el = matches
        .next()
        .with_context(|| format!("Element '{target}' not found in current page XHTML."))?;
    if matches.next().is_some() {
        bail!("Element target '{target}' is ambiguous in current page XHTML.");
    }
    if !can_replace_element(el) {
        bail!(
            "Graph does not support replacing element '{target}' ({}).",
            el.value().name()
        );
    }
    let id = non_empty_attr(el, "id")
        .or_else(|| {
            if matches!(el.value().name(), "img" | "object") {
                return non_empty_attr(el, "data-id").map(|id| format!("#{id}"));
            }
            None
        })
        .with_context(|| {
            format!("Element '{target}' has no generated Graph ID for replacement.")
        })?;
    Ok((el, id))
}

pub fn build_checked_block_replacement(
    detail: &OnenotePageDetail,
    target: &str,
    markdown: &str,
) -> Result<OnenotePatchCommand> {
    let doc = Html::parse_document(&normalize_xhtml_for_html5ever(&detail.raw_xhtml));
    let (_, id) = find_replace_element(&doc, target)?;
    Ok(build_replace_block_patch(&id, markdown))
}

/// Replace one unambiguous occurrence in a single text node of the live element.
pub fn build_replace_block_text_patch(
    detail: &OnenotePageDetail,
    target: &str,
    from: &str,
    to: &str,
) -> Result<Option<OnenotePatchCommand>> {
    let mut doc = Html::parse_document(&normalize_xhtml_for_html5ever(&detail.raw_xhtml));
    let id = replace_element_text(&mut doc, target, from, to, true)?;
    if from == to {
        return Ok(None);
    }
    let (el, _) = find_replace_element(&doc, &id)?;
    Ok(Some(replace_element(&id, el.html())))
}
