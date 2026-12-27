//! Static compile-time platform boundary (`Boundary Discipline`).
//!
//! Keeps all OS-specific paths, desktop theme readers, and clipboard watcher
//! implementations isolated under `src/platform/` while exposing a small,
//! uniform facade to core modules and the UI shell.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as imp;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as imp;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod fallback;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
use fallback as imp;

mod windows_logic;

use crate::cli::LaunchRequest;
use crate::clipboard::{
    EchoGuard, SelectionReadError, SelectionSource, WatchCapability, WatchMode, WatchUpdate,
};
use crate::theme::SystemTheme;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// Handle to a recently auto-cleared selection captured by the active watcher
/// (preserves `--paste-once` for forwarded `--from-selection` triggers).
#[derive(Clone, Default)]
pub struct ClearedSelection {
    inner: imp::ClearedSelection,
}

impl ClearedSelection {
    /// Takes the recently auto-cleared selection once if still fresh.
    pub fn take(&self) -> Option<String> {
        self.inner.take()
    }
}

/// Active live watch handle that stops and cleans up platform resources on drop.
pub struct WatchHandle {
    inner: imp::WatchHandle,
}

impl WatchHandle {
    /// Stops live watching and reaps any platform helper process.
    pub fn stop(&self) {
        self.inner.stop();
    }

    /// Returns a cloneable fallback handle for recently auto-cleared selections.
    pub fn cleared_fallback(&self) -> ClearedSelection {
        ClearedSelection {
            inner: self.inner.cleared_fallback(),
        }
    }
}

/// Resolves the platform-appropriate path for persisted **App State** (`state.toml`).
pub fn state_file_path() -> Option<PathBuf> {
    imp::state_file_path()
}

/// Loads optional desktop palette and UI font overrides from the current platform.
pub fn load_system_theme() -> SystemTheme {
    imp::load_system_theme()
}

/// Returns the live watch capability of the current platform/session.
pub fn watch_capability() -> WatchCapability {
    imp::watch_capability()
}

/// Reads the requested selection buffer once for a **One-Shot Trigger**.
pub fn read_selection(source: SelectionSource) -> Result<Option<String>, SelectionReadError> {
    imp::read_selection(source)
}

/// Starts window-scoped live clipboard or selection watching if supported by the platform.
pub fn start_watch(
    mode: WatchMode,
    echo_guard: Arc<Mutex<EchoGuard>>,
    window_focused: Arc<AtomicBool>,
    latest_generation: Arc<AtomicU64>,
    initial_trigger: Option<SelectionSource>,
    on_event: Sender<WatchUpdate>,
    wake: impl Fn() + Send + Sync + 'static,
) -> Option<WatchHandle> {
    imp::start_watch(
        mode,
        echo_guard,
        window_focused,
        latest_generation,
        initial_trigger,
        on_event,
        wake,
    )
    .map(|inner| WatchHandle { inner })
}

/// Prepares a parsed launch request before `SingleInstance` acquisition or
/// window creation.
///
/// On Windows, `--from-selection` captures the foreground window's highlighted
/// selection before `glossa` creates or focuses its own window, rewriting both
/// the local request and forwarded single-instance arguments to `--text`.
pub fn prepare_launch_request(
    request: LaunchRequest,
    raw_args: Vec<String>,
) -> (LaunchRequest, Vec<String>) {
    imp::prepare_launch_request(request, raw_args)
}

/// Attaches the process to its parent console on Windows GUI-subsystem builds
/// so CLI output (`--help`, `--version`, errors, `GLOSSA_DEBUG=1`) is visible
/// when invoked from a terminal. No-op on other platforms.
pub fn attach_parent_console() {
    imp::attach_parent_console();
}

/// Returns `true` when the current platform session should map with a
/// temporary fixed size (`min_size == max_size`) so tiling window managers
/// float the window on open before restoring resizable limits.
pub fn should_float_on_open() -> bool {
    imp::should_float_on_open()
}

/// Runs the internal `--frame-stdin` helper mode used by Linux Wayland clipboard watching.
pub fn run_frame_stdin() -> io::Result<()> {
    imp::run_frame_stdin()
}

/// Returns `true` when `GLOSSA_NO_WATCH` disables live clipboard/selection watching.
pub(super) fn watch_disabled() -> bool {
    watch_disabled_value(std::env::var("GLOSSA_NO_WATCH").ok().as_deref())
}

fn watch_disabled_value(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true" | "TRUE" | "yes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_disabled_accepts_expected_truthy_values() {
        assert!(!watch_disabled_value(None));
        assert!(!watch_disabled_value(Some("")));
        assert!(!watch_disabled_value(Some("0")));
        assert!(!watch_disabled_value(Some("false")));
        assert!(watch_disabled_value(Some("1")));
        assert!(watch_disabled_value(Some("true")));
        assert!(watch_disabled_value(Some("TRUE")));
        assert!(watch_disabled_value(Some("yes")));
    }
}
