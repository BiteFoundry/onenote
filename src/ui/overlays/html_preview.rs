//! Interactive HTML Viewer modal (`H` / `[H: HTML]` / `.html` resource / auto-routed HTML),
//! backed by `bitefoundry_tui_preview::HtmlPreviewState` and `draw_html_preview_modal`.

use std::{
    fmt,
    ops::{Deref, DerefMut},
};

use bitefoundry_html::{HtmlEffect, SourceKind};
use bitefoundry_tui_preview::{
    draw_html_preview_modal, mask_pixel_cells, HtmlPreviewState, HtmlRenderContext,
    PixelLayerPlacement,
};
use ratatui::{layout::Rect, text::Span, widgets::Paragraph, Frame};

use crate::{
    img_preview::ActivePixelGraphic,
    models::OnenotePageDetail,
    ui::{
        action::Action,
        app::{PendingPixelGraphic, UiState},
        hitmap::{ButtonId, HitMap, HitTarget},
        overlays::OverlayOutcome,
    },
};

pub struct HtmlPreviewOverlay {
    pub state: HtmlPreviewState,
    pub content_rect: Rect,
    pub total_lines: usize,
    pub last_width: u16,
    pub follow_focus: bool,
}

impl Deref for HtmlPreviewOverlay {
    type Target = HtmlPreviewState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl DerefMut for HtmlPreviewOverlay {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

impl fmt::Debug for HtmlPreviewOverlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HtmlPreviewOverlay")
            .field("title", &self.state.session.title())
            .field("raw_mode", &self.state.session.raw_mode)
            .field("js_active", &self.state.session.js_active)
            .field("scroll_y", &self.state.session.scroll_y)
            .field("focused_control", &self.state.session.focused_control)
            .finish()
    }
}

impl HtmlPreviewOverlay {
    pub fn new(title: Option<String>, raw_html: String) -> Self {
        Self {
            state: HtmlPreviewState::new(title, raw_html),
            content_rect: Rect::default(),
            total_lines: 0,
            last_width: 80,
            follow_focus: false,
        }
    }

    pub fn new_markdown(title: Option<String>, raw_md: String) -> Self {
        Self {
            state: HtmlPreviewState::new_markdown(title, raw_md),
            content_rect: Rect::default(),
            total_lines: 0,
            last_width: 80,
            follow_focus: false,
        }
    }

    pub fn from_onenote_page(detail: &OnenotePageDetail) -> Self {
        let title = if detail.summary.title.trim().is_empty() {
            "OneNote Page".to_string()
        } else {
            detail.summary.title.trim().to_string()
        };
        let html = if detail.raw_xhtml.trim().is_empty() {
            let escaped_title = escape_html(&title);
            let escaped_body = escape_html(&detail.body_plain);
            format!(
                "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{escaped_title}</title></head><body><h1>{escaped_title}</h1><p>{escaped_body}</p></body></html>"
            )
        } else {
            detail.raw_xhtml.clone()
        };
        Self::new(Some(title), html)
    }

    pub fn title(&self) -> String {
        self.state.title().to_string()
    }

    pub fn raw_html(&self) -> &str {
        self.state.raw_html()
    }

    pub fn serve_html(&self) -> String {
        self.state.serve_html()
    }

    pub fn accepts_text(&self) -> bool {
        self.state.is_editing_input()
    }

    pub fn modal_rect(area: Rect) -> Rect {
        HtmlPreviewState::modal_rect(area)
    }

    fn ensure_rendered(&mut self, ui: &UiState) {
        let width = if self.content_rect.width >= 12 {
            self.content_rect.width
        } else {
            self.last_width.max(20)
        };
        let html_theme = ui.theme.to_html_theme();
        let _ = self
            .state
            .session
            .render(width, &html_theme, ui.show_inline_hrefs);
    }

    pub fn toggle_raw_mode(&mut self) -> bool {
        let mode = self.state.toggle_mode();
        self.follow_focus = false;
        mode.is_raw()
    }

    fn apply_effects(&mut self, effects: Vec<HtmlEffect>) -> OverlayOutcome {
        let mut toast: Option<String> = None;
        let mut open_url: Option<String> = None;

        for effect in effects {
            match effect {
                HtmlEffect::None | HtmlEffect::DomChanged => {}
                HtmlEffect::OpenUrl(url) => {
                    open_url = Some(url);
                }
                HtmlEffect::Toast(msg) => {
                    self.state.session.last_status = Some(msg.clone());
                    toast = Some(msg);
                }
                HtmlEffect::FormSubmitted { action, fields } => {
                    let pairs = fields
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let msg = if action.trim().is_empty() {
                        format!("Form submitted ({pairs})")
                    } else {
                        format!("Form submitted -> {action} ({pairs})")
                    };
                    self.state.session.last_status = Some(msg.clone());
                    toast = Some(msg);
                }
            }
        }

        if let Some((_url, msg)) = self.state.session.take_script_url() {
            self.state.session.last_status = Some(msg.clone());
            toast = Some(msg);
        }
        if let Some(url) = open_url {
            OverlayOutcome::Dispatch(Action::OpenUrl(url))
        } else if let Some(msg) = toast {
            OverlayOutcome::Dispatch(Action::ShowToast(msg))
        } else {
            OverlayOutcome::Handled
        }
    }

    pub fn handle(&mut self, action: &Action, ui: &UiState) -> OverlayOutcome {
        if matches!(action, Action::Quit | Action::QuitConfirm) {
            return OverlayOutcome::NotHandled;
        }

        if self.state.session.editing_input.is_some() {
            return match action {
                Action::Input(ch) => {
                    self.state.session.input_char(*ch);
                    OverlayOutcome::Handled
                }
                Action::Paste(text) => {
                    for ch in text.chars() {
                        if ch != '\r' && ch != '\n' {
                            self.state.session.input_char(ch);
                        }
                    }
                    OverlayOutcome::Handled
                }
                Action::Backspace => {
                    self.state.session.backspace();
                    OverlayOutcome::Handled
                }
                Action::Activate | Action::OverlaySubmit | Action::CloseOverlay => {
                    let effects = self.state.session.finish_editing();
                    self.apply_effects(effects)
                }
                Action::Tab => {
                    let _ = self.state.session.finish_editing();
                    self.ensure_rendered(ui);
                    self.state.session.focus_next_control();
                    self.follow_focus = true;
                    OverlayOutcome::Handled
                }
                Action::PrevFocus => {
                    let _ = self.state.session.finish_editing();
                    self.ensure_rendered(ui);
                    self.state.session.focus_prev_control();
                    self.follow_focus = true;
                    OverlayOutcome::Handled
                }
                Action::MouseScroll { delta, .. } => {
                    self.scroll_by(*delta);
                    OverlayOutcome::Handled
                }
                _ => OverlayOutcome::Handled,
            };
        }

        match action {
            Action::CloseOverlay | Action::Input('q') | Action::Input('Q') => OverlayOutcome::Close,
            Action::Tab => {
                self.ensure_rendered(ui);
                self.state.session.focus_next_control();
                self.follow_focus = true;
                OverlayOutcome::Handled
            }
            Action::PrevFocus => {
                self.ensure_rendered(ui);
                self.state.session.focus_prev_control();
                self.follow_focus = true;
                OverlayOutcome::Handled
            }
            Action::Activate | Action::Input(' ') | Action::OnenoteToggleTodo(None) => {
                self.ensure_rendered(ui);
                let effects = self.state.session.activate_focused();
                self.apply_effects(effects)
            }
            Action::Input('m')
            | Action::Input('M')
            | Action::Input('r')
            | Action::Input('R')
            | Action::RefreshAll => {
                self.toggle_raw_mode();
                OverlayOutcome::Handled
            }
            Action::OnenoteOpenWeb | Action::Input('o') | Action::Input('O') => {
                OverlayOutcome::Dispatch(Action::ServeHtmlPreviewInBrowser)
            }
            Action::MoveUp | Action::Input('k') => {
                self.state.session.scroll_y = self.state.session.scroll_y.saturating_sub(2);
                self.follow_focus = false;
                OverlayOutcome::Handled
            }
            Action::MoveDown | Action::Input('j') => {
                self.state.session.scroll_y = self.state.session.scroll_y.saturating_add(2);
                self.follow_focus = false;
                OverlayOutcome::Handled
            }
            Action::PageUp => {
                self.state.session.scroll_y = self.state.session.scroll_y.saturating_sub(10);
                self.follow_focus = false;
                OverlayOutcome::Handled
            }
            Action::PageDown => {
                self.state.session.scroll_y = self.state.session.scroll_y.saturating_add(10);
                self.follow_focus = false;
                OverlayOutcome::Handled
            }
            Action::CursorHome | Action::ScrollTop | Action::Input('g') => {
                self.state.session.scroll_y = 0;
                self.follow_focus = false;
                OverlayOutcome::Handled
            }
            Action::CursorEnd | Action::ScrollBottom | Action::Input('G') => {
                self.state.session.scroll_y = u16::MAX;
                self.follow_focus = false;
                OverlayOutcome::Handled
            }
            Action::MouseScroll { delta, .. } => {
                self.scroll_by(*delta);
                OverlayOutcome::Handled
            }
            _ => OverlayOutcome::Handled,
        }
    }

    fn scroll_by(&mut self, delta: i32) {
        if delta < 0 {
            self.state.session.scroll_y = self
                .state
                .session
                .scroll_y
                .saturating_sub(delta.unsigned_abs() as u16);
        } else {
            self.state.session.scroll_y = self.state.session.scroll_y.saturating_add(delta as u16);
        }
        self.follow_focus = false;
    }

    pub fn handle_click(&mut self, col: u16, row: u16, ui: &UiState) -> OverlayOutcome {
        let r = self.content_rect;
        if col < r.x || col >= r.right() || row < r.y || row >= r.bottom() {
            if self.state.session.editing_input.is_some() {
                let effects = self.state.session.finish_editing();
                return self.apply_effects(effects);
            }
            return OverlayOutcome::Handled;
        }
        self.ensure_rendered(ui);
        let line_idx = self.state.session.scroll_y as usize + (row - r.y) as usize;
        let local_col = col - r.x;
        let effects = self.state.session.click_at(line_idx, local_col);
        self.apply_effects(effects)
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, ui: &mut UiState, hitmap: &mut HitMap) {
        hitmap.add(area, HitTarget::OverlayBackdrop);
        self.state.show_link_urls = ui.show_inline_hrefs;

        let active_pixels: Vec<ActivePixelGraphic> = ui
            .active_pixel_graphic
            .as_ref()
            .map(|(key, rect, proto)| ActivePixelGraphic::new(key.clone(), *rect, *proto, 0))
            .into_iter()
            .collect();
        let hovered_pos = ui.hover.pos.map(|p| (p.x, p.y));
        let ctx = HtmlRenderContext::new(&ui.theme.styles)
            .with_graphics_caps(ui.graphics_caps)
            .with_active_pixels(&active_pixels)
            .with_hovered_pos(hovered_pos);

        let mut pending_pixels: Vec<PixelLayerPlacement> = Vec::new();
        let layout =
            draw_html_preview_modal(frame, area, &mut self.state, &ctx, &mut pending_pixels);
        if layout.is_empty() {
            self.content_rect = Rect::default();
            return;
        }

        // Preserve OneNote's explicit `RAW HTML` / `RAW MD` mode badge in the modal header.
        if self.state.session.raw_mode && layout.modal.width > 16 {
            let mode_badge = if self.state.session.source_kind() == SourceKind::Markdown {
                "RAW MD"
            } else {
                "RAW HTML"
            };
            let js_badge = if self.state.session.js_active {
                " · JS"
            } else {
                ""
            };
            let title = format!(
                " {} [{mode_badge}{js_badge}] ",
                crate::ui::chrome::truncate_width(&self.title(), 32)
            );
            let title_end = if !layout.mode_button.is_empty() {
                layout.mode_button.x.saturating_sub(1)
            } else {
                layout.modal.right().saturating_sub(1)
            };
            let title_w = title_end.saturating_sub(layout.modal.x.saturating_add(1));
            if title_w > 0 {
                let rect = Rect::new(layout.modal.x + 1, layout.modal.y, title_w, 1);
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        crate::ui::chrome::truncate_width(&title, title_w as usize),
                        ui.theme.title(true),
                    )),
                    rect,
                );
            }
        }

        hitmap.add(layout.modal, HitTarget::OverlayBody);
        if !layout.mode_button.is_empty() {
            hitmap.add(
                layout.mode_button,
                HitTarget::Button(ButtonId::HtmlToggleRaw),
            );
        }
        if !layout.browser_button.is_empty() {
            hitmap.add(
                layout.browser_button,
                HitTarget::Button(ButtonId::HtmlServeBrowser),
            );
        }
        if !layout.close_button.is_empty() {
            hitmap.add(
                layout.close_button,
                HitTarget::Button(ButtonId::ConfirmCancel),
            );
        }

        self.content_rect = layout.viewport;
        self.last_width = layout.viewport.width.max(1);
        self.total_lines = layout.total_lines;
        self.follow_focus = false;

        for pg in pending_pixels {
            mask_pixel_cells(frame.buffer_mut(), pg.rect);
            ui.pending_pixel_graphics.push(PendingPixelGraphic {
                cache_key: pg.cache_key,
                rect: pg.rect,
                protocol: pg.protocol,
                preencoded_payload: pg.payload,
            });
        }
    }
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use ratatui::{backend::TestBackend, Terminal};

    use super::*;
    use crate::config::AppConfig;
    #[cfg(all(feature = "html-js", feature = "svg-graphics"))]
    use crate::img_preview::{self, TerminalImageProtocol};

    fn render_overlay(
        overlay: &mut HtmlPreviewOverlay,
        ui: &mut UiState,
        width: u16,
        height: u16,
    ) -> (HitMap, String) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut hitmap = HitMap::new();
        ui.pending_pixel_graphics.clear();
        terminal
            .draw(|frame| {
                let area = frame.area();
                overlay.draw(frame, area, ui, &mut hitmap);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        (hitmap, out)
    }

    #[cfg(feature = "html-js")]
    #[test]
    fn script_url_shows_notice_and_direct_link_opens() {
        let html = r#"<button onclick="window.open('https://example.com/js')">Script</button>
            <a href="https://example.com/direct">Link</a>"#;
        let mut ui = UiState::from_config(&AppConfig::default());
        let mut overlay = HtmlPreviewOverlay::new(None, html.into());
        render_overlay(&mut overlay, &mut ui, 100, 28);
        let rect = overlay.content_rect;
        let theme = ui.theme.to_html_theme();
        let mut click = |index: usize| {
            let hit = &overlay.session.render(rect.width, &theme, false).controls[index];
            let (x, y) = (rect.x + hit.col_start, rect.y + hit.line as u16);
            overlay.handle_click(x, y, &ui)
        };

        assert_eq!(
            click(0),
            OverlayOutcome::Dispatch(Action::ShowToast(
                "Script requested https://example.com/js".into()
            ))
        );
        assert_eq!(
            click(1),
            OverlayOutcome::Dispatch(Action::OpenUrl("https://example.com/direct".into()))
        );
    }

    #[cfg(feature = "html-js")]
    #[test]
    fn test_html_preview_onclick_button_click_at_and_raw_toggle() {
        let html = r#"
            <!DOCTYPE html>
            <html>
              <head><title>Interactive Note</title></head>
              <body>
                <h1>Counter Demo</h1>
                <p id="status">Clicks: 0</p>
                <button onclick="document.getElementById('status').textContent = 'Clicks: 1'">Increment</button>
              </body>
            </html>
        "#;
        let mut ui = UiState::from_config(&AppConfig::default());
        let mut overlay = HtmlPreviewOverlay::new(None, html.to_string());
        assert!(
            overlay.session.js_active,
            "onclick handler should activate on-demand QuickJS"
        );

        let (hitmap, screen0) = render_overlay(&mut overlay, &mut ui, 100, 28);
        assert!(screen0.contains("Clicks: 0"));
        assert!(screen0.contains("[ Increment ]"));

        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::HtmlToggleRaw))
            .is_some());
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::HtmlServeBrowser))
            .is_some());
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::ConfirmCancel))
            .is_some());
        assert_eq!(hitmap.hit(0, 0), Some(HitTarget::OverlayBackdrop));

        let theme = ui.theme.to_html_theme();
        let width = overlay.content_rect.width;
        let ctrl = overlay.session.render(width, &theme, false).controls[0].clone();
        let click_col = overlay.content_rect.x + ctrl.col_start + 1;
        let click_row = overlay.content_rect.y + ctrl.line as u16;
        let click_outcome = overlay.handle_click(click_col, click_row, &ui);
        assert_eq!(click_outcome, OverlayOutcome::Handled);

        let (_, screen1) = render_overlay(&mut overlay, &mut ui, 100, 28);
        assert!(
            screen1.contains("Clicks: 1"),
            "expected onclick DOM mutation to render 'Clicks: 1', got:\n{screen1}"
        );

        assert_eq!(
            overlay.handle(&Action::Input('m'), &ui),
            OverlayOutcome::Handled
        );
        assert!(overlay.session.raw_mode);
        let (_, raw_screen) = render_overlay(&mut overlay, &mut ui, 100, 28);
        assert!(raw_screen.contains("<button") && raw_screen.contains("RAW HTML"));

        assert_eq!(
            overlay.handle(&Action::Input('m'), &ui),
            OverlayOutcome::Handled
        );
        assert!(!overlay.session.raw_mode);

        assert_eq!(
            overlay.handle(&Action::Input('o'), &ui),
            OverlayOutcome::Dispatch(Action::ServeHtmlPreviewInBrowser)
        );
        assert_eq!(
            overlay.handle(&Action::OnenoteOpenWeb, &ui),
            OverlayOutcome::Dispatch(Action::ServeHtmlPreviewInBrowser)
        );

        assert_eq!(
            overlay.handle(&Action::Input('q'), &ui),
            OverlayOutcome::Close
        );
        assert_eq!(
            overlay.handle(&Action::CloseOverlay, &ui),
            OverlayOutcome::Close
        );
    }

    #[test]
    fn test_html_preview_static_zero_js_tab_focus_input_and_scrollbar() {
        let mut long_body = String::from(
            r#"<form action="/save"><input type="text" name="note" value="v1" /><button type="submit">Save</button></form>"#,
        );
        for i in 0..40 {
            long_body.push_str(&format!("<p>Line {i} of static HTML content.</p>"));
        }
        let mut ui = UiState::from_config(&AppConfig::default());
        let mut overlay = HtmlPreviewOverlay::new(Some("Static Doc".into()), long_body);
        assert!(
            !overlay.session.js_active,
            "static HTML must keep QuickJS at 0 MB idle"
        );

        let _ = render_overlay(&mut overlay, &mut ui, 90, 20);
        assert!(overlay.total_lines > overlay.content_rect.height as usize);

        overlay.handle(&Action::Tab, &ui);
        assert_eq!(overlay.session.focused_control, Some(0));
        overlay.handle(&Action::Activate, &ui);
        assert!(overlay.accepts_text());
        overlay.handle(&Action::Input('!'), &ui);
        overlay.handle(&Action::Backspace, &ui);
        overlay.handle(&Action::Input('2'), &ui);
        overlay.handle(&Action::Activate, &ui);
        assert!(!overlay.accepts_text());

        overlay.handle(&Action::Tab, &ui);
        assert_eq!(overlay.session.focused_control, Some(1));
        let submit = overlay.handle(&Action::OnenoteToggleTodo(None), &ui);
        assert!(
            matches!(submit, OverlayOutcome::Dispatch(Action::ShowToast(ref s)) if s.contains("note=v12"))
        );

        overlay.handle(&Action::Input('j'), &ui);
        assert_eq!(overlay.session.scroll_y, 2);
        overlay.handle(&Action::ScrollBottom, &ui);
        let _ = render_overlay(&mut overlay, &mut ui, 90, 20);
        assert!(overlay.session.scroll_y > 0);
        overlay.handle(
            &Action::MouseScroll {
                delta: -3,
                column: 20,
                row: 10,
            },
            &ui,
        );
        overlay.handle(&Action::ScrollTop, &ui);
        assert_eq!(overlay.session.scroll_y, 0);
    }

    #[cfg(all(feature = "html-js", feature = "svg-graphics"))]
    #[test]
    fn test_html_preview_inline_svg_renders_halfblock_and_pixel_preserving_button_click() {
        let html = r##"
            <!DOCTYPE html>
            <html>
              <head><title>SVG + Button</title></head>
              <body>
                <p>Header before graphic</p>
                <svg width="80" height="40">
                  <rect width="80" height="40" fill="#e11d48"/>
                </svg>
                <p id="out">Init</p>
                <button onclick="document.getElementById('out').textContent = 'Clicked!'">Run Action</button>
              </body>
            </html>
        "##;

        let mut ui = UiState::from_config(&AppConfig::default());
        ui.graphics_caps = img_preview::TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Halfblock,
            cell_px: (8, 16),
            cell_px_exact: true,
        };
        let mut overlay = HtmlPreviewOverlay::new(None, html.to_string());
        let mut terminal = Terminal::new(TestBackend::new(100, 32)).unwrap();
        let mut hitmap = HitMap::new();
        terminal
            .draw(|frame| {
                ui.pending_pixel_graphics.clear();
                overlay.draw(frame, frame.area(), &mut ui, &mut hitmap);
            })
            .unwrap();

        let html_theme = ui.theme.to_html_theme();
        let width = overlay.content_rect.width;
        let (graphic_slot, btn_ctrl) = {
            let r = overlay.session.render(width, &html_theme, false);
            assert_eq!(r.graphics.len(), 1, "expected 1 inline SVG graphic");
            assert_eq!(r.controls.len(), 1, "expected 1 button control below SVG");
            let g = &r.graphics[0];
            ((g.line_start, g.line_count), r.controls[0].clone())
        };
        assert!(
            btn_ctrl.line >= graphic_slot.0 + graphic_slot.1,
            "button should sit below the graphic slot"
        );

        let buf = terminal.backend().buffer();
        let slot_has_halfblock =
            (graphic_slot.0..graphic_slot.0 + graphic_slot.1).any(|line_idx| {
                let y = overlay.content_rect.y + line_idx as u16;
                (overlay.content_rect.x..overlay.content_rect.right())
                    .any(|x| buf[(x, y)].symbol() == "▀")
            });
        assert!(
            slot_has_halfblock,
            "expected halfblock '▀' inside reserved graphic slot {:?}",
            graphic_slot
        );
        assert!(ui.pending_pixel_graphics.is_empty());

        let click_col = overlay.content_rect.x + btn_ctrl.col_start + 1;
        let click_row = overlay.content_rect.y + btn_ctrl.line as u16;
        assert_eq!(
            overlay.handle_click(click_col, click_row, &ui),
            OverlayOutcome::Handled
        );
        let (_, screen_after) = render_overlay(&mut overlay, &mut ui, 100, 32);
        assert!(
            screen_after.contains("Clicked!"),
            "expected button click below SVG to mutate DOM to 'Clicked!', got:\n{screen_after}"
        );

        ui.graphics_caps = img_preview::TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Kitty,
            cell_px: (8, 16),
            cell_px_exact: true,
        };
        let mut covered_cell_skipped = false;
        terminal
            .draw(|frame| {
                ui.pending_pixel_graphics.clear();
                hitmap.clear();
                overlay.draw(frame, frame.area(), &mut ui, &mut hitmap);
                if let Some(pg) = ui.pending_pixel_graphics.first() {
                    covered_cell_skipped = frame.buffer_mut()[(pg.rect.x, pg.rect.y)].diff_option
                        == ratatui::buffer::CellDiffOption::Skip;
                }
            })
            .unwrap();
        assert_eq!(
            ui.pending_pixel_graphics.len(),
            1,
            "expected 1 pending pixel graphic for Kitty"
        );
        let pg = &ui.pending_pixel_graphics[0];
        assert!(pg.cache_key.starts_with("html:"));
        assert!(pg
            .preencoded_payload
            .as_deref()
            .is_some_and(|p| p.contains("\x1b_G")));
        assert!(
            covered_cell_skipped,
            "expected covered pixel graphic cell to be marked skip=true in frame buffer"
        );
    }
}
