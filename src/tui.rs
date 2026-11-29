//! TUI entry shell: terminal raw mode, mouse capture, keyboard enhancement, event loop, external editor.

use std::borrow::Cow;
use std::io::{self, BufWriter, Stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
#[cfg(not(windows))]
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::event::{
    DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture,
    Event as CrosstermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    KeyboardEnhancementFlags, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement, BeginSynchronizedUpdate,
    EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::{execute, queue};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use tokio::sync::{mpsc, watch};

use crate::auth::AuthManager;
use crate::config::{AppConfig, ImageProtocolPreference, Persona};
use crate::graph::GraphClient;
use crate::img_preview::{self, ActivePixelGraphic, TerminalGraphicsCaps, TerminalImageProtocol};
use crate::models::CoreEvent;
use crate::storage::Storage;
use crate::sync::{self, FocusTarget, SyncCommand, SyncController};
use crate::ui::{
    self, action,
    action::Action,
    app::{AppState, UiMsg, UiState},
    composer, event,
    overlays::Overlay,
};

static KITTY_USED_GLOBAL: AtomicBool = AtomicBool::new(false);

/// VT DECSET sequences for X10 + button-motion + any-event hover (`?1003h`) + SGR mouse reporting.
/// `crossterm 0.28` skips ANSI mouse codes on Windows, so writing these explicitly
/// ensures ConPTY / Windows Terminal / xterm.js report mouse wheel, drag, and hover events cleanly.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const VT_ENABLE_FOCUS: &str = "\x1b[?1004h";
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const VT_DISABLE_FOCUS: &str = "\x1b[?1004l";

pub(crate) fn write_vt_mouse_enable(w: &mut impl io::Write) -> io::Result<()> {
    bitefoundry_tui_mouse::write_enable_mouse_any(w)
}

pub(crate) fn write_vt_mouse_disable(w: &mut impl io::Write) -> io::Result<()> {
    bitefoundry_tui_mouse::write_disable_mouse(w)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn write_vt_focus_enable(w: &mut impl io::Write) -> io::Result<()> {
    w.write_all(VT_ENABLE_FOCUS.as_bytes())?;
    w.flush()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn write_vt_focus_disable(w: &mut impl io::Write) -> io::Result<()> {
    w.write_all(VT_DISABLE_FOCUS.as_bytes())?;
    w.flush()
}

#[cfg(windows)]
mod win_console {
    use std::ptr::null_mut;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;
    const INVALID_HANDLE_VALUE: isize = -1;
    const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;

    const ENABLE_WINDOW_INPUT: u32 = 0x0008;
    const ENABLE_MOUSE_INPUT: u32 = 0x0010;
    const ENABLE_QUICK_EDIT_MODE: u32 = 0x0040;
    pub const ENABLE_EXTENDED_FLAGS: u32 = 0x0080;

    /// Raw-mode + ConPTY mouse capture console input mode (`0x0098`):
    /// enables `ENABLE_WINDOW_INPUT | ENABLE_MOUSE_INPUT | ENABLE_EXTENDED_FLAGS`,
    /// explicitly clearing `ENABLE_QUICK_EDIT_MODE`, `ENABLE_VIRTUAL_TERMINAL_INPUT`,
    /// `ENABLE_LINE_INPUT`, `ENABLE_ECHO_INPUT`, and `ENABLE_PROCESSED_INPUT`.
    pub const TUI_MOUSE_CAPTURE_MODE: u32 =
        ENABLE_WINDOW_INPUT | ENABLE_MOUSE_INPUT | ENABLE_EXTENDED_FLAGS;

    /// Raw-mode console input mode when mouse capture is toggled OFF (`Alt+M`, `0x00C8`):
    /// enables `ENABLE_WINDOW_INPUT | ENABLE_QUICK_EDIT_MODE | ENABLE_EXTENDED_FLAGS`
    /// and clears `ENABLE_MOUSE_INPUT` so native terminal text selection works while raw
    /// keyboard shortcuts (including `Alt+M` to restore) continue working.
    pub const TUI_MOUSE_DISABLED_QUICK_EDIT_MODE: u32 =
        ENABLE_WINDOW_INPUT | ENABLE_QUICK_EDIT_MODE | ENABLE_EXTENDED_FLAGS;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *mut std::ffi::c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: isize,
        ) -> isize;
        fn CloseHandle(h_object: isize) -> i32;
        fn GetStdHandle(n_std_handle: u32) -> isize;
        fn GetConsoleMode(h_console_handle: isize, lp_mode: *mut u32) -> i32;
        fn SetConsoleMode(h_console_handle: isize, dw_mode: u32) -> i32;
    }

    fn with_conin_handle<T>(f: impl FnOnce(isize) -> Option<T>) -> Option<T> {
        const CONIN_WIDE: [u16; 7] = [
            b'C' as u16,
            b'O' as u16,
            b'N' as u16,
            b'I' as u16,
            b'N' as u16,
            b'$' as u16,
            0,
        ];
        let conin = unsafe {
            CreateFileW(
                CONIN_WIDE.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null_mut(),
                OPEN_EXISTING,
                0,
                0,
            )
        };
        if conin != 0 && conin != INVALID_HANDLE_VALUE {
            let res = f(conin);
            unsafe {
                CloseHandle(conin);
            }
            return res;
        }
        let std_in = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if std_in != 0 && std_in != INVALID_HANDLE_VALUE {
            f(std_in)
        } else {
            None
        }
    }

    pub fn snapshot_console_mode() -> Option<u32> {
        with_conin_handle(|h| {
            let mut mode = 0u32;
            if unsafe { GetConsoleMode(h, &mut mode) } != 0 {
                Some(mode)
            } else {
                None
            }
        })
    }

    pub fn enforce_windows_mouse_capture() {
        let _ = with_conin_handle(|h| {
            unsafe {
                SetConsoleMode(h, TUI_MOUSE_CAPTURE_MODE);
            }
            Some(())
        });
    }

    pub fn enable_windows_quick_edit() {
        let _ = with_conin_handle(|h| {
            unsafe {
                SetConsoleMode(h, TUI_MOUSE_DISABLED_QUICK_EDIT_MODE);
            }
            Some(())
        });
    }

    pub fn restore_console_mode(orig_mode: Option<u32>) {
        if let Some(mode) = orig_mode {
            let _ = with_conin_handle(|h| {
                unsafe {
                    SetConsoleMode(h, mode | ENABLE_EXTENDED_FLAGS);
                }
                Some(())
            });
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PixelReconcilePlan {
    erase_and_redraw: bool,
    erase_in_place_only: bool,
    delete_kitty: bool,
    erase_rects: Vec<Rect>,
    emit_desired: bool,
}

#[derive(Debug, Default)]
struct PixelLayerTracker {
    active: Vec<ActivePixelGraphic>,
    last_term_size: (u16, u16),
}

impl PixelLayerTracker {
    fn clear(&mut self) {
        self.active.clear();
    }

    fn plan_transition(
        &self,
        desired: &[ActivePixelGraphic],
        term_size: (u16, u16),
        kitty_used: bool,
    ) -> PixelReconcilePlan {
        let term_resized = self.last_term_size != term_size;
        if self.active.as_slice() == desired && !term_resized {
            return PixelReconcilePlan {
                erase_and_redraw: false,
                erase_in_place_only: false,
                delete_kitty: false,
                erase_rects: Vec::new(),
                emit_desired: false,
            };
        }

        // Fast path for Sixel viewport scroll on the exact same rect & base image:
        // erase only the previous rect in place (no full `terminal.clear()` flicker).
        let sixel_crop_only_update = !term_resized
            && self.active.len() == 1
            && desired.len() == 1
            && self.active[0].protocol == TerminalImageProtocol::Sixel
            && desired[0].protocol == TerminalImageProtocol::Sixel
            && self.active[0].rect == desired[0].rect
            && {
                let (prev_base, _) = parse_pixel_key(&self.active[0].cache_key);
                let (next_base, _) = parse_pixel_key(&desired[0].cache_key);
                prev_base == next_base
            };

        let erase_rects = self
            .active
            .iter()
            .map(|prev| {
                Rect::new(
                    prev.rect.x,
                    prev.rect.y,
                    prev.rect.width.max(prev.cols),
                    prev.rect.height.max(prev.rows),
                )
            })
            .collect();

        if sixel_crop_only_update {
            return PixelReconcilePlan {
                erase_and_redraw: false,
                erase_in_place_only: true,
                delete_kitty: false,
                erase_rects,
                emit_desired: true,
            };
        }

        let had_active = !self.active.is_empty();
        let delete_kitty = had_active
            && (kitty_used
                || self
                    .active
                    .iter()
                    .any(|g| g.protocol == TerminalImageProtocol::Kitty));

        PixelReconcilePlan {
            erase_and_redraw: had_active,
            erase_in_place_only: false,
            delete_kitty,
            erase_rects,
            emit_desired: !desired.is_empty(),
        }
    }

    fn commit(&mut self, desired: Vec<ActivePixelGraphic>, term_size: (u16, u16)) {
        self.active = desired;
        self.last_term_size = term_size;
    }
}

/// Overlay Z-order guard: allows modal pixel graphics only when `ImagePreview` or `HtmlPreview`
/// is the top-most overlay, and blocks all pixel graphics whenever another modal sits on top.
fn pixel_graphics_allowed_for_overlays(overlays: &[Overlay], cache_key: &str) -> bool {
    if overlays.is_empty() {
        !cache_key.starts_with("hd:") && !cache_key.starts_with("html:")
    } else if matches!(overlays.last(), Some(Overlay::ImagePreview(_))) {
        !cache_key.starts_with("inline:") && !cache_key.starts_with("html:")
    } else if matches!(overlays.last(), Some(Overlay::HtmlPreview(_))) {
        cache_key.starts_with("html:")
    } else {
        false
    }
}

fn parse_pixel_key(key: &str) -> (&str, Option<(u16, u16, u16, u16)>) {
    if let Some((base, crop_str)) = key.rsplit_once("#crop:") {
        let mut parts = crop_str.split(',');
        if let (Some(sx), Some(sy), Some(vw), Some(vh), None) = (
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next().and_then(|s| s.parse::<u16>().ok()),
            parts.next(),
        ) {
            return (base, Some((sx, sy, vw, vh)));
        }
    }
    (key, None)
}

struct TerminalGuard {
    keyboard_enhanced: bool,
    kitty_used: bool,
    pixel_tracker: PixelLayerTracker,
    #[cfg(windows)]
    orig_conin_mode: Option<u32>,
}

type TuiTerminal = Terminal<CrosstermBackend<BufWriter<Stdout>>>;

impl TerminalGuard {
    fn enter(
        image_protocol: ImageProtocolPreference,
    ) -> Result<(Self, TuiTerminal, TerminalGraphicsCaps)> {
        #[cfg(windows)]
        let orig_conin_mode = win_console::snapshot_console_mode();

        enable_raw_mode()?;
        // Probe graphics & cell pixel dimensions while raw mode is active, BEFORE entering
        // alternate screen / mouse capture so Windows VT probe never clobbers ConPTY mouse mode.
        let graphics_caps = img_preview::probe_terminal_graphics_caps(image_protocol);

        let mut stdout = io::stdout();
        #[cfg(not(windows))]
        {
            execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableFocusChange,
                EnableBracketedPaste
            )?;
            write_vt_mouse_enable(&mut stdout)?;
        }
        #[cfg(windows)]
        {
            execute!(
                stdout,
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableFocusChange
            )?;
            write_vt_mouse_enable(&mut stdout)?;
            write_vt_focus_enable(&mut stdout)?;
        }

        let keyboard_enhanced = if supports_keyboard_enhancement().unwrap_or(false) {
            execute!(
                stdout,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
            )
            .is_ok()
        } else {
            false
        };

        #[cfg(windows)]
        {
            win_console::enforce_windows_mouse_capture();
            let _ = write_vt_mouse_enable(&mut stdout);
            let _ = write_vt_focus_enable(&mut stdout);
        }

        let backend = CrosstermBackend::new(BufWriter::with_capacity(64 * 1024, stdout));
        let mut terminal = Terminal::new(backend)?;
        terminal.hide_cursor()?;
        terminal.clear()?;

        Ok((
            Self {
                keyboard_enhanced,
                kitty_used: false,
                pixel_tracker: PixelLayerTracker::default(),
                #[cfg(windows)]
                orig_conin_mode,
            },
            terminal,
            graphics_caps,
        ))
    }

    fn restore(&self) {
        use std::io::Write;
        let mut stdout = io::stdout();
        if self.kitty_used || KITTY_USED_GLOBAL.load(Ordering::Relaxed) {
            let _ = stdout.write_all(img_preview::kitty_delete_preview_sequence().as_bytes());
            let _ = stdout.write_all(img_preview::kitty_delete_all_sequence().as_bytes());
            let _ = stdout.flush();
        }
        if self.keyboard_enhanced {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        #[cfg(not(windows))]
        {
            let _ = write_vt_mouse_disable(&mut stdout);
            let _ = execute!(
                stdout,
                DisableBracketedPaste,
                DisableFocusChange,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
        }
        #[cfg(windows)]
        {
            let _ = write_vt_focus_disable(&mut stdout);
            let _ = write_vt_mouse_disable(&mut stdout);
            let _ = execute!(
                stdout,
                DisableFocusChange,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
        }
        let _ = disable_raw_mode();
        #[cfg(windows)]
        win_console::restore_console_mode(self.orig_conin_mode);
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn install_panic_hook(keyboard_enhanced: bool, orig_conin_mode: Option<u32>) {
    #[cfg(not(windows))]
    let _ = orig_conin_mode;
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let mut stdout = io::stdout();
        if KITTY_USED_GLOBAL.load(Ordering::Relaxed) {
            let _ = stdout.write_all(img_preview::kitty_delete_preview_sequence().as_bytes());
            let _ = stdout.write_all(img_preview::kitty_delete_all_sequence().as_bytes());
            let _ = stdout.flush();
        }
        if keyboard_enhanced {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        #[cfg(not(windows))]
        {
            let _ = write_vt_mouse_disable(&mut stdout);
            let _ = execute!(
                stdout,
                DisableBracketedPaste,
                DisableFocusChange,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
        }
        #[cfg(windows)]
        {
            let _ = write_vt_focus_disable(&mut stdout);
            let _ = write_vt_mouse_disable(&mut stdout);
            let _ = execute!(
                stdout,
                DisableFocusChange,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
        }
        let _ = disable_raw_mode();
        #[cfg(windows)]
        win_console::restore_console_mode(orig_conin_mode);
        prev(info);
    }));
}

const MAX_COALESCED_EVENTS: usize = 64;
const ACTIVITY_THROTTLE: Duration = Duration::from_secs(5);
const PASTE_BURST_POLL: Duration = Duration::from_millis(2);
const MAX_PASTE_BURST_EVENTS: usize = 4096;
const EVENT_READER_POLL: Duration = Duration::from_millis(25);

enum ReaderMsg {
    Event(CrosstermEvent),
    Eof,
}

/// Lock-free terminal event reader backed by a dedicated OS thread and Tokio unbounded channel.
///
/// Avoids `crossterm::event::EventStream::next().now_or_never()`, which on `crossterm 0.28`
/// poisons `EventStream`'s background waker with `noop_waker` (causing up to 200ms timer-tick
/// input stalls) and blocks the main thread on `INTERNAL_EVENT_READER` on Windows until the next
/// console event arrives.
struct TerminalEventReader {
    rx: mpsc::UnboundedReceiver<ReaderMsg>,
    tx: mpsc::UnboundedSender<ReaderMsg>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl TerminalEventReader {
    fn start() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let mut reader = Self {
            rx,
            tx,
            stop,
            handle: None,
        };
        reader.resume();
        reader
    }

    #[cfg(test)]
    fn from_channel(
        tx: mpsc::UnboundedSender<ReaderMsg>,
        rx: mpsc::UnboundedReceiver<ReaderMsg>,
    ) -> Self {
        Self {
            rx,
            tx,
            stop: Arc::new(AtomicBool::new(true)),
            handle: None,
        }
    }

    fn resume(&mut self) {
        if self.handle.is_some() {
            return;
        }
        self.stop.store(false, Ordering::Release);
        let stop = self.stop.clone();
        let tx = self.tx.clone();
        self.handle = std::thread::Builder::new()
            .name("tui-event-reader".to_string())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    match crossterm::event::poll(EVENT_READER_POLL) {
                        Ok(true) => match crossterm::event::read() {
                            Ok(ev) => {
                                if tx.send(ReaderMsg::Event(ev)).is_err() {
                                    break;
                                }
                            }
                            Err(_) => {
                                let _ = tx.send(ReaderMsg::Eof);
                                break;
                            }
                        },
                        Ok(false) => continue,
                        Err(_) => {
                            let _ = tx.send(ReaderMsg::Eof);
                            break;
                        }
                    }
                }
            })
            .ok();
    }

    fn pause(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    async fn recv(&mut self) -> Option<CrosstermEvent> {
        match self.rx.recv().await {
            Some(ReaderMsg::Event(ev)) => Some(ev),
            Some(ReaderMsg::Eof) | None => None,
        }
    }

    fn try_recv(&mut self) -> std::result::Result<CrosstermEvent, mpsc::error::TryRecvError> {
        match self.rx.try_recv() {
            Ok(ReaderMsg::Event(ev)) => Ok(ev),
            Ok(ReaderMsg::Eof) => Err(mpsc::error::TryRecvError::Disconnected),
            Err(err) => Err(err),
        }
    }
}

impl Drop for TerminalEventReader {
    fn drop(&mut self) {
        self.pause();
    }
}

#[derive(Debug, Default)]
struct PasteBurstDetector {
    keys: Vec<KeyEvent>,
}

impl PasteBurstDetector {
    fn is_candidate_key(key: &KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        match key.code {
            KeyCode::Enter => key.modifiers == KeyModifiers::NONE,
            KeyCode::Char(ch) => {
                !ch.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            }
            _ => false,
        }
    }

    fn push(&mut self, key: KeyEvent) {
        self.keys.push(key);
    }

    fn len(&self) -> usize {
        self.keys.len()
    }

    fn into_paste_or_keys(mut self) -> std::result::Result<String, Vec<KeyEvent>> {
        let has_enter = self
            .keys
            .iter()
            .any(|k| k.code == KeyCode::Enter && k.modifiers == KeyModifiers::NONE);
        let has_char = self.keys.iter().any(|k| matches!(k.code, KeyCode::Char(_)));
        if self.keys.len() >= 2 && has_enter && has_char {
            let mut out = String::with_capacity(self.keys.len());
            for k in self.keys.drain(..) {
                match k.code {
                    KeyCode::Char(ch) => out.push(ch),
                    KeyCode::Enter => out.push('\n'),
                    _ => {}
                }
            }
            Ok(out)
        } else {
            Err(self.keys)
        }
    }
}

enum LoopStep {
    Continue,
    RedrawNow,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UiLayoutSnapshot {
    overlays_len: usize,
    top_overlay_kind: Option<ui::overlays::OverlayKind>,
    focus: ui::app::Focus,
    inline_editing: bool,
    inline_editor_scroll: usize,
    show_nav_rail: bool,
    nav_rail_width: Option<u16>,
    page_list_width: Option<u16>,
    page_list_scroll: Option<usize>,
    density: crate::config::DensityMode,
    onenote_scroll: usize,
    onenote_selected_block: usize,
    active_notebook_key: Option<String>,
    active_section_key: Option<String>,
    active_page_key: Option<String>,
    notebooks_len: usize,
    sections_len: usize,
    pages_len: usize,
}

impl UiLayoutSnapshot {
    fn capture(app: &AppState, ui: &UiState) -> Self {
        Self {
            overlays_len: ui.overlays.len(),
            top_overlay_kind: ui.overlays.last().map(ui::overlays::Overlay::kind),
            focus: ui.focus,
            inline_editing: ui.inline_editor.is_some(),
            inline_editor_scroll: ui.inline_editor.as_ref().map_or(0, |ed| ed.scroll_offset),
            show_nav_rail: ui.show_nav_rail,
            nav_rail_width: ui.nav_rail_width,
            page_list_width: ui.page_list_width,
            page_list_scroll: ui.page_list_scroll,
            density: ui.density,
            onenote_scroll: ui.onenote_scroll,
            onenote_selected_block: ui.onenote_selected_block,
            active_notebook_key: app.active_notebook_key.clone(),
            active_section_key: app.active_section_key.clone(),
            active_page_key: app.active_page_key.clone(),
            notebooks_len: app.notebooks.len(),
            sections_len: app.sections.len(),
            pages_len: app.pages.len(),
        }
    }
}

fn event_invalidates_hitmap(ev: &CrosstermEvent) -> bool {
    match ev {
        CrosstermEvent::Resize(_, _) => true,
        CrosstermEvent::Mouse(m) => matches!(
            m.kind,
            MouseEventKind::Down(_)
                | MouseEventKind::Up(_)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
        ),
        _ => false,
    }
}

fn apply_mouse_capture_state(enabled: bool) {
    let mut stdout = io::stdout();
    if enabled {
        #[cfg(not(windows))]
        {
            let _ = execute!(stdout, EnableMouseCapture);
            let _ = write_vt_mouse_enable(&mut stdout);
        }
        #[cfg(windows)]
        {
            let _ = execute!(stdout, EnableMouseCapture);
            win_console::enforce_windows_mouse_capture();
            let _ = write_vt_mouse_enable(&mut stdout);
        }
    } else {
        let _ = write_vt_mouse_disable(&mut stdout);
        let _ = execute!(stdout, DisableMouseCapture);
        #[cfg(windows)]
        win_console::enable_windows_quick_edit();
    }
}

fn flush_pending_terminal_side_effects(ui: &mut UiState) {
    use std::io::Write;
    if ui.mouse_capture_sync_needed {
        ui.mouse_capture_sync_needed = false;
        apply_mouse_capture_state(ui.hover.capture_enabled);
    }
    if let Some(seq) = ui.pending_osc52.take() {
        let mut stdout = io::stdout();
        let _ = stdout.write_all(seq.as_bytes());
        let _ = stdout.flush();
    }
}

async fn process_terminal_event_with_burst(
    first_ev: CrosstermEvent,
    events: &mut TerminalEventReader,
    app: &mut AppState,
    ui: &mut UiState,
    dirty: &mut bool,
    last_activity_sent: &mut Option<Instant>,
) -> LoopStep {
    let before = UiLayoutSnapshot::capture(app, ui);
    let hitmap_sensitive = event_invalidates_hitmap(&first_ev);
    let CrosstermEvent::Key(first_key) = first_ev else {
        let step = handle_terminal_event(first_ev, events, app, ui, dirty, last_activity_sent);
        if matches!(step, LoopStep::Quit) {
            return LoopStep::Quit;
        }
        let after = UiLayoutSnapshot::capture(app, ui);
        return if hitmap_sensitive || before != after {
            LoopStep::RedrawNow
        } else {
            LoopStep::Continue
        };
    };
    if !ui.accepts_text_input() || !PasteBurstDetector::is_candidate_key(&first_key) {
        let step = handle_terminal_event(
            CrosstermEvent::Key(first_key),
            events,
            app,
            ui,
            dirty,
            last_activity_sent,
        );
        if matches!(step, LoopStep::Quit) {
            return LoopStep::Quit;
        }
        let after = UiLayoutSnapshot::capture(app, ui);
        return if before != after {
            LoopStep::RedrawNow
        } else {
            LoopStep::Continue
        };
    }

    let mut detector = PasteBurstDetector::default();
    detector.push(first_key);
    let mut trailing_event: Option<CrosstermEvent> = None;
    let mut stream_ended = false;

    while detector.len() < MAX_PASTE_BURST_EVENTS {
        let has_enter = detector
            .keys
            .iter()
            .any(|k| k.code == KeyCode::Enter && k.modifiers == KeyModifiers::NONE);
        let next_ev = match events.try_recv() {
            Ok(ev) => Some(ev),
            Err(mpsc::error::TryRecvError::Disconnected) => {
                stream_ended = true;
                break;
            }
            Err(mpsc::error::TryRecvError::Empty) => {
                // Only wait briefly after Enter when Enter would otherwise submit an overlay form.
                // In the direct inline canvas editor, Enter always inserts a newline, so return immediately.
                let wait_after_enter =
                    has_enter && (ui.inline_editor.is_none() || !ui.overlays.is_empty());
                if !wait_after_enter {
                    break;
                }
                match tokio::time::timeout(PASTE_BURST_POLL, events.recv()).await {
                    Ok(Some(ev)) => Some(ev),
                    Ok(None) => {
                        stream_ended = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
        };
        match next_ev {
            Some(CrosstermEvent::Key(k)) if k.kind == KeyEventKind::Release => {
                continue;
            }
            Some(CrosstermEvent::Key(k)) if PasteBurstDetector::is_candidate_key(&k) => {
                detector.push(k);
            }
            Some(other) => {
                trailing_event = Some(other);
                break;
            }
            None => break,
        }
    }

    match detector.into_paste_or_keys() {
        Ok(coalesced) => {
            notify_activity_throttled(app, last_activity_sent);
            *dirty = true;
            if action::dispatch(Action::Paste(coalesced), app, ui) {
                return LoopStep::Quit;
            }
        }
        Err(keys) => {
            for k in keys {
                if matches!(
                    handle_terminal_event(
                        CrosstermEvent::Key(k),
                        events,
                        app,
                        ui,
                        dirty,
                        last_activity_sent
                    ),
                    LoopStep::Quit
                ) {
                    return LoopStep::Quit;
                }
            }
        }
    }

    let mut trailing_invalidates = false;
    if let Some(extra) = trailing_event {
        trailing_invalidates = event_invalidates_hitmap(&extra);
        if matches!(
            handle_terminal_event(extra, events, app, ui, dirty, last_activity_sent),
            LoopStep::Quit
        ) {
            return LoopStep::Quit;
        }
    }

    if stream_ended {
        LoopStep::Quit
    } else if trailing_invalidates || before != UiLayoutSnapshot::capture(app, ui) {
        LoopStep::RedrawNow
    } else {
        LoopStep::Continue
    }
}

fn notify_activity_throttled(app: &AppState, last_activity_sent: &mut Option<Instant>) {
    if last_activity_sent.is_none_or(|t| t.elapsed() >= ACTIVITY_THROTTLE) {
        app.sync_ctrl.request(SyncCommand::NotifyUserActivity);
        *last_activity_sent = Some(Instant::now());
    }
}

fn draw_frame(
    terminal: &mut Terminal<CrosstermBackend<BufWriter<Stdout>>>,
    app: &mut AppState,
    ui: &mut UiState,
    guard: &mut TerminalGuard,
) -> Result<()> {
    use std::io::Write;

    let _ = queue!(terminal.backend_mut(), BeginSynchronizedUpdate);

    let draw_res: Result<()> = (|| {
        let mut cursor_pos = None;
        let mut cursor_set_in_draw = false;
        terminal.draw(|frame| {
            cursor_pos = ui::draw(frame, app, ui);
            if ui.pending_pixel_graphics.is_empty() {
                if let Some((cx, cy)) = cursor_pos {
                    frame.set_cursor_position((cx, cy));
                    cursor_set_in_draw = true;
                }
            }
        })?;
        if ui.drag_selection.is_pending() || ui.drag_selection.is_active() {
            ui.last_frame_buf = Some(terminal.current_buffer_mut().clone());
        } else {
            ui.last_frame_buf = None;
        }

        // Resolve lightweight pixel descriptors with overlay Z-order and bottom-row safety guards.
        // Defer expensive `viewport_pixel_payload` encoding until AFTER `plan_transition` confirms
        // `plan.emit_desired == true`, so steady/spinner frames do zero PNG/Sixel work.
        enum DeferredPayloadSource {
            Preencoded(usize),
            Cached {
                base_key: String,
                crop: Option<(u16, u16, u16, u16)>,
                safe_max_w: u16,
                safe_max_h: u16,
            },
        }

        let mut desired: Vec<ActivePixelGraphic> = Vec::new();
        let mut desired_sources: Vec<DeferredPayloadSource> = Vec::new();
        for (pg_idx, pg) in ui.pending_pixel_graphics.iter().enumerate() {
            if !pixel_graphics_allowed_for_overlays(&ui.overlays, &pg.cache_key) {
                continue;
            }
            // Never allow pixel graphics to touch the bottom-most status row (`term_height - 1`).
            let safe_max_h = ui.term_height.saturating_sub(1).saturating_sub(pg.rect.y);
            let safe_max_w = ui.term_width.saturating_sub(pg.rect.x);
            let fit_w = pg.rect.width.min(safe_max_w);
            let fit_h = pg.rect.height.min(safe_max_h);
            if fit_w == 0 || fit_h == 0 {
                continue;
            }

            let (payload_len, source) = if let Some(ref preencoded) = pg.preencoded_payload {
                (preencoded.len(), DeferredPayloadSource::Preencoded(pg_idx))
            } else {
                let (base_key, crop) = parse_pixel_key(&pg.cache_key);
                let Some(rendered) = app.image_cache.get(base_key) else {
                    continue;
                };
                if !rendered.protocol.is_pixel() {
                    continue;
                }
                if crop.is_none() && rendered.pixel_payload.is_none() {
                    continue;
                }
                let base_len = rendered.pixel_payload.as_ref().map_or(0, String::len);
                (
                    base_len,
                    DeferredPayloadSource::Cached {
                        base_key: base_key.to_string(),
                        crop,
                        safe_max_w,
                        safe_max_h,
                    },
                )
            };

            desired.push(ActivePixelGraphic {
                cache_key: pg.cache_key.clone(),
                rect: Rect::new(pg.rect.x, pg.rect.y, fit_w, fit_h),
                protocol: pg.protocol,
                cols: fit_w,
                rows: fit_h,
                payload_len,
            });
            desired_sources.push(source);
        }

        let term_size = (ui.term_width, ui.term_height);
        let plan = guard
            .pixel_tracker
            .plan_transition(&desired, term_size, guard.kitty_used);

        if plan.erase_and_redraw {
            if plan.delete_kitty {
                terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_preview_sequence().as_bytes())?;
                terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_all_sequence().as_bytes())?;
            }
            for rect in &plan.erase_rects {
                let erase = img_preview::erase_pixel_rect_sequence(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    ui.term_width,
                    ui.term_height,
                );
                if !erase.is_empty() {
                    terminal.backend_mut().write_all(erase.as_bytes())?;
                }
            }
            terminal.backend_mut().flush()?;
            terminal.clear()?;
            ui.active_pixel_graphic = None;
            terminal.draw(|frame| {
                cursor_pos = ui::draw(frame, app, ui);
            })?;
        } else if plan.erase_in_place_only {
            for rect in &plan.erase_rects {
                let erase = img_preview::erase_pixel_rect_sequence(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    ui.term_width,
                    ui.term_height,
                );
                if !erase.is_empty() {
                    terminal.backend_mut().write_all(erase.as_bytes())?;
                }
            }
        }

        let mut committed_graphics = Vec::new();
        if plan.emit_desired {
            let mut resolved_pairs: Vec<(ActivePixelGraphic, Cow<'_, str>)> =
                Vec::with_capacity(desired.len());
            for (graphic, source) in desired.into_iter().zip(desired_sources) {
                let resolved_payload: Option<Cow<'_, str>> = match source {
                    DeferredPayloadSource::Preencoded(idx) => ui
                        .pending_pixel_graphics
                        .get(idx)
                        .and_then(|pg| pg.preencoded_payload.as_deref())
                        .map(Cow::Borrowed),
                    DeferredPayloadSource::Cached {
                        base_key,
                        crop,
                        safe_max_w,
                        safe_max_h,
                    } => app.image_cache.get(&base_key).and_then(|rendered| {
                        if let Some((sx, sy, vw, vh)) = crop {
                            let eff_vw = vw.min(safe_max_w);
                            let eff_vh = vh.min(safe_max_h);
                            rendered
                                .viewport_pixel_payload(sx, sy, eff_vw, eff_vh)
                                .map(|(p, _, _)| Cow::Owned(p))
                                .or_else(|| {
                                    if rendered.cols <= eff_vw && rendered.rows <= eff_vh {
                                        rendered.pixel_payload.as_deref().map(Cow::Borrowed)
                                    } else {
                                        None
                                    }
                                })
                        } else {
                            rendered.pixel_payload.as_deref().map(Cow::Borrowed)
                        }
                    }),
                };
                if let Some(payload) = resolved_payload {
                    resolved_pairs.push((graphic, payload));
                }
            }

            let has_kitty = resolved_pairs
                .iter()
                .any(|(g, _)| g.protocol == TerminalImageProtocol::Kitty);
            if has_kitty {
                terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_preview_sequence().as_bytes())?;
                if resolved_pairs.len() > 1 {
                    terminal
                        .backend_mut()
                        .write_all(img_preview::kitty_delete_all_sequence().as_bytes())?;
                }
                guard.kitty_used = true;
                KITTY_USED_GLOBAL.store(true, Ordering::Relaxed);
            }

            let kitty_id_token = format!(",i={},", img_preview::KITTY_PREVIEW_IMAGE_ID);
            let mut kitty_idx = 0u32;
            for (graphic, payload) in &resolved_pairs {
                let emit_bytes: Cow<'_, str> =
                    if graphic.protocol == TerminalImageProtocol::Kitty && kitty_idx > 0 {
                        let next_id = img_preview::KITTY_PREVIEW_IMAGE_ID.saturating_add(kitty_idx);
                        Cow::Owned(payload.replacen(&kitty_id_token, &format!(",i={next_id},"), 1))
                    } else {
                        Cow::Borrowed(payload.as_ref())
                    };
                if graphic.protocol == TerminalImageProtocol::Kitty {
                    kitty_idx = kitty_idx.saturating_add(1);
                }
                crossterm::queue!(
                    terminal.backend_mut(),
                    crossterm::cursor::MoveTo(graphic.rect.x, graphic.rect.y)
                )?;
                terminal.backend_mut().write_all(emit_bytes.as_bytes())?;
            }
            if !resolved_pairs.is_empty() {
                terminal.backend_mut().flush()?;
            }
            committed_graphics = resolved_pairs.into_iter().map(|(g, _)| g).collect();
            ui.active_pixel_graphic = committed_graphics
                .first()
                .map(|g| (g.cache_key.clone(), g.rect, g.protocol));
        } else {
            if plan.delete_kitty {
                guard.kitty_used = false;
            }
            if desired.is_empty() {
                ui.active_pixel_graphic = None;
            } else {
                committed_graphics = desired;
            }
        }

        guard.pixel_tracker.commit(committed_graphics, term_size);

        if plan.erase_and_redraw
            || plan.emit_desired
            || plan.erase_in_place_only
            || !cursor_set_in_draw
        {
            if let Some((cx, cy)) = cursor_pos {
                let _ = terminal.show_cursor();
                let _ = terminal.set_cursor_position((cx, cy));
            } else {
                let _ = terminal.hide_cursor();
            }
        }
        Ok(())
    })();

    let _ = execute!(terminal.backend_mut(), EndSynchronizedUpdate);
    draw_res
}

fn handle_terminal_event(
    ev: CrosstermEvent,
    events: &mut TerminalEventReader,
    app: &mut AppState,
    ui: &mut UiState,
    dirty: &mut bool,
    last_activity_sent: &mut Option<Instant>,
) -> LoopStep {
    match ev {
        CrosstermEvent::Key(key) => {
            let act = event::key_to_action(key, ui.focus(), &ui.keymap, ui.accepts_text_input())
                .or_else(|| {
                    (key.kind == crossterm::event::KeyEventKind::Press
                        && key.code == KeyCode::BackTab)
                        .then_some(Action::PrevFocus)
                });
            if let Some(act) = act {
                notify_activity_throttled(app, last_activity_sent);
                *dirty = true;
                if action::dispatch(act, app, ui) {
                    return LoopStep::Quit;
                }
            }
        }
        CrosstermEvent::Mouse(mouse) => {
            if !ui.hover.capture_enabled {
                return LoopStep::Continue;
            }
            match mouse.kind {
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                    let delta = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                        -3
                    } else {
                        3
                    };
                    let act = if mouse.modifiers.contains(KeyModifiers::CONTROL) {
                        Action::MouseZoom {
                            delta,
                            column: mouse.column,
                            row: mouse.row,
                        }
                    } else if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                        Action::MouseScrollHorizontal {
                            delta,
                            column: mouse.column,
                            row: mouse.row,
                        }
                    } else {
                        Action::MouseScroll {
                            delta,
                            column: mouse.column,
                            row: mouse.row,
                        }
                    };
                    notify_activity_throttled(app, last_activity_sent);
                    *dirty = true;
                    if action::dispatch(act, app, ui) {
                        return LoopStep::Quit;
                    }
                }
                MouseEventKind::Moved => {
                    let prev_pos = ui.hover.pos;
                    if !ui.hover.set_coords(mouse.column, mouse.row) {
                        return LoopStep::Continue;
                    }
                    let prev_picker_hover = ui.theme_picker_hover;
                    let prev_target = prev_pos.and_then(|p| ui.hitmap.hit(p.y, p.x));
                    let next_target = ui.hitmap.hit(mouse.row, mouse.column);
                    let prev_link = ui.link_hits.hovered_url(prev_pos).map(str::to_string);
                    let next_link = ui.link_hits.hovered_url(ui.hover.pos).map(str::to_string);
                    if action::dispatch(
                        Action::MouseMove {
                            col: mouse.column,
                            row: mouse.row,
                        },
                        app,
                        ui,
                    ) {
                        return LoopStep::Quit;
                    }
                    let is_hover_visual = |t: Option<ui::hitmap::HitTarget>| {
                        matches!(
                            t,
                            Some(
                                ui::hitmap::HitTarget::PaneDivider(_)
                                    | ui::hitmap::HitTarget::Scrollbar { .. }
                                    | ui::hitmap::HitTarget::Button(
                                        ui::hitmap::ButtonId::ImagePrev
                                            | ui::hitmap::ButtonId::ImageNext
                                            | ui::hitmap::ButtonId::ImageZoomOut
                                            | ui::hitmap::ButtonId::ImageZoomIn
                                            | ui::hitmap::ButtonId::ImageFit
                                            | ui::hitmap::ButtonId::ImageProtocol
                                    )
                            )
                        )
                    };
                    if prev_picker_hover != ui.theme_picker_hover
                        || prev_link != next_link
                        || (prev_target != next_target
                            && (is_hover_visual(prev_target) || is_hover_visual(next_target)))
                    {
                        *dirty = true;
                    }
                }
                MouseEventKind::Drag(crossterm::event::MouseButton::Left) => {
                    let had_drag = ui.divider_drag.is_dragging()
                        || ui.scrollbar_drag.is_dragging()
                        || ui.drag_selection.is_pending()
                        || ui.drag_selection.is_active();
                    if had_drag {
                        if let Some(act) = event::mouse_to_action(mouse, &ui.hitmap) {
                            notify_activity_throttled(app, last_activity_sent);
                            *dirty = true;
                            if action::dispatch(act, app, ui) {
                                return LoopStep::Quit;
                            }
                        }
                    }
                }
                MouseEventKind::Up(crossterm::event::MouseButton::Left) => {
                    let had_active = ui.divider_drag.is_dragging()
                        || ui.scrollbar_drag.is_dragging()
                        || ui.drag_selection.is_pending()
                        || ui.drag_selection.is_active();
                    if had_active {
                        if let Some(act) = event::mouse_to_action(mouse, &ui.hitmap) {
                            *dirty = true;
                            if action::dispatch(act, app, ui) {
                                return LoopStep::Quit;
                            }
                        }
                    }
                }
                _ => {
                    if let Some(act) = event::mouse_to_action(mouse, &ui.hitmap) {
                        notify_activity_throttled(app, last_activity_sent);
                        *dirty = true;
                        if action::dispatch(act, app, ui) {
                            return LoopStep::Quit;
                        }
                    }
                }
            }
        }
        CrosstermEvent::Paste(text) => {
            notify_activity_throttled(app, last_activity_sent);
            *dirty = true;
            if action::dispatch(Action::Paste(text), app, ui) {
                return LoopStep::Quit;
            }
        }
        CrosstermEvent::Resize(w, h) => {
            ui.term_width = w;
            ui.term_height = h;
            *dirty = true;
            // Re-measure cell_px on resize (HiDPI monitor move / font zoom).
            // On Windows, pause the dedicated event reader before VT probing so stdin has no reader contention,
            // then re-enforce mouse capture and resume the reader.
            #[cfg(windows)]
            {
                events.pause();
                let _ = img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
                if ui.hover.capture_enabled {
                    win_console::enforce_windows_mouse_capture();
                    let mut stdout = io::stdout();
                    let _ = write_vt_mouse_enable(&mut stdout);
                    let _ = write_vt_focus_enable(&mut stdout);
                } else {
                    win_console::enable_windows_quick_edit();
                    let mut stdout = io::stdout();
                    let _ = write_vt_focus_enable(&mut stdout);
                }
                events.resume();
            }
            #[cfg(not(windows))]
            {
                let _ = events;
                let _ = img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
            }
            if matches!(
                ui.overlays.last(),
                Some(ui::overlays::Overlay::ImagePreview(_))
            ) {
                let _ = action::dispatch(Action::LoadPreviewImage, app, ui);
            }
        }
        CrosstermEvent::FocusGained => {
            app.sync_ctrl.notify_activity();
            *last_activity_sent = Some(Instant::now());
            app.on_terminal_focus_gained();
        }
        _ => {}
    }
    LoopStep::Continue
}

struct SyncSupervisorArgs {
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    core_tx: mpsc::UnboundedSender<CoreEvent>,
    ui_tx: mpsc::UnboundedSender<UiMsg>,
    proxy_focus_rx: watch::Receiver<FocusTarget>,
    proxy_nudge_rx: mpsc::UnboundedReceiver<SyncCommand>,
}

fn spawn_sync_supervisor(args: SyncSupervisorArgs) {
    let SyncSupervisorArgs {
        config,
        auth,
        graph,
        storage,
        core_tx,
        ui_tx,
        mut proxy_focus_rx,
        mut proxy_nudge_rx,
    } = args;
    tokio::spawn(async move {
        let expected_user_id = auth
            .current_tokens()
            .await
            .and_then(|t| t.user_id)
            .filter(|id| !id.is_empty());

        if core_tx.is_closed() {
            return;
        }

        if config.auto_daemon {
            let _ = crate::daemon::ensure_daemon_started(&config).await;
        }

        if core_tx.is_closed() {
            return;
        }

        let mut fell_back_from_daemon = false;

        if let Some(mut conn) =
            crate::daemon::try_connect_tui(&config, expected_user_id.as_deref()).await
        {
            let _ = ui_tx.send(UiMsg::DaemonAttached {
                pid: conn.status.pid,
                sync_busy: conn.status.sync_busy,
            });
            let initial_focus = proxy_focus_rx.borrow_and_update().clone();
            if initial_focus != FocusTarget::default() {
                conn.sync_ctrl.set_focus(initial_focus);
            }
            loop {
                tokio::select! {
                    ev = conn.events_rx.recv() => {
                        match ev {
                            Some(core_ev) => {
                                if core_tx.send(core_ev).is_err() {
                                    return;
                                }
                            }
                            None => {
                                fell_back_from_daemon = true;
                                break;
                            }
                        }
                    }
                    cmd = proxy_nudge_rx.recv() => {
                        match cmd {
                            None | Some(SyncCommand::Shutdown) => return,
                            Some(cmd) => conn.sync_ctrl.request(cmd),
                        }
                    }
                    changed = proxy_focus_rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let focus = proxy_focus_rx.borrow_and_update().clone();
                        conn.sync_ctrl.set_focus(focus);
                    }
                }
            }
        }

        if core_tx.is_closed() {
            return;
        }

        let local_ctrl = sync::spawn_sync_engine(config, graph, storage, core_tx);
        if fell_back_from_daemon {
            let _ = ui_tx.send(UiMsg::DaemonDetached);
        } else {
            let _ = ui_tx.send(UiMsg::StartLocalBootstrap);
        }

        let current_focus = proxy_focus_rx.borrow_and_update().clone();
        if current_focus != FocusTarget::default() {
            local_ctrl.set_focus(current_focus);
        }

        loop {
            tokio::select! {
                cmd = proxy_nudge_rx.recv() => {
                    match cmd {
                        None | Some(SyncCommand::Shutdown) => {
                            local_ctrl.request(SyncCommand::Shutdown);
                            break;
                        }
                        Some(cmd) => local_ctrl.request(cmd),
                    }
                }
                changed = proxy_focus_rx.changed() => {
                    if changed.is_err() {
                        local_ctrl.request(SyncCommand::Shutdown);
                        break;
                    }
                    let focus = proxy_focus_rx.borrow_and_update().clone();
                    local_ctrl.set_focus(focus);
                }
            }
        }
    });
}

pub async fn run(
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
) -> Result<()> {
    run_with_persona(config, Persona::detect(), auth, graph, storage).await
}

pub async fn run_with_persona(
    config: AppConfig,
    persona: Persona,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
) -> Result<()> {
    run_with_persona_and_theme(config, persona, auth, graph, storage, None).await
}

pub async fn run_with_persona_and_theme(
    config: AppConfig,
    _persona: Persona,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    theme_override: Option<&str>,
) -> Result<()> {
    // Enter raw mode, probe graphics caps BEFORE alternate screen / mouse capture, then configure terminal.
    let (mut guard, mut terminal, graphics_caps) = TerminalGuard::enter(config.image_protocol)?;
    #[cfg(windows)]
    let orig_conin_mode = guard.orig_conin_mode;
    #[cfg(not(windows))]
    let orig_conin_mode = None;
    install_panic_hook(guard.keyboard_enhanced, orig_conin_mode);

    let (core_tx, mut core_rx) = mpsc::unbounded_channel::<CoreEvent>();
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiMsg>();

    let (proxy_focus_tx, proxy_focus_rx) = watch::channel(FocusTarget::default());
    let (proxy_nudge_tx, proxy_nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
    let sync_ctrl = SyncController::from_channels(proxy_focus_tx, proxy_nudge_tx);

    let mut ui = UiState::from_config_with_theme_override(&config, theme_override);
    if let Ok(sz) = terminal.size() {
        ui.term_width = sz.width;
        ui.term_height = sz.height;
    }
    ui.graphics_caps = graphics_caps;
    ui.kitty_keyboard_supported = guard.keyboard_enhanced;
    let mut app = AppState::new(
        config.clone(),
        auth.clone(),
        graph.clone(),
        storage.clone(),
        sync_ctrl.clone(),
        ui_tx.clone(),
    );
    app.load_cached_initial();
    draw_frame(&mut terminal, &mut app, &mut ui, &mut guard)?;

    spawn_sync_supervisor(SyncSupervisorArgs {
        config,
        auth,
        graph,
        storage,
        core_tx,
        ui_tx,
        proxy_focus_rx,
        proxy_nudge_rx,
    });

    let mut events = TerminalEventReader::start();
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut dirty = true;
    let mut last_activity_sent: Option<Instant> = None;

    loop {
        if ui.editor_requested {
            ui.editor_requested = false;
            events.pause();
            if guard.kitty_used || KITTY_USED_GLOBAL.load(Ordering::Relaxed) {
                use std::io::Write;
                let _ = terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_preview_sequence().as_bytes());
                let _ = terminal
                    .backend_mut()
                    .write_all(img_preview::kitty_delete_all_sequence().as_bytes());
                let _ = terminal.backend_mut().flush();
            }
            guard.pixel_tracker.clear();
            ui.active_pixel_graphic = None;
            guard.restore();
            let initial_body = match ui.overlays.last() {
                Some(ui::overlays::Overlay::OnenoteForm(form)) => form.body.clone(),
                _ => ui
                    .inline_editor
                    .as_ref()
                    .map(|ed| ed.composer.text().to_string())
                    .unwrap_or_default(),
            };
            let result = composer::external_edit(&initial_body);
            let mut stdout = io::stdout();
            enable_raw_mode()?;
            #[cfg(not(windows))]
            {
                execute!(
                    stdout,
                    EnterAlternateScreen,
                    EnableFocusChange,
                    EnableBracketedPaste
                )?;
                if ui.hover.capture_enabled {
                    execute!(stdout, EnableMouseCapture)?;
                    write_vt_mouse_enable(&mut stdout)?;
                }
            }
            #[cfg(windows)]
            {
                execute!(stdout, EnterAlternateScreen, EnableFocusChange)?;
                if ui.hover.capture_enabled {
                    execute!(stdout, EnableMouseCapture)?;
                    write_vt_mouse_enable(&mut stdout)?;
                }
                write_vt_focus_enable(&mut stdout)?;
            }
            if guard.keyboard_enhanced {
                let _ = execute!(
                    stdout,
                    PushKeyboardEnhancementFlags(
                        KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                            | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                    )
                );
            }
            #[cfg(windows)]
            {
                if ui.hover.capture_enabled {
                    win_console::enforce_windows_mouse_capture();
                    let _ = write_vt_mouse_enable(&mut stdout);
                } else {
                    win_console::enable_windows_quick_edit();
                }
            }
            terminal.clear()?;
            events.resume();
            dirty = true;

            match result {
                Ok(edited) => {
                    if let Some(ui::overlays::Overlay::OnenoteForm(ref mut form)) =
                        ui.overlays.last_mut()
                    {
                        form.body = edited;
                    } else if let Some(ref mut ed) = ui.inline_editor {
                        ed.composer.load_text(&edited);
                        ed.mark_dirty();
                        app.flush_inline_editor(&mut ui, false);
                    }
                    ui.info("Updated OneNote Markdown from external editor");
                }
                Err(err) => {
                    ui.error(format!("External editor error: {err}"));
                }
            }
        }

        flush_pending_terminal_side_effects(&mut ui);

        if dirty {
            draw_frame(&mut terminal, &mut app, &mut ui, &mut guard)?;
            dirty = false;
        }

        let mut should_quit = false;
        let mut redraw_immediately = false;
        tokio::select! {
            _ = tick.tick() => {
                let now = std::time::Instant::now();
                let before = ui.toasts.len();
                ui.toasts.tick(now);
                if ui.toasts.len() != before {
                    dirty = true;
                }
                if ui.inline_editor.as_ref().is_some_and(|ed| ed.should_autosave(now)) {
                    app.flush_inline_editor(&mut ui, false);
                    dirty = true;
                }
                if ui.poll_retrying || app.syncing || ui.tasks.first_running().is_some() {
                    ui.spinner_tick = ui.spinner_tick.wrapping_add(1);
                    dirty = true;
                }
            }
            maybe_core = core_rx.recv() => {
                match maybe_core {
                    Some(ev) => {
                        app.handle_core_event(&mut ui, ev);
                        dirty = true;
                    }
                    None => should_quit = true,
                }
            }
            maybe_ui = ui_rx.recv() => {
                if let Some(msg) = maybe_ui {
                    app.handle_ui_msg(&mut ui, msg);
                    dirty = true;
                }
            }
            maybe_ev = events.recv() => {
                match maybe_ev {
                    Some(ev) => {
                        match process_terminal_event_with_burst(
                            ev,
                            &mut events,
                            &mut app,
                            &mut ui,
                            &mut dirty,
                            &mut last_activity_sent,
                        )
                        .await
                        {
                            LoopStep::Quit => should_quit = true,
                            LoopStep::RedrawNow => redraw_immediately = true,
                            LoopStep::Continue => {}
                        }
                    }
                    None => should_quit = true,
                }
            }
        }
        if should_quit {
            break;
        }

        // Coalesce burst events (fast typing, sync batches) before redrawing,
        // but break immediately after mouse clicks/scrolls, resizes, or overlay/navigation/list
        // changes so the next click never queries a stale `ui.hitmap`.
        let mut drained = 0usize;
        while !redraw_immediately && drained < MAX_COALESCED_EVENTS && !ui.editor_requested {
            let mut progressed = false;
            while drained < MAX_COALESCED_EVENTS {
                match core_rx.try_recv() {
                    Ok(ev) => {
                        app.handle_core_event(&mut ui, ev);
                        dirty = true;
                        drained += 1;
                        progressed = true;
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        should_quit = true;
                        break;
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            if should_quit {
                break;
            }
            while drained < MAX_COALESCED_EVENTS {
                match ui_rx.try_recv() {
                    Ok(msg) => {
                        app.handle_ui_msg(&mut ui, msg);
                        dirty = true;
                        drained += 1;
                        progressed = true;
                    }
                    Err(_) => break,
                }
            }
            while !redraw_immediately && drained < MAX_COALESCED_EVENTS && !ui.editor_requested {
                match events.try_recv() {
                    Ok(ev) => {
                        drained += 1;
                        progressed = true;
                        match process_terminal_event_with_burst(
                            ev,
                            &mut events,
                            &mut app,
                            &mut ui,
                            &mut dirty,
                            &mut last_activity_sent,
                        )
                        .await
                        {
                            LoopStep::Quit => {
                                should_quit = true;
                                break;
                            }
                            LoopStep::RedrawNow => {
                                redraw_immediately = true;
                                break;
                            }
                            LoopStep::Continue => {}
                        }
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        should_quit = true;
                        break;
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            if should_quit || redraw_immediately || !progressed {
                break;
            }
        }
        if should_quit {
            break;
        }
    }

    if let Some(ui::overlays::Overlay::OnenoteForm(form)) = ui.overlays.last() {
        if let Some((key, entry)) = form.draft_entry_snapshot() {
            app.save_draft_entry(key, entry);
        }
    } else if let Some(ed) = ui.inline_editor.as_ref() {
        if ed.dirty {
            app.save_draft(
                format!("inline:{}", ed.page_key),
                ed.page_title.clone(),
                ed.composer.text().to_string(),
            );
        }
    }
    app.html_server.shutdown();
    sync_ctrl.request(SyncCommand::Shutdown);
    events.pause();
    drop(guard);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn paste_burst_detector_coalesces_multiline_burst() {
        let mut d = PasteBurstDetector::default();
        for ch in ['h', 'i'] {
            let k = press(KeyCode::Char(ch), KeyModifiers::NONE);
            assert!(PasteBurstDetector::is_candidate_key(&k));
            d.push(k);
        }
        d.push(press(KeyCode::Enter, KeyModifiers::NONE));
        d.push(press(KeyCode::Char('b'), KeyModifiers::SHIFT));
        assert_eq!(d.into_paste_or_keys(), Ok("hi\nb".to_string()));
    }

    #[test]
    fn paste_burst_detector_preserves_single_enter_and_plain_typing() {
        let mut single_enter = PasteBurstDetector::default();
        single_enter.push(press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(single_enter.into_paste_or_keys().is_err());

        let mut plain_typing = PasteBurstDetector::default();
        plain_typing.push(press(KeyCode::Char('a'), KeyModifiers::NONE));
        plain_typing.push(press(KeyCode::Char('b'), KeyModifiers::NONE));
        assert!(plain_typing.into_paste_or_keys().is_err());

        let mut only_enters = PasteBurstDetector::default();
        only_enters.push(press(KeyCode::Enter, KeyModifiers::NONE));
        only_enters.push(press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(only_enters.into_paste_or_keys().is_err());

        assert!(!PasteBurstDetector::is_candidate_key(&press(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        )));
        assert!(!PasteBurstDetector::is_candidate_key(&press(
            KeyCode::Enter,
            KeyModifiers::ALT
        )));
    }

    #[test]
    fn test_parse_pixel_key_extracts_base_and_crop() {
        assert_eq!(
            parse_pixel_key("hd:me|p1:0:92:100:Sixel#crop:2,10,80,25"),
            ("hd:me|p1:0:92:100:Sixel", Some((2, 10, 80, 25)))
        );
        assert_eq!(
            parse_pixel_key("hd:me|p1:0:92:100:Sixel"),
            ("hd:me|p1:0:92:100:Sixel", None)
        );
        assert_eq!(
            parse_pixel_key("hd:me|p1:0:92:100:Sixel#crop:bad"),
            ("hd:me|p1:0:92:100:Sixel#crop:bad", None)
        );
    }

    #[cfg(windows)]
    #[test]
    fn test_windows_mouse_capture_mode_bits() {
        // 0x0098 = ENABLE_WINDOW_INPUT (0x0008) | ENABLE_MOUSE_INPUT (0x0010) | ENABLE_EXTENDED_FLAGS (0x0080)
        assert_eq!(win_console::TUI_MOUSE_CAPTURE_MODE, 0x0098);
        assert_eq!(win_console::TUI_MOUSE_CAPTURE_MODE & 0x0040, 0); // QuickEdit cleared
        assert_eq!(win_console::TUI_MOUSE_CAPTURE_MODE & 0x0200, 0); // VTInput cleared

        // 0x00C8 = ENABLE_WINDOW_INPUT (0x0008) | ENABLE_QUICK_EDIT_MODE (0x0040) | ENABLE_EXTENDED_FLAGS (0x0080)
        assert_eq!(win_console::TUI_MOUSE_DISABLED_QUICK_EDIT_MODE, 0x00C8);
        assert_ne!(win_console::TUI_MOUSE_DISABLED_QUICK_EDIT_MODE & 0x0040, 0); // QuickEdit restored
        assert_eq!(win_console::TUI_MOUSE_DISABLED_QUICK_EDIT_MODE & 0x0010, 0);
        // MouseInput cleared
    }

    #[test]
    fn test_vt_mouse_enable_and_disable_ansi_sequences() {
        let mut enable_buf = Vec::new();
        write_vt_mouse_enable(&mut enable_buf).unwrap();
        assert_eq!(
            String::from_utf8(enable_buf).unwrap(),
            "\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h"
        );

        let mut disable_buf = Vec::new();
        write_vt_mouse_disable(&mut disable_buf).unwrap();
        assert_eq!(
            String::from_utf8(disable_buf).unwrap(),
            "\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l"
        );

        let mut focus_en = Vec::new();
        write_vt_focus_enable(&mut focus_en).unwrap();
        assert_eq!(String::from_utf8(focus_en).unwrap(), "\x1b[?1004h");

        let mut focus_dis = Vec::new();
        write_vt_focus_disable(&mut focus_dis).unwrap();
        assert_eq!(String::from_utf8(focus_dis).unwrap(), "\x1b[?1004l");
    }

    #[test]
    fn test_pixel_tracker_erase_on_close_switch_scroll_and_overlay_z_order() {
        let mut tracker = PixelLayerTracker::default();
        let sixel_a = ActivePixelGraphic {
            cache_key: "hd:me|p1:0:80:100:Sixel#crop:0,0,78,24".to_string(),
            rect: Rect::new(4, 3, 78, 24),
            protocol: TerminalImageProtocol::Sixel,
            cols: 78,
            rows: 24,
            payload_len: 4096,
        };
        let sixel_a_scrolled = ActivePixelGraphic {
            cache_key: "hd:me|p1:0:80:100:Sixel#crop:0,6,78,24".to_string(),
            rect: Rect::new(4, 3, 78, 24),
            protocol: TerminalImageProtocol::Sixel,
            cols: 78,
            rows: 24,
            payload_len: 4096,
        };
        let kitty_b = ActivePixelGraphic {
            cache_key: "hd:me|p2:0:80:100:Kitty#crop:0,0,78,24".to_string(),
            rect: Rect::new(4, 3, 78, 24),
            protocol: TerminalImageProtocol::Kitty,
            cols: 78,
            rows: 24,
            payload_len: 3000,
        };

        // Initial paint emits desired with no prior erase
        let init_plan = tracker.plan_transition(std::slice::from_ref(&sixel_a), (120, 34), false);
        assert!(!init_plan.erase_and_redraw);
        assert!(!init_plan.erase_in_place_only);
        assert!(init_plan.emit_desired);
        tracker.commit(vec![sixel_a.clone()], (120, 34));

        // Unchanged spinner tick skips erase and re-emit
        let noop_plan = tracker.plan_transition(std::slice::from_ref(&sixel_a), (120, 34), false);
        assert!(!noop_plan.erase_and_redraw);
        assert!(!noop_plan.erase_in_place_only);
        assert!(!noop_plan.emit_desired);

        // Sixel vertical scroll on same rect uses fast in-place rect erase without full clear
        let scroll_plan =
            tracker.plan_transition(std::slice::from_ref(&sixel_a_scrolled), (120, 34), false);
        assert!(!scroll_plan.erase_and_redraw);
        assert!(scroll_plan.erase_in_place_only);
        assert_eq!(scroll_plan.erase_rects, vec![sixel_a.rect]);
        assert!(scroll_plan.emit_desired);
        tracker.commit(vec![sixel_a_scrolled.clone()], (120, 34));

        // Closing modal (desired = empty) triggers full erase_and_redraw + rect erase
        let close_plan = tracker.plan_transition(&[], (120, 34), false);
        assert!(close_plan.erase_and_redraw);
        assert!(!close_plan.delete_kitty);
        assert_eq!(close_plan.erase_rects, vec![sixel_a_scrolled.rect]);
        assert!(!close_plan.emit_desired);

        // Kitty image closed -> delete_kitty = true
        tracker.commit(vec![kitty_b.clone()], (120, 34));
        let kitty_close = tracker.plan_transition(&[], (120, 34), true);
        assert!(kitty_close.erase_and_redraw);
        assert!(kitty_close.delete_kitty);
        assert_eq!(kitty_close.erase_rects, vec![kitty_b.rect]);

        // Overlay Z-order guard: modal pixel graphic allowed ONLY when ImagePreview or HtmlPreview is top overlay
        assert!(!pixel_graphics_allowed_for_overlays(
            &[],
            "hd:me|p1:0:80:100:Sixel"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(&[], "html:node1:w80"));
        assert!(!pixel_graphics_allowed_for_overlays(
            &[Overlay::command_palette()],
            "hd:me|p1:0:80:100:Sixel"
        ));
        let html_overlay = vec![Overlay::HtmlPreview(Box::new(
            crate::ui::overlays::html_preview::HtmlPreviewOverlay::new(None, "<p>x</p>".into()),
        ))];
        assert!(pixel_graphics_allowed_for_overlays(
            &html_overlay,
            "html:node1:w80"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &html_overlay,
            "hd:me|p1:0:80:100:Sixel"
        ));
        let confirm_over_preview = vec![Overlay::confirm(
            "Quit Microsoft OneNote TUI?",
            Some(Action::Quit),
        )];
        assert!(!pixel_graphics_allowed_for_overlays(
            &confirm_over_preview,
            "hd:me|p1:0:80:100:Sixel"
        ));
        assert!(!pixel_graphics_allowed_for_overlays(
            &confirm_over_preview,
            "html:node1:w80"
        ));
    }

    #[tokio::test]
    async fn terminal_event_reader_try_recv_is_non_blocking_and_wakes_immediately() {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut reader = TerminalEventReader::from_channel(tx.clone(), rx);

        // Empty queue returns immediately without blocking.
        let t0 = Instant::now();
        assert!(matches!(
            reader.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(t0.elapsed() < Duration::from_millis(5));

        // Async recv wakes immediately on single keystroke without waiting for any tick.
        let tx_bg = tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let _ = tx_bg.send(ReaderMsg::Event(CrosstermEvent::Key(press(
                KeyCode::Char('a'),
                KeyModifiers::NONE,
            ))));
        });
        let t1 = Instant::now();
        let ev = tokio::time::timeout(Duration::from_millis(100), reader.recv())
            .await
            .expect("recv must wake immediately");
        assert!(matches!(
            ev,
            Some(CrosstermEvent::Key(KeyEvent {
                code: KeyCode::Char('a'),
                ..
            }))
        ));
        assert!(t1.elapsed() < Duration::from_millis(80));

        // Subsequent try_recv does not poison future async recv wakers.
        assert!(matches!(
            reader.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let _ = tx.send(ReaderMsg::Event(CrosstermEvent::Key(press(
            KeyCode::Char('b'),
            KeyModifiers::NONE,
        ))));
        let ev2 = tokio::time::timeout(Duration::from_millis(50), reader.recv())
            .await
            .expect("second recv must wake immediately after try_recv");
        assert!(matches!(
            ev2,
            Some(CrosstermEvent::Key(KeyEvent {
                code: KeyCode::Char('b'),
                ..
            }))
        ));

        // Explicit EOF reports clean termination even while sender handle exists.
        let _ = tx.send(ReaderMsg::Eof);
        assert!(reader.recv().await.is_none());
    }
}
