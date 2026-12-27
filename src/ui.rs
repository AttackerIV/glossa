//! Thin CPU-rendered **CPUI** shell for `glossa`.
//!
//! All domain logic lives in the UI-agnostic `glossa` library crate; this module
//! renders the frameless floating overlay, Book-Spine editorial layout, whisper
//! input dock, and lifecycle hooks.

use crate::brand::{
    paint_incipit, paint_input_slot, paint_select_mode_icon, paint_status_dot, paint_wordmark,
    DotPhase, InputSlotVisual, FOCUS_RIPPLE_SECS, INPUT_RIPPLE_BLEED, SETTLE_BLOOM_SECS,
    WORDMARK_HEIGHT, WORDMARK_SHEEN_SECS, WORDMARK_WIDTH,
};
use cpui::{
    App, AppControl, Bitmap, Color, CursorIcon, Font, FontSpec, IconName, Key, Options, Shortcut,
    Sizing, Style, Theme, Ui, Waker, Window,
};
use cpui_desktop::SingleInstance;
use futures_util::{pin_mut, select_biased, FutureExt};
use glossa::cli::{parse_args, CliAction, LaunchRequest};
use glossa::clipboard::{
    normalize_text, EchoGuard, SelectionReadError, SelectionSource, WatchCapability, WatchMode,
    WatchUpdate,
};
use glossa::platform::{self, WatchHandle};
use glossa::state::{AppState, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH};
use glossa::theme::{Rgb, SystemTheme};
use glossa::translate::card::{join_zh, pos_title, MAX_EN_GLOSSES};
use glossa::translate::{
    detect_direction, Direction, TranslationOutput, TranslationResult, Translator,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub const APP_ID: &str = "io.github.attackeriv.glossa";
const WINDOW_TITLE: &str = "GLOSSA";
const RESIZE_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);
const INCIPIT_MAX_CHARS: usize = 160;
const MIN_NETWORK_INTERVAL: Duration = Duration::from_millis(100);
const WORKER_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusKind {
    Waiting,
    Working,
    Done,
    Failed,
}

impl StatusKind {
    fn settled_color(self, theme: &Theme) -> Color {
        match self {
            Self::Waiting => theme.muted_foreground,
            Self::Working => theme.accent,
            Self::Done => theme.success,
            Self::Failed => theme.danger,
        }
    }
}

#[derive(Debug, Clone)]
struct TranslationJob {
    generation: u64,
    text: String,
}

enum WorkerUpdate {
    Done(u64, String, TranslationResult),
    Failed(u64, String),
}

enum DisplayContent {
    Empty,
    Result {
        query: String,
        result: TranslationResult,
    },
    Error(String),
}

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/io.github.attackeriv.glossa.png");

/// Decodes the embedded 64×64 PNG application icon for window/taskbar branding.
fn app_icon_bitmap() -> Option<Bitmap> {
    Bitmap::from_png(APP_ICON_PNG).ok()
}

/// Builds the initial `cpui::Options` from persisted **App State** and
/// optional platform desktop palette/font overrides.
pub fn window_options(state: &AppState) -> Options {
    let mut options = Options::new(WINDOW_TITLE)
        .app_id(APP_ID)
        .size(state.width, state.height)
        .min_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
        .decorations(false)
        .always_on_top(true)
        .float_on_open(platform::should_float_on_open());

    if let Some(icon) = app_icon_bitmap() {
        options = options.icon(icon);
    }

    let system = platform::load_system_theme();
    if let Some(theme) = build_cpui_theme(&system) {
        options = options.theme(theme);
    }
    if let Some(family) = system.font_family {
        options = options.font(FontSpec::Name(family));
    }
    options
}

fn to_color(rgb: Rgb) -> Color {
    Color::hex(rgb.to_u32())
}

fn build_cpui_theme(sys: &SystemTheme) -> Option<Theme> {
    let mut theme = if let (Some(bg_rgb), Some(fg_rgb)) = (sys.background, sys.foreground) {
        let is_dark = sys.dark_mode.unwrap_or_else(|| bg_rgb.is_dark());
        let mut theme = if is_dark {
            Theme::dark()
        } else {
            Theme::light()
        };

        let bg = to_color(bg_rgb);
        let fg = to_color(fg_rgb);
        let surface = sys
            .surface
            .map(to_color)
            .unwrap_or_else(|| bg.mix(fg, 0.03));
        let muted = bg.mix(fg, 0.07);
        let muted_fg = fg.mix(bg, 0.38);
        let border = sys.border.map(to_color).unwrap_or_else(|| bg.mix(fg, 0.14));
        let border_strong = border.mix(fg, 0.18);

        theme.background = bg;
        theme.foreground = fg;
        theme.surface = surface;
        theme.muted = muted;
        theme.muted_foreground = muted_fg;
        theme.border = border;
        theme.border_strong = border_strong;
        theme.secondary = bg.mix(fg, 0.10);
        theme.secondary_foreground = fg;
        theme.tooltip = fg;
        theme.tooltip_foreground = bg;
        theme
    } else if sys.dark_mode.is_some() || sys.accent.is_some() {
        if sys.dark_mode.unwrap_or(false) {
            Theme::dark()
        } else {
            Theme::light()
        }
    } else {
        return None;
    };

    let fg = theme.foreground;
    if let Some(accent) = sys.accent.map(to_color) {
        theme.accent = accent;
        theme.accent_hover = accent.mix(fg, 0.12);
        theme.accent_active = accent.mix(fg, 0.22);
        theme.ring = accent.alpha(0.32);
        theme.selection = accent.alpha(0.24);
    }
    if let Some(accent_fg) = sys.accent_foreground.map(to_color) {
        theme.accent_foreground = accent_fg;
    }
    if let Some(success) = sys.success.map(to_color) {
        theme.success = success;
    }
    if let Some(warning) = sys.warning.map(to_color) {
        theme.warning = warning;
    }
    if let Some(danger) = sys.danger.map(to_color) {
        theme.danger = danger;
        theme.danger_hover = danger.mix(fg, 0.12);
        theme.danger_active = danger.mix(fg, 0.22);
    }

    Some(theme)
}

/// Renders a compact, self-explanatory ghost icon button with zero tooltip.
/// Returns `(clicked, hovered)`.
fn ghost_icon_button(ui: &mut Ui<'_>, icon: IconName, alpha: f32, disabled: bool) -> (bool, bool) {
    let theme = ui.theme();
    let icon_color = if disabled {
        theme.muted_foreground.alpha(0.22)
    } else {
        theme.muted_foreground.alpha(alpha)
    };
    let mut box_ui = ui.container(Style::row().w(24).h(24).center().rounded(5));
    if !disabled {
        box_ui = box_ui.hover(|s| s.bg(theme.muted));
    }
    let ((), resp) = box_ui.children_with_response(|ui| {
        ui.icon(icon).size(14.0).text_color(icon_color);
    });
    let hovered = !disabled && resp.hovered();
    if hovered {
        ui.set_cursor(CursorIcon::Pointer);
    }
    (!disabled && resp.clicked(), hovered)
}

/// Renders the bottom-dock single-icon `Select` live-capture toggle (Icon A).
/// Returns `(clicked, hovered)`.
fn select_mode_button(ui: &mut Ui<'_>, active: bool, alpha: f32) -> (bool, bool) {
    let theme = ui.theme();
    let muted_stroke = theme.muted_foreground.alpha(alpha);
    let mut style = Style::row().w(24).h(24).center().rounded(5);
    if active {
        style = style.bg(theme.accent.alpha(0.11));
    }
    let hover_bg = if active {
        theme.accent.alpha(0.17)
    } else {
        theme.muted
    };
    let ((), resp) = ui
        .container(style)
        .hover(|s| s.bg(hover_bg))
        .children_with_response(|ui| {
            ui.canvas(14.0, 14.0)
                .pointer_events_none()
                .paint(|p| paint_select_mode_icon(p, active, muted_stroke));
        });
    if resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    (resp.clicked(), resp.hovered())
}

/// Collapses whitespace into a single clean line for the prose **Incipit**.
fn format_incipit(raw: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for part in raw.split_whitespace() {
        if !out.is_empty() {
            if count >= INCIPIT_MAX_CHARS {
                break;
            }
            out.push(' ');
            count += 1;
        }
        for ch in part.chars() {
            if count >= INCIPIT_MAX_CHARS {
                return out;
            }
            out.push(ch);
            count += 1;
        }
    }
    out
}

/// Renders the shared 1px horizontal divider separating Source from Gloss.
fn section_divider(ui: &mut Ui<'_>, color: Color) {
    ui.container(Style::row().w_fill().h(1).bg(color))
        .children(|_| {});
}

/// Renders the unified 2px Book-Spine Margin Rule flanking translated glosses.
fn margin_rule_block(ui: &mut Ui<'_>, rule_color: Color, body: impl FnOnce(&mut Ui<'_>)) {
    ui.container(Style::row().w_fill().items_stretch().gap(10))
        .children(|ui| {
            ui.container(Style::column().w(2).h_fill().rounded(1).bg(rule_color))
                .children(|_| {});
            ui.column().w_fill().gap(5).children(body);
        });
}

/// Immediate-mode CPUI application state.
pub struct GlossaApp {
    instance: SingleInstance,
    state: AppState,
    state_dirty_since: Option<Instant>,
    input: String,
    status: StatusKind,
    status_changed_at: Instant,
    in_flight_query: Option<String>,
    content: DisplayContent,
    copied_until: Option<Instant>,
    close_hovered: bool,
    input_hovered: bool,
    select_hovered: bool,
    copy_hovered: bool,
    input_focused: bool,
    focus_ripple_started_at: Option<Instant>,
    wordmark_sheen_started_at: Option<Instant>,
    window_focused: Arc<AtomicBool>,
    echo_guard: Arc<Mutex<EchoGuard>>,
    latest_generation: Arc<AtomicU64>,
    worker_tx: Option<watch::Sender<Option<TranslationJob>>>,
    worker_handle: Option<thread::JoinHandle<()>>,
    worker_rx: Receiver<WorkerUpdate>,
    worker_waker: Arc<Mutex<Option<Waker>>>,
    trigger_rx: Receiver<Result<String, SelectionReadError>>,
    trigger_tx: Sender<Result<String, SelectionReadError>>,
    watch_rx: Option<Receiver<WatchUpdate>>,
    watch_started: bool,
    watch_handle: Option<WatchHandle>,
    watch_capability: WatchCapability,
    initial_request: Option<LaunchRequest>,
}

impl GlossaApp {
    pub fn new(
        instance: SingleInstance,
        state: AppState,
        initial_request: LaunchRequest,
    ) -> Result<Self, String> {
        let translator = Translator::new().map_err(|err| err.to_string())?;
        let (worker_tx, work_rx) = watch::channel::<Option<TranslationJob>>(None);
        let (result_tx, worker_rx) = mpsc::channel::<WorkerUpdate>();
        let (trigger_tx, trigger_rx) = mpsc::channel::<Result<String, SelectionReadError>>();
        let latest_generation = Arc::new(AtomicU64::new(0));
        let worker_waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));

        let worker_handle = spawn_worker(
            translator,
            work_rx,
            result_tx,
            Arc::clone(&latest_generation),
            Arc::clone(&worker_waker),
        )?;

        let initial_request = match initial_request {
            LaunchRequest::Open => None,
            other => Some(other),
        };
        let watch_capability = platform::watch_capability();
        if let Some(hint) = watch_capability.degraded_hint() {
            eprintln!("glossa: {hint}");
        }

        Ok(Self {
            instance,
            state,
            state_dirty_since: None,
            input: String::new(),
            status: StatusKind::Waiting,
            status_changed_at: Instant::now(),
            in_flight_query: None,
            content: DisplayContent::Empty,
            copied_until: None,
            close_hovered: false,
            input_hovered: false,
            select_hovered: false,
            copy_hovered: false,
            input_focused: false,
            focus_ripple_started_at: None,
            wordmark_sheen_started_at: Some(Instant::now()),
            window_focused: Arc::new(AtomicBool::new(true)),
            echo_guard: Arc::new(Mutex::new(EchoGuard::new())),
            latest_generation,
            worker_tx: Some(worker_tx),
            worker_handle: Some(worker_handle),
            worker_rx,
            worker_waker,
            trigger_rx,
            trigger_tx,
            watch_rx: None,
            watch_started: false,
            watch_handle: None,
            watch_capability,
            initial_request,
        })
    }

    fn effective_watch_mode(&self) -> WatchMode {
        if self.watch_capability.supports_live_watch() {
            self.state.watch_mode
        } else {
            WatchMode::Copy
        }
    }

    /// Replaces any active watcher with a fresh mode-scoped channel and handle.
    /// Dropping the previous receiver guarantees a stopped watcher can never
    /// deliver late text after a mode switch.
    fn start_watcher(&mut self, waker: Waker, initial_trigger: Option<SelectionSource>) {
        if let Some(handle) = self.watch_handle.take() {
            handle.stop();
        }
        self.watch_rx = None;

        let (watch_tx, watch_rx) = mpsc::channel::<WatchUpdate>();
        self.watch_handle = platform::start_watch(
            self.effective_watch_mode(),
            Arc::clone(&self.echo_guard),
            Arc::clone(&self.window_focused),
            Arc::clone(&self.latest_generation),
            initial_trigger,
            watch_tx,
            move || waker.wake(),
        );
        // Retain `watch_rx` even if `start_watch` returns `None`, so runtime
        // degradation notices (or a one-shot initial trigger) are still drained.
        self.watch_rx = Some(watch_rx);
    }

    fn toggle_watch_mode(&mut self) {
        if !self.watch_capability.supports_live_watch() {
            return;
        }
        self.state.toggle_watch_mode();
        self.state.save();
        let waker = self.worker_waker.lock().ok().and_then(|slot| slot.clone());
        if let Some(waker) = waker {
            self.start_watcher(waker, None);
        } else {
            if let Some(handle) = self.watch_handle.take() {
                handle.stop();
            }
            self.watch_rx = None;
        }
    }

    fn set_status(&mut self, next: StatusKind) {
        if self.status != next || next == StatusKind::Done || next == StatusKind::Failed {
            self.status = next;
            self.status_changed_at = Instant::now();
            if next == StatusKind::Done {
                self.wordmark_sheen_started_at = Some(Instant::now());
            }
        }
    }

    fn enqueue_translation(&mut self, text: String) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let normalized = normalize_text(trimmed);
        if should_skip_duplicate_in_flight(
            self.status,
            self.in_flight_query.as_deref(),
            &normalized,
        ) {
            return;
        }
        if let Ok(mut guard) = self.echo_guard.lock() {
            guard.record_input(&normalized, Instant::now());
        }
        let gen = self.latest_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.copied_until = None;
        let job = TranslationJob {
            generation: gen,
            text: trimmed.to_owned(),
        };
        match &self.worker_tx {
            Some(tx) if tx.send(Some(job)).is_ok() => {
                self.in_flight_query = Some(normalized);
                self.set_status(StatusKind::Working);
            }
            _ => {
                self.in_flight_query = None;
                self.content = DisplayContent::Error("translation worker stopped".to_owned());
                self.set_status(StatusKind::Failed);
            }
        }
    }

    fn dispatch_launch_request(&mut self, request: LaunchRequest) {
        match request {
            LaunchRequest::Open => {}
            LaunchRequest::FromSelection => self.spawn_selection_read(SelectionSource::Selection),
            LaunchRequest::FromClipboard => self.spawn_selection_read(SelectionSource::Clipboard),
            LaunchRequest::Text(text) => self.enqueue_translation(text),
        }
    }

    /// Reads the requested selection off the UI thread so a slow clipboard owner
    /// never blocks window rendering or input handling.
    fn spawn_selection_read(&self, source: SelectionSource) {
        let tx = self.trigger_tx.clone();
        let waker_slot = Arc::clone(&self.worker_waker);
        let fallback =
            if source == SelectionSource::Selection && self.effective_watch_mode().is_select() {
                self.watch_handle
                    .as_ref()
                    .map(WatchHandle::cleared_fallback)
            } else {
                None
            };
        let _ = thread::Builder::new()
            .name("glossa-selection-read".into())
            .spawn(move || {
                let outcome = match platform::read_selection(source) {
                    Ok(Some(text)) => Some(Ok(text)),
                    Ok(None) => {
                        // Genuinely empty selections stay quiet unless a recently
                        // auto-cleared selection is recoverable; Err never falls back.
                        let recovered = fallback.and_then(|slot| {
                            slot.take().or_else(|| {
                                thread::sleep(Duration::from_millis(25));
                                slot.take()
                            })
                        });
                        recovered.map(Ok)
                    }
                    Err(err) => Some(Err(err)),
                };
                if let Some(outcome) = outcome {
                    if tx.send(outcome).is_ok() {
                        wake(&waker_slot);
                    }
                }
            });
    }

    fn drain_background_events(&mut self) {
        while let Ok(result) = self.trigger_rx.try_recv() {
            match result {
                Ok(text) => self.enqueue_translation(text),
                Err(err) => {
                    self.in_flight_query = None;
                    self.content = DisplayContent::Error(err.to_string());
                    self.set_status(StatusKind::Failed);
                }
            }
        }
        let mut pending_watch = Vec::new();
        if let Some(rx) = &self.watch_rx {
            while let Ok(update) = rx.try_recv() {
                pending_watch.push(update);
            }
        }
        let batch_gen = self.latest_generation.load(Ordering::Relaxed);
        let mut latest_watch = None;
        for update in pending_watch {
            match update {
                WatchUpdate::Event(event) => {
                    if event
                        .seen_generation
                        .is_none_or(|seen_gen| seen_gen == batch_gen)
                    {
                        latest_watch = Some(event);
                    }
                }
                WatchUpdate::Degraded(reason) => {
                    // Tier 2 Degraded Capability: switch to manual typing and stop
                    // the watcher, leaving status neutral (never red).
                    self.watch_capability = WatchCapability::Degraded(reason);
                    if let Some(handle) = self.watch_handle.take() {
                        handle.stop();
                    }
                    self.watch_rx = None;
                }
            }
        }
        if let Some(event) = latest_watch {
            self.enqueue_translation(event.text);
        }

        let current_gen = self.latest_generation.load(Ordering::Relaxed);
        while let Ok(update) = self.worker_rx.try_recv() {
            match update {
                WorkerUpdate::Done(gen, query, result) if gen == current_gen => {
                    let plain = result.output.plain_text();
                    if let Ok(mut guard) = self.echo_guard.lock() {
                        guard.record_output(&plain);
                    }
                    self.in_flight_query = None;
                    self.content = DisplayContent::Result { query, result };
                    self.set_status(StatusKind::Done);
                }
                WorkerUpdate::Failed(gen, msg) if gen == current_gen => {
                    self.in_flight_query = None;
                    self.content = DisplayContent::Error(msg);
                    self.set_status(StatusKind::Failed);
                }
                _ => {}
            }
        }
    }

    fn copyable_plain_text(&self) -> Option<String> {
        match &self.content {
            DisplayContent::Result { result, .. } => Some(result.output.plain_text()),
            _ => None,
        }
    }

    fn dot_phase(&self, theme: &Theme) -> (DotPhase, bool) {
        let elapsed = self.status_changed_at.elapsed().as_secs_f32();
        match self.status {
            StatusKind::Waiting => (DotPhase::Idle, false),
            StatusKind::Working => (
                DotPhase::Working {
                    elapsed_secs: elapsed,
                },
                true,
            ),
            StatusKind::Done | StatusKind::Failed => {
                let progress = (elapsed / SETTLE_BLOOM_SECS).clamp(0.0, 1.0);
                (
                    DotPhase::Settled {
                        color: self.status.settled_color(theme),
                        bloom_progress: progress,
                    },
                    progress < 1.0,
                )
            }
        }
    }

    fn flush_dirty_state(&mut self, force: bool) {
        let Some(since) = self.state_dirty_since else {
            return;
        };
        if force || since.elapsed() >= RESIZE_SAVE_DEBOUNCE {
            self.state.save();
            self.state_dirty_since = None;
        }
    }

    fn shutdown(&mut self) {
        self.flush_dirty_state(true);
        if let Some(handle) = self.watch_handle.take() {
            handle.stop();
        }
        self.watch_rx = None;
        // Drop the sole job sender so the async worker cancels any in-flight
        // HTTP request and exits cleanly before joining.
        drop(self.worker_tx.take());
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for GlossaApp {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl App for GlossaApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        let waker = app.waker();
        if let Ok(mut slot) = self.worker_waker.lock() {
            if slot.is_none() {
                *slot = Some(waker.clone());
            }
        }
        self.instance.wake_with(waker.clone());

        if !self.watch_started {
            self.watch_started = true;
            let initial_trigger = if self.watch_capability == WatchCapability::Available {
                let mode = self.effective_watch_mode();
                match self.initial_request {
                    Some(LaunchRequest::FromClipboard) if mode == WatchMode::Copy => {
                        self.initial_request = None;
                        Some(SelectionSource::Clipboard)
                    }
                    Some(LaunchRequest::FromSelection) if mode == WatchMode::Select => {
                        self.initial_request = None;
                        Some(SelectionSource::Selection)
                    }
                    _ => None,
                }
            } else {
                // Let `dispatch_launch_request` run a one-shot read so
                // `GLOSSA_NO_WATCH=1` still translates and missing `wl-clipboard`
                // surfaces as a Tier 3 Action Error.
                None
            };
            self.start_watcher(waker.clone(), initial_trigger);
        }

        if let Some(initial) = self.initial_request.take() {
            self.dispatch_launch_request(initial);
        }

        let activations: Vec<_> = self.instance.activations().collect();
        for activation in activations {
            let raw_args: Vec<String> = activation
                .args()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            if let Ok(CliAction::Run(request)) = parse_args(raw_args) {
                self.dispatch_launch_request(request);
            }
            app.focus_window_with_token(Window::MAIN, activation.activation_token());
        }

        self.drain_background_events();
        self.flush_dirty_state(false);

        if app.windows().is_empty() {
            self.shutdown();
            app.quit();
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        // Persist resized window dimensions with debounce.
        let (win_w, win_h) = ui.window_size();
        if win_w > 0.0 && win_h > 0.0 && self.state.set_window_size(win_w, win_h) {
            self.state_dirty_since = Some(Instant::now());
        }

        // Inline font-size shortcuts (Ctrl/Cmd + =/+/-/0).
        let zoomed_in = ui.shortcut_pressed(Shortcut::command('='))
            || ui.shortcut_pressed(Shortcut::command('+'))
            || ui.shortcut_pressed(Shortcut::command('=').shift());
        let font_changed = if zoomed_in {
            self.state.zoom_in()
        } else if ui.shortcut_pressed(Shortcut::command('-')) {
            self.state.zoom_out()
        } else if ui.shortcut_pressed(Shortcut::command('0')) {
            self.state.zoom_reset()
        } else {
            false
        };
        if font_changed {
            self.state.save();
        }

        let theme = ui.theme();
        let font_size = self.state.font_size;
        let rule_color = theme.accent.alpha(0.42);
        let (dot_phase, dot_animating) = self.dot_phase(&theme);

        let now = Instant::now();
        let copy_active = self.copied_until.is_some_and(|until| now < until);
        if !copy_active {
            self.copied_until = None;
        }
        let focus_ripple = self.focus_ripple_started_at.and_then(|started| {
            let progress = started.elapsed().as_secs_f32() / FOCUS_RIPPLE_SECS;
            (progress < 1.0).then_some(progress)
        });
        if focus_ripple.is_none() {
            self.focus_ripple_started_at = None;
        }
        let wordmark_sheen = self.wordmark_sheen_started_at.and_then(|started| {
            let progress = started.elapsed().as_secs_f32() / WORDMARK_SHEEN_SECS;
            (progress < 1.0).then_some(progress)
        });
        if wordmark_sheen.is_none() {
            self.wordmark_sheen_started_at = None;
        }
        if dot_animating || copy_active || focus_ripple.is_some() || wordmark_sheen.is_some() {
            ui.request_repaint();
        }

        let has_copyable = matches!(self.content, DisplayContent::Result { .. });
        let is_select_mode = self.effective_watch_mode().is_select();
        let (empty_prompt, empty_hint) =
            empty_view_copy(self.watch_capability, self.effective_watch_mode());

        // Per-control independent hover animations (non-interactive chrome stays quiet).
        let close_reveal = ui.animate("close_hover", if self.close_hovered { 1.0 } else { 0.0 });
        let close_alpha = 0.56 + 0.44 * close_reveal;
        let slot_reveal = ui.animate(
            "dock_reveal",
            if self.input_focused || self.input_hovered {
                1.0
            } else {
                0.0
            },
        );
        let select_reveal = ui.animate("select_hover", if self.select_hovered { 1.0 } else { 0.0 });
        let select_alpha = 0.42 + 0.58 * select_reveal;
        let copy_reveal = ui.animate(
            "copy_hover",
            if has_copyable && self.copy_hovered {
                1.0
            } else {
                0.0
            },
        );
        let copy_alpha = if copy_active {
            1.0
        } else {
            0.38 + 0.62 * copy_reveal
        };
        let slot_visual = InputSlotVisual {
            reveal: slot_reveal,
            focused: self.input_focused,
            focus_ripple,
        };

        self.window_focused
            .store(ui.window_focused(), Ordering::Relaxed);

        let mut close_requested = false;
        let mut submit_text: Option<String> = None;
        let mut toggle_select_clicked = false;
        let mut copy_clicked = false;
        let mut next_close_hovered = false;
        let mut next_input_hovered = false;
        let mut next_select_hovered = false;
        let mut next_copy_hovered = false;
        let mut next_input_focused = false;

        ui.column()
            .w_fill()
            .h_fill()
            .px(12)
            .pt(7)
            .pb(8)
            .gap(6)
            .children(|ui| {
                // 1. Frameless whisper header: 4.8° Book-Lift vector wordmark + quiet Close.
                ui.container(Style::row().w_fill().items_center().gap(6))
                    .drag_window()
                    .children(|ui| {
                        ui.canvas(WORDMARK_WIDTH, WORDMARK_HEIGHT)
                            .pointer_events_none()
                            .paint(|p| paint_wordmark(p, wordmark_sheen));
                        ui.spacer();
                        let (clicked, hovered) =
                            ghost_icon_button(ui, IconName::Close, close_alpha, false);
                        next_close_hovered = hovered;
                        if clicked {
                            close_requested = true;
                        }
                    });

                // 2. Main editorial viewport (Empty / Word / Prose / Error).
                ui.scroll()
                    .w_fill()
                    .h_fill()
                    .children(|ui| match &self.content {
                        DisplayContent::Empty => {
                            ui.container(Style::column().w_fill().h_fill().center().gap(10))
                                .children(|ui| {
                                    ui.text(empty_prompt)
                                        .text_size(font_size)
                                        .text_color(theme.muted_foreground.alpha(0.86));

                                    // Frameless shortcut guide (zero keycap pills).
                                    ui.container(Style::row().items_baseline().gap(6)).children(
                                        |ui| {
                                            let hint_size = (font_size - 3.0).max(10.0);
                                            let key_color = theme.foreground.alpha(0.66);
                                            let desc_color = theme.muted_foreground.alpha(0.58);
                                            ui.text("Esc")
                                                .mono()
                                                .text_size(hint_size)
                                                .text_color(key_color);
                                            ui.text("close")
                                                .text_size(hint_size)
                                                .text_color(desc_color);
                                            ui.text("·")
                                                .text_size(hint_size)
                                                .text_color(theme.muted_foreground.alpha(0.34));
                                            ui.text("Ctrl ±")
                                                .mono()
                                                .text_size(hint_size)
                                                .text_color(key_color);
                                            ui.text("size")
                                                .text_size(hint_size)
                                                .text_color(desc_color);
                                        },
                                    );

                                    if let Some(hint) = empty_hint {
                                        ui.text(hint)
                                            .text_size((font_size - 4.0).max(10.0))
                                            .text_color(theme.warning.alpha(0.9));
                                    }
                                });
                        }
                        DisplayContent::Error(err) => {
                            margin_rule_block(ui, theme.danger.alpha(0.6), |ui| {
                                ui.text(format_args!("Failed: {err}"))
                                    .text_size(font_size)
                                    .text_color(theme.danger)
                                    .w_fill()
                                    .selectable();
                            });
                        }
                        DisplayContent::Result { query, result } => match &result.output {
                            TranslationOutput::WordCard(card) => {
                                ui.column().w_fill().gap(10).children(|ui| {
                                    // Headword + frameless Phonemic Transcription (/…/).
                                    // CPUI's `flex_wrap()` falls back to top alignment for
                                    // `Align::Baseline`, so use a non-wrapping baseline row when
                                    // the pair fits and stack cleanly on narrow windows.
                                    let head_size = font_size + 4.0;
                                    let ipa_size = (font_size - 2.5).max(10.5);
                                    let approx_row_w = card.ipa.as_ref().map_or(0.0, |ipa| {
                                        card.headword.chars().count() as f32 * head_size * 0.62
                                            + ipa.chars().count() as f32 * ipa_size * 0.65
                                            + 12.0
                                    });
                                    let stack_headword = card.ipa.is_some()
                                        && win_w > 0.0
                                        && approx_row_w > (win_w - 28.0);

                                    ui.column().w_fill().gap(8).children(|ui| {
                                        let head_style = if stack_headword {
                                            Style::column().w_fill().gap(2)
                                        } else {
                                            Style::row().w_fill().items_baseline().gap(8)
                                        };
                                        ui.container(head_style).children(|ui| {
                                            ui.text(&card.headword)
                                                .text_size(head_size)
                                                .font_bold()
                                                .selectable();
                                            if let Some(ipa) = &card.ipa {
                                                ui.text(ipa)
                                                    .mono()
                                                    .text_size(ipa_size)
                                                    .text_color(theme.muted_foreground.alpha(0.84))
                                                    .selectable();
                                            }
                                        });
                                        section_divider(ui, theme.border);
                                    });

                                    // <gramGrp> standalone POS header + Book-Spine Sense Blocks.
                                    ui.column().w_fill().gap(13).children(|ui| {
                                        let pos_size = (font_size - 3.5).max(9.5);
                                        let en_size = (font_size - 2.0).max(10.5);
                                        for block in &card.blocks {
                                            ui.column().w_fill().gap(5).children(|ui| {
                                                ui.text(pos_title(&block.pos).to_ascii_uppercase())
                                                    .text_size(pos_size)
                                                    .font_bold()
                                                    .text_color(theme.accent);

                                                margin_rule_block(ui, rule_color, |ui| {
                                                    if let Some(joined) = join_zh(&block.zh) {
                                                        ui.text(joined)
                                                            .text_size(font_size)
                                                            .line_height(font_size * 1.52)
                                                            .font_medium()
                                                            .w_fill()
                                                            .selectable();
                                                    }
                                                    if !block.en.is_empty() {
                                                        ui.rich_text::<()>(|rt| {
                                                            for (idx, gloss) in block
                                                                .en
                                                                .iter()
                                                                .take(MAX_EN_GLOSSES)
                                                                .enumerate()
                                                            {
                                                                if idx > 0 {
                                                                    rt.text("\n");
                                                                }
                                                                rt.text(format_args!(
                                                                    "{}. {gloss}",
                                                                    idx + 1
                                                                ));
                                                            }
                                                        })
                                                        .text_size(en_size)
                                                        .line_height(en_size * 1.44)
                                                        .muted()
                                                        .w_fill()
                                                        .selectable();
                                                    }
                                                });
                                            });
                                        }
                                    });
                                });
                            }
                            TranslationOutput::Text(text) => {
                                let incipit = format_incipit(query);
                                let incipit_size = (font_size - 2.0).max(11.0);
                                let incipit_h = (incipit_size * 1.55).ceil();
                                let incipit_font = Font::ui(incipit_size);
                                let incipit_color = theme.muted_foreground.alpha(0.84);
                                let prose_leading = match detect_direction(text) {
                                    Direction::ToEnglish => font_size * 1.70,
                                    Direction::ToSimplifiedChinese => font_size * 1.54,
                                };

                                ui.column().w_fill().gap(10).children(|ui| {
                                    // Edge-Fade Incipit + 1px hairline divider.
                                    ui.column().w_fill().gap(7).children(|ui| {
                                        ui.canvas(Sizing::FILL, incipit_h)
                                            .pointer_events_none()
                                            .paint(|p| {
                                                paint_incipit(
                                                    p,
                                                    &incipit,
                                                    incipit_font,
                                                    incipit_color,
                                                    theme.background,
                                                );
                                            });
                                        section_divider(ui, theme.border);
                                    });

                                    // Book-Spine Margin Rule carrying primary translation.
                                    margin_rule_block(ui, rule_color, |ui| {
                                        ui.text(text)
                                            .text_size(font_size)
                                            .line_height(prose_leading)
                                            .w_fill()
                                            .selectable();
                                    });
                                });
                            }
                        },
                    });

                // 3. Whisper-quiet bottom dock: [dot] [blank slot] [optional select toggle] [copy]
                ui.container(Style::row().w_fill().gap(5).items_center())
                    .children(|ui| {
                        ui.canvas(16, 16)
                            .pointer_events_none()
                            .paint(|p| paint_status_dot(p, dot_phase));

                        let pad_x = INPUT_RIPPLE_BLEED + 7.0;
                        let pad_y = INPUT_RIPPLE_BLEED + 4.0;
                        let ((), shell_resp) = ui
                            .container(Style::stack().w_fill())
                            .children_with_response(|ui| {
                                ui.canvas(Sizing::FILL, Sizing::FILL)
                                    .pointer_events_none()
                                    .paint(|p| paint_input_slot(p, slot_visual));

                                ui.container(Style::row().w_fill().px(pad_x).py(pad_y))
                                    .children(|ui| {
                                        let input_resp = ui
                                            .text_input(&mut self.input)
                                            .unframed()
                                            .w_fill()
                                            .response();
                                        if input_resp.hovered() {
                                            next_input_hovered = true;
                                        }
                                        next_input_focused = input_resp.focused();
                                        if input_resp.submitted() {
                                            submit_text = Some(self.input.clone());
                                        }

                                        // Do not close the window on Esc while composing with an IME.
                                        let ime_active = ui
                                            .ime_on(&input_resp)
                                            .is_some_and(|ime| !ime.preedit().is_empty());
                                        if !ime_active && ui.key_pressed(Key::Escape) {
                                            close_requested = true;
                                        }
                                    });
                            });
                        if shell_resp.hovered() {
                            next_input_hovered = true;
                        }

                        if self.watch_capability.supports_live_watch() {
                            let (clicked, hovered) =
                                select_mode_button(ui, is_select_mode, select_alpha);
                            next_select_hovered = hovered;
                            if clicked {
                                toggle_select_clicked = true;
                            }
                        }

                        let copy_icon = if copy_active {
                            IconName::Check
                        } else {
                            IconName::Copy
                        };
                        let (clicked, hovered) =
                            ghost_icon_button(ui, copy_icon, copy_alpha, !has_copyable);
                        next_copy_hovered = hovered;
                        if clicked {
                            copy_clicked = true;
                        }
                    });
            });

        if !self.input_focused && next_input_focused {
            self.focus_ripple_started_at = Some(Instant::now());
            ui.request_repaint();
        }
        if self.close_hovered != next_close_hovered
            || self.input_hovered != next_input_hovered
            || self.input_focused != next_input_focused
            || self.select_hovered != next_select_hovered
            || self.copy_hovered != next_copy_hovered
        {
            ui.request_repaint();
        }
        self.close_hovered = next_close_hovered;
        self.input_hovered = next_input_hovered;
        self.input_focused = next_input_focused;
        self.select_hovered = next_select_hovered;
        self.copy_hovered = next_copy_hovered;

        if toggle_select_clicked {
            self.toggle_watch_mode();
        }

        if let Some(text) = submit_text {
            self.enqueue_translation(text);
        }

        if copy_clicked {
            if let Some(plain) = self.copyable_plain_text() {
                if let Ok(mut guard) = self.echo_guard.lock() {
                    guard.record_output(&plain);
                }
                ui.copy_text(&plain);
                self.copied_until = Some(Instant::now() + Duration::from_secs(2));
            }
        }

        if close_requested {
            self.shutdown();
            ui.quit();
        }
    }
}

fn empty_view_copy(
    capability: WatchCapability,
    watch_mode: WatchMode,
) -> (&'static str, Option<&'static str>) {
    match (capability, watch_mode) {
        (WatchCapability::Available, WatchMode::Select) => ("Type or Select", None),
        (WatchCapability::Available, WatchMode::Copy) => ("Type or Copy", None),
        (WatchCapability::DisabledByEnv, _) => ("Type to translate", None),
        (WatchCapability::Degraded(reason), _) => ("Type to translate", Some(reason.hint())),
    }
}

fn spawn_worker(
    mut translator: Translator,
    mut job_rx: watch::Receiver<Option<TranslationJob>>,
    tx: Sender<WorkerUpdate>,
    latest_generation: Arc<AtomicU64>,
    waker_slot: Arc<Mutex<Option<Waker>>>,
) -> Result<thread::JoinHandle<()>, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("async runtime init failed: {err}"))?;

    thread::Builder::new()
        .name("glossa-worker".into())
        .spawn(move || {
            rt.block_on(async move {
                let mut pending: Option<TranslationJob> = None;
                let mut last_network_start: Option<Instant> = None;

                loop {
                    let job = match pending.take() {
                        Some(job) => job,
                        None => {
                            if job_rx.changed().await.is_err() {
                                break;
                            }
                            match job_rx.borrow_and_update().clone() {
                                Some(job) => job,
                                None => continue,
                            }
                        }
                    };

                    if job.generation != latest_generation.load(Ordering::Relaxed) {
                        continue;
                    }

                    // Cache hits return immediately without pacing or network I/O.
                    if let Some(result) = translator.cached_word(&job.text) {
                        if job.generation == latest_generation.load(Ordering::Relaxed) {
                            let _ = tx.send(WorkerUpdate::Done(job.generation, job.text, result));
                            wake(&waker_slot);
                        }
                        continue;
                    }

                    // Cancellable 100ms minimum interval between uncached network starts
                    // so rapid Copy bursts cannot flood upstream endpoints while a newer
                    // superseding job still overrides immediately.
                    if let Some(prev) = last_network_start {
                        let elapsed = prev.elapsed();
                        if elapsed < MIN_NETWORK_INTERVAL {
                            let wait_res = {
                                let wait =
                                    tokio::time::sleep(MIN_NETWORK_INTERVAL - elapsed).fuse();
                                let changed = job_rx.changed().fuse();
                                pin_mut!(wait, changed);
                                select_biased! {
                                    res = changed => Some(res),
                                    _ = wait => None,
                                }
                            };
                            if let Some(res) = wait_res {
                                if res.is_err() {
                                    break;
                                }
                                pending = job_rx.borrow_and_update().clone();
                                continue;
                            }
                        }
                    }

                    last_network_start = Some(Instant::now());
                    enum RaceOutcome {
                        Completed(Result<TranslationResult, glossa::translate::TranslateError>),
                        Changed,
                        Closed,
                    }
                    let race = {
                        let work = translator.translate(&job.text).fuse();
                        let changed = job_rx.changed().fuse();
                        pin_mut!(work, changed);
                        select_biased! {
                            res = changed => {
                                if res.is_err() {
                                    RaceOutcome::Closed
                                } else {
                                    RaceOutcome::Changed
                                }
                            }
                            res = work => RaceOutcome::Completed(res),
                        }
                    };
                    let outcome = match race {
                        RaceOutcome::Closed => break,
                        RaceOutcome::Changed => {
                            pending = job_rx.borrow_and_update().clone();
                            continue;
                        }
                        RaceOutcome::Completed(res) => res,
                    };

                    if job.generation == latest_generation.load(Ordering::Relaxed) {
                        let update = match outcome {
                            Ok(result) => {
                                glossa::debug_log!(
                                    "translated via {}: {} chars",
                                    result.source.status_label(),
                                    result.output.plain_text().chars().count()
                                );
                                WorkerUpdate::Done(job.generation, job.text, result)
                            }
                            Err(err) => {
                                glossa::debug_log!("translation failed: {err}");
                                WorkerUpdate::Failed(job.generation, err.to_string())
                            }
                        };
                        let _ = tx.send(update);
                        wake(&waker_slot);
                    }
                }
                drop(translator);
            });
            rt.shutdown_timeout(WORKER_SHUTDOWN_TIMEOUT);
        })
        .map_err(|err| format!("failed to spawn translation worker: {err}"))
}

fn should_skip_duplicate_in_flight(
    status: StatusKind,
    in_flight_query: Option<&str>,
    incoming_normalized: &str,
) -> bool {
    status == StatusKind::Working && in_flight_query == Some(incoming_normalized)
}

fn wake(slot: &Arc<Mutex<Option<Waker>>>) {
    if let Ok(guard) = slot.lock() {
        if let Some(waker) = guard.as_ref() {
            waker.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui_desktop::Acquired;
    use glossa::clipboard::{DegradedReason, WatchEvent};

    fn test_app() -> GlossaApp {
        static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let id = format!(
            "io.github.attackeriv.glossa.test.{}.{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        );
        let instance = match SingleInstance::acquire(&id) {
            Ok(Acquired::Held(instance)) => instance,
            other => panic!("expected fresh single-instance lock: {other:?}"),
        };
        let mut app = GlossaApp::new(instance, AppState::default(), LaunchRequest::Open)
            .expect("GlossaApp initializes offline");
        // Prevent filesystem writes on drop if any state method marks dirty.
        app.state_dirty_since = None;
        app
    }

    #[test]
    fn empty_view_copy_covers_all_capability_and_mode_combinations() {
        use DegradedReason as D;
        use WatchCapability as C;
        use WatchMode as M;

        assert_eq!(
            empty_view_copy(C::Available, M::Copy),
            ("Type or Copy", None)
        );
        assert_eq!(
            empty_view_copy(C::Available, M::Select),
            ("Type or Select", None)
        );
        for mode in [M::Copy, M::Select] {
            assert_eq!(
                empty_view_copy(C::DisabledByEnv, mode),
                ("Type to translate", None)
            );
            for reason in [
                D::NonWaylandSession,
                D::MissingWlClipboard,
                D::UnsupportedWaylandDataControl,
                D::UnsupportedPlatform,
            ] {
                assert_eq!(
                    empty_view_copy(C::Degraded(reason), mode),
                    ("Type to translate", Some(reason.hint()))
                );
            }
        }
    }

    #[test]
    fn tier2_degradation_keeps_status_neutral_and_hides_select() {
        let mut app = test_app();
        app.watch_capability = WatchCapability::Available;
        app.status = StatusKind::Waiting;
        app.content = DisplayContent::Empty;
        let (watch_tx, watch_rx) = mpsc::channel::<WatchUpdate>();
        app.watch_rx = Some(watch_rx);

        watch_tx
            .send(WatchUpdate::Degraded(DegradedReason::MissingWlClipboard))
            .unwrap();
        app.drain_background_events();

        assert_eq!(
            app.watch_capability,
            WatchCapability::Degraded(DegradedReason::MissingWlClipboard)
        );
        assert!(!app.watch_capability.supports_live_watch());
        assert_eq!(app.status, StatusKind::Waiting);
        assert_eq!(
            app.status.settled_color(&Theme::light()),
            Theme::light().muted_foreground
        );
        assert!(matches!(app.content, DisplayContent::Empty));
        assert!(app.watch_handle.is_none());
        assert_eq!(
            empty_view_copy(app.watch_capability, app.effective_watch_mode()),
            (
                "Type to translate",
                Some("Install wl-clipboard for live Copy / Select")
            )
        );
    }

    #[test]
    fn tier3_selection_read_error_turns_status_and_margin_rule_red() {
        let mut app = test_app();
        app.watch_capability = WatchCapability::Degraded(DegradedReason::MissingWlClipboard);
        app.status = StatusKind::Waiting;
        app.in_flight_query = Some("stale".into());

        app.trigger_tx
            .send(Err(SelectionReadError::MissingWlClipboard))
            .unwrap();
        app.drain_background_events();

        assert_eq!(app.status, StatusKind::Failed);
        assert!(app.in_flight_query.is_none());
        assert_eq!(
            app.status.settled_color(&Theme::dark()),
            Theme::dark().danger
        );
        match &app.content {
            DisplayContent::Error(msg) => {
                assert_eq!(msg, "wl-paste not found — install wl-clipboard")
            }
            _ => panic!("expected DisplayContent::Error, got empty or result"),
        }
        // Capability stays degraded; the status dot color belongs to Tier 3.
        assert!(!app.watch_capability.supports_live_watch());
    }

    #[test]
    fn watch_text_events_still_reach_translation_enqueue() {
        let mut app = test_app();
        app.watch_capability = WatchCapability::Available;
        let (watch_tx, watch_rx) = mpsc::channel::<WatchUpdate>();
        app.watch_rx = Some(watch_rx);

        watch_tx
            .send(WatchUpdate::Event(WatchEvent {
                text: "conserve".into(),
                seen_generation: None,
            }))
            .unwrap();
        app.drain_background_events();

        // Watch text enters translation (Working status with an in-flight query).
        assert_eq!(app.status, StatusKind::Working);
        assert_eq!(app.in_flight_query.as_deref(), Some("conserve"));
    }

    #[test]
    fn duplicate_in_flight_query_is_skipped_only_while_working() {
        assert!(should_skip_duplicate_in_flight(
            StatusKind::Working,
            Some("marginal gloss"),
            "marginal gloss"
        ));
        assert!(!should_skip_duplicate_in_flight(
            StatusKind::Working,
            Some("marginal gloss"),
            "other text"
        ));
        assert!(!should_skip_duplicate_in_flight(
            StatusKind::Done,
            Some("marginal gloss"),
            "marginal gloss"
        ));
        assert!(!should_skip_duplicate_in_flight(
            StatusKind::Working,
            None,
            "marginal gloss"
        ));
    }

    #[test]
    fn embedded_app_icon_decodes_to_64x64_bitmap() {
        let icon = app_icon_bitmap().expect("embedded PNG icon should decode");
        assert_eq!(icon.size(), (64, 64));
    }

    #[test]
    fn build_cpui_theme_returns_none_for_empty_system_theme() {
        assert!(build_cpui_theme(&SystemTheme::default()).is_none());
    }

    #[test]
    fn build_cpui_theme_supports_dark_mode_and_accent_override_without_full_palette() {
        let accent = Rgb::new(0x00, 0x78, 0xD4);
        let theme = build_cpui_theme(&SystemTheme {
            dark_mode: Some(true),
            accent: Some(accent),
            ..SystemTheme::default()
        })
        .expect("accent + dark_mode should produce theme");

        assert_eq!(theme.background, Theme::dark().background);
        assert_eq!(theme.foreground, Theme::dark().foreground);
        assert_eq!(theme.accent, to_color(accent));
        assert_eq!(theme.ring, to_color(accent).alpha(0.32));
        assert_eq!(theme.selection, to_color(accent).alpha(0.24));

        let light = build_cpui_theme(&SystemTheme {
            dark_mode: Some(false),
            accent: Some(accent),
            ..SystemTheme::default()
        })
        .expect("light mode + accent should produce theme");
        assert_eq!(light.background, Theme::light().background);
        assert_eq!(light.accent, to_color(accent));
    }

    #[test]
    fn build_cpui_theme_preserves_full_palette_overrides() {
        let bg = Rgb::new(0x1E, 0x1E, 0x2E);
        let fg = Rgb::new(0xCD, 0xD6, 0xF4);
        let accent = Rgb::new(0x89, 0xB4, 0xFA);
        let theme = build_cpui_theme(&SystemTheme {
            background: Some(bg),
            foreground: Some(fg),
            accent: Some(accent),
            ..SystemTheme::default()
        })
        .expect("full palette should produce theme");

        assert_eq!(theme.background, to_color(bg));
        assert_eq!(theme.foreground, to_color(fg));
        assert_eq!(theme.accent, to_color(accent));
    }
}
