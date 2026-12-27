//! Linux platform adapters: XDG paths, Wayland `wl-paste` clipboard watch, and
//! progressive GTK4/GTK3 theme/font discovery.

use crate::cli::LaunchRequest;
use crate::clipboard::{
    normalize_bounded_selection, run_trailing_debounce, DebounceInput, DegradedReason, EchoGuard,
    SelectionReadError, SelectionSource, StartupSeed, WatchCapability, WatchEvent, WatchMode,
    WatchUpdate, SELECT_DEBOUNCE,
};
use crate::theme::{Rgb, SystemTheme};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Hard cap on a single clipboard frame read by `--frame-stdin` (64 KiB).
pub const MAX_FRAME_BYTES: usize = 64 * 1024;
/// Cap on retained `wl-paste --watch` stderr text used to classify compositor refusals.
const MAX_WATCH_STDERR_BYTES: usize = 2048;
/// How long an unsettled selection auto-cleared by `--paste-once` remains
/// recoverable for an explicit forwarded `--from-selection` request.
const RECENT_CLEAR_TTL: Duration = Duration::from_secs(5);

/// Resolves `$XDG_STATE_HOME/glossa/state.toml` per XDG Base Directory Specification.
pub(super) fn state_file_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("glossa").join("state.toml"));
        }
    }
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("glossa")
            .join("state.toml"),
    )
}

/// Reads optional GTK4 (falling back to GTK3) `@define-color` palette and
/// `gtk-font-name` from `$XDG_CONFIG_HOME` without linking against GTK.
pub(super) fn load_system_theme() -> SystemTheme {
    let Some(config_dir) = xdg_config_home() else {
        return SystemTheme::default();
    };
    let mut theme = SystemTheme::default();

    for sub in ["gtk-4.0", "gtk-3.0"] {
        let dir = config_dir.join(sub);
        if !theme.has_palette() {
            if let Ok(css) = fs::read_to_string(dir.join("gtk.css")) {
                let parsed = parse_gtk_css(&css);
                if parsed.has_palette() {
                    theme.background = parsed.background;
                    theme.foreground = parsed.foreground;
                    theme.surface = parsed.surface;
                    theme.border = parsed.border;
                    theme.accent = parsed.accent;
                    theme.accent_foreground = parsed.accent_foreground;
                    theme.success = parsed.success;
                    theme.warning = parsed.warning;
                    theme.danger = parsed.danger;
                }
            }
        }
        if theme.font_family.is_none() {
            if let Ok(ini) = fs::read_to_string(dir.join("settings.ini")) {
                theme.font_family = parse_gtk_font_family(&ini);
            }
        }
    }

    theme
}

/// Reads the Wayland clipboard or primary selection once via `wl-paste`,
/// explicitly requesting UTF-8 text and capping reads at `MAX_FRAME_BYTES`.
pub(super) fn read_selection(
    source: SelectionSource,
) -> Result<Option<String>, SelectionReadError> {
    let stop = AtomicBool::new(false);
    let child_slot = Arc::new(Mutex::new(None));
    read_selection_cancellable(source, &stop, &child_slot)
}

/// Cancellable variant of [`read_selection`] whose spawned `wl-paste` child is
/// tracked in `child_slot` so [`WatchHandle::stop`] immediately kills and reaps
/// a slow or hung clipboard owner. Only actionable environment failures return
/// `Err`; empty/non-text/oversized or stopped reads return `Ok(None)`.
fn read_selection_cancellable(
    source: SelectionSource,
    stop: &AtomicBool,
    child_slot: &Arc<Mutex<Option<Child>>>,
) -> Result<Option<String>, SelectionReadError> {
    if !wayland_session() {
        return Err(SelectionReadError::NonWaylandSession);
    }
    if stop.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let mut cmd = Command::new("wl-paste");
    cmd.args(["--no-newline", "--type", "text/plain;charset=utf-8"]);
    if matches!(source, SelectionSource::Selection) {
        cmd.arg("--primary");
    }
    let mut child = match cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(SelectionReadError::MissingWlClipboard);
        }
        Err(_) => return Ok(None),
    };

    let mut stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
    };
    {
        let Ok(mut slot) = child_slot.lock() else {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        };
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        *slot = Some(child);
    }

    let mut buf = Vec::new();
    let read_ok = stdout
        .by_ref()
        .take((MAX_FRAME_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_ok();
    drop(stdout);

    let Some(mut child) = child_slot.lock().ok().and_then(|mut slot| slot.take()) else {
        // Already killed and reaped by WatchHandle::stop().
        return Ok(None);
    };

    if stop.load(Ordering::Relaxed) || !read_ok || buf.len() > MAX_FRAME_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(None);
    }

    let Ok(status) = child.wait() else {
        return Ok(None);
    };
    if !status.success() {
        return Ok(None);
    }
    Ok(parse_selection_bytes(&buf))
}

fn parse_selection_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > MAX_FRAME_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    normalize_bounded_selection(text)
}

pub(super) fn prepare_launch_request(
    request: LaunchRequest,
    raw_args: Vec<String>,
) -> (LaunchRequest, Vec<String>) {
    (request, raw_args)
}

pub(super) fn attach_parent_console() {}

/// Returns `true` on Linux desktops that are not known to float all windows by
/// default so tiling Wayland/X11 compositors (Niri, Sway, Hyprland, i3) float
/// `glossa` on open without requiring a window rule.
pub(super) fn should_float_on_open() -> bool {
    desktop_prefers_float_on_open(std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref())
}

fn desktop_prefers_float_on_open(xdg_current_desktop: Option<&str>) -> bool {
    const FLOATING_DESKTOPS: &[&str] = &[
        "GNOME",
        "KDE",
        "XFCE",
        "Cinnamon",
        "MATE",
        "LXQt",
        "LXDE",
        "Budgie",
        "Pantheon",
        "Unity",
        "Deepin",
        "Enlightenment",
    ];
    let Some(desktops) = xdg_current_desktop else {
        return true;
    };
    !desktops.split(':').any(|entry| {
        FLOATING_DESKTOPS
            .iter()
            .any(|floating| entry.eq_ignore_ascii_case(floating))
    })
}

/// Bounded length-prefixed framer run via `wl-paste --watch glossa --frame-stdin`.
pub(super) fn run_frame_stdin() -> io::Result<()> {
    let state = std::env::var("CLIPBOARD_STATE").ok();
    frame_stream(io::stdin().lock(), io::stdout().lock(), state.as_deref())
}

/// Cloneable fallback slot for a `Select`-mode selection consumed and
/// immediately auto-cleared by `wl-copy --primary --paste-once`.
#[derive(Clone, Default)]
pub(super) struct ClearedSelection {
    slot: Arc<Mutex<Option<(String, Instant)>>>,
}

impl ClearedSelection {
    pub(super) fn take(&self) -> Option<String> {
        let mut guard = self.slot.lock().ok()?;
        let (text, at) = guard.take()?;
        (at.elapsed() <= RECENT_CLEAR_TTL).then_some(text)
    }

    fn record(&self, text: String) {
        if let Ok(mut guard) = self.slot.lock() {
            *guard = Some((text, Instant::now()));
        }
    }

    fn clear(&self) {
        if let Ok(mut guard) = self.slot.lock() {
            *guard = None;
        }
    }
}

/// Linux Wayland `wl-paste --watch` handle.
pub(super) struct WatchHandle {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    recently_cleared: ClearedSelection,
}

impl WatchHandle {
    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.recently_cleared.clear();
        reap_child(&self.child);
    }

    pub(super) fn cleared_fallback(&self) -> ClearedSelection {
        self.recently_cleared.clone()
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) fn watch_capability() -> WatchCapability {
    classify_linux_capability(
        wayland_session(),
        super::watch_disabled(),
        find_in_path("wl-paste", std::env::var_os("PATH").as_deref()),
    )
}

fn classify_linux_capability(
    wayland_display: bool,
    watch_disabled: bool,
    has_wl_paste: bool,
) -> WatchCapability {
    if watch_disabled {
        WatchCapability::DisabledByEnv
    } else if !wayland_display {
        WatchCapability::Degraded(DegradedReason::NonWaylandSession)
    } else if !has_wl_paste {
        WatchCapability::Degraded(DegradedReason::MissingWlClipboard)
    } else {
        WatchCapability::Available
    }
}

fn find_in_path(program: &str, path_env: Option<&OsStr>) -> bool {
    path_env.is_some_and(|paths| {
        std::env::split_paths(paths).any(|dir| {
            fs::metadata(dir.join(program))
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
    })
}

fn classify_watch_stderr(stderr: &str) -> Option<DegradedReason> {
    let lower = stderr.to_ascii_lowercase();
    [
        "data-control",
        "data_control",
        "zwlr_data_control",
        "ext_data_control",
        "compositor doesn't support",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    .then_some(DegradedReason::UnsupportedWaylandDataControl)
}

fn drain_watch_stderr(mut stderr: impl Read) -> String {
    let mut kept = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < MAX_WATCH_STDERR_BYTES {
                    let take = n.min(MAX_WATCH_STDERR_BYTES - kept.len());
                    kept.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

pub(super) fn start_watch(
    mode: WatchMode,
    echo_guard: Arc<Mutex<EchoGuard>>,
    window_focused: Arc<AtomicBool>,
    latest_generation: Arc<AtomicU64>,
    initial_trigger: Option<SelectionSource>,
    on_event: Sender<WatchUpdate>,
    wake: impl Fn() + Send + Sync + 'static,
) -> Option<WatchHandle> {
    if !wayland_session() {
        crate::debug_log!("WAYLAND_DISPLAY unset; skipping Wayland clipboard watch");
        return None;
    }
    let disabled = super::watch_disabled();
    let watched_source = mode.selection_source();
    let trigger_same_source = initial_trigger == Some(watched_source);
    if disabled && !trigger_same_source {
        return None;
    }
    let exe = std::env::current_exe().ok()?;

    let stop = Arc::new(AtomicBool::new(false));
    let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let recently_cleared = ClearedSelection::default();
    let wake = Arc::new(wake);

    let stop_thread = Arc::clone(&stop);
    let child_thread = Arc::clone(&child_slot);
    let cleared_thread = recently_cleared.clone();
    thread::Builder::new()
        .name("glossa-clipboard-watch".into())
        .spawn(move || {
            // Read the watched buffer off the UI thread at most once, tracked in
            // `child_thread` so stopping the watcher cancels blocked clipboard owners:
            // - Keeps the startup seed watcher-local so mode switches never interfere.
            // - When the initial one-shot trigger targets the same buffer, reuses this
            //   single read so `--paste-once` selections are never drained early.
            let existing = read_selection_cancellable(watched_source, &stop_thread, &child_thread)
                .ok()
                .flatten();
            if stop_thread.load(Ordering::Acquire) {
                return;
            }
            let mut startup_seed = StartupSeed::from_raw(existing.as_deref());
            if trigger_same_source {
                if let Some(text) = existing {
                    let event = WatchEvent {
                        text,
                        seen_generation: None,
                    };
                    if on_event.send(WatchUpdate::Event(event)).is_ok() {
                        wake();
                    }
                }
            }

            if disabled || stop_thread.load(Ordering::Acquire) {
                return;
            }

            let mut cmd = Command::new("wl-paste");
            if mode.is_select() {
                cmd.arg("--primary");
            }
            let mut child = match cmd
                .args(["--type", "text/plain;charset=utf-8", "--watch"])
                .arg(&exe)
                .arg("--frame-stdin")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(child) => child,
                Err(err) => {
                    crate::debug_log!("failed to spawn wl-paste watcher: {err}");
                    if err.kind() == io::ErrorKind::NotFound && !stop_thread.load(Ordering::Acquire)
                    {
                        let reason = DegradedReason::MissingWlClipboard;
                        eprintln!("glossa: {}", reason.hint());
                        if on_event.send(WatchUpdate::Degraded(reason)).is_ok() {
                            wake();
                        }
                    }
                    return;
                }
            };

            let Some(stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                return;
            };
            let stderr_reader = child
                .stderr
                .take()
                .map(|stderr| thread::spawn(move || drain_watch_stderr(stderr)));
            if let Ok(mut slot) = child_thread.lock() {
                if stop_thread.load(Ordering::Acquire) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                *slot = Some(child);
            }

            let mut reader = BufReader::new(stdout);
            if mode.is_select() {
                // Select mode uses a 250ms trailing-edge debouncer so dragging across
                // a sentence emits only the settled final selection, and invalidating
                // events (clear / sensitive / oversize) cancel obsolete fragments.
                let (debounce_tx, debounce_rx) = mpsc::channel::<DebounceInput>();
                let stop_debounce = Arc::clone(&stop_thread);
                let guard_debounce = Arc::clone(&echo_guard);
                let gen_debounce = Arc::clone(&latest_generation);
                let tx_debounce = on_event.clone();
                let wake_debounce = Arc::clone(&wake);
                let debounce_handle = thread::Builder::new()
                    .name("glossa-select-debounce".into())
                    .spawn(move || {
                        run_trailing_debounce(debounce_rx, SELECT_DEBOUNCE, |raw, seen_gen| {
                            if stop_debounce.load(Ordering::Acquire)
                                || gen_debounce.load(Ordering::Relaxed) != seen_gen
                            {
                                return;
                            }
                            let accepted = guard_debounce.lock().ok().and_then(|mut guard| {
                                if stop_debounce.load(Ordering::Acquire)
                                    || gen_debounce.load(Ordering::Relaxed) != seen_gen
                                {
                                    return None;
                                }
                                guard.accept_watch_event(
                                    WatchMode::Select,
                                    &raw,
                                    false,
                                    Instant::now(),
                                )
                            });
                            if let Some(text) = accepted {
                                let event = WatchEvent {
                                    text,
                                    seen_generation: Some(seen_gen),
                                };
                                if !stop_debounce.load(Ordering::Acquire)
                                    && gen_debounce.load(Ordering::Relaxed) == seen_gen
                                    && tx_debounce.send(WatchUpdate::Event(event)).is_ok()
                                {
                                    wake_debounce();
                                }
                            }
                        });
                    })
                    .ok();

                let mut pending_unsettled: Option<(String, Instant)> = None;
                while !stop_thread.load(Ordering::Acquire) {
                    match read_frame(&mut reader) {
                        Ok(Some(WatchFrame::Clear)) => {
                            if stop_thread.load(Ordering::Acquire) {
                                break;
                            }
                            startup_seed.clear();
                            if let Some((text, arrived)) = pending_unsettled.take() {
                                if arrived.elapsed() <= SELECT_DEBOUNCE {
                                    cleared_thread.record(text);
                                }
                            }
                            if debounce_tx.send(DebounceInput::Cancel).is_err() {
                                break;
                            }
                        }
                        Ok(Some(WatchFrame::Reject)) => {
                            if stop_thread.load(Ordering::Acquire) {
                                break;
                            }
                            startup_seed.clear();
                            pending_unsettled = None;
                            cleared_thread.clear();
                            if debounce_tx.send(DebounceInput::Cancel).is_err() {
                                break;
                            }
                        }
                        Ok(Some(WatchFrame::Text(raw))) => {
                            if stop_thread.load(Ordering::Acquire) {
                                break;
                            }
                            let Some(normalized) = normalize_bounded_selection(&raw) else {
                                pending_unsettled = None;
                                cleared_thread.clear();
                                if debounce_tx.send(DebounceInput::Cancel).is_err() {
                                    break;
                                }
                                continue;
                            };
                            // Check focus at arrival time so drags inside glossa never
                            // enter the debouncer, while clicking glossa shortly after
                            // selecting in another app does not drop the external selection.
                            // Track `pending_unsettled` even when focused so an immediate
                            // `Clear` from `wl-copy --primary --paste-once` remains
                            // recoverable for an explicit forwarded `--from-selection`.
                            if window_focused.load(Ordering::Relaxed) {
                                if !startup_seed.consume_if_matches(&normalized) {
                                    cleared_thread.clear();
                                    pending_unsettled = Some((normalized, Instant::now()));
                                }
                                continue;
                            }
                            if startup_seed.take_and_matches(&normalized) {
                                continue;
                            }
                            cleared_thread.clear();
                            pending_unsettled = Some((normalized.clone(), Instant::now()));
                            let generation = latest_generation.load(Ordering::Relaxed);
                            if debounce_tx
                                .send(DebounceInput::Text {
                                    text: normalized,
                                    generation,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
                drop(debounce_tx);
                if let Some(handle) = debounce_handle {
                    let _ = handle.join();
                }
            } else {
                while !stop_thread.load(Ordering::Acquire) {
                    match read_frame(&mut reader) {
                        Ok(Some(WatchFrame::Clear | WatchFrame::Reject)) => {
                            startup_seed.clear();
                        }
                        Ok(Some(WatchFrame::Text(raw))) => {
                            if stop_thread.load(Ordering::Acquire) {
                                break;
                            }
                            let Some(normalized) = normalize_bounded_selection(&raw) else {
                                continue;
                            };
                            if startup_seed.take_and_matches(&normalized) {
                                continue;
                            }
                            let focused = window_focused.load(Ordering::Relaxed);
                            let accepted = echo_guard.lock().ok().and_then(|mut guard| {
                                if stop_thread.load(Ordering::Acquire) {
                                    return None;
                                }
                                guard.accept_watch_event(
                                    WatchMode::Copy,
                                    &normalized,
                                    focused,
                                    Instant::now(),
                                )
                            });
                            if let Some(text) = accepted {
                                let event = WatchEvent {
                                    text,
                                    seen_generation: None,
                                };
                                if !stop_thread.load(Ordering::Acquire)
                                    && on_event.send(WatchUpdate::Event(event)).is_ok()
                                {
                                    wake();
                                }
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
            }
            reap_child(&child_thread);
            let stderr_text = stderr_reader
                .and_then(|handle| handle.join().ok())
                .unwrap_or_default();
            if !stop_thread.load(Ordering::Acquire) {
                if let Some(reason) = classify_watch_stderr(&stderr_text) {
                    eprintln!("glossa: {}", reason.hint());
                    if on_event.send(WatchUpdate::Degraded(reason)).is_ok() {
                        wake();
                    }
                }
            }
        })
        .ok()?;

    Some(WatchHandle {
        stop,
        child: child_slot,
        recently_cleared,
    })
}

fn wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
}

fn reap_child(slot: &Arc<Mutex<Option<Child>>>) {
    if let Ok(mut guard) = slot.lock() {
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum WatchFrame {
    Text(String),
    Clear,
    Reject,
}

fn frame_stream<R: Read, W: Write>(
    reader: R,
    mut writer: W,
    clipboard_state: Option<&str>,
) -> io::Result<()> {
    match clipboard_state {
        Some("clear" | "nil") => {
            writeln!(writer, "C")?;
            return writer.flush();
        }
        Some("sensitive") => {
            writeln!(writer, "R")?;
            return writer.flush();
        }
        _ => {}
    }
    let mut buf = Vec::new();
    reader
        .take((MAX_FRAME_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    if buf.is_empty() {
        writeln!(writer, "C")?;
        return writer.flush();
    }
    if buf.len() > MAX_FRAME_BYTES || std::str::from_utf8(&buf).is_err() {
        writeln!(writer, "R")?;
        return writer.flush();
    }
    writeln!(writer, "{}", buf.len())?;
    writer.write_all(&buf)?;
    writer.flush()
}

fn read_frame<R: BufRead>(reader: &mut R) -> io::Result<Option<WatchFrame>> {
    let mut len_line = String::new();
    loop {
        len_line.clear();
        let n = reader.read_line(&mut len_line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = len_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "C" {
            return Ok(Some(WatchFrame::Clear));
        }
        if trimmed == "R" || trimmed == "0" {
            return Ok(Some(WatchFrame::Reject));
        }
        let Ok(len) = trimmed.parse::<usize>() else {
            crate::debug_log!("ignoring invalid clipboard frame header: {trimmed}");
            continue;
        };
        if len > MAX_FRAME_BYTES {
            return Ok(Some(WatchFrame::Reject));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        return match String::from_utf8(buf) {
            Ok(text) => Ok(Some(WatchFrame::Text(text))),
            Err(_) => Ok(Some(WatchFrame::Reject)),
        };
    }
}

fn xdg_config_home() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg));
        }
    }
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".config"))
}

fn parse_gtk_css(css: &str) -> SystemTheme {
    let mut raw: HashMap<String, String> = HashMap::new();
    for line in css.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("@define-color") else {
            continue;
        };
        let rest = rest.trim();
        let Some(split_at) = rest.find(char::is_whitespace) else {
            continue;
        };
        let name = rest[..split_at].trim();
        let value = rest[split_at..].trim().trim_end_matches(';').trim();
        if !name.is_empty() && !value.is_empty() {
            raw.insert(name.to_owned(), value.to_owned());
        }
    }

    let lookup =
        |keys: &[&str]| -> Option<Rgb> { keys.iter().find_map(|key| resolve_color(&raw, key, 0)) };

    SystemTheme {
        dark_mode: None,
        background: lookup(&["window_bg_color", "theme_bg_color", "view_bg_color"]),
        foreground: lookup(&["window_fg_color", "theme_fg_color", "view_fg_color"]),
        surface: lookup(&[
            "card_bg_color",
            "headerbar_bg_color",
            "popover_bg_color",
            "view_bg_color",
        ]),
        border: lookup(&["scrollbar_outline_color", "borders", "unfocused_borders"]),
        accent: lookup(&["accent_bg_color", "accent_color", "theme_selected_bg_color"]),
        accent_foreground: lookup(&["accent_fg_color", "theme_selected_fg_color"]),
        success: lookup(&["success_bg_color", "success_color"]),
        warning: lookup(&["warning_bg_color", "warning_color"]),
        danger: lookup(&["destructive_bg_color", "destructive_color", "error_color"]),
        font_family: None,
    }
}

fn parse_gtk_font_family(ini: &str) -> Option<String> {
    for line in ini.lines() {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "gtk-font-name" {
            continue;
        }
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if value.is_empty() {
            return None;
        }
        let mut tokens: Vec<&str> = value.split_whitespace().collect();
        if tokens
            .last()
            .is_some_and(|last| last.parse::<f32>().is_ok())
        {
            tokens.pop();
        }
        let family = tokens.join(" ");
        if !family.is_empty() {
            return Some(family);
        }
    }
    None
}

fn resolve_color(raw: &HashMap<String, String>, key: &str, depth: usize) -> Option<Rgb> {
    if depth > 6 {
        return None;
    }
    let value = raw.get(key)?;
    if let Some(alias) = value.strip_prefix('@') {
        return resolve_color(raw, alias.trim(), depth + 1);
    }
    parse_css_color(value)
}

fn parse_css_color(value: &str) -> Option<Rgb> {
    let trimmed = value.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
        return match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(Rgb::new(r, g, b))
            }
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some(Rgb::new(r, g, b))
            }
            _ => None,
        };
    }

    let inner = trimmed
        .strip_prefix("rgba(")
        .or_else(|| trimmed.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() < 3 {
        return None;
    }
    let r = parse_channel(parts[0])?;
    let g = parse_channel(parts[1])?;
    let b = parse_channel(parts[2])?;
    Some(Rgb::new(r, g, b))
}

fn parse_channel(token: &str) -> Option<u8> {
    let v: f32 = token.parse().ok()?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    if v <= 1.0 && token.contains('.') {
        Some((v * 255.0).round().clamp(0.0, 255.0) as u8)
    } else {
        Some(v.round().clamp(0.0, 255.0) as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_round_trip_handles_utf8_and_distinguishes_clear_from_reject() {
        let mut wire = Vec::new();
        frame_stream(Cursor::new("secret-pw"), &mut wire, Some("sensitive")).unwrap();
        assert!(!String::from_utf8_lossy(&wire).contains("secret-pw"));

        frame_stream(Cursor::new("cleared"), &mut wire, Some("clear")).unwrap();
        frame_stream(Cursor::new("能量守恒\nhello"), &mut wire, None).unwrap();
        let mut reader = BufReader::new(Cursor::new(wire));
        assert_eq!(read_frame(&mut reader).unwrap(), Some(WatchFrame::Reject));
        assert_eq!(read_frame(&mut reader).unwrap(), Some(WatchFrame::Clear));
        assert_eq!(
            read_frame(&mut reader).unwrap(),
            Some(WatchFrame::Text("能量守恒\nhello".into()))
        );
        assert_eq!(read_frame(&mut reader).unwrap(), None);
    }

    #[test]
    fn frame_rejects_oversized_and_invalid_utf8_payloads() {
        let huge = vec![b'a'; MAX_FRAME_BYTES + 10];
        let mut wire = Vec::new();
        frame_stream(Cursor::new(huge), &mut wire, None).unwrap();
        frame_stream(
            Cursor::new(&[0x89, b'P', b'N', b'G', 0xff][..]),
            &mut wire,
            None,
        )
        .unwrap();

        let mut reader = BufReader::new(Cursor::new(wire));
        assert_eq!(read_frame(&mut reader).unwrap(), Some(WatchFrame::Reject));
        assert_eq!(read_frame(&mut reader).unwrap(), Some(WatchFrame::Reject));
        assert_eq!(read_frame(&mut reader).unwrap(), None);
    }

    #[test]
    fn parses_gtk4_define_colors_and_aliases() {
        let css = r#"
            @define-color accent_bg_color #907aa9;
            @define-color accent_fg_color #faf4ed;
            @define-color window_bg_color #faf4ed;
            @define-color window_fg_color #575279;
            @define-color card_bg_color @headerbar_bg_color;
            @define-color headerbar_bg_color #fffaf3;
            @define-color success_color #286983;
            @define-color destructive_color #b4637a;
            @define-color warning_color #ea9d34;
            @define-color scrollbar_outline_color #f2e9de;
        "#;
        let theme = parse_gtk_css(css);
        assert!(theme.has_palette());
        assert_eq!(theme.background, Some(Rgb::new(0xfa, 0xf4, 0xed)));
        assert_eq!(theme.foreground, Some(Rgb::new(0x57, 0x52, 0x79)));
        assert_eq!(theme.surface, Some(Rgb::new(0xff, 0xfa, 0xf3)));
        assert_eq!(theme.accent, Some(Rgb::new(0x90, 0x7a, 0xa9)));
        assert!(!theme.background.unwrap().is_dark());
    }

    #[test]
    fn parses_gtk_font_family_without_point_size() {
        let ini = "[Settings]\ngtk-font-name=LXGW WenKai Screen 12\n";
        assert_eq!(
            parse_gtk_font_family(ini).as_deref(),
            Some("LXGW WenKai Screen")
        );
    }

    #[test]
    fn malformed_non_ascii_hex_color_does_not_panic() {
        let css = "@define-color window_bg_color #红;\n@define-color window_fg_color #中文字;\n";
        let theme = parse_gtk_css(css);
        assert!(!theme.has_palette());
    }

    #[test]
    fn classify_linux_capability_covers_all_environment_combinations() {
        for wayland in [false, true] {
            for disabled in [false, true] {
                for has_wl_paste in [false, true] {
                    let got = classify_linux_capability(wayland, disabled, has_wl_paste);
                    let expected = if disabled {
                        WatchCapability::DisabledByEnv
                    } else if !wayland {
                        WatchCapability::Degraded(DegradedReason::NonWaylandSession)
                    } else if !has_wl_paste {
                        WatchCapability::Degraded(DegradedReason::MissingWlClipboard)
                    } else {
                        WatchCapability::Available
                    };
                    assert_eq!(
                        got, expected,
                        "wayland={wayland} disabled={disabled} has_wl_paste={has_wl_paste}"
                    );
                }
            }
        }
    }

    #[test]
    fn find_in_path_requires_executable_regular_file_in_listed_dirs() {
        let base = std::env::temp_dir().join(format!(
            "glossa-path-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let non_exec = dir_a.join("wl-paste");
        fs::write(&non_exec, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();

        let exec = dir_b.join("wl-paste");
        fs::write(&exec, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).unwrap();

        let dir_c = base.join("c");
        fs::create_dir_all(dir_c.join("wl-paste")).unwrap();
        assert!(!find_in_path("wl-paste", Some(dir_c.as_os_str())));

        let both = std::env::join_paths([&dir_a, &dir_b]).unwrap();
        let only_a = std::env::join_paths([&dir_a]).unwrap();

        assert!(!find_in_path("wl-paste", None));
        assert!(!find_in_path("wl-paste", Some(only_a.as_os_str())));
        assert!(find_in_path("wl-paste", Some(both.as_os_str())));
        assert!(find_in_path("wl-paste", Some(dir_b.as_os_str())));
        assert!(!find_in_path("missing-tool", Some(both.as_os_str())));

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn classify_watch_stderr_detects_compositor_data_control_refusals_only() {
        for refusal in [
            "wl-paste: error: compositor doesn't support the zwlr_data_control_manager_v1 global",
            "Error: ext-data-control protocol is not supported by the compositor",
            "failed to bind data_control manager",
            "COMPOSITOR DOESN'T SUPPORT data-control",
        ] {
            assert_eq!(
                classify_watch_stderr(refusal),
                Some(DegradedReason::UnsupportedWaylandDataControl),
                "expected refusal match for: {refusal}"
            );
        }
        for benign in [
            "",
            "wl-paste: stopped by signal",
            "permission denied on /tmp/sock",
        ] {
            assert_eq!(
                classify_watch_stderr(benign),
                None,
                "unexpected match: {benign}"
            );
        }
    }

    #[test]
    fn drain_watch_stderr_is_bounded_and_keeps_prefix() {
        let large = format!("data-control unsupported\n{}", "x".repeat(10_000));
        let drained = drain_watch_stderr(Cursor::new(large.into_bytes()));
        assert_eq!(drained.len(), MAX_WATCH_STDERR_BYTES);
        assert!(classify_watch_stderr(&drained).is_some());
    }

    #[test]
    fn selection_parser_rejects_binary_and_oversized_payloads() {
        assert_eq!(parse_selection_bytes(&[0x89, b'P', b'N', b'G', 0xff]), None);
        assert_eq!(
            parse_selection_bytes(&vec![b'a'; MAX_FRAME_BYTES + 1]),
            None
        );
        assert_eq!(
            parse_selection_bytes("  conserve \n".as_bytes()),
            Some("conserve".into())
        );
    }

    #[test]
    fn desktop_prefers_float_on_open_skips_floating_desktops() {
        assert!(desktop_prefers_float_on_open(None));
        assert!(desktop_prefers_float_on_open(Some("")));
        assert!(desktop_prefers_float_on_open(Some("niri")));
        assert!(desktop_prefers_float_on_open(Some("Hyprland")));
        assert!(desktop_prefers_float_on_open(Some("sway")));
        assert!(!desktop_prefers_float_on_open(Some("GNOME")));
        assert!(!desktop_prefers_float_on_open(Some("ubuntu:GNOME")));
        assert!(!desktop_prefers_float_on_open(Some("KDE")));
        assert!(!desktop_prefers_float_on_open(Some("XFCE")));
    }
}
