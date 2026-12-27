//! Fallback platform implementation for targets other than Linux and Windows.

use crate::cli::LaunchRequest;
use crate::clipboard::{
    DegradedReason, EchoGuard, SelectionReadError, SelectionSource, WatchCapability, WatchMode,
    WatchUpdate,
};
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

pub(super) fn watch_capability() -> WatchCapability {
    if super::watch_disabled() {
        WatchCapability::DisabledByEnv
    } else {
        WatchCapability::Degraded(DegradedReason::UnsupportedPlatform)
    }
}

pub(super) fn read_selection(
    _source: SelectionSource,
) -> Result<Option<String>, SelectionReadError> {
    Err(SelectionReadError::UnsupportedPlatform)
}

pub(super) fn start_watch(
    _mode: WatchMode,
    _echo_guard: Arc<Mutex<EchoGuard>>,
    _window_focused: Arc<AtomicBool>,
    _latest_generation: Arc<AtomicU64>,
    _initial_trigger: Option<SelectionSource>,
    _on_event: Sender<WatchUpdate>,
    _wake: impl Fn() + Send + Sync + 'static,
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

pub(super) fn should_float_on_open() -> bool {
    false
}

pub(super) fn run_frame_stdin() -> io::Result<()> {
    Ok(())
}
