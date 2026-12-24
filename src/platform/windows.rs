//! Windows platform adapter (`x86_64-pc-windows-msvc`).
//!
//! Owns `%LOCALAPPDATA%\glossa\state.toml` path resolution, DWM accent &
//! light/dark registry discovery, parent-console attachment for GUI-subsystem
//! CLI output, and window-scoped Win32 clipboard / selection watching.

use super::windows_logic::{
    decode_utf16_clipboard_units, resolve_local_app_data_state_path, should_ignore_sequence,
    system_theme_from_registry, ClipboardPrivacyFlags, MAX_CLIPBOARD_BYTES,
};
use crate::clipboard::{EchoGuard, SelectionSource, StartupSeed, WatchEvent, WatchMode};
use crate::theme::SystemTheme;
use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_SUCCESS, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassW, SetWindowLongPtrW,
    GWLP_USERDATA, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_CLOSE,
    WM_DESTROY, WNDCLASSW,
};

const CLIPBOARD_CLASS_NAME: PCWSTR = w!("GlossaClipboardWatcher");
const OPEN_CLIPBOARD_RETRIES: usize = 8;
const OPEN_CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(12);

/// Sequence number recorded when `glossa`'s own selection fallback writes to the
/// clipboard so `Copy` mode never self-triggers on fallback capture.
static SELF_WRITTEN_CLIPBOARD_SEQ: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Default)]
pub(super) struct ClearedSelection;

impl ClearedSelection {
    pub(super) fn take(&self) -> Option<String> {
        None
    }
}

pub(super) struct WatchHandle {
    stop_flag: Arc<AtomicBool>,
    /// Raw `HWND` value stored as `usize` so `WatchHandle` remains `Send`.
    hwnd_raw: usize,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl WatchHandle {
    pub(super) fn stop(&self) {
        self.stop_flag.store(true, Ordering::Release);
        if self.hwnd_raw != 0 {
            let hwnd = HWND(self.hwnd_raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Ok(mut slot) = self.thread.lock() {
            if let Some(handle) = slot.take() {
                let _ = handle.join();
            }
        }
    }

    pub(super) fn cleared_fallback(&self) -> ClearedSelection {
        ClearedSelection
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.stop();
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

pub(super) fn read_selection(source: SelectionSource) -> Option<String> {
    match source {
        SelectionSource::Clipboard => match read_clipboard_text(None) {
            ClipboardRead::Text(text) => Some(text),
            ClipboardRead::EmptyOrSkipped => None,
        },
        SelectionSource::Selection => None,
    }
}

pub(super) fn start_watch(
    mode: WatchMode,
    echo_guard: Arc<Mutex<EchoGuard>>,
    window_focused: Arc<AtomicBool>,
    _latest_generation: Arc<AtomicU64>,
    initial_trigger: Option<SelectionSource>,
    on_event: Sender<WatchEvent>,
    wake: impl Fn() + Send + 'static,
) -> Option<WatchHandle> {
    if watch_disabled_by_env() {
        return None;
    }

    match mode {
        WatchMode::Copy => start_copy_watch(
            echo_guard,
            window_focused,
            initial_trigger,
            on_event,
            Box::new(wake),
        ),
        WatchMode::Select => None,
    }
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

fn watch_disabled_by_env() -> bool {
    matches!(
        std::env::var("GLOSSA_NO_WATCH").ok().as_deref(),
        Some("1" | "true" | "TRUE" | "yes")
    )
}

#[derive(Clone, Copy)]
struct PrivacyFormatIds {
    exclude_monitor: u32,
    viewer_ignore: u32,
    can_include_history: u32,
    can_upload_cloud: u32,
}

fn privacy_format_ids() -> PrivacyFormatIds {
    static IDS: OnceLock<PrivacyFormatIds> = OnceLock::new();
    *IDS.get_or_init(|| unsafe {
        PrivacyFormatIds {
            exclude_monitor: RegisterClipboardFormatW(w!(
                "ExcludeClipboardContentFromMonitorProcessing"
            )),
            viewer_ignore: RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
            can_include_history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
            can_upload_cloud: RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
        }
    })
}

struct ClipboardLock;

impl ClipboardLock {
    fn acquire(stop: Option<&AtomicBool>) -> Option<Self> {
        for attempt in 0..OPEN_CLIPBOARD_RETRIES {
            if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return None;
            }
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Some(Self);
            }
            if attempt + 1 < OPEN_CLIPBOARD_RETRIES {
                thread::sleep(OPEN_CLIPBOARD_RETRY_DELAY);
            }
        }
        None
    }
}

impl Drop for ClipboardLock {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct GlobalLockGuard {
    hmem: HGLOBAL,
    ptr: *const c_void,
}

impl GlobalLockGuard {
    unsafe fn lock(hmem: HGLOBAL) -> Option<Self> {
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            None
        } else {
            Some(Self { hmem, ptr })
        }
    }

    fn as_ptr(&self) -> *const c_void {
        self.ptr
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = GlobalUnlock(self.hmem);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ClipboardRead {
    Text(String),
    EmptyOrSkipped,
}

/// Safely reads normalized plain text from the Windows clipboard without
/// triggering delayed rendering of non-text formats and while honoring standard
/// password-manager and transient-paste exclusion markers.
fn read_clipboard_text(stop: Option<&AtomicBool>) -> ClipboardRead {
    let cf_unicode = u32::from(CF_UNICODETEXT.0);
    // Cheap metadata check before taking the clipboard lock so image/file
    // copies never incur lock contention or delayed rendering.
    if unsafe { IsClipboardFormatAvailable(cf_unicode) }.is_err() {
        return ClipboardRead::EmptyOrSkipped;
    }

    let Some(_lock) = ClipboardLock::acquire(stop) else {
        return ClipboardRead::EmptyOrSkipped;
    };

    if unsafe { IsClipboardFormatAvailable(cf_unicode) }.is_err() {
        return ClipboardRead::EmptyOrSkipped;
    }

    let flags = inspect_privacy_flags_locked();
    if flags.should_skip() {
        crate::debug_log!("windows clipboard: skipped sensitive or excluded entry");
        return ClipboardRead::EmptyOrSkipped;
    }

    let Ok(handle) = (unsafe { GetClipboardData(cf_unicode) }) else {
        return ClipboardRead::EmptyOrSkipped;
    };
    let hmem = HGLOBAL(handle.0);
    if hmem.is_invalid() {
        return ClipboardRead::EmptyOrSkipped;
    }

    let byte_len = unsafe { GlobalSize(hmem) };
    if byte_len < 2 {
        return ClipboardRead::EmptyOrSkipped;
    }

    let Some(guard) = (unsafe { GlobalLockGuard::lock(hmem) }) else {
        return ClipboardRead::EmptyOrSkipped;
    };

    // Never read beyond MAX_CLIPBOARD_BYTES + 2 bytes even on huge allocations.
    let cap_bytes = MAX_CLIPBOARD_BYTES + 2;
    let truncated_allocation = byte_len > cap_bytes;
    let units_len = byte_len.min(cap_bytes) / 2;
    let mut units = Vec::with_capacity(units_len);
    let src = guard.as_ptr().cast::<u16>();
    for idx in 0..units_len {
        let unit = unsafe { std::ptr::read_unaligned(src.add(idx)) };
        units.push(unit);
        if unit == 0 {
            break;
        }
    }

    match decode_utf16_clipboard_units(&units, truncated_allocation, MAX_CLIPBOARD_BYTES) {
        Some(text) => ClipboardRead::Text(text),
        None => ClipboardRead::EmptyOrSkipped,
    }
}

fn inspect_privacy_flags_locked() -> ClipboardPrivacyFlags {
    let ids = privacy_format_ids();
    let is_present = |fmt: u32| fmt != 0 && unsafe { IsClipboardFormatAvailable(fmt) }.is_ok();
    ClipboardPrivacyFlags {
        exclude_monitor_processing: is_present(ids.exclude_monitor),
        clipboard_viewer_ignore: is_present(ids.viewer_ignore),
        can_include_in_history: read_clipboard_dword_locked(ids.can_include_history),
        can_upload_to_cloud: read_clipboard_dword_locked(ids.can_upload_cloud),
    }
}

fn read_clipboard_dword_locked(format_id: u32) -> Option<u32> {
    if format_id == 0 || unsafe { IsClipboardFormatAvailable(format_id) }.is_err() {
        return None;
    }
    let handle = unsafe { GetClipboardData(format_id) }.ok()?;
    let hmem = HGLOBAL(handle.0);
    if hmem.is_invalid() || unsafe { GlobalSize(hmem) } < std::mem::size_of::<u32>() {
        return None;
    }
    let guard = unsafe { GlobalLockGuard::lock(hmem) }?;
    let value = unsafe { std::ptr::read_unaligned(guard.as_ptr().cast::<u32>()) };
    Some(u32::from_le(value))
}

struct CopyWatcherState {
    stop_flag: Arc<AtomicBool>,
    echo_guard: Arc<Mutex<EchoGuard>>,
    window_focused: Arc<AtomicBool>,
    startup_seed: StartupSeed,
    last_seq: u32,
    on_event: Sender<WatchEvent>,
    wake: Box<dyn Fn() + Send + 'static>,
}

impl CopyWatcherState {
    fn handle_clipboard_update(&mut self) {
        if self.stop_flag.load(Ordering::Acquire) {
            return;
        }
        let seq = unsafe { GetClipboardSequenceNumber() };
        let self_seq = SELF_WRITTEN_CLIPBOARD_SEQ.load(Ordering::Acquire);
        if should_ignore_sequence(seq, self.last_seq, self_seq) {
            return;
        }
        if seq != 0 {
            self.last_seq = seq;
        }

        match read_clipboard_text(Some(&self.stop_flag)) {
            ClipboardRead::EmptyOrSkipped => {
                self.startup_seed.clear();
            }
            ClipboardRead::Text(raw) => {
                if self.startup_seed.take_and_matches(&raw) {
                    return;
                }
                let focused = self.window_focused.load(Ordering::Relaxed);
                let accepted = self.echo_guard.lock().ok().and_then(|mut guard| {
                    guard.accept_watch_event(WatchMode::Copy, &raw, focused, Instant::now())
                });
                if let Some(text) = accepted {
                    let event = WatchEvent {
                        text,
                        seen_generation: None,
                    };
                    if self.on_event.send(event).is_ok() {
                        (self.wake)();
                    }
                }
            }
        }
    }
}

fn ensure_clipboard_window_class(hinstance: HINSTANCE) -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(clipboard_wnd_proc),
            hInstance: hinstance,
            lpszClassName: CLIPBOARD_CLASS_NAME,
            ..Default::default()
        };
        unsafe { RegisterClassW(&wc) != 0 }
    })
}

fn start_copy_watch(
    echo_guard: Arc<Mutex<EchoGuard>>,
    window_focused: Arc<AtomicBool>,
    initial_trigger: Option<SelectionSource>,
    on_event: Sender<WatchEvent>,
    wake: Box<dyn Fn() + Send + 'static>,
) -> Option<WatchHandle> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop_flag);
    let (ready_tx, ready_rx) = mpsc::channel::<Option<usize>>();

    let thread = thread::Builder::new()
        .name("glossa-win-copy-watch".into())
        .spawn(move || {
            let Ok(hmodule) = (unsafe { GetModuleHandleW(None) }) else {
                let _ = ready_tx.send(None);
                return;
            };
            let hinstance = HINSTANCE(hmodule.0);
            if !ensure_clipboard_window_class(hinstance) {
                let _ = ready_tx.send(None);
                return;
            }

            let Ok(hwnd) = (unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    CLIPBOARD_CLASS_NAME,
                    w!(""),
                    WINDOW_STYLE::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(hinstance),
                    None,
                )
            }) else {
                let _ = ready_tx.send(None);
                return;
            };

            let initial_seq = unsafe { GetClipboardSequenceNumber() };
            let initial_text = match read_clipboard_text(Some(&stop_thread)) {
                ClipboardRead::Text(text) => Some(text),
                ClipboardRead::EmptyOrSkipped => None,
            };
            let startup_seed = StartupSeed::from_raw(initial_text.as_deref());

            if initial_trigger == Some(SelectionSource::Clipboard) {
                if let Some(text) = initial_text {
                    if !stop_thread.load(Ordering::Acquire)
                        && on_event
                            .send(WatchEvent {
                                text,
                                seen_generation: None,
                            })
                            .is_ok()
                    {
                        (wake)();
                    }
                }
            }

            let state = Box::new(CopyWatcherState {
                stop_flag: Arc::clone(&stop_thread),
                echo_guard,
                window_focused,
                startup_seed,
                last_seq: initial_seq,
                on_event,
                wake,
            });
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
            }

            if unsafe { AddClipboardFormatListener(hwnd) }.is_err() {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                let _ = ready_tx.send(None);
                return;
            }

            let _ = ready_tx.send(Some(hwnd.0 as usize));

            let mut msg = MSG::default();
            loop {
                let status = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                if status.0 <= 0 {
                    break;
                }
                unsafe {
                    DispatchMessageW(&msg);
                }
            }
        })
        .ok()?;

    match ready_rx.recv() {
        Ok(Some(hwnd_raw)) => Some(WatchHandle {
            stop_flag,
            hwnd_raw,
            thread: Mutex::new(Some(thread)),
        }),
        _ => {
            let _ = thread.join();
            None
        }
    }
}

unsafe extern "system" fn clipboard_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CopyWatcherState;
            if !ptr.is_null() {
                (*ptr).handle_clipboard_update();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = RemoveClipboardFormatListener(hwnd);
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut CopyWatcherState;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_watcher_starts_and_stops_cleanly_on_windows() {
        let (tx, _rx) = mpsc::channel();
        let handle = start_copy_watch(
            Arc::new(Mutex::new(EchoGuard::new())),
            Arc::new(AtomicBool::new(false)),
            None,
            tx,
            Box::new(|| {}),
        )
        .expect("HWND_MESSAGE copy watcher should start cleanly");
        handle.stop();
    }
}
