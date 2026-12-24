//! Windows platform adapter (`x86_64-pc-windows-msvc`).
//!
//! Owns `%LOCALAPPDATA%\glossa\state.toml` path resolution, DWM accent &
//! light/dark registry discovery, parent-console attachment for GUI-subsystem
//! CLI output, window-scoped `HWND_MESSAGE` `Copy` clipboard watching, and
//! window-scoped `WH_MOUSE_LL` + UIA-first / `SendInput(Ctrl+C)` `Select`
//! capture.

use super::windows_logic::{
    capture_selection_with_backend, decode_utf16_clipboard_units, normalize_bounded_selection,
    resolve_local_app_data_state_path, rewrite_windows_launch_request, should_ignore_sequence,
    system_theme_from_registry, ClipboardPrivacyFlags, MouseEvent, MouseGestureTracker,
    MouseThresholds, SelectionBackend, UiaOutcome, MAX_CLIPBOARD_BYTES,
};
use crate::cli::LaunchRequest;
use crate::clipboard::{
    EchoGuard, SelectionSource, StartupSeed, WatchEvent, WatchMode, MAX_WATCH_CHARS,
};
use crate::theme::SystemTheme;
use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GlobalFree, ERROR_SUCCESS, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationTextPattern, UIA_GridPatternId,
    UIA_SelectionPatternId, UIA_TextPatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_C, VK_CONTROL, VK_LCONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetCursorInfo, GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowThreadProcessId, LoadCursorW, PeekMessageW, PostMessageW, PostQuitMessage,
    PostThreadMessageW, RegisterClassW, SetWindowLongPtrW, SetWindowsHookExW, UnhookWindowsHookEx,
    CURSORINFO, CURSOR_SHOWING, GWLP_USERDATA, HWND_MESSAGE, IDC_IBEAM, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, SM_CXDOUBLECLK, SM_CXDRAG, SM_CYDOUBLECLK, SM_CYDRAG, WH_MOUSE_LL,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_QUIT, WNDCLASSW,
};

const CLIPBOARD_CLASS_NAME: PCWSTR = w!("GlossaClipboardWatcher");
const OPEN_CLIPBOARD_RETRIES: usize = 8;
const OPEN_CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(12);
const UIA_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_UIA_ANCESTOR_DEPTH: usize = 12;
const CTRL_C_POLL_TIMEOUT: Duration = Duration::from_millis(220);
const CTRL_C_POLL_STEP: Duration = Duration::from_millis(10);
/// Neutral unassigned virtual key injected before releasing Alt/Win modifiers
/// to prevent Windows from activating menu bars or the Start menu.
const VK_NEUTRAL_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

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

enum WatchResources {
    Copy {
        hwnd_raw: usize,
        thread: Option<JoinHandle<()>>,
    },
    Select {
        hook_tid: u32,
        hook_thread: Option<JoinHandle<()>>,
        worker_thread: Option<JoinHandle<()>>,
    },
}

pub(super) struct WatchHandle {
    stop_flag: Arc<AtomicBool>,
    resources: Mutex<WatchResources>,
}

impl WatchHandle {
    pub(super) fn stop(&self) {
        self.stop_flag.store(true, Ordering::Release);
        let Ok(mut res) = self.resources.lock() else {
            return;
        };
        match &mut *res {
            WatchResources::Copy { hwnd_raw, thread } => {
                if *hwnd_raw != 0 {
                    let hwnd = HWND(*hwnd_raw as *mut c_void);
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    *hwnd_raw = 0;
                }
                if let Some(handle) = thread.take() {
                    let _ = handle.join();
                }
            }
            WatchResources::Select {
                hook_tid,
                hook_thread,
                worker_thread,
            } => {
                clear_active_mouse_hook();
                if *hook_tid != 0 {
                    unsafe {
                        let _ = PostThreadMessageW(*hook_tid, WM_QUIT, WPARAM(0), LPARAM(0));
                    }
                    *hook_tid = 0;
                }
                if let Some(handle) = hook_thread.take() {
                    let _ = handle.join();
                }
                if let Some(handle) = worker_thread.take() {
                    let _ = handle.join();
                }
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
    true
}

pub(super) fn read_selection(source: SelectionSource) -> Option<String> {
    match source {
        SelectionSource::Clipboard => match read_clipboard_text(None) {
            ClipboardRead::Text(text) => Some(text),
            ClipboardRead::EmptyOrSkipped => None,
        },
        SelectionSource::Selection => capture_foreground_selection(None),
    }
}

pub(super) fn prepare_launch_request(
    request: LaunchRequest,
    raw_args: Vec<String>,
) -> (LaunchRequest, Vec<String>) {
    rewrite_windows_launch_request(request, raw_args, || capture_foreground_selection(None))
}

pub(super) fn start_watch(
    mode: WatchMode,
    echo_guard: Arc<Mutex<EchoGuard>>,
    window_focused: Arc<AtomicBool>,
    latest_generation: Arc<AtomicU64>,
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
        WatchMode::Select => start_select_watch(
            echo_guard,
            window_focused,
            latest_generation,
            on_event,
            Box::new(wake),
        ),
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

/// Best-effort appends non-empty `DWORD(0)` exclusion markers to the current
/// clipboard without clearing it, and updates `SELF_WRITTEN_CLIPBOARD_SEQ`.
fn tag_clipboard_exclusion_markers(stop: Option<&AtomicBool>) {
    let ids = privacy_format_ids();
    let Some(_lock) = ClipboardLock::acquire(stop) else {
        return;
    };
    for fmt in [ids.exclude_monitor, ids.viewer_ignore] {
        if fmt == 0 {
            continue;
        }
        unsafe {
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of::<u32>()) else {
                continue;
            };
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                continue;
            }
            std::ptr::write_unaligned(ptr.cast::<u32>(), 0u32);
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(fmt, Some(HANDLE(hmem.0))).is_err() {
                let _ = GlobalFree(Some(hmem));
            }
        }
    }
    let seq = unsafe { GetClipboardSequenceNumber() };
    if seq != 0 {
        SELF_WRITTEN_CLIPBOARD_SEQ.store(seq, Ordering::Release);
    }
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
            let Ok(hmodule) = (unsafe { GetModuleHandleW(PCWSTR::null()) }) else {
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
            resources: Mutex::new(WatchResources::Copy {
                hwnd_raw,
                thread: Some(thread),
            }),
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

// ---------------------------------------------------------------------------
// Selection capture (UIA-first + atomic SendInput(Ctrl+C) fallback)
// ---------------------------------------------------------------------------

struct ComMtaGuard {
    initialized: bool,
}

impl ComMtaGuard {
    fn enter() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComMtaGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn uia_worker_sender() -> Option<&'static SyncSender<Sender<UiaOutcome>>> {
    static TX: OnceLock<Option<SyncSender<Sender<UiaOutcome>>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Sender<UiaOutcome>>(1);
        thread::Builder::new()
            .name("glossa-win-uia".into())
            .spawn(move || {
                let _com = ComMtaGuard::enter();
                let uia: Option<IUIAutomation> =
                    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
                while let Ok(reply) = rx.recv() {
                    let outcome = match &uia {
                        Some(client) => query_uia_focused_selection(client),
                        None => UiaOutcome::Unavailable,
                    };
                    let _ = reply.send(outcome);
                }
            })
            .ok()?;
        Some(tx)
    })
    .as_ref()
}

fn query_uia_focused_selection(uia: &IUIAutomation) -> UiaOutcome {
    let Ok(focused) = (unsafe { uia.GetFocusedElement() }) else {
        return UiaOutcome::Unavailable;
    };

    if unsafe { focused.CurrentIsPassword() }
        .map(|b| b.as_bool())
        .unwrap_or(false)
    {
        return UiaOutcome::PasswordField;
    }

    let walker = unsafe { uia.ControlViewWalker() }.ok();
    let mut current = Some(focused);

    for _ in 0..MAX_UIA_ANCESTOR_DEPTH {
        let Some(element) = current.take() else {
            break;
        };

        if let Ok(text_pattern) =
            unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
        {
            if let Ok(ranges) = unsafe { text_pattern.GetSelection() } {
                if let Ok(len) = unsafe { ranges.Length() } {
                    let mut combined = String::new();
                    let limit = (MAX_WATCH_CHARS + 1) as i32;
                    for idx in 0..len {
                        let Ok(range) = (unsafe { ranges.GetElement(idx) }) else {
                            continue;
                        };
                        let Ok(bstr) = (unsafe { range.GetText(limit) }) else {
                            continue;
                        };
                        let piece = bstr.to_string();
                        if !piece.is_empty() {
                            if !combined.is_empty() {
                                combined.push(' ');
                            }
                            combined.push_str(&piece);
                            if combined.chars().count() > MAX_WATCH_CHARS {
                                break;
                            }
                        }
                    }
                    if let Some(normalized) = normalize_bounded_selection(&combined) {
                        return UiaOutcome::Text(normalized);
                    }
                }
            }
        }

        // Stop ascending across list/table containers so we never pull an entire grid.
        if unsafe { element.GetCurrentPattern(UIA_SelectionPatternId) }.is_ok()
            || unsafe { element.GetCurrentPattern(UIA_GridPatternId) }.is_ok()
        {
            break;
        }

        current = walker
            .as_ref()
            .and_then(|w| unsafe { w.GetParentElement(&element) }.ok());
    }

    UiaOutcome::Unavailable
}

fn is_foreground_window_self() -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return false;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid != 0 && pid == unsafe { GetCurrentProcessId() }
}

fn key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn dispatch_atomic_ctrl_c() {
    let mut inputs = Vec::with_capacity(18);
    let release_modifiers = [
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
        VK_LCONTROL,
        VK_RCONTROL,
    ];
    let any_alt_or_win_held = [VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN]
        .iter()
        .any(|vk| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0);

    if any_alt_or_win_held {
        inputs.push(key_input(VK_NEUTRAL_MASK, KEYBD_EVENT_FLAGS(0)));
        inputs.push(key_input(VK_NEUTRAL_MASK, KEYEVENTF_KEYUP));
    }
    for vk in release_modifiers {
        if unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0 {
            inputs.push(key_input(vk, KEYEVENTF_KEYUP));
        }
    }

    inputs.push(key_input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)));
    inputs.push(key_input(VK_C, KEYBD_EVENT_FLAGS(0)));
    inputs.push(key_input(VK_C, KEYEVENTF_KEYUP));
    inputs.push(key_input(VK_CONTROL, KEYEVENTF_KEYUP));

    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

struct WinSelectionBackend<'a> {
    stop: Option<&'a AtomicBool>,
}

impl SelectionBackend for WinSelectionBackend<'_> {
    fn is_foreground_self(&self) -> bool {
        is_foreground_window_self()
    }

    fn read_uia_selection(&mut self) -> UiaOutcome {
        let Some(tx) = uia_worker_sender() else {
            return UiaOutcome::Unavailable;
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx.try_send(reply_tx).is_err() {
            return UiaOutcome::Unavailable;
        }
        reply_rx
            .recv_timeout(UIA_TIMEOUT)
            .unwrap_or(UiaOutcome::Unavailable)
    }

    fn read_via_ctrl_c_fallback(&mut self) -> Option<String> {
        let before_seq = unsafe { GetClipboardSequenceNumber() };
        dispatch_atomic_ctrl_c();

        let deadline = Instant::now() + CTRL_C_POLL_TIMEOUT;
        let mut observed_seq = before_seq;
        while Instant::now() < deadline {
            if self.stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return None;
            }
            thread::sleep(CTRL_C_POLL_STEP);
            let now_seq = unsafe { GetClipboardSequenceNumber() };
            if before_seq == 0 || now_seq != before_seq {
                observed_seq = now_seq;
                break;
            }
        }

        if before_seq != 0 && observed_seq == before_seq {
            return None;
        }
        if observed_seq != 0 {
            SELF_WRITTEN_CLIPBOARD_SEQ.store(observed_seq, Ordering::Release);
        }

        let text = match read_clipboard_text(self.stop) {
            ClipboardRead::Text(text) => Some(text),
            ClipboardRead::EmptyOrSkipped => None,
        };
        if text.is_some() {
            tag_clipboard_exclusion_markers(self.stop);
        }
        text
    }
}

fn capture_foreground_selection(stop: Option<&AtomicBool>) -> Option<String> {
    let mut backend = WinSelectionBackend { stop };
    capture_selection_with_backend(&mut backend)
}

// ---------------------------------------------------------------------------
// Window-scoped WH_MOUSE_LL live Select watcher
// ---------------------------------------------------------------------------

struct MouseHookContext {
    tracker: MouseGestureTracker,
    ibeam_cursor_raw: usize,
    latest_generation: Arc<AtomicU64>,
    gesture_tx: SyncSender<u64>,
}

static ACTIVE_MOUSE_HOOK: Mutex<Option<MouseHookContext>> = Mutex::new(None);

fn clear_active_mouse_hook() {
    if let Ok(mut slot) = ACTIVE_MOUSE_HOOK.lock() {
        *slot = None;
    }
}

fn current_cursor_is_ibeam(ibeam_cursor_raw: usize) -> bool {
    if ibeam_cursor_raw == 0 {
        return false;
    }
    let mut info = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetCursorInfo(&mut info) }.is_err() {
        return false;
    }
    (info.flags.0 & CURSOR_SHOWING.0) != 0 && (info.hCursor.0 as usize) == ibeam_cursor_raw
}

fn system_mouse_thresholds() -> MouseThresholds {
    unsafe {
        MouseThresholds {
            drag_x: GetSystemMetrics(SM_CXDRAG).max(4),
            drag_y: GetSystemMetrics(SM_CYDRAG).max(4),
            dblclick_x: GetSystemMetrics(SM_CXDOUBLECLK).max(4),
            dblclick_y: GetSystemMetrics(SM_CYDOUBLECLK).max(4),
            dblclick_ms: GetDoubleClickTime().max(250),
        }
    }
}

unsafe extern "system" fn low_level_mouse_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode >= 0 {
        let msg = wparam.0 as u32;
        if matches!(msg, WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP) {
            let info = lparam.0 as *const MSLLHOOKSTRUCT;
            if !info.is_null() {
                let pt = (*info).pt;
                let time_ms = (*info).time;
                if let Ok(mut slot) = ACTIVE_MOUSE_HOOK.try_lock() {
                    if let Some(ctx) = slot.as_mut() {
                        let is_ibeam = current_cursor_is_ibeam(ctx.ibeam_cursor_raw);
                        let ev = match msg {
                            WM_LBUTTONDOWN => MouseEvent::LeftDown {
                                x: pt.x,
                                y: pt.y,
                                time_ms,
                                is_ibeam,
                            },
                            WM_MOUSEMOVE => MouseEvent::Move {
                                x: pt.x,
                                y: pt.y,
                                is_ibeam,
                            },
                            _ => MouseEvent::LeftUp {
                                x: pt.x,
                                y: pt.y,
                                time_ms,
                                is_ibeam,
                            },
                        };
                        if ctx.tracker.on_event(ev) {
                            let generation = ctx.latest_generation.load(Ordering::Relaxed);
                            let _ = ctx.gesture_tx.try_send(generation);
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(None, ncode, wparam, lparam)
}

fn start_select_watch(
    echo_guard: Arc<Mutex<EchoGuard>>,
    window_focused: Arc<AtomicBool>,
    latest_generation: Arc<AtomicU64>,
    on_event: Sender<WatchEvent>,
    wake: Box<dyn Fn() + Send + 'static>,
) -> Option<WatchHandle> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let (gesture_tx, gesture_rx) = mpsc::sync_channel::<u64>(1);
    let ibeam_cursor_raw = unsafe { LoadCursorW(None, IDC_IBEAM) }
        .map(|h| h.0 as usize)
        .unwrap_or(0);

    {
        let Ok(mut slot) = ACTIVE_MOUSE_HOOK.lock() else {
            return None;
        };
        *slot = Some(MouseHookContext {
            tracker: MouseGestureTracker::new(system_mouse_thresholds()),
            ibeam_cursor_raw,
            latest_generation: Arc::clone(&latest_generation),
            gesture_tx,
        });
    }

    let stop_worker = Arc::clone(&stop_flag);
    let worker_thread = match thread::Builder::new()
        .name("glossa-win-select-worker".into())
        .spawn(move || {
            while let Ok(mut seen_gen) = gesture_rx.recv() {
                // Drain any queued newer gesture so only the latest selection runs.
                while let Ok(newer) = gesture_rx.try_recv() {
                    seen_gen = newer;
                }
                if stop_worker.load(Ordering::Acquire) {
                    break;
                }
                if window_focused.load(Ordering::Relaxed) {
                    continue;
                }
                // Brief settle delay lets the target app finalize its selection range
                // after WM_LBUTTONUP before UIA queries it.
                thread::sleep(Duration::from_millis(30));
                if stop_worker.load(Ordering::Acquire) || window_focused.load(Ordering::Relaxed) {
                    continue;
                }
                let Some(raw) = capture_foreground_selection(Some(&stop_worker)) else {
                    continue;
                };
                if stop_worker.load(Ordering::Acquire) {
                    break;
                }
                let focused = window_focused.load(Ordering::Relaxed);
                let accepted = echo_guard.lock().ok().and_then(|mut guard| {
                    guard.accept_watch_event(WatchMode::Select, &raw, focused, Instant::now())
                });
                if let Some(text) = accepted {
                    let event = WatchEvent {
                        text,
                        seen_generation: Some(seen_gen),
                    };
                    if on_event.send(event).is_ok() {
                        (wake)();
                    }
                }
            }
        }) {
        Ok(handle) => handle,
        Err(_) => {
            clear_active_mouse_hook();
            return None;
        }
    };

    let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
    let hook_thread = match thread::Builder::new()
        .name("glossa-win-mouse-hook".into())
        .spawn(move || {
            // Ensure this thread's message queue exists before exposing its thread ID
            // so `PostThreadMessageW(tid, WM_QUIT, ...)` can never race on startup.
            let mut msg = MSG::default();
            unsafe {
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            }
            let tid = unsafe { GetCurrentThreadId() };
            let Ok(hook) =
                (unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), None, 0) })
            else {
                clear_active_mouse_hook();
                let _ = ready_tx.send(None);
                return;
            };

            let _ = ready_tx.send(Some(tid));

            loop {
                let status = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                if status.0 <= 0 {
                    break;
                }
                unsafe {
                    DispatchMessageW(&msg);
                }
            }

            clear_active_mouse_hook();
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }) {
        Ok(handle) => handle,
        Err(_) => {
            clear_active_mouse_hook();
            stop_flag.store(true, Ordering::Release);
            let _ = worker_thread.join();
            return None;
        }
    };

    match ready_rx.recv() {
        Ok(Some(hook_tid)) => Some(WatchHandle {
            stop_flag,
            resources: Mutex::new(WatchResources::Select {
                hook_tid,
                hook_thread: Some(hook_thread),
                worker_thread: Some(worker_thread),
            }),
        }),
        _ => {
            clear_active_mouse_hook();
            stop_flag.store(true, Ordering::Release);
            let _ = hook_thread.join();
            let _ = worker_thread.join();
            None
        }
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

    #[test]
    fn select_watcher_installs_and_unhooks_cleanly_on_windows() {
        let (tx, _rx) = mpsc::channel();
        let handle = start_select_watch(
            Arc::new(Mutex::new(EchoGuard::new())),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
            tx,
            Box::new(|| {}),
        )
        .expect("WH_MOUSE_LL select watcher should start cleanly");
        handle.stop();
    }
}
