//! Modal overlay opening/closing, search, link extraction, image preview, and HTML preview actions.

use crate::ui::{
    app::{AppState, Focus, NarrowPane, UiState},
    overlays::{
        context_menu::ContextTarget, html_preview::HtmlPreviewOverlay,
        image_preview::ImagePreviewOverlay, links::LinkExtractorOverlay, Overlay, OverlayKind,
    },
};

use super::{dispatch, Action};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::CloseOverlay => {
            if ui.item_drag.cancel() {
                return Ok(false);
            }
            if ui.leader.take().is_some() {
                return Ok(false);
            }
            app.cancel_pending_html_resource_load();
            match ui.overlays.pop() {
                Some(Overlay::ThemePicker(_)) => {
                    ui.theme_picker_hover = None;
                    ui.theme_picker_layout = bitefoundry_theme::ThemePickerLayout::default();
                }
                Some(_) => {}
                None => {
                    if ui.zoomed_pane.take().is_some() {
                        return Ok(false);
                    }
                }
            }
            Ok(false)
        }
        Action::OpenOverlay(kind) => {
            match kind {
                OverlayKind::CommandPalette => ui.overlays.push(Overlay::command_palette()),
                OverlayKind::Settings => ui.overlays.push(Overlay::settings()),
                OverlayKind::Search => {
                    app.search_query.clear();
                    app.search_results.clear();
                    ui.overlays.push(Overlay::search());
                }
                OverlayKind::Attachments => ui.overlays.push(Overlay::attachments()),
                OverlayKind::PathInput => ui.overlays.push(Overlay::path_input()),
                OverlayKind::FilePicker => ui.overlays.push(Overlay::file_picker()),
                OverlayKind::Help => ui.overlays.push(Overlay::help()),
                OverlayKind::Links => return Ok(dispatch(Action::OpenLinkExtractor, app, ui)),
                OverlayKind::ImagePreview => {
                    return Ok(dispatch(Action::OpenImagePreview, app, ui));
                }
                OverlayKind::HtmlPreview => return Ok(dispatch(Action::OpenHtmlPreview, app, ui)),
                OverlayKind::ThemePicker => return Ok(dispatch(Action::OpenThemePicker, app, ui)),
                _ => {}
            }
            Ok(false)
        }
        Action::OpenSearch => {
            app.search_query.clear();
            app.search_results.clear();
            ui.overlays.push(Overlay::search());
            Ok(false)
        }
        Action::OpenSearchWithQuery(query) => {
            app.search_query = query.clone();
            app.search_results = if query.trim().is_empty() {
                Vec::new()
            } else {
                app.storage
                    .search_onenote_pages(&query, None, 40)
                    .unwrap_or_default()
            };
            ui.overlays.push(Overlay::search_with_query(query));
            Ok(false)
        }
        Action::OpenFilePicker => {
            ui.overlays.push(Overlay::file_picker());
            Ok(false)
        }
        Action::OpenLinkExtractor => {
            if let Some(detail) = app.active_page_detail() {
                let overlay = LinkExtractorOverlay::from_onenote_page(detail);
                if overlay.links.is_empty() {
                    ui.info("No links found on this OneNote page");
                } else {
                    ui.overlays.push(Overlay::links(overlay));
                }
            } else {
                ui.warn("Open a OneNote page first to extract links");
            }
            Ok(false)
        }
        Action::OpenImagePreview => {
            if let Some(detail) = app.active_page_detail() {
                if let Some(ov) = ImagePreviewOverlay::from_onenote_page(detail, None) {
                    ui.overlays.push(Overlay::ImagePreview(ov));
                    return Ok(dispatch(Action::LoadPreviewImage, app, ui));
                } else {
                    ui.info("No embedded images on this OneNote page");
                }
            } else {
                ui.warn("Open a OneNote page first");
            }
            Ok(false)
        }
        Action::OpenImagePreviewAt(res_idx) => {
            if let Some(detail) = app.active_page_detail() {
                if let Some(res) = detail.resources.get(res_idx) {
                    if crate::ui::app::is_markup_resource_meta(
                        Some(&res.mime_type),
                        res.file_name.as_deref(),
                    ) {
                        return Ok(dispatch(Action::OpenHtmlResource(res_idx), app, ui));
                    }
                }
                if let Some(ov) = ImagePreviewOverlay::from_onenote_page(detail, Some(res_idx)) {
                    ui.overlays.push(Overlay::ImagePreview(ov));
                    return Ok(dispatch(Action::LoadPreviewImage, app, ui));
                }
            }
            ui.info("Resource is not a previewable image");
            Ok(false)
        }
        Action::LoadPreviewImage => {
            let req = if let Some(Overlay::ImagePreview(preview)) = ui.overlays.last() {
                preview.current().and_then(|target| {
                    let fit = preview.fit_box(ui.term_width, ui.term_height);
                    let cache_key = preview.current_cache_key(
                        ui.term_width,
                        ui.term_height,
                        ui.graphics_caps,
                    )?;
                    Some((
                        cache_key,
                        target.url.clone(),
                        target.display_name.clone(),
                        target.mime_type.clone(),
                        fit,
                    ))
                })
            } else {
                None
            };
            if let Some((cache_key, url, display_name, mime_type, fit)) = req {
                // Index, zoom, protocol and size changes leave earlier HD renders unreachable.
                app.image_cache
                    .retain(|k, _| !k.starts_with("hd:") || *k == cache_key);
                let bg_rgb = ui.modal_image_bg_rgb();
                app.request_onenote_image_with_meta(
                    cache_key,
                    url,
                    Some(display_name),
                    Some(mime_type),
                    fit,
                    bg_rgb,
                    ui.graphics_caps,
                    false,
                );
            }
            Ok(false)
        }
        Action::OpenHtmlPreview => {
            if let Some(detail) = app.active_page_detail() {
                let ov = HtmlPreviewOverlay::from_onenote_page(detail);
                ui.overlays.push(Overlay::HtmlPreview(Box::new(ov)));
            } else {
                ui.warn("Open a OneNote page first to inspect HTML");
            }
            Ok(false)
        }
        Action::OpenHtmlContent { title, html } => {
            ui.overlays
                .push(Overlay::HtmlPreview(Box::new(HtmlPreviewOverlay::new(
                    Some(title),
                    html,
                ))));
            Ok(false)
        }
        Action::OpenHtmlResource(res_idx) => {
            app.spawn_load_html_resource(res_idx, ui);
            Ok(false)
        }
        Action::ServeHtmlPreviewInBrowser => {
            let payload = if let Some(Overlay::HtmlPreview(preview)) = ui.overlays.last() {
                Some((preview.title(), preview.serve_html()))
            } else {
                None
            };
            if let Some((title, html)) = payload {
                app.spawn_serve_html_in_browser(title, html, ui);
            }
            Ok(false)
        }
        Action::OpenContextMenu { col, row } => {
            if !ui.overlays.is_empty() {
                return Ok(false);
            }
            let target = match ui.focus {
                Focus::Pages => ContextTarget::PageItem,
                Focus::Canvas => ContextTarget::CanvasBlock,
                _ => ContextTarget::Global,
            };
            let menu = app.build_context_menu(target, (col, row));
            ui.overlays.push(Overlay::context_menu(menu));
            Ok(false)
        }
        Action::SearchLocalPages(query) => {
            app.search_query = query.clone();
            app.search_results = if query.trim().is_empty() {
                Vec::new()
            } else {
                app.storage
                    .search_onenote_pages(&query, None, 40)
                    .unwrap_or_default()
            };
            Ok(false)
        }
        Action::JumpToSearchHit(idx) => {
            if let Some(hit) = app.search_results.get(idx).cloned() {
                let sec_key = hit.scope.make_entity_key(&hit.section_id);
                if let Some(sec) = app.sections.iter().find(|s| s.section_key == sec_key) {
                    if let Some(nb_id) = sec.notebook_id.as_deref() {
                        let nb_key = sec.scope.make_entity_key(nb_id);
                        app.set_active_notebook_key(Some(nb_key));
                    }
                }
                app.select_section(sec_key, ui);
                app.select_page(hit.page_key, ui);
                ui.focus = Focus::Canvas;
                ui.narrow_pane = NarrowPane::Canvas;
            }
            Ok(false)
        }
        other => Err(other),
    }
}
