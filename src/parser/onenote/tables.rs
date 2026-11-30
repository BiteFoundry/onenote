//! OneNote HTML table & nested-table parsing into `OnenoteBlockKind::Table`.

use scraper::{ElementRef, Node};

use crate::models::{OnenoteBlock, OnenoteBlockKind, RichSpan, TextStyleFlags};

use super::html_helpers::{
    apply_css_style, collect_raw_text, has_display_none, is_all_bold_header_row,
    is_ignored_noise_tag, non_empty_attr, parse_data_tag, push_inline_text, push_raw_span,
    spans_are_blank, trim_spans,
};
use super::xhtml_parser::OnenoteXhtmlParser;

impl OnenoteXhtmlParser {
    pub(super) fn parse_table_block(
        &mut self,
        table_el: ElementRef<'_>,
        style: &TextStyleFlags,
    ) -> Option<OnenoteBlock> {
        let element_id = non_empty_attr(table_el, "id");
        let block_tag = parse_data_tag(table_el.value().attr("data-tag"));
        let table_style = apply_css_style(style, table_el.value().attr("style"));

        let mut thead_rows: Vec<(Vec<Vec<RichSpan>>, bool)> = Vec::new();
        let mut body_rows: Vec<(Vec<Vec<RichSpan>>, bool)> = Vec::new();

        for child in table_el.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            match child_el.value().name() {
                "thead" => {
                    for tr_node in child_el.children() {
                        if let Some(tr_el) = ElementRef::wrap(tr_node) {
                            if tr_el.value().name() == "tr" {
                                if let Some(parsed) = self.parse_table_row(tr_el, &table_style) {
                                    thead_rows.push(parsed);
                                }
                            }
                        }
                    }
                }
                "tbody" | "tfoot" => {
                    for tr_node in child_el.children() {
                        if let Some(tr_el) = ElementRef::wrap(tr_node) {
                            if tr_el.value().name() == "tr" {
                                if let Some(parsed) = self.parse_table_row(tr_el, &table_style) {
                                    body_rows.push(parsed);
                                }
                            }
                        }
                    }
                }
                "tr" => {
                    if let Some(parsed) = self.parse_table_row(child_el, &table_style) {
                        body_rows.push(parsed);
                    }
                }
                _ => {}
            }
        }

        if thead_rows.is_empty() && body_rows.is_empty() && block_tag.is_none() {
            return None;
        }

        let (headers, rows) = if !thead_rows.is_empty() {
            let (first_head, _) = thead_rows.remove(0);
            let mut rest_rows: Vec<Vec<Vec<RichSpan>>> =
                thead_rows.into_iter().map(|(r, _)| r).collect();
            rest_rows.extend(body_rows.into_iter().map(|(r, _)| r));
            (first_head, rest_rows)
        } else if !body_rows.is_empty() {
            let (_, first_uses_th) = &body_rows[0];
            let promote_bold_header =
                body_rows.len() >= 2 && is_all_bold_header_row(&body_rows[0].0);
            if *first_uses_th || promote_bold_header {
                let (first_row, _) = body_rows.remove(0);
                let rest: Vec<Vec<Vec<RichSpan>>> = body_rows.into_iter().map(|(r, _)| r).collect();
                (first_row, rest)
            } else {
                let all: Vec<Vec<Vec<RichSpan>>> = body_rows.into_iter().map(|(r, _)| r).collect();
                (Vec::new(), all)
            }
        } else {
            (Vec::new(), Vec::new())
        };

        Some(OnenoteBlock {
            element_id,
            tag: block_tag,
            raw_html: None,
            kind: OnenoteBlockKind::Table { headers, rows },
        })
    }

    fn parse_table_row(
        &mut self,
        tr_el: ElementRef<'_>,
        style: &TextStyleFlags,
    ) -> Option<(Vec<Vec<RichSpan>>, bool)> {
        let tr_style = apply_css_style(style, tr_el.value().attr("style"));
        let mut cells = Vec::new();
        let mut has_th = false;
        let mut all_th = true;

        for child in tr_el.children() {
            let Some(cell_el) = ElementRef::wrap(child) else {
                continue;
            };
            let cell_name = cell_el.value().name();
            if cell_name != "td" && cell_name != "th" {
                continue;
            }
            if cell_name == "th" {
                has_th = true;
            } else {
                all_th = false;
            }
            let mut cell_style = apply_css_style(&tr_style, cell_el.value().attr("style"));
            if cell_name == "th" {
                cell_style.bold = true;
            }
            cells.push(self.parse_table_cell(cell_el, &cell_style));
        }

        if cells.is_empty() {
            None
        } else {
            Some((cells, has_th && all_th))
        }
    }

    fn format_cell_media_span(block: &OnenoteBlock) -> Option<RichSpan> {
        match &block.kind {
            OnenoteBlockKind::Image {
                resource_index,
                src,
                alt,
                ..
            } => {
                let label = alt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("image-{}", resource_index + 1));
                Some(RichSpan::plain(format!("![{label}]({src})")))
            }
            OnenoteBlockKind::Attachment { name, src, .. } => {
                let text = if src.trim().is_empty() {
                    format!("[Attachment: {name}]")
                } else {
                    format!("[📎 {name}]({src})")
                };
                Some(RichSpan::plain(text))
            }
            _ => None,
        }
    }

    fn flush_cell_inline_buf(inline_buf: &mut Vec<RichSpan>, segments: &mut Vec<Vec<RichSpan>>) {
        if !spans_are_blank(inline_buf) {
            segments.push(trim_spans(std::mem::take(inline_buf)));
        } else {
            inline_buf.clear();
        }
    }

    fn walk_table_cell_children(
        &mut self,
        parent: ElementRef<'_>,
        style: &TextStyleFlags,
        segments: &mut Vec<Vec<RichSpan>>,
        inline_buf: &mut Vec<RichSpan>,
    ) {
        for child in parent.children() {
            match child.value() {
                Node::Text(t) => {
                    push_inline_text(inline_buf, t.text.as_ref(), style);
                }
                Node::Element(el) => {
                    let Some(child_el) = ElementRef::wrap(child) else {
                        continue;
                    };
                    let tag_name = el.name();
                    if is_ignored_noise_tag(tag_name) || has_display_none(el) {
                        continue;
                    }
                    let mut next = apply_css_style(style, el.attr("style"));
                    match tag_name {
                        "p" | "div" | "li" | "ul" | "ol" => {
                            Self::flush_cell_inline_buf(inline_buf, segments);
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                            Self::flush_cell_inline_buf(inline_buf, segments);
                        }
                        "table" => {
                            Self::flush_cell_inline_buf(inline_buf, segments);
                            self.collect_nested_table_segments(child_el, &next, segments);
                        }
                        "img" => {
                            if let Some(img_block) = self.build_image_block(child_el) {
                                Self::flush_cell_inline_buf(inline_buf, segments);
                                if let Some(span) = Self::format_cell_media_span(&img_block) {
                                    segments.push(vec![span]);
                                }
                            }
                        }
                        "object" => {
                            if let Some(att_block) = self.build_attachment_block(child_el) {
                                Self::flush_cell_inline_buf(inline_buf, segments);
                                if let Some(span) = Self::format_cell_media_span(&att_block) {
                                    segments.push(vec![span]);
                                }
                            }
                        }
                        "br" => {
                            push_raw_span(inline_buf, "\n", &TextStyleFlags::default());
                        }
                        "b" | "strong" => {
                            next.bold = true;
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        "i" | "em" => {
                            next.italic = true;
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        "u" => {
                            next.underline = true;
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        "s" | "del" | "strike" => {
                            next.strike = true;
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        "code" => {
                            next.code = true;
                            let raw = collect_raw_text(child_el);
                            if !raw.is_empty() {
                                push_raw_span(inline_buf, &raw, &next);
                            }
                        }
                        "a" => {
                            if let Some(href) = non_empty_attr(child_el, "href") {
                                next.link_url = Some(href);
                            }
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        _ => {
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_nested_table_segments(
        &mut self,
        table_el: ElementRef<'_>,
        style: &TextStyleFlags,
        segments: &mut Vec<Vec<RichSpan>>,
    ) {
        let mut collect_row = |this: &mut Self, tr_el: ElementRef<'_>| {
            if let Some((cells, _)) = this.parse_table_row(tr_el, style) {
                let mut row_spans: Vec<RichSpan> = Vec::new();
                for cell in cells {
                    if spans_are_blank(&cell) {
                        continue;
                    }
                    if !row_spans.is_empty() {
                        push_raw_span(&mut row_spans, " ", &TextStyleFlags::default());
                    }
                    for sp in cell {
                        push_raw_span(&mut row_spans, &sp.text, &sp.style);
                    }
                }
                if !spans_are_blank(&row_spans) {
                    segments.push(trim_spans(row_spans));
                }
            }
        };

        for child in table_el.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            match child_el.value().name() {
                "thead" | "tbody" | "tfoot" => {
                    for tr_node in child_el.children() {
                        if let Some(tr_el) = ElementRef::wrap(tr_node) {
                            if tr_el.value().name() == "tr" {
                                collect_row(self, tr_el);
                            }
                        }
                    }
                }
                "tr" => {
                    collect_row(self, child_el);
                }
                _ => {}
            }
        }
    }

    fn parse_table_cell(
        &mut self,
        cell_el: ElementRef<'_>,
        style: &TextStyleFlags,
    ) -> Vec<RichSpan> {
        let mut segments: Vec<Vec<RichSpan>> = Vec::new();
        let mut inline_buf: Vec<RichSpan> = Vec::new();
        self.walk_table_cell_children(cell_el, style, &mut segments, &mut inline_buf);
        Self::flush_cell_inline_buf(&mut inline_buf, &mut segments);

        let mut joined: Vec<RichSpan> = Vec::new();
        for (idx, seg) in segments.into_iter().enumerate() {
            if idx > 0 {
                push_raw_span(&mut joined, " / ", &TextStyleFlags::default());
            }
            for mut sp in seg {
                if sp.text.contains('\n') {
                    sp.text = sp.text.replace('\n', " / ");
                }
                push_raw_span(&mut joined, &sp.text, &sp.style);
            }
        }
        trim_spans(joined)
    }
}
