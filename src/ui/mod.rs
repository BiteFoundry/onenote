//! Root UI facade: module declarations and public re-exports for `chrome` and `render`.

pub mod action;
pub mod app;
pub mod chrome;
pub mod composer;
pub mod event;
pub mod hitmap;
pub mod inline_editor;
pub mod keymap;
pub mod nav_pane;
pub mod notification;
pub mod onenote_view;
pub mod overlays;
pub mod render;
pub mod theme;
pub mod toast;

pub use self::chrome::{selection_offset, truncate_width};
pub use self::render::draw;
