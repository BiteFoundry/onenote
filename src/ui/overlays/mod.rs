//! Overlay stack & HelpOverlay (`?`) for standalone Microsoft OneNote TUI.

pub mod attachments;
pub mod command_palette;
pub mod confirm;
pub mod context_menu;
pub mod file_picker;
pub mod html_preview;
pub mod image_preview;
pub mod links;
pub mod onenote_form;
pub mod path_input;
pub mod search;
pub mod settings;

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
    Frame,
};

use crate::ui::{
    action::Action,
    app::{AppState, UiState},
    hitmap::{HitMap, HitTarget},
    overlays::{
        attachments::AttachmentsState, command_palette::CommandPalette, confirm::ConfirmDialog,
        context_menu::ContextMenu, file_picker::FilePickerOverlay,
        html_preview::HtmlPreviewOverlay, image_preview::ImagePreviewOverlay,
        links::LinkExtractorOverlay, onenote_form::OnenoteFormOverlay, path_input::PathInputState,
        search::SearchOverlay, settings::SettingsState,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    ContextMenu,
    CommandPalette,
    Settings,
    Search,
    Attachments,
    PathInput,
    FilePicker,
    Links,
    OnenoteForm,
    ImagePreview,
    HtmlPreview,
    ThemePicker,
    Help,
    Confirm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayOutcome {
    Handled,
    Close,
    Dispatch(Action),
    CloseAndDispatch(Action),
    NotHandled,
}

#[derive(Debug)]
pub enum Overlay {
    ContextMenu(ContextMenu),
    CommandPalette(CommandPalette),
    Settings(SettingsState),
    Search(SearchOverlay),
    Attachments(AttachmentsState),
    PathInput(PathInputState),
    FilePicker(FilePickerOverlay),
    Links(LinkExtractorOverlay),
    OnenoteForm(Box<OnenoteFormOverlay>),
    ImagePreview(ImagePreviewOverlay),
    HtmlPreview(Box<HtmlPreviewOverlay>),
    ThemePicker(Box<bitefoundry_theme::ThemePickerState>),
    Help(HelpOverlay),
    Confirm(ConfirmDialog),
}

impl Overlay {
    pub fn kind(&self) -> OverlayKind {
        match self {
            Overlay::ContextMenu(_) => OverlayKind::ContextMenu,
            Overlay::CommandPalette(_) => OverlayKind::CommandPalette,
            Overlay::Settings(_) => OverlayKind::Settings,
            Overlay::Search(_) => OverlayKind::Search,
            Overlay::Attachments(_) => OverlayKind::Attachments,
            Overlay::PathInput(_) => OverlayKind::PathInput,
            Overlay::FilePicker(_) => OverlayKind::FilePicker,
            Overlay::Links(_) => OverlayKind::Links,
            Overlay::OnenoteForm(_) => OverlayKind::OnenoteForm,
            Overlay::ImagePreview(_) => OverlayKind::ImagePreview,
            Overlay::HtmlPreview(_) => OverlayKind::HtmlPreview,
            Overlay::ThemePicker(_) => OverlayKind::ThemePicker,
            Overlay::Help(_) => OverlayKind::Help,
            Overlay::Confirm(_) => OverlayKind::Confirm,
        }
    }

    pub fn accepts_text(&self) -> bool {
        match self {
            Overlay::Search(_)
            | Overlay::CommandPalette(_)
            | Overlay::PathInput(_)
            | Overlay::FilePicker(_)
            | Overlay::ThemePicker(_) => true,
            Overlay::OnenoteForm(form) => form.accepts_text(),
            Overlay::HtmlPreview(html) => html.accepts_text(),
            _ => false,
        }
    }

    pub fn context_menu(menu: ContextMenu) -> Self {
        Overlay::ContextMenu(menu)
    }

    pub fn command_palette() -> Self {
        Overlay::CommandPalette(CommandPalette::new())
    }

    pub fn settings() -> Self {
        Overlay::Settings(SettingsState::default())
    }

    pub fn search() -> Self {
        Overlay::Search(SearchOverlay::default())
    }

    pub fn search_with_query(query: String) -> Self {
        Overlay::Search(SearchOverlay::with_query(query))
    }

    pub fn attachments() -> Self {
        Overlay::Attachments(AttachmentsState::default())
    }

    pub fn path_input() -> Self {
        Overlay::PathInput(PathInputState::new())
    }

    pub fn file_picker() -> Self {
        Overlay::FilePicker(FilePickerOverlay::new())
    }

    pub fn links(overlay: LinkExtractorOverlay) -> Self {
        Overlay::Links(overlay)
    }

    pub fn onenote_form(form: OnenoteFormOverlay) -> Self {
        Overlay::OnenoteForm(Box::new(form))
    }

    pub fn theme_picker(state: bitefoundry_theme::ThemePickerState) -> Self {
        Overlay::ThemePicker(Box::new(state))
    }

    pub fn help() -> Self {
        Overlay::Help(HelpOverlay::default())
    }

    pub fn confirm(message: impl Into<String>, on_confirm: Option<Action>) -> Self {
        Overlay::Confirm(ConfirmDialog::new(message, on_confirm))
    }

    pub fn confirm_with_spec(
        spec: bitefoundry_tui_chrome::ConfirmSpec,
        on_confirm: Option<Action>,
    ) -> Self {
        Overlay::Confirm(ConfirmDialog::from_spec(spec, on_confirm))
    }

    pub fn confirm_destructive(
        title: impl Into<String>,
        summary: impl Into<String>,
        blast_radius: Vec<(String, String)>,
        on_confirm: Option<Action>,
    ) -> Self {
        Overlay::Confirm(ConfirmDialog::destructive(
            title,
            summary,
            blast_radius,
            on_confirm,
        ))
    }

    pub fn handle(&mut self, action: &Action, app: &AppState, ui: &UiState) -> OverlayOutcome {
        match self {
            Overlay::ContextMenu(menu) => match action {
                Action::MoveUp => {
                    menu.prev();
                    OverlayOutcome::Handled
                }
                Action::MoveDown => {
                    menu.next();
                    OverlayOutcome::Handled
                }
                Action::Activate => menu.activate(),
                Action::CloseOverlay => OverlayOutcome::Close,
                Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
                _ => OverlayOutcome::Handled,
            },
            Overlay::CommandPalette(palette) => match action {
                Action::Tab => palette.handle(&Action::MoveDown, app, ui),
                Action::PrevFocus => palette.handle(&Action::MoveUp, app, ui),
                other => palette.handle(other, app, ui),
            },
            Overlay::Settings(settings) => match action {
                Action::Tab => settings.handle(&Action::MoveDown, app),
                Action::PrevFocus => settings.handle(&Action::MoveUp, app),
                other => settings.handle(other, app),
            },
            Overlay::Search(search) => search.handle(action, app),
            Overlay::Attachments(tray) => {
                let detail = app
                    .active_page_key
                    .as_ref()
                    .and_then(|k| app.page_details.get(k));
                tray.handle(action, detail)
            }
            Overlay::PathInput(input) => input.handle(action),
            Overlay::FilePicker(picker) => picker.handle(action),
            Overlay::Links(links) => links.handle(action),
            Overlay::OnenoteForm(form) => form.handle(action),
            Overlay::ImagePreview(preview) => preview.handle(action),
            Overlay::HtmlPreview(html) => html.handle(action, ui),
            Overlay::ThemePicker(picker) => match action {
                Action::MoveUp | Action::CursorUp => {
                    if let Some(entry) = picker.move_up() {
                        OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                            entry.tokens.clone(),
                        )))
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::MoveDown | Action::CursorDown => {
                    if let Some(entry) = picker.move_down() {
                        OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                            entry.tokens.clone(),
                        )))
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::PageUp => {
                    if let Some(entry) = picker.page_up(8) {
                        OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                            entry.tokens.clone(),
                        )))
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::PageDown => {
                    if let Some(entry) = picker.page_down(8) {
                        OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                            entry.tokens.clone(),
                        )))
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::Input('k') if !picker.filter_active => {
                    if let Some(entry) = picker.move_up() {
                        OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                            entry.tokens.clone(),
                        )))
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::Input('j') if !picker.filter_active => {
                    if let Some(entry) = picker.move_down() {
                        OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                            entry.tokens.clone(),
                        )))
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::Input('/') if !picker.filter_active => {
                    picker.filter_active = true;
                    OverlayOutcome::Handled
                }
                Action::Input(ch) if picker.filter_active => {
                    if let Some(entry) = picker.push_filter_char(*ch) {
                        OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                            entry.tokens.clone(),
                        )))
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::Paste(text) if picker.filter_active => {
                    for ch in text.chars().filter(|c| !matches!(c, '\r' | '\n')) {
                        let _ = picker.push_filter_char(ch);
                    }
                    if let Some(entry) = picker.selected_entry() {
                        OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                            entry.tokens.clone(),
                        )))
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::Backspace if picker.filter_active || !picker.query.is_empty() => {
                    if let Some(entry) = picker.pop_filter_char() {
                        OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                            entry.tokens.clone(),
                        )))
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::Activate | Action::OverlaySubmit => {
                    if let Some(entry) = picker.confirm() {
                        OverlayOutcome::CloseAndDispatch(Action::ApplyTheme {
                            id: entry.id.clone(),
                            label: entry.label.clone(),
                            tokens: Box::new(entry.tokens.clone()),
                        })
                    } else {
                        OverlayOutcome::Handled
                    }
                }
                Action::CloseOverlay => {
                    if picker.filter_active || !picker.query.is_empty() {
                        if let Some(entry) = picker.clear_filter() {
                            OverlayOutcome::Dispatch(Action::PreviewThemeTokens(Box::new(
                                entry.tokens.clone(),
                            )))
                        } else {
                            OverlayOutcome::Handled
                        }
                    } else {
                        let fallback = picker
                            .original_entry()
                            .map(|entry| Box::new(entry.tokens.clone()));
                        OverlayOutcome::CloseAndDispatch(Action::RevertThemePreview(fallback))
                    }
                }
                Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
                _ => OverlayOutcome::Handled,
            },
            Overlay::Help(help) => match action {
                Action::CloseOverlay | Action::Activate | Action::Input('q') => {
                    OverlayOutcome::Close
                }
                Action::MoveUp | Action::CursorUp => {
                    help.scroll_y = help.scroll_y.saturating_sub(2);
                    OverlayOutcome::Handled
                }
                Action::MoveDown | Action::CursorDown => {
                    help.scroll_y = help.scroll_y.saturating_add(2);
                    OverlayOutcome::Handled
                }
                Action::PageUp => {
                    help.scroll_y = help.scroll_y.saturating_sub(8);
                    OverlayOutcome::Handled
                }
                Action::PageDown => {
                    help.scroll_y = help.scroll_y.saturating_add(8);
                    OverlayOutcome::Handled
                }
                Action::ScrollTop => {
                    help.scroll_y = 0;
                    OverlayOutcome::Handled
                }
                Action::ScrollBottom => {
                    help.scroll_y = u16::MAX;
                    OverlayOutcome::Handled
                }
                Action::MouseScroll { delta, .. } => {
                    if *delta < 0 {
                        help.scroll_y = help.scroll_y.saturating_sub(delta.unsigned_abs() as u16);
                    } else {
                        help.scroll_y = help.scroll_y.saturating_add(*delta as u16);
                    }
                    OverlayOutcome::Handled
                }
                Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
                _ => OverlayOutcome::Handled,
            },
            Overlay::Confirm(dialog) => dialog.handle(action),
        }
    }

    pub fn select(&mut self, index: usize) {
        match self {
            Overlay::ContextMenu(menu) => menu.select(index),
            Overlay::CommandPalette(palette) => palette.select(index),
            Overlay::Settings(settings) => settings.select(index),
            Overlay::Search(search) => search.select(index),
            Overlay::Attachments(tray) => tray.select(index),
            Overlay::FilePicker(picker) => picker.select(index),
            Overlay::Links(links) => links.select(index),
            Overlay::OnenoteForm(form) => form.select(index),
            Overlay::ImagePreview(_)
            | Overlay::HtmlPreview(_)
            | Overlay::ThemePicker(_)
            | Overlay::PathInput(_)
            | Overlay::Help(_)
            | Overlay::Confirm(_) => {}
        }
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        app: &AppState,
        ui: &mut UiState,
        hitmap: &mut HitMap,
    ) {
        match self {
            Overlay::ContextMenu(menu) => menu.draw(frame, area, ui, hitmap),
            Overlay::CommandPalette(palette) => palette.draw(frame, area, app, ui, hitmap),
            Overlay::Settings(settings) => settings.draw(frame, area, app, ui, hitmap),
            Overlay::Search(search) => search.draw(frame, area, app, ui, hitmap),
            Overlay::Attachments(tray) => {
                let detail = app
                    .active_page_key
                    .as_ref()
                    .and_then(|k| app.page_details.get(k));
                tray.draw(frame, area, detail, ui, hitmap)
            }
            Overlay::PathInput(input) => input.draw(frame, area, ui, hitmap),
            Overlay::FilePicker(picker) => picker.draw(frame, area, ui, hitmap),
            Overlay::Links(links) => links.draw(frame, area, ui, hitmap),
            Overlay::OnenoteForm(form) => form.draw(frame, area, ui, hitmap),
            Overlay::ImagePreview(preview) => preview.draw(frame, area, app, ui, hitmap),
            Overlay::HtmlPreview(html) => html.draw(frame, area, ui, hitmap),
            Overlay::ThemePicker(picker) => {
                hitmap.add(area, HitTarget::OverlayBackdrop);
                let tokens = ui.theme.to_tokens();
                let layout = bitefoundry_theme::draw_theme_picker_layout(
                    frame,
                    area,
                    picker,
                    &tokens,
                    ui.theme_picker_hover,
                );
                if layout.modal_area.width > 0 && layout.modal_area.height > 0 {
                    hitmap.add(layout.modal_area, HitTarget::OverlayBody);
                    ui.modal_body_rect = layout.modal_area;
                }
                ui.theme_picker_layout = layout;
            }
            Overlay::Help(help) => {
                help.draw(frame, area, ui, hitmap);
                if let Some(r) = hitmap.region_of(HitTarget::OverlayBody) {
                    ui.modal_body_rect = r;
                }
            }
            Overlay::Confirm(dialog) => dialog.draw(frame, area, ui, hitmap),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct HelpOverlay {
    pub scroll_y: u16,
}

impl HelpOverlay {
    pub fn draw(&mut self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        let theme = &ui.theme;
        hitmap.add(area, HitTarget::OverlayBackdrop);
        let rect = centered_rect(
            area,
            area.width.saturating_sub(6).min(102),
            area.height.saturating_sub(3).min(28),
        );
        bitefoundry_tui_chrome::clear_box_area(frame.buffer_mut(), rect);
        hitmap.add(rect, HitTarget::OverlayBody);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::default().bg(theme.bg_elevated).fg(theme.fg))
            .title(Line::from(Span::styled(
                " Microsoft OneNote TUI · Keyboard Shortcuts · Esc Close ",
                theme.title(true),
            )))
            .border_style(theme.border_style(true));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let groups = crate::ui::action::ONENOTE_ACTIONS.help_groups();
        let build_group_lines = |slice: &[(
            &'static str,
            Vec<
                &'static bitefoundry_tui_chrome::ActionDescriptor<
                    crate::ui::action::OnenoteActionId,
                    crate::ui::action::OnenoteActionScope,
                >,
            >,
        )],
                                 col_width: usize|
         -> Vec<Line<'static>> {
            let key_cap_w = if col_width >= 48 { 15usize } else { 12usize };
            let mut out: Vec<Line<'static>> = Vec::new();
            for (g_idx, (title, entries)) in slice.iter().enumerate() {
                if g_idx > 0 {
                    out.push(Line::default());
                }
                out.push(Line::from(Span::styled(
                    format!(" {title}"),
                    theme.title(true),
                )));
                for action in entries {
                    if action.keys.is_empty() {
                        continue;
                    }
                    let key_str = action.keys.join(" ");
                    let key_col = crate::ui::chrome::truncate_width(&key_str, key_cap_w);
                    let pad = (key_cap_w + 1)
                        .saturating_sub(unicode_width::UnicodeWidthStr::width(key_col.as_str()));
                    let desc_budget = col_width.saturating_sub(key_cap_w + 4).max(8);
                    let desc = crate::ui::chrome::truncate_width(action.label, desc_budget);
                    out.push(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(key_col, theme.accent_style()),
                        Span::raw(" ".repeat(pad)),
                        Span::styled(desc, Style::default().fg(theme.fg)),
                    ]));
                }
            }
            out
        };

        if inner.width >= 76 && groups.len() >= 2 {
            let columns = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(inner);
            let split_at = groups.len().div_ceil(2).min(groups.len());
            let left_lines = build_group_lines(&groups[..split_at], columns[0].width as usize);
            let right_lines = build_group_lines(&groups[split_at..], columns[1].width as usize);
            let max_len = left_lines.len().max(right_lines.len());
            let max_scroll = max_len.saturating_sub(inner.height as usize) as u16;
            self.scroll_y = self.scroll_y.min(max_scroll);
            frame.render_widget(
                Paragraph::new(left_lines).scroll((self.scroll_y, 0)),
                columns[0],
            );
            frame.render_widget(
                Paragraph::new(right_lines).scroll((self.scroll_y, 0)),
                columns[1],
            );
        } else {
            let lines = build_group_lines(&groups, inner.width as usize);
            let max_scroll = lines.len().saturating_sub(inner.height as usize) as u16;
            self.scroll_y = self.scroll_y.min(max_scroll);
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll_y, 0)),
                inner,
            );
        }
    }
}

pub fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(area.height.saturating_sub(h) / 2),
            Constraint::Length(h),
            Constraint::Min(0),
        ])
        .split(area);
    let horiz = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(area.width.saturating_sub(w) / 2),
            Constraint::Length(w),
            Constraint::Min(0),
        ])
        .split(vert[1]);
    horiz[1]
}
