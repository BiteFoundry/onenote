//! Inline span collection, media (`<img>`, `<object>`) block builders, and loose paragraph flushing.

use scraper::{ElementRef, Node};

use crate::models::{
    OnenoteBlock, OnenoteBlockKind, OnenoteResource, OnenoteTagKind, RichSpan, TextStyleFlags,
};

use super::html_helpers::{
    apply_css_style, collect_raw_text, has_display_none, is_ignored_noise_tag, non_empty_attr,
    parse_data_tag, parse_dimension_px, push_inline_text, push_raw_span, spans_are_blank,
    trim_spans,
};
use super::xhtml_parser::OnenoteXhtmlParser;

pub(super) struct InlineCollectResult {
    pub(super) spans: Vec<RichSpan>,
    pub(super) media_blocks: Vec<OnenoteBlock>,
}

impl OnenoteXhtmlParser {
    pub(super) fn build_image_block(&mut self, el_ref: ElementRef<'_>) -> Option<OnenoteBlock> {
        let el = el_ref.value();
        let src_attr = non_empty_attr(el_ref, "src");
        let fullres_url = non_empty_attr(el_ref, "data-fullres-src");

        // Ignore OneNote tag icon or spacer images with empty src (unless fullres is explicitly given).
        if src_attr.is_none() && fullres_url.is_none() {
            return None;
        }
        if src_attr.is_none() && el.attr("src").is_some() && fullres_url.is_none() {
            return None;
        }

        let width = parse_dimension_px(el.attr("width"));
        let height = parse_dimension_px(el.attr("height"));
        if width == Some(0) || height == Some(0) || (width == Some(1) && height == Some(1)) {
            return None;
        }

        let effective_src = fullres_url.clone().or(src_attr)?;
        let mime_type =
            non_empty_attr(el_ref, "data-src-type").unwrap_or_else(|| "image/png".to_string());
        let alt = non_empty_attr(el_ref, "alt");
        let element_id = non_empty_attr(el_ref, "id");
        let tag = parse_data_tag(el.attr("data-tag"));

        let is_image = crate::img_preview::is_image_mime_or_name(&mime_type, None);
        let resource_index = self.resources.len();
        self.resources.push(OnenoteResource {
            element_id: element_id.clone(),
            resource_url: effective_src.clone(),
            fullres_url,
            mime_type,
            file_name: None,
            is_image,
            alt_text: alt.clone(),
        });

        Some(OnenoteBlock {
            element_id,
            tag,
            raw_html: None,
            kind: OnenoteBlockKind::Image {
                resource_index,
                src: effective_src,
                alt,
                width,
                height,
            },
        })
    }

    pub(super) fn build_attachment_block(
        &mut self,
        el_ref: ElementRef<'_>,
    ) -> Option<OnenoteBlock> {
        let el = el_ref.value();
        let src = non_empty_attr(el_ref, "data").or_else(|| non_empty_attr(el_ref, "src"));
        let name_attr =
            non_empty_attr(el_ref, "data-attachment").or_else(|| non_empty_attr(el_ref, "name"));

        if src.is_none() && name_attr.is_none() {
            return None;
        }

        let src = src.unwrap_or_default();
        let name = name_attr.unwrap_or_else(|| "attachment".to_string());
        let mime_type = non_empty_attr(el_ref, "type")
            .unwrap_or_else(|| "application/octet-stream".to_string());
        let element_id = non_empty_attr(el_ref, "id");
        let tag = parse_data_tag(el.attr("data-tag"));

        let resource_index = self.resources.len();
        self.resources.push(OnenoteResource {
            element_id: element_id.clone(),
            resource_url: src.clone(),
            fullres_url: None,
            mime_type: mime_type.clone(),
            file_name: Some(name.clone()),
            is_image: false,
            alt_text: None,
        });

        Some(OnenoteBlock {
            element_id,
            tag,
            raw_html: None,
            kind: OnenoteBlockKind::Attachment {
                resource_index,
                name,
                src,
                mime_type,
            },
        })
    }

    pub(super) fn collect_inline(
        &mut self,
        parent: ElementRef<'_>,
        style: &TextStyleFlags,
        skip_nested_lists: bool,
    ) -> InlineCollectResult {
        let mut spans = Vec::new();
        let mut media_blocks = Vec::new();
        self.walk_inline_children(
            parent,
            style,
            skip_nested_lists,
            &mut spans,
            &mut media_blocks,
        );
        InlineCollectResult {
            spans,
            media_blocks,
        }
    }

    fn walk_inline_children(
        &mut self,
        parent: ElementRef<'_>,
        style: &TextStyleFlags,
        skip_nested_lists: bool,
        spans: &mut Vec<RichSpan>,
        media_blocks: &mut Vec<OnenoteBlock>,
    ) {
        for child in parent.children() {
            match child.value() {
                Node::Text(t) => {
                    push_inline_text(spans, t.text.as_ref(), style);
                }
                Node::Element(_) => {
                    if let Some(child_el) = ElementRef::wrap(child) {
                        self.walk_inline_element(
                            child_el,
                            style,
                            skip_nested_lists,
                            spans,
                            media_blocks,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn walk_inline_element(
        &mut self,
        el_ref: ElementRef<'_>,
        style: &TextStyleFlags,
        skip_nested_lists: bool,
        spans: &mut Vec<RichSpan>,
        media_blocks: &mut Vec<OnenoteBlock>,
    ) {
        let el = el_ref.value();
        let tag_name = el.name();

        if skip_nested_lists && matches!(tag_name, "ul" | "ol") {
            return;
        }
        if is_ignored_noise_tag(tag_name) || has_display_none(el) {
            return;
        }

        let mut next = apply_css_style(style, el.attr("style"));

        match tag_name {
            "table" => {
                media_blocks.extend(self.parse_table_block(el_ref, style));
            }
            "br" => {
                push_raw_span(spans, "\n", &TextStyleFlags::default());
            }
            "b" | "strong" => {
                next.bold = true;
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "i" | "em" => {
                next.italic = true;
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "u" => {
                next.underline = true;
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "s" | "del" | "strike" => {
                next.strike = true;
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "code" => {
                next.code = true;
                let raw = collect_raw_text(el_ref);
                if !raw.is_empty() {
                    push_raw_span(spans, &raw, &next);
                }
            }
            "a" => {
                if let Some(href) = non_empty_attr(el_ref, "href") {
                    next.link_url = Some(href);
                }
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "img" => {
                if let Some(img_block) = self.build_image_block(el_ref) {
                    media_blocks.push(img_block);
                }
            }
            "object" => {
                if let Some(att_block) = self.build_attachment_block(el_ref) {
                    media_blocks.push(att_block);
                }
            }
            "p" | "div" => {
                if !spans_are_blank(spans)
                    && !spans
                        .last()
                        .map(|s| s.text.ends_with('\n'))
                        .unwrap_or(false)
                {
                    push_raw_span(spans, "\n", &TextStyleFlags::default());
                }
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            _ => {
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
        }
    }

    pub(super) fn flush_loose_paragraph(
        &mut self,
        element_id: Option<String>,
        block_tag: Option<OnenoteTagKind>,
    ) {
        let spans = std::mem::take(&mut self.loose_spans);
        if !spans_are_blank(&spans) || block_tag.is_some() {
            self.blocks.push(OnenoteBlock {
                element_id,
                tag: block_tag,
                raw_html: None,
                kind: OnenoteBlockKind::Paragraph {
                    spans: trim_spans(spans),
                },
            });
        }
    }
}
