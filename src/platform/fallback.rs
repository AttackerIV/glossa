//! Fallback platform implementation for non-Linux targets until dedicated
//! `macos.rs` / `windows.rs` adapters are added.

use crate::cli::LaunchRequest;
use crate::clipboard::{EchoGuard, SelectionSource, WatchEvent, WatchMode};
use crate::theme::SystemTheme;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub(super) struct ClearedSelection;

impl ClearedSelection {
    pub(super) fn take(&self) -> Option<String> {
        None
    }
}

pub(super) struct WatchHandle;

impl WatchHandle {
    pub(super) fn stop(&self) {}

    pub(super) fn cleared_fallback(&self) -> ClearedSelection {
        ClearedSelection
    }
}

pub(super) fn state_file_path() -> Option<PathBuf> {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        if !local_app_data.is_empty() {
            return Some(
                PathBuf::from(local_app_data)
                    .join("glossa")
                    .join("state.toml"),
            );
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

pub(super) fn load_system_theme() -> SystemTheme {
    SystemTheme::default()
}

pub(super) fn supports_selection_watch() -> bool {
    false
}

pub(super) fn read_selection(_source: SelectionSource) -> Option<String> {
    None
}

pub(super) fn start_watch(
    _mode: WatchMode,
    _echo_guard: Arc<Mutex<EchoGuard>>,
    _window_focused: Arc<AtomicBool>,
    _latest_generation: Arc<AtomicU64>,
    _initial_trigger: Option<SelectionSource>,
    _on_event: Sender<WatchEvent>,
    _wake: impl Fn() + Send + 'static,
) -> Option<WatchHandle> {
    None
}

pub(super) fn prepare_launch_request(
    request: LaunchRequest,
    raw_args: Vec<String>,
) -> (LaunchRequest, Vec<String>) {
    (request, raw_args)
}

pub(super) fn attach_parent_console() {}

pub(super) fn run_frame_stdin() -> io::Result<()> {
    Ok(())
}
