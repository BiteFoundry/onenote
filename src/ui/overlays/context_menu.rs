//! Context Menu Overlay (`.` or right-click) for OneNote pages, blocks, and global actions,
//! rendered via `bitefoundry_tui_chrome::modals::menu`.

use bitefoundry_tui_chrome::modals::{render_context_menu, ContextMenuItem, ContextMenuState};
use ratatui::{layout::Rect, Frame};

use crate::ui::{
    action::Action,
    app::UiState,
    hitmap::{HitMap, HitTarget},
    overlays::{OverlayKind, OverlayOutcome},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextTarget {
    PageItem,
    CanvasBlock,
    Global,
}

#[derive(Debug, Clone)]
pub struct MenuItem {
    pub label: String,
    pub shortcut: Option<String>,
    pub action: Action,
}

impl MenuItem {
    fn new(label: impl Into<String>, shortcut: Option<&str>, action: Action) -> Self {
        Self {
            label: label.into(),
            shortcut: shortcut.map(str::to_string),
            action,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContextMenu {
    pub context: ContextTarget,
    pub anchor: (u16, u16),
    pub items: Vec<MenuItem>,
    pub selected: usize,
}

impl ContextMenu {
    pub fn build(target: ContextTarget, anchor: (u16, u16), has_resources: bool) -> Self {
        let mut items = match target {
            ContextTarget::PageItem => vec![
                MenuItem::new(
                    "New Page",
                    Some("n"),
                    Action::OpenOnenoteCreatePage { level: 0 },
                ),
                MenuItem::new("Append Markdown", Some("a"), Action::OpenOnenoteAppend),
                MenuItem::new("Extract Links", Some("u"), Action::OpenLinkExtractor),
                MenuItem::new("Inspect Page HTML", Some("H"), Action::OpenHtmlPreview),
                MenuItem::new("Open in Browser", Some("o"), Action::OnenoteOpenWeb),
                MenuItem::new(
                    "Copy Page Markdown",
                    Some("y"),
                    Action::CopyActivePageMarkdown,
                ),
                MenuItem::new("Delete Page", Some("D"), Action::ConfirmDeleteOnenotePage),
            ],
            ContextTarget::CanvasBlock => vec![
                MenuItem::new(
                    "Edit Selected Block",
                    Some("e"),
                    Action::OpenOnenoteEditBlock,
                ),
                MenuItem::new(
                    "Toggle To-Do Checkbox",
                    Some("Space"),
                    Action::OnenoteToggleTodo(None),
                ),
                MenuItem::new("Append Markdown", Some("a"), Action::OpenOnenoteAppend),
                MenuItem::new("Extract Links", Some("u"), Action::OpenLinkExtractor),
                MenuItem::new(
                    "Toggle Inline Link URLs",
                    Some("h"),
                    Action::ToggleShowLinkUrls,
                ),
                MenuItem::new("Inspect Page HTML", Some("H"), Action::OpenHtmlPreview),
                MenuItem::new("Preview Images", Some("v"), Action::OpenImagePreview),
                MenuItem::new(
                    "Resources & Attachments",
                    Some("A"),
                    Action::OpenOverlay(OverlayKind::Attachments),
                ),
                MenuItem::new("Open in Browser", Some("o"), Action::OnenoteOpenWeb),
            ],
            ContextTarget::Global => vec![
                MenuItem::new(
                    "New Page",
                    Some("n"),
                    Action::OpenOnenoteCreatePage { level: 0 },
                ),
                MenuItem::new("New Section", Some("S"), Action::OpenOnenoteCreateSection),
                MenuItem::new("New Notebook", Some("B"), Action::OpenOnenoteCreateNotebook),
                MenuItem::new("Search Pages", Some("/"), Action::OpenSearch),
                MenuItem::new("Refresh All", Some("Ctrl+R"), Action::RefreshAll),
                MenuItem::new(
                    "Settings",
                    Some("Ctrl+,"),
                    Action::OpenOverlay(OverlayKind::Settings),
                ),
            ],
        };

        if matches!(target, ContextTarget::PageItem) && has_resources {
            items.push(MenuItem::new(
                "Resources & Attachments",
                Some("A"),
                Action::OpenOverlay(OverlayKind::Attachments),
            ));
            items.push(MenuItem::new(
                "Preview Images",
                Some("v"),
                Action::OpenImagePreview,
            ));
        }

        Self {
            context: target,
            anchor,
            items,
            selected: 0,
        }
    }

    pub fn select(&mut self, index: usize) {
        if index < self.items.len() {
            self.selected = index;
        }
    }

    pub fn prev(&mut self) {
        if !self.items.is_empty() {
            self.selected = (self.selected + self.items.len() - 1) % self.items.len();
        }
    }

    pub fn next(&mut self) {
        if !self.items.is_empty() {
            self.selected = (self.selected + 1) % self.items.len();
        }
    }

    pub fn activate(&self) -> OverlayOutcome {
        match self.items.get(self.selected) {
            Some(item) => OverlayOutcome::CloseAndDispatch(item.action.clone()),
            None => OverlayOutcome::Close,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        hitmap.add(area, HitTarget::OverlayBackdrop);
        let chrome_items: Vec<ContextMenuItem> = self
            .items
            .iter()
            .map(|item| ContextMenuItem::new(item.label.clone(), item.shortcut.as_deref()))
            .collect();
        let mut state = ContextMenuState::new("Actions", self.anchor, chrome_items);
        state.selected = self.selected.min(self.items.len().saturating_sub(1));

        let rect = render_context_menu(frame.buffer_mut(), area, &state, &ui.theme.styles);
        if rect.width < 4 || rect.height < 3 {
            return;
        }
        hitmap.add(rect, HitTarget::OverlayBody);

        let inner_w = rect.width.saturating_sub(2);
        let visible = usize::from(rect.height.saturating_sub(2));
        if inner_w == 0 || visible == 0 || self.items.is_empty() {
            return;
        }
        let skip =
            bitefoundry_tui_chrome::selection_offset(state.selected, self.items.len(), visible, 0);
        for (row_idx, idx) in (0..self.items.len()).skip(skip).take(visible).enumerate() {
            hitmap.add_line(
                rect.x + 1,
                rect.y + 1 + row_idx as u16,
                inner_w,
                HitTarget::OverlayItem { index: idx },
            );
        }
    }
}
