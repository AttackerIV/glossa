//! Windows platform adapter (`x86_64-pc-windows-msvc`).
//!
//! Owns `%LOCALAPPDATA%\glossa\state.toml` path resolution, DWM accent &
//! light/dark registry discovery, parent-console attachment for GUI-subsystem
//! CLI output, and window-scoped Win32 clipboard / selection watching.

use super::windows_logic::{resolve_local_app_data_state_path, system_theme_from_registry};
use crate::clipboard::{EchoGuard, SelectionSource, WatchEvent, WatchMode};
use crate::theme::SystemTheme;
use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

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
    resolve_local_app_data_state_path(std::env::var_os("LOCALAPPDATA").as_deref())
}

pub(super) fn load_system_theme() -> SystemTheme {
    let apps_use_light_theme = read_hkcu_dword(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("AppsUseLightTheme"),
    );
    let dwm_accent = read_hkcu_dword(w!("Software\\Microsoft\\Windows\\DWM"), w!("AccentColor"));
    system_theme_from_registry(apps_use_light_theme, dwm_accent)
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

pub(super) fn attach_parent_console() {
    // Best-effort: fails harmlessly when launched from Explorer/taskbar with no parent console.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub(super) fn run_frame_stdin() -> io::Result<()> {
    Ok(())
}

fn read_hkcu_dword(subkey: PCWSTR, value_name: PCWSTR) -> Option<u32> {
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value_name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast::<c_void>()),
            Some(&mut size),
        )
    };
    if status == ERROR_SUCCESS && size == std::mem::size_of::<u32>() as u32 {
        Some(data)
    } else {
        None
    }
}
