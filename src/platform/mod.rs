//! Static compile-time platform boundary (`Boundary Discipline`).
//!
//! Keeps all OS-specific paths, desktop theme readers, and clipboard watcher
//! implementations isolated under `src/platform/` while exposing a small,
//! uniform facade to core modules and the UI shell.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as imp;

#[cfg(not(target_os = "linux"))]
mod fallback;
#[cfg(not(target_os = "linux"))]
use fallback as imp;

use crate::clipboard::{EchoGuard, SelectionSource};
use crate::theme::SystemTheme;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// Active **Clipboard Watch** handle that stops and cleans up platform resources on drop.
pub struct WatchHandle {
    inner: imp::WatchHandle,
}

impl WatchHandle {
    /// Stops live clipboard watching and reaps any platform helper process.
    pub fn stop(&self) {
        self.inner.stop();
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

/// Reads the requested selection buffer once for a **One-Shot Trigger**.
pub fn read_selection(source: SelectionSource) -> Option<String> {
    imp::read_selection(source)
}

/// Starts window-scoped live **Clipboard Watch** if supported by the current platform.
pub fn start_clipboard_watch(
    echo_guard: Arc<Mutex<EchoGuard>>,
    window_focused: Arc<AtomicBool>,
    translate_initial_clipboard: bool,
    on_text: Sender<String>,
    wake: impl Fn() + Send + 'static,
) -> Option<WatchHandle> {
    imp::start_clipboard_watch(
        echo_guard,
        window_focused,
        translate_initial_clipboard,
        on_text,
        wake,
    )
    .map(|inner| WatchHandle { inner })
}

/// Runs the internal `--frame-stdin` helper mode used by Linux Wayland clipboard watching.
pub fn run_frame_stdin() -> io::Result<()> {
    imp::run_frame_stdin()
}
