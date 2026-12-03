//! Workspace preferences, themes, clipboard/URL export, resource download, and self-update actions.

use std::path::PathBuf;

use crate::{
    config::{DensityMode, ThemePreset},
    img_preview::TerminalImageProtocol,
    ui::{
        app::{AppState, UiState},
        composer,
        overlays::Overlay,
        theme::Theme,
    },
};

use super::{dispatch, Action};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::OnenoteOpenWeb => {
            let url = app
                .active_page_summary()
                .and_then(|p| p.web_url.clone())
                .or_else(|| app.active_onenote_section().and_then(|s| s.web_url.clone()))
                .or_else(|| {
                    app.active_onenote_notebook()
                        .and_then(|n| n.web_url.clone())
                });
            if let Some(u) = url {
                return Ok(dispatch(Action::OpenUrl(u), app, ui));
            } else {
                ui.warn("No web URL available for this item");
            }
            Ok(false)
        }
        Action::DownloadResource(idx) => {
            app.spawn_download_resource(idx, ui);
            Ok(false)
        }
        Action::CopyActivePageMarkdown => {
            if let Some(detail) = app.active_page_detail() {
                match composer::copy_to_clipboard(&detail.body_markdown) {
                    Ok(()) => ui.success("Copied page Markdown to clipboard"),
                    Err(err) => ui.error(format!("Clipboard copy failed: {err}")),
                }
            } else {
                ui.warn("No OneNote page loaded to copy");
            }
            Ok(false)
        }
        Action::CopyActivePageLink => {
            let url = app
                .active_page_summary()
                .and_then(|p| p.web_url.clone())
                .or_else(|| app.active_onenote_section().and_then(|s| s.web_url.clone()))
                .or_else(|| {
                    app.active_onenote_notebook()
                        .and_then(|n| n.web_url.clone())
                });
            if let Some(u) = url {
                match composer::copy_to_clipboard(&u) {
                    Ok(()) => ui.success(format!("Copied web link: {u}")),
                    Err(err) => ui.error(format!("Clipboard copy failed: {err}")),
                }
            } else {
                ui.warn("No web link available for this item");
            }
            Ok(false)
        }
        Action::CopyActivePageId => {
            let id = app
                .active_page_summary()
                .map(|p| p.page_key.clone())
                .or_else(|| app.active_onenote_section().map(|s| s.section_key.clone()))
                .or_else(|| {
                    app.active_onenote_notebook()
                        .map(|n| n.notebook_key.clone())
                });
            if let Some(key) = id {
                match composer::copy_to_clipboard(&key) {
                    Ok(()) => ui.success(format!("Copied ID: {key}")),
                    Err(err) => ui.error(format!("Clipboard copy failed: {err}")),
                }
            } else {
                ui.warn("No active page ID available");
            }
            Ok(false)
        }
        Action::OpenUrl(url) => {
            if !bitefoundry_runtime::is_openable_url(&url) {
                ui.error("Cannot open URL. Use an HTTP, HTTPS, or mailto link.");
                return Ok(false);
            }
            let url = url.trim();
            match open::that(url) {
                Ok(()) => ui.info(format!("Opened {url}")),
                Err(err) => ui.error(format!("Failed to open URL: {err}")),
            }
            Ok(false)
        }
        Action::CopyUrlToClipboard(url) => {
            match composer::copy_to_clipboard(&url) {
                Ok(()) => ui.success(format!("Copied URL: {url}")),
                Err(err) => ui.error(format!("Clipboard copy failed: {err}")),
            }
            Ok(false)
        }
        Action::ToggleNavRail => {
            ui.show_nav_rail = !ui.show_nav_rail;
            app.persist_config(ui);
            Ok(false)
        }
        Action::ToggleNotify => {
            ui.notify = !ui.notify;
            app.persist_config(ui);
            ui.info(format!(
                "Desktop notifications: {}",
                if ui.notify { "On" } else { "Off" }
            ));
            Ok(false)
        }
        Action::ToggleInlineImages => {
            ui.inline_images = !ui.inline_images;
            app.persist_config(ui);
            ui.info(format!(
                "Inline image previews: {}",
                if ui.inline_images { "On" } else { "Off" }
            ));
            Ok(false)
        }
        Action::ToggleShowLinkUrls => {
            ui.show_inline_hrefs = !ui.show_inline_hrefs;
            app.persist_config(ui);
            ui.info(format!(
                "Inline link URLs (href): {}",
                if ui.show_inline_hrefs {
                    "Visible"
                } else {
                    "Hidden"
                }
            ));
            Ok(false)
        }
        Action::ToggleDensity => {
            ui.density = match ui.density {
                DensityMode::Cozy => DensityMode::Compact,
                DensityMode::Compact => DensityMode::Cozy,
            };
            app.persist_config(ui);
            ui.info(format!("List density: {}", ui.density.label()));
            Ok(false)
        }
        Action::ToggleMouseCapture => {
            let enabled = ui.hover.toggle_capture();
            ui.mouse_capture_sync_needed = true;
            if !enabled {
                ui.drag_selection.clear();
                ui.divider_drag.cancel();
                ui.scrollbar_drag.cancel();
                ui.theme_picker_hover = None;
                ui.info("Mouse capture OFF (native terminal selection) · Alt+M to restore");
            } else {
                ui.info("Mouse capture ON · Alt+M to toggle");
            }
            Ok(false)
        }
        Action::OpenThemePicker => {
            let dirs = bitefoundry_theme::default_theme_dirs(&crate::config::config_dir());
            let dir_refs: Vec<&std::path::Path> = dirs.iter().map(PathBuf::as_path).collect();
            let catalog = bitefoundry_theme::discover_themes(&dir_refs);
            let current_id = ui.active_theme_id();
            let picker = bitefoundry_theme::ThemePickerState::new(catalog, &current_id);
            ui.theme_before_picker = Some(ui.theme.clone());
            ui.theme_picker_hover = None;
            ui.theme_picker_layout = bitefoundry_theme::ThemePickerLayout::default();
            ui.overlays.push(Overlay::theme_picker(picker));
            Ok(false)
        }
        Action::PreviewThemeTokens(tokens) => {
            ui.theme = Theme::from_tokens(&tokens);
            Ok(false)
        }
        Action::ApplyTheme { id, label, tokens } => {
            ui.theme = Theme::from_tokens(&tokens);
            ui.theme_name = Some(id);
            ui.cli_theme_override = None;
            ui.theme_before_picker = None;
            ui.theme_picker_hover = None;
            ui.theme_picker_layout = bitefoundry_theme::ThemePickerLayout::default();
            app.image_cache.clear();
            app.persist_config(ui);
            ui.success(format!("Theme saved: {label}"));
            Ok(false)
        }
        Action::RevertThemePreview(fallback_tokens) => {
            if let Some(prev) = ui.theme_before_picker.take() {
                ui.theme = prev;
            } else if let Some(tokens) = fallback_tokens {
                ui.theme = Theme::from_tokens(&tokens);
            }
            ui.theme_picker_hover = None;
            ui.theme_picker_layout = bitefoundry_theme::ThemePickerLayout::default();
            Ok(false)
        }
        Action::CycleTheme => {
            ui.theme_preset = match ui.theme_preset {
                ThemePreset::Auto => ThemePreset::Dark,
                ThemePreset::Dark => ThemePreset::Light,
                ThemePreset::Light => ThemePreset::Ansi256,
                ThemePreset::Ansi256 => ThemePreset::Ansi16,
                ThemePreset::Ansi16 => ThemePreset::NoColor,
                ThemePreset::NoColor => ThemePreset::Auto,
            };
            ui.theme_name = None;
            ui.cli_theme_override = None;
            ui.theme = Theme::detect(ui.theme_preset);
            app.image_cache.clear();
            app.persist_config(ui);
            ui.info(format!("Theme: {}", ui.theme_preset.label()));
            Ok(false)
        }
        Action::CycleImageProtocol => {
            ui.graphics_caps.protocol = match ui.graphics_caps.protocol {
                TerminalImageProtocol::Kitty => TerminalImageProtocol::ITerm2,
                TerminalImageProtocol::ITerm2 => TerminalImageProtocol::Sixel,
                TerminalImageProtocol::Sixel => TerminalImageProtocol::Halfblock,
                TerminalImageProtocol::Halfblock => TerminalImageProtocol::Kitty,
            };
            ui.image_protocol_user_chosen = true;
            app.persist_config(ui);
            ui.info(format!(
                "Image protocol: {}",
                ui.graphics_caps.protocol.label()
            ));
            if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) {
                return Ok(dispatch(Action::LoadPreviewImage, app, ui));
            }
            Ok(false)
        }
        Action::ShowDownloadDir => {
            ui.info(format!("Download folder: {}", app.download_dir.display()));
            Ok(false)
        }
        Action::ShowToast(msg) => {
            ui.info(msg);
            Ok(false)
        }
        Action::CheckForUpdates => {
            app.spawn_update_check(false, ui);
            Ok(false)
        }
        Action::ApplySelfUpdate => {
            app.spawn_update_check(true, ui);
            Ok(false)
        }
        other => Err(other),
    }
}
