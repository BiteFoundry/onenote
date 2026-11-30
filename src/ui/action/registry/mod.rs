//! Single-source-of-truth action registry (`ONENOTE_ACTIONS`) for `which-key` leader popups,
//! scoped responsive hints, `?` Help groups, and Command Palette commands.

mod descriptors;

use bitefoundry_tui_chrome::ActionRegistry;

use super::Action;
use crate::ui::app::Focus;
use crate::ui::overlays::OverlayKind;

pub use descriptors::ONENOTE_ACTION_DESCRIPTORS;

/// Logical UI scope for filtering [`ONENOTE_ACTIONS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnenoteActionScope {
    Nav,
    Pages,
    Canvas,
}

impl OnenoteActionScope {
    #[must_use]
    pub const fn from_focus(focus: Focus) -> Self {
        match focus {
            Focus::Nav => Self::Nav,
            Focus::Pages => Self::Pages,
            Focus::Canvas | Focus::Overlay => Self::Canvas,
        }
    }
}

/// Returns the header title displayed in the `which-key` popup for `leader`.
#[must_use]
pub const fn leader_title(leader: char) -> &'static str {
    match leader {
        'g' => "g · Go",
        'y' => "y · Yank",
        _ => "Leader",
    }
}

/// Canonical identifier for every action declared in [`ONENOTE_ACTIONS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnenoteActionId {
    // Navigation & Go Leader (`g`)
    OpenCommandPalette,
    GoNotebooks,
    GoPages,
    GoReader,
    GoTop,
    GoBottom,
    NextFocus,
    PrevSection,
    NextSection,
    OpenSearch,

    // Preview Scroll & Yank Leader (`y`)
    YankMarkdown,
    YankMarkdownQuick,
    YankWebLink,
    YankPageId,
    PreviewScrollDown,
    PreviewScrollUp,
    PreviewScrollHalfPageDown,
    PreviewScrollHalfPageUp,

    // OneNote Authoring & Actions
    NewPage,
    AppendMarkdown,
    EditBlock,
    ToggleTodo,
    NewNotebook,
    NewSection,
    DeletePage,
    OpenWeb,
    ExternalEditor,

    // Reader, Links & Media
    OpenLinkExtractor,
    ToggleShowLinkUrls,
    OpenHtmlPreview,
    OpenImagePreview,
    OpenAttachments,
    OpenFilePicker,
    OpenContextMenu,

    // View & Workspace
    ToggleZoom,
    ToggleNavRail,
    ToggleDensity,
    OpenThemePicker,
    CycleTheme,
    CycleImageProtocol,
    ToggleInlineImages,
    ToggleNotify,
    RefreshAll,
    CheckForUpdates,
    ApplySelfUpdate,
    OpenSettings,
    OpenHelp,
    QuitConfirm,
}

impl OnenoteActionId {
    /// Converts a registry identifier into a dispatchable [`Action`].
    #[must_use]
    pub fn to_action(self) -> Action {
        match self {
            Self::OpenCommandPalette => Action::OpenOverlay(OverlayKind::CommandPalette),
            Self::GoNotebooks => Action::GoNotebooks,
            Self::GoPages => Action::GoPages,
            Self::GoReader => Action::GoReader,
            Self::GoTop => Action::ScrollTop,
            Self::GoBottom => Action::ScrollBottom,
            Self::NextFocus => Action::NextFocus,
            Self::PrevSection => Action::OnenotePrevSection,
            Self::NextSection => Action::OnenoteNextSection,
            Self::OpenSearch => Action::OpenSearch,
            Self::YankMarkdown | Self::YankMarkdownQuick => Action::CopyActivePageMarkdown,
            Self::YankWebLink => Action::CopyActivePageLink,
            Self::YankPageId => Action::CopyActivePageId,
            Self::PreviewScrollDown => Action::PreviewScrollDown,
            Self::PreviewScrollUp => Action::PreviewScrollUp,
            Self::PreviewScrollHalfPageDown => Action::PreviewScrollHalfPageDown,
            Self::PreviewScrollHalfPageUp => Action::PreviewScrollHalfPageUp,
            Self::NewPage => Action::OpenOnenoteCreatePage { level: 0 },
            Self::AppendMarkdown => Action::OpenOnenoteAppend,
            Self::EditBlock => Action::StartInlineEdit,
            Self::ToggleTodo => Action::OnenoteToggleTodo(None),
            Self::NewNotebook => Action::OpenOnenoteCreateNotebook,
            Self::NewSection => Action::OpenOnenoteCreateSection,
            Self::DeletePage => Action::ConfirmDeleteOnenotePage,
            Self::OpenWeb => Action::OnenoteOpenWeb,
            Self::ExternalEditor => Action::RequestExternalEditor,
            Self::OpenLinkExtractor => Action::OpenLinkExtractor,
            Self::ToggleShowLinkUrls => Action::ToggleShowLinkUrls,
            Self::OpenHtmlPreview => Action::OpenHtmlPreview,
            Self::OpenImagePreview => Action::OpenImagePreview,
            Self::OpenAttachments => Action::OpenOverlay(OverlayKind::Attachments),
            Self::OpenFilePicker => Action::OpenFilePicker,
            Self::OpenContextMenu => Action::OpenContextMenu { col: 12, row: 5 },
            Self::ToggleZoom => Action::ToggleZoom,
            Self::ToggleNavRail => Action::ToggleNavRail,
            Self::ToggleDensity => Action::ToggleDensity,
            Self::OpenThemePicker => Action::OpenThemePicker,
            Self::CycleTheme => Action::CycleTheme,
            Self::CycleImageProtocol => Action::CycleImageProtocol,
            Self::ToggleInlineImages => Action::ToggleInlineImages,
            Self::ToggleNotify => Action::ToggleNotify,
            Self::RefreshAll => Action::RefreshAll,
            Self::CheckForUpdates => Action::CheckForUpdates,
            Self::ApplySelfUpdate => Action::ApplySelfUpdate,
            Self::OpenSettings => Action::OpenOverlay(OverlayKind::Settings),
            Self::OpenHelp => Action::OpenOverlay(OverlayKind::Help),
            Self::QuitConfirm => Action::QuitConfirm,
        }
    }
}

/// Single-source-of-truth action registry for the Microsoft OneNote TUI.
pub static ONENOTE_ACTIONS: ActionRegistry<OnenoteActionId, OnenoteActionScope> =
    ActionRegistry::new(ONENOTE_ACTION_DESCRIPTORS);
