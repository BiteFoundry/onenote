//! `pulldown-cmark` event-stream compiler emitting valid OneNote XHTML fragments.

use bitefoundry_html::pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Tag, TagEnd};

use super::compiler_state::{
    escape_xml, escape_xml_attr, is_inline_br_tag, is_safe_onenote_image_src,
    is_safe_onenote_link_url, parse_gfm_callout_prefix, parse_tag_prefix, BlockQuoteState,
    CodeBlockState, ContainerFrame, HeadingState, ImageCapture, ListItemState, ListState,
    OnenoteXhtmlCompiler, ParagraphState,
};

impl OnenoteXhtmlCompiler {
    pub(super) fn finish(mut self) -> String {
        while let Some(frame) = self.frames.pop() {
            self.finalize_frame(frame);
        }
        self.root
    }

    pub(super) fn append_block_html(&mut self, html: &str) {
        if let Some(parent) = self.frames.last_mut() {
            match parent {
                ContainerFrame::BlockQuote(bq) => {
                    bq.seen_any_content = true;
                    bq.has_non_para_block = true;
                    bq.buf.push_str(html);
                }
                ContainerFrame::ListItem(item) => {
                    item.has_nested_block = true;
                    item.buf.push_str(html);
                }
                ContainerFrame::Table { buf, .. } => buf.push_str(html),
                ContainerFrame::Paragraph(p) => {
                    p.flush_pending_break();
                    p.at_line_start = false;
                    p.current_html.push_str(html);
                }
                ContainerFrame::Heading(h) => {
                    h.at_start = false;
                    h.buf.push_str(html);
                }
                ContainerFrame::CodeBlock(cb) => cb.buf.push_str(html),
                ContainerFrame::List(_) => self.root.push_str(html),
            }
        } else {
            self.root.push_str(html);
        }
    }

    fn append_inline_raw(&mut self, html: &str) {
        if let Some(frame) = self.frames.last_mut() {
            match frame {
                ContainerFrame::Paragraph(p) => {
                    p.flush_pending_break();
                    p.at_line_start = false;
                    p.current_html.push_str(html);
                }
                ContainerFrame::Heading(h) => {
                    h.at_start = false;
                    h.buf.push_str(html);
                }
                ContainerFrame::ListItem(item) => {
                    item.buf.push_str(html);
                }
                ContainerFrame::Table { buf, .. } => {
                    buf.push_str(html);
                }
                ContainerFrame::BlockQuote(bq) => {
                    bq.seen_any_content = true;
                    bq.buf.push_str(html);
                }
                ContainerFrame::CodeBlock(cb) => cb.buf.push_str(html),
                ContainerFrame::List(_) => self.root.push_str(html),
            }
        } else {
            self.root.push_str(html);
        }
    }

    fn open_u_mut(&mut self) -> Option<&mut usize> {
        match self.frames.last_mut() {
            Some(ContainerFrame::Paragraph(p)) => Some(&mut p.open_u),
            Some(ContainerFrame::Heading(h)) => Some(&mut h.open_u),
            Some(ContainerFrame::ListItem(item)) => Some(&mut item.open_u),
            Some(ContainerFrame::Table { cell_open_u, .. }) => Some(cell_open_u),
            _ => None,
        }
    }

    pub(super) fn handle_event(&mut self, event: Event<'_>) {
        // When capturing image alt text, collect plain text/code into `image_capture.alt`.
        if self.image_capture.is_some() {
            match event {
                Event::Text(t) | Event::Code(t) => {
                    if let Some(ref mut img) = self.image_capture {
                        img.alt.push_str(&t);
                    }
                    return;
                }
                Event::SoftBreak | Event::HardBreak => {
                    if let Some(ref mut img) = self.image_capture {
                        img.alt.push(' ');
                    }
                    return;
                }
                Event::End(TagEnd::Image) => {
                    if let Some(img) = self.image_capture.take() {
                        if is_safe_onenote_image_src(&img.dest_url) {
                            let tag = format!(
                                "<img src=\"{}\" alt=\"{}\" />",
                                escape_xml_attr(&img.dest_url),
                                escape_xml_attr(&img.alt)
                            );
                            self.append_inline_raw(&tag);
                        } else if !img.alt.is_empty() {
                            self.append_inline_raw(&escape_xml(&img.alt));
                        }
                    }
                    return;
                }
                _ => return,
            }
        }

        match event {
            Event::Start(tag) => self.handle_start_tag(tag),
            Event::End(tag_end) => self.handle_end_tag(tag_end),
            Event::Text(text) => self.handle_text(&text),
            Event::Code(code) => {
                let html = format!("<code>{}</code>", escape_xml(&code));
                self.append_inline_raw(&html);
            }
            Event::SoftBreak => {
                if let Some(ContainerFrame::Paragraph(p)) = self.frames.last_mut() {
                    if p.allow_tag_split && self.inline_depth == 0 {
                        p.pending_soft_break = true;
                        p.at_line_start = true;
                    } else if !p.current_html.is_empty() || !p.at_line_start {
                        p.current_html.push_str("<br />");
                    }
                } else if matches!(self.frames.last(), Some(ContainerFrame::CodeBlock(_))) {
                    if let Some(ContainerFrame::CodeBlock(cb)) = self.frames.last_mut() {
                        cb.buf.push('\n');
                    }
                } else {
                    self.append_inline_raw("<br />");
                }
            }
            Event::HardBreak => {
                self.append_inline_raw("<br />");
            }
            Event::Rule => {
                self.append_block_html("<hr />");
            }
            Event::TaskListMarker(checked) => {
                let tag = if checked { "to-do:completed" } else { "to-do" };
                for frame in self.frames.iter_mut().rev() {
                    if let ContainerFrame::ListItem(item) = frame {
                        if item.task_tag.is_none() {
                            item.task_tag = Some(tag);
                        }
                        break;
                    }
                }
            }
            Event::InlineHtml(raw) => {
                let trimmed = raw.trim();
                if is_inline_br_tag(trimmed) {
                    self.append_inline_raw("<br />");
                } else if trimmed.eq_ignore_ascii_case("<u>") {
                    self.append_inline_raw("<u>");
                    if let Some(u) = self.open_u_mut() {
                        *u += 1;
                    }
                } else if trimmed.eq_ignore_ascii_case("</u>") {
                    let can_close = self.open_u_mut().is_some_and(|u| {
                        if *u > 0 {
                            *u -= 1;
                            true
                        } else {
                            false
                        }
                    });
                    if can_close {
                        self.append_inline_raw("</u>");
                    }
                } else {
                    self.append_inline_raw(&escape_xml(&raw));
                }
            }
            Event::Html(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return;
                }
                if is_inline_br_tag(trimmed) {
                    if self.frames.is_empty() {
                        self.append_block_html("<p><br /></p>");
                    } else {
                        self.append_inline_raw("<br />");
                    }
                } else if self.frames.is_empty()
                    || matches!(
                        self.frames.last(),
                        Some(ContainerFrame::BlockQuote(_) | ContainerFrame::ListItem(_))
                    )
                {
                    let escaped = format!("<p>{}</p>", escape_xml(trimmed));
                    self.append_block_html(&escaped);
                } else {
                    self.append_inline_raw(&escape_xml(&raw));
                }
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                let html = format!("<code>{}</code>", escape_xml(&math));
                self.append_inline_raw(&html);
            }
            Event::FootnoteReference(label) => {
                let html = format!("<sup>[{}]</sup>", escape_xml(&label));
                self.append_inline_raw(&html);
            }
        }
    }

    fn handle_start_tag(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                let allow_tag_split = self.frames.is_empty();
                self.frames
                    .push(ContainerFrame::Paragraph(ParagraphState::new(
                        allow_tag_split,
                    )));
            }
            Tag::Heading { level, .. } => {
                let lvl = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                self.frames.push(ContainerFrame::Heading(HeadingState {
                    level: lvl,
                    tag_attr: None,
                    buf: String::new(),
                    at_start: true,
                    open_u: 0,
                }));
            }
            Tag::BlockQuote(kind) => {
                self.frames
                    .push(ContainerFrame::BlockQuote(BlockQuoteState {
                        kind,
                        buf: String::new(),
                        para_count: 0,
                        has_non_para_block: false,
                        first_para_inner: None,
                        seen_any_content: false,
                    }));
            }
            Tag::CodeBlock(kind) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.frames.push(ContainerFrame::CodeBlock(CodeBlockState {
                    lang,
                    buf: String::new(),
                }));
            }
            Tag::List(start) => {
                let is_top_level = self.frames.is_empty();
                self.frames.push(ContainerFrame::List(ListState {
                    ordered: start.is_some(),
                    start,
                    is_top_level,
                    items: Vec::new(),
                }));
            }
            Tag::Item => {
                self.frames.push(ContainerFrame::ListItem(ListItemState {
                    task_tag: None,
                    buf: String::new(),
                    para_count: 0,
                    has_nested_block: false,
                    open_u: 0,
                }));
            }
            Tag::Table(_) => {
                self.frames.push(ContainerFrame::Table {
                    buf: String::from("<table border=\"1\">"),
                    in_head: false,
                    cell_open_u: 0,
                });
            }
            Tag::TableHead => {
                if let Some(ContainerFrame::Table { buf, in_head, .. }) = self.frames.last_mut() {
                    *in_head = true;
                    buf.push_str("<tr>");
                }
            }
            Tag::TableRow => {
                if let Some(ContainerFrame::Table { buf, .. }) = self.frames.last_mut() {
                    buf.push_str("<tr>");
                }
            }
            Tag::TableCell => {
                if let Some(ContainerFrame::Table {
                    buf,
                    in_head,
                    cell_open_u,
                }) = self.frames.last_mut()
                {
                    *cell_open_u = 0;
                    buf.push_str(if *in_head { "<th>" } else { "<td>" });
                }
            }
            Tag::Strong => {
                self.append_inline_raw("<strong>");
                self.inline_depth += 1;
            }
            Tag::Emphasis => {
                self.append_inline_raw("<em>");
                self.inline_depth += 1;
            }
            Tag::Strikethrough => {
                self.append_inline_raw("<s>");
                self.inline_depth += 1;
            }
            Tag::Link { dest_url, .. } => {
                let url = dest_url.trim();
                if !url.is_empty() && is_safe_onenote_link_url(url) {
                    let open = format!("<a href=\"{}\">", escape_xml_attr(url));
                    self.append_inline_raw(&open);
                    self.link_open_stack.push(true);
                } else {
                    self.link_open_stack.push(false);
                }
                self.inline_depth += 1;
            }
            Tag::Image { dest_url, .. } => {
                self.image_capture = Some(ImageCapture {
                    dest_url: dest_url.trim().to_string(),
                    alt: String::new(),
                });
            }
            Tag::HtmlBlock
            | Tag::FootnoteDefinition(_)
            | Tag::MetadataBlock(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript => {}
        }
    }

    fn handle_end_tag(&mut self, tag_end: TagEnd) {
        match tag_end {
            TagEnd::Strong => {
                self.inline_depth = self.inline_depth.saturating_sub(1);
                self.append_inline_raw("</strong>");
            }
            TagEnd::Emphasis => {
                self.inline_depth = self.inline_depth.saturating_sub(1);
                self.append_inline_raw("</em>");
            }
            TagEnd::Strikethrough => {
                self.inline_depth = self.inline_depth.saturating_sub(1);
                self.append_inline_raw("</s>");
            }
            TagEnd::Link => {
                self.inline_depth = self.inline_depth.saturating_sub(1);
                if self.link_open_stack.pop() == Some(true) {
                    self.append_inline_raw("</a>");
                }
            }
            TagEnd::Image => {}
            TagEnd::TableHead => {
                if let Some(ContainerFrame::Table { buf, in_head, .. }) = self.frames.last_mut() {
                    buf.push_str("</tr>");
                    *in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(ContainerFrame::Table { buf, .. }) = self.frames.last_mut() {
                    buf.push_str("</tr>");
                }
            }
            TagEnd::TableCell => {
                if let Some(ContainerFrame::Table {
                    buf,
                    in_head,
                    cell_open_u,
                }) = self.frames.last_mut()
                {
                    while *cell_open_u > 0 {
                        buf.push_str("</u>");
                        *cell_open_u -= 1;
                    }
                    buf.push_str(if *in_head { "</th>" } else { "</td>" });
                }
            }
            TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::BlockQuote(_)
            | TagEnd::CodeBlock
            | TagEnd::List(_)
            | TagEnd::Item
            | TagEnd::Table => {
                if let Some(frame) = self.frames.pop() {
                    self.finalize_frame(frame);
                }
            }
            TagEnd::HtmlBlock
            | TagEnd::FootnoteDefinition
            | TagEnd::MetadataBlock(_)
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript => {}
        }
    }

    fn handle_text(&mut self, text: &str) {
        if let Some(ContainerFrame::CodeBlock(cb)) = self.frames.last_mut() {
            cb.buf.push_str(text);
            return;
        }

        if let Some(ContainerFrame::Heading(h)) = self.frames.last_mut() {
            if h.at_start && self.inline_depth == 0 {
                h.at_start = false;
                if let Some((tag, rest)) = parse_tag_prefix(text.trim_start()) {
                    h.tag_attr = Some(tag);
                    h.buf.push_str(&escape_xml(rest));
                    return;
                }
            }
            h.at_start = false;
            h.buf.push_str(&escape_xml(text));
            return;
        }

        // Check for inline GFM callout prefix (`> [!note] ...`) at the start of a BlockQuote(None)
        let in_untyped_blockquote_start = self.frames.len() >= 2
            && matches!(self.frames.last(), Some(ContainerFrame::Paragraph(p)) if p.at_line_start && p.current_html.is_empty() && p.segments.is_empty())
            && matches!(
                &self.frames[self.frames.len() - 2],
                ContainerFrame::BlockQuote(bq) if bq.kind.is_none() && !bq.seen_any_content
            );
        if in_untyped_blockquote_start && self.inline_depth == 0 {
            if let Some((callout_kind, rest)) = parse_gfm_callout_prefix(text.trim_start()) {
                let bq_idx = self.frames.len() - 2;
                if let ContainerFrame::BlockQuote(ref mut bq) = self.frames[bq_idx] {
                    bq.kind = Some(callout_kind);
                    bq.seen_any_content = true;
                }
                if let Some(ContainerFrame::Paragraph(p)) = self.frames.last_mut() {
                    if !rest.is_empty() {
                        p.at_line_start = false;
                        p.current_html.push_str(&escape_xml(rest));
                    }
                }
                return;
            }
        }

        if let Some(ContainerFrame::Paragraph(p)) = self.frames.last_mut() {
            if p.allow_tag_split && p.at_line_start && self.inline_depth == 0 {
                if let Some((tag, rest)) = parse_tag_prefix(text.trim_start()) {
                    if p.pending_soft_break {
                        p.close_open_u();
                        let prev_tag = p.current_tag.take();
                        let prev_html = std::mem::take(&mut p.current_html);
                        if !prev_html.is_empty() || prev_tag.is_some() {
                            p.segments.push((prev_tag, prev_html));
                        }
                        p.pending_soft_break = false;
                    }
                    p.current_tag = Some(tag);
                    p.at_line_start = false;
                    p.current_html.push_str(&escape_xml(rest));
                    return;
                }
            }
            p.flush_pending_break();
            p.at_line_start = false;
            p.current_html.push_str(&escape_xml(text));
            return;
        }

        self.append_inline_raw(&escape_xml(text));
    }
}
