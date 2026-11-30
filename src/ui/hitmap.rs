//! Rendered screen region -> clickable target mapping (`HitMap`).
//!
//! Rebuilt every frame; later registrations (drawn on top) win on overlap.

use bitefoundry_tui_mouse::ScrollbarGeom;
use ratatui::layout::{Position, Rect};

/// Identifies a draggable vertical pane divider (`│`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DividerId {
    NavRail,
    PageList,
}

/// Identifies a clickable / draggable vertical scrollbar track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollbarId {
    Canvas,
    PageList,
    ImagePreview,
}

/// Toolbar, header, and modal button identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonId {
    Search,
    CommandPalette,
    DensityToggle,
    Help,
    Settings,
    Refresh,
    // OneNote toolbar actions
    OnenoteNewNotebook,
    OnenoteNewSection,
    OnenoteNewPage,
    OnenoteAppend,
    OnenoteEditBlock,
    OnenoteToggleTodo,
    OnenoteDeletePage,
    OnenoteOpenWeb,
    OnenoteLinks,
    OnenoteToggleHrefs,
    Attachments,
    ImagePreview,
    ImagePrev,
    ImageNext,
    ImageZoomOut,
    ImageZoomIn,
    ImageFit,
    ImageProtocol,
    HtmlPreview,
    HtmlToggleRaw,
    HtmlServeBrowser,
    // Narrow responsive bar pills
    NarrowNotebooks,
    NarrowPages,
    NarrowCanvas,
    // Confirm dialog & modal forms
    ConfirmOk,
    ConfirmCancel,
    FormSubmit,
    FormCancel,
    // Inline canvas editor buttons
    InlineToggleMode,
    InlineSave,
    InlineDone,
    // Mouse capture & zoom status pills
    MouseCaptureToggle,
    ZoomToggle,
}

/// Clickable targets on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    /// Pane-level background / header containers (lowest z-order within each pane).
    PaneNav,
    PanePages,
    PaneCanvas,
    /// Draggable vertical pane divider (`│`).
    PaneDivider(DividerId),
    /// Clickable / draggable vertical scrollbar track.
    Scrollbar {
        id: ScrollbarId,
        geom: ScrollbarGeom,
    },
    /// A notebook row in the left sidebar (`nav_pane`).
    NavRow(usize),
    /// A section tab in the OneNote top section ribbon.
    OnenoteSectionTab(usize),
    /// A section ribbon overflow cue (`‹` / `›`) jumping to a hidden section (never a drop target).
    OnenoteSectionOverflow(usize),
    /// A page row in the OneNote wide page list (draggable to section tabs).
    OnenotePageItem(usize),
    /// A narrow-mode compact page bar step button (`[◀ K]` / `[J ▶]`, never draggable).
    OnenotePageStep(usize),
    /// A content block in the OneNote page reader canvas.
    OnenoteBlock(usize),
    /// An interactive `to-do` checkbox inside the OneNote page canvas.
    OnenoteTodoToggle(usize),
    /// An embedded image or file resource chip inside the OneNote page canvas.
    OnenoteResource(usize),
    /// Header / toolbar / status / modal button.
    Button(ButtonId),
    /// Full-screen backdrop behind a modal (clicking outside the modal closes it).
    OverlayBackdrop,
    /// Modal / overlay outer frame (prevents clicks inside modal padding from closing the modal).
    OverlayBody,
    /// Item inside the top overlay.
    OverlayItem {
        index: usize,
    },
    /// Direct inline canvas text editor area.
    InlineEditorBody,
}

#[derive(Debug, Clone, Default)]
pub struct HitMap {
    inner: bitefoundry_tui_mouse::HitMap<HitTarget>,
}

impl HitMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.inner.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Registers a clickable rectangle. Zero-sized areas are ignored.
    pub fn add(&mut self, area: Rect, target: HitTarget) {
        self.inner.push(area, target);
    }

    /// Registers a single-row clickable span.
    pub fn add_line(&mut self, x: u16, row: u16, width: u16, target: HitTarget) {
        self.inner.add_line(x, row, width, target);
    }

    /// Resolves `(row, col)` to the top-most target.
    pub fn hit(&self, row: u16, col: u16) -> Option<HitTarget> {
        self.inner.hit(col, row)
    }

    /// Resolves `(row, col)` to the top-most non-overlay target (ignoring overlay backdrop/body/items).
    pub fn hit_under_overlay(&self, row: u16, col: u16) -> Option<HitTarget> {
        let position = Position::new(col, row);
        self.inner
            .entries()
            .iter()
            .rev()
            .filter(|(_, target)| {
                !matches!(
                    target,
                    HitTarget::OverlayBackdrop
                        | HitTarget::OverlayBody
                        | HitTarget::OverlayItem { .. }
                )
            })
            .find(|(area, _)| area.contains(position))
            .map(|(_, target)| *target)
    }

    pub fn region_of(&self, target: HitTarget) -> Option<Rect> {
        self.inner.find_rect(|item| *item == target)
    }

    pub fn regions(&self) -> impl Iterator<Item = &(Rect, HitTarget)> {
        self.inner.entries().iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_inside_and_outside_and_overlap() {
        let mut map = HitMap::new();
        map.add(Rect::new(2, 3, 5, 2), HitTarget::NavRow(7));
        assert_eq!(map.hit(3, 2), Some(HitTarget::NavRow(7)));
        assert_eq!(map.hit(4, 6), Some(HitTarget::NavRow(7)));
        assert_eq!(map.hit(2, 2), None);

        map.add(Rect::new(0, 0, 20, 4), HitTarget::OnenotePageItem(1));
        map.add_line(2, 2, 8, HitTarget::OnenoteTodoToggle(0));
        assert_eq!(map.hit(2, 3), Some(HitTarget::OnenoteTodoToggle(0)));
        assert_eq!(map.hit(0, 0), Some(HitTarget::OnenotePageItem(1)));
    }
}
