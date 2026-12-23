//! Thin CPU-rendered **CPUI** shell for `glossa`.
//!
//! All domain logic lives in the UI-agnostic `glossa` library crate; this module
//! renders the frameless floating overlay, Book-Spine editorial layout, whisper
//! input dock, and lifecycle hooks.

use crate::brand::{
    paint_incipit, paint_input_slot, paint_status_dot, paint_wordmark, DotPhase, InputSlotVisual,
    FOCUS_RIPPLE_SECS, INPUT_RIPPLE_BLEED, SETTLE_BLOOM_SECS, WORDMARK_HEIGHT, WORDMARK_WIDTH,
};
use cpui::{
    App, AppControl, Color, CursorIcon, Font, FontSpec, IconName, Key, Options, Shortcut, Sizing,
    Style, Theme, Ui, Waker, Window,
};
use cpui_desktop::SingleInstance;
use glossa::cli::{parse_args, CliAction, LaunchRequest};
use glossa::clipboard::{EchoGuard, SelectionSource};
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

pub const APP_ID: &str = "io.github.attackeriv.glossa";
const WINDOW_TITLE: &str = "GLOSSA";
const RESIZE_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);
const INCIPIT_MAX_CHARS: usize = 160;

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

enum WorkerUpdate {
    Working(u64),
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

/// Builds the initial `cpui::Options` from persisted **App State** and
/// optional platform desktop palette/font overrides.
pub fn window_options(state: &AppState) -> Options {
    let mut options = Options::new(WINDOW_TITLE)
        .app_id(APP_ID)
        .size(state.width, state.height)
        .min_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
        .decorations(false)
        .always_on_top(true);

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
    let bg_rgb = sys.background?;
    let fg_rgb = sys.foreground?;
    let is_dark = bg_rgb.is_dark();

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
fn ghost_icon_button(ui: &mut Ui<'_>, icon: IconName, alpha: f32, disabled: bool) -> bool {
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
    if !disabled && resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    !disabled && resp.clicked()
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
    content: DisplayContent,
    copied_until: Option<Instant>,
    hdr_hovered: bool,
    dock_hovered: bool,
    input_focused: bool,
    focus_ripple_started_at: Option<Instant>,
    window_focused: Arc<AtomicBool>,
    echo_guard: Arc<Mutex<EchoGuard>>,
    latest_generation: Arc<AtomicU64>,
    worker_tx: Sender<(u64, String)>,
    worker_rx: Receiver<WorkerUpdate>,
    worker_waker: Arc<Mutex<Option<Waker>>>,
    watch_rx: Receiver<String>,
    watch_tx: Sender<String>,
    watch_started: bool,
    watch_handle: Option<WatchHandle>,
    initial_request: Option<LaunchRequest>,
}

impl GlossaApp {
    pub fn new(
        instance: SingleInstance,
        state: AppState,
        initial_request: LaunchRequest,
    ) -> Result<Self, String> {
        let translator = Translator::new().map_err(|err| err.to_string())?;
        let (worker_tx, work_rx) = mpsc::channel::<(u64, String)>();
        let (result_tx, worker_rx) = mpsc::channel::<WorkerUpdate>();
        let (watch_tx, watch_rx) = mpsc::channel::<String>();
        let latest_generation = Arc::new(AtomicU64::new(0));
        let worker_waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));

        spawn_worker(
            translator,
            work_rx,
            result_tx,
            Arc::clone(&latest_generation),
            Arc::clone(&worker_waker),
        );

        let initial_request = match initial_request {
            LaunchRequest::Open => None,
            other => Some(other),
        };

        Ok(Self {
            instance,
            state,
            state_dirty_since: None,
            input: String::new(),
            status: StatusKind::Waiting,
            status_changed_at: Instant::now(),
            content: DisplayContent::Empty,
            copied_until: None,
            hdr_hovered: false,
            dock_hovered: false,
            input_focused: false,
            focus_ripple_started_at: None,
            window_focused: Arc::new(AtomicBool::new(true)),
            echo_guard: Arc::new(Mutex::new(EchoGuard::new())),
            latest_generation,
            worker_tx,
            worker_rx,
            worker_waker,
            watch_rx,
            watch_tx,
            watch_started: false,
            watch_handle: None,
            initial_request,
        })
    }

    fn set_status(&mut self, next: StatusKind) {
        if self.status != next || next == StatusKind::Done || next == StatusKind::Failed {
            self.status = next;
            self.status_changed_at = Instant::now();
        }
    }

    fn enqueue_translation(&mut self, text: String) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let gen = self.latest_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.set_status(StatusKind::Working);
        self.copied_until = None;
        let _ = self.worker_tx.send((gen, trimmed.to_owned()));
    }

    fn dispatch_launch_request(&mut self, request: LaunchRequest) {
        match request {
            LaunchRequest::Open => {}
            LaunchRequest::FromPrimary => self.spawn_selection_read(SelectionSource::Primary),
            LaunchRequest::FromClipboard => self.spawn_selection_read(SelectionSource::Clipboard),
            LaunchRequest::Text(text) => self.enqueue_translation(text),
        }
    }

    /// Reads the requested selection off the UI thread so a slow clipboard owner
    /// never blocks window rendering or input handling.
    fn spawn_selection_read(&self, source: SelectionSource) {
        let tx = self.watch_tx.clone();
        let waker_slot = Arc::clone(&self.worker_waker);
        let _ = thread::Builder::new()
            .name("glossa-selection-read".into())
            .spawn(move || {
                if let Some(text) = platform::read_selection(source) {
                    if tx.send(text).is_ok() {
                        wake(&waker_slot);
                    }
                }
            });
    }

    fn drain_background_events(&mut self) {
        while let Ok(text) = self.watch_rx.try_recv() {
            self.enqueue_translation(text);
        }

        let current_gen = self.latest_generation.load(Ordering::Relaxed);
        while let Ok(update) = self.worker_rx.try_recv() {
            match update {
                WorkerUpdate::Working(gen) if gen == current_gen => {
                    self.set_status(StatusKind::Working);
                }
                WorkerUpdate::Done(gen, query, result) if gen == current_gen => {
                    let plain = result.output.plain_text();
                    if let Ok(mut guard) = self.echo_guard.lock() {
                        guard.record_output(&plain);
                    }
                    self.content = DisplayContent::Result { query, result };
                    self.set_status(StatusKind::Done);
                }
                WorkerUpdate::Failed(gen, msg) if gen == current_gen => {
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
            let translate_initial_clipboard =
                matches!(self.initial_request, Some(LaunchRequest::FromClipboard));
            if translate_initial_clipboard {
                self.initial_request = None;
            }
            let watch_waker = waker.clone();
            self.watch_handle = platform::start_clipboard_watch(
                Arc::clone(&self.echo_guard),
                Arc::clone(&self.window_focused),
                translate_initial_clipboard,
                self.watch_tx.clone(),
                move || watch_waker.wake(),
            );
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
        if dot_animating || copy_active || focus_ripple.is_some() {
            ui.request_repaint();
        }

        // Smooth whisper chrome animations (header & bottom dock).
        let hdr_alpha = ui.animate("hdr_alpha", if self.hdr_hovered { 1.0 } else { 0.56 });
        let slot_reveal = ui.animate(
            "dock_reveal",
            if self.input_focused || self.dock_hovered {
                1.0
            } else {
                0.0
            },
        );
        let copy_alpha = if copy_active {
            1.0
        } else {
            0.38 + 0.62 * slot_reveal
        };
        let slot_visual = InputSlotVisual {
            reveal: slot_reveal,
            focused: self.input_focused,
            focus_ripple,
        };

        self.window_focused
            .store(ui.window_focused(), Ordering::Relaxed);

        let has_copyable = matches!(self.content, DisplayContent::Result { .. });
        let mut close_requested = false;
        let mut submit_text: Option<String> = None;
        let mut copy_clicked = false;
        let mut next_hdr_hovered = false;
        let mut next_dock_hovered = false;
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
                let ((), hdr_resp) = ui
                    .container(Style::row().w_fill().items_center().gap(6))
                    .drag_window()
                    .children_with_response(|ui| {
                        ui.canvas(WORDMARK_WIDTH, WORDMARK_HEIGHT)
                            .pointer_events_none()
                            .paint(|p| paint_wordmark(p, hdr_alpha));
                        ui.spacer();
                        if ghost_icon_button(ui, IconName::Close, hdr_alpha, false) {
                            close_requested = true;
                        }
                    });
                next_hdr_hovered = hdr_resp.hovered();

                // 2. Main editorial viewport (Empty / Word / Prose / Error).
                ui.scroll()
                    .w_fill()
                    .h_fill()
                    .children(|ui| match &self.content {
                        DisplayContent::Empty => {
                            ui.container(Style::column().w_fill().h_fill().center().gap(10))
                                .children(|ui| {
                                    ui.text("Type or Copy")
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
                                    ui.column().w_fill().gap(8).children(|ui| {
                                        ui.container(
                                            Style::row()
                                                .w_fill()
                                                .items_baseline()
                                                .flex_wrap()
                                                .gap(8),
                                        )
                                        .children(|ui| {
                                            ui.text(&card.headword)
                                                .text_size(font_size + 4.0)
                                                .font_bold()
                                                .selectable();
                                            if let Some(ipa) = &card.ipa {
                                                ui.text(ipa)
                                                    .mono()
                                                    .text_size((font_size - 2.5).max(10.5))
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

                // 3. Whisper-quiet bottom dock: [animated dot] [blank slot + click ripple] [ghost copy]
                let ((), dock_resp) = ui
                    .container(Style::row().w_fill().gap(6).items_center())
                    .children_with_response(|ui| {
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
                                            next_dock_hovered = true;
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
                            next_dock_hovered = true;
                        }

                        let copy_icon = if copy_active {
                            IconName::Check
                        } else {
                            IconName::Copy
                        };
                        if ghost_icon_button(ui, copy_icon, copy_alpha, !has_copyable) {
                            copy_clicked = true;
                        }
                    });
                if dock_resp.hovered() {
                    next_dock_hovered = true;
                }
            });

        if !self.input_focused && next_input_focused {
            self.focus_ripple_started_at = Some(Instant::now());
            ui.request_repaint();
        }
        self.hdr_hovered = next_hdr_hovered;
        self.dock_hovered = next_dock_hovered;
        self.input_focused = next_input_focused;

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

fn spawn_worker(
    translator: Translator,
    rx: Receiver<(u64, String)>,
    tx: Sender<WorkerUpdate>,
    latest_generation: Arc<AtomicU64>,
    waker_slot: Arc<Mutex<Option<Waker>>>,
) {
    let _ = thread::Builder::new()
        .name("glossa-worker".into())
        .spawn(move || {
            while let Ok((mut gen, mut text)) = rx.recv() {
                // Drain queued jobs and keep only the latest request (Latest-Wins).
                while let Ok((next_gen, next_text)) = rx.try_recv() {
                    gen = next_gen;
                    text = next_text;
                }

                if gen != latest_generation.load(Ordering::Relaxed) {
                    continue;
                }
                let _ = tx.send(WorkerUpdate::Working(gen));
                wake(&waker_slot);

                let update = match translator.translate(&text) {
                    Ok(result) => {
                        glossa::debug_log!(
                            "translated via {}: {} chars",
                            result.source.status_label(),
                            result.output.plain_text().chars().count()
                        );
                        WorkerUpdate::Done(gen, text, result)
                    }
                    Err(err) => {
                        glossa::debug_log!("translation failed: {err}");
                        WorkerUpdate::Failed(gen, err.to_string())
                    }
                };

                if gen == latest_generation.load(Ordering::Relaxed) {
                    let _ = tx.send(update);
                    wake(&waker_slot);
                }
            }
        });
}

fn wake(slot: &Arc<Mutex<Option<Waker>>>) {
    if let Ok(guard) = slot.lock() {
        if let Some(waker) = guard.as_ref() {
            waker.wake();
        }
    }
}
