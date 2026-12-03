//! Page Resources & Attachments tray overlay (`A`) for downloading or previewing embedded OneNote images and files.

use bitefoundry_tui_chrome::modals::{render_list_modal, ListModalItem, ListModalState};
use ratatui::{layout::Rect, Frame};

use crate::{
    models::OnenotePageDetail,
    ui::{
        action::Action,
        app::UiState,
        hitmap::{HitMap, HitTarget},
        overlays::OverlayOutcome,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceRow {
    pub resource_index: usize,
    pub name: String,
    pub mime_type: String,
    pub is_image: bool,
    pub is_html: bool,
    pub is_markdown: bool,
}

impl ResourceRow {
    pub fn label(&self) -> String {
        let icon = if self.is_html {
            "[HTML]"
        } else if self.is_markdown {
            "[MD]"
        } else if self.is_image {
            "[IMG]"
        } else {
            "[FILE]"
        };
        format!("{icon} {} ({})", self.name, self.mime_type)
    }
}

pub fn rows_from_onenote_page(detail: &OnenotePageDetail) -> Vec<ResourceRow> {
    detail
        .resources
        .iter()
        .enumerate()
        .map(|(resource_index, res)| {
            let name = res
                .file_name
                .as_deref()
                .or(res.alt_text.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if res.is_image {
                        format!("image-{}", resource_index + 1)
                    } else {
                        format!("resource-{}", resource_index + 1)
                    }
                });
            let kind = bitefoundry_html::sniff_content_kind(
                Some(&res.mime_type),
                res.file_name.as_deref().or(Some(name.as_str())),
                None,
            );
            let is_html = kind == bitefoundry_html::ContentKind::Html;
            let is_markdown = kind == bitefoundry_html::ContentKind::Markdown;
            ResourceRow {
                resource_index,
                name,
                mime_type: res.mime_type.clone(),
                is_image: res.is_image && !is_html && !is_markdown,
                is_html,
                is_markdown,
            }
        })
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct AttachmentsState {
    pub selected: usize,
}

impl AttachmentsState {
    pub fn select(&mut self, index: usize) {
        self.selected = index;
    }

    pub fn handle(
        &mut self,
        action: &Action,
        detail: Option<&OnenotePageDetail>,
    ) -> OverlayOutcome {
        let items = detail.map(rows_from_onenote_page).unwrap_or_default();
        match action {
            Action::MoveUp => {
                self.selected = self.selected.saturating_sub(1);
                OverlayOutcome::Handled
            }
            Action::MoveDown => {
                if !items.is_empty() && self.selected + 1 < items.len() {
                    self.selected += 1;
                }
                OverlayOutcome::Handled
            }
            Action::Activate => {
                let idx = self.selected.min(items.len().saturating_sub(1));
                match items.get(idx) {
                    Some(row) if row.is_html || row.is_markdown => {
                        OverlayOutcome::CloseAndDispatch(Action::OpenHtmlResource(
                            row.resource_index,
                        ))
                    }
                    Some(row) if row.is_image => OverlayOutcome::CloseAndDispatch(
                        Action::OpenImagePreviewAt(row.resource_index),
                    ),
                    Some(row) => OverlayOutcome::CloseAndDispatch(Action::DownloadResource(
                        row.resource_index,
                    )),
                    None => OverlayOutcome::Close,
                }
            }
            Action::Input('d') => {
                let idx = self.selected.min(items.len().saturating_sub(1));
                match items.get(idx) {
                    Some(row) => OverlayOutcome::CloseAndDispatch(Action::DownloadResource(
                        row.resource_index,
                    )),
                    None => OverlayOutcome::Close,
                }
            }
            Action::Input('v')
            | Action::OpenImagePreview
            | Action::OpenHtmlPreview
            | Action::Input('H') => {
                let idx = self.selected.min(items.len().saturating_sub(1));
                match items.get(idx) {
                    Some(row) if row.is_html || row.is_markdown => {
                        OverlayOutcome::CloseAndDispatch(Action::OpenHtmlResource(
                            row.resource_index,
                        ))
                    }
                    Some(row) if row.is_image => OverlayOutcome::CloseAndDispatch(
                        Action::OpenImagePreviewAt(row.resource_index),
                    ),
                    _ => OverlayOutcome::Handled,
                }
            }
            Action::CloseOverlay | Action::Input('q') => OverlayOutcome::Close,
            Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
            _ => OverlayOutcome::Handled,
        }
    }

    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        detail: Option<&OnenotePageDetail>,
        ui: &UiState,
        hitmap: &mut HitMap,
    ) {
        hitmap.add(area, HitTarget::OverlayBackdrop);
        let items = detail.map(rows_from_onenote_page).unwrap_or_default();
        let list_items: Vec<ListModalItem> = items
            .iter()
            .map(|row| ListModalItem::new(row.label(), ""))
            .collect();
        let title = format!(
            "Page Resources ({}) · Enter/v Preview · d Download · Esc Close",
            items.len()
        );
        let mut state = ListModalState::new(title, list_items)
            .with_empty_message("No embedded images or attachments on this page.")
            .with_footer_hint("[Enter/v] Preview   [d] Download   [Esc] Close");
        state.selected = self.selected.min(items.len().saturating_sub(1));

        let rect = render_list_modal(frame.buffer_mut(), area, &state, &ui.theme.styles);
        if rect.width < 4 || rect.height < 3 {
            return;
        }
        hitmap.add(rect, HitTarget::OverlayBody);

        let inner_w = rect.width.saturating_sub(2);
        let inner_h = rect.height.saturating_sub(2);
        if inner_w == 0 || inner_h == 0 || items.is_empty() {
            return;
        }
        let visible = usize::from(if inner_h >= 3 {
            inner_h.saturating_sub(2)
        } else {
            inner_h
        });
        let skip =
            bitefoundry_tui_chrome::selection_offset(state.selected, items.len(), visible, 0);
        for (row_idx, idx) in (0..items.len()).skip(skip).take(visible).enumerate() {
            hitmap.add_line(
                rect.x + 1,
                rect.y + 1 + row_idx as u16,
                inner_w,
                HitTarget::OverlayItem { index: idx },
            );
        }
    }
}
