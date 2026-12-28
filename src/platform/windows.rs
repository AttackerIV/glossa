//! Windows platform adapter (`x86_64-pc-windows-msvc`).
//!
//! Owns `%LOCALAPPDATA%\glossa\state.toml` path resolution, DWM accent &
//! light/dark registry discovery, parent-console attachment for GUI-subsystem
//! CLI output, window-scoped `HWND_MESSAGE` `Copy` clipboard watching, and
//! window-scoped `WH_MOUSE_LL` + UIA-first / synthetic copy `Select`
//! capture.

use super::windows_logic::{
    allow_copy_fallback_for_gesture, can_send_copy_fallback_to_foreground,
    capture_selection_with_backend, classify_uia_selection, decode_gesture_token,
    decode_utf16_clipboard_units, encode_gesture_token, reader_compat_for_process,
    resolve_local_app_data_state_path, rewrite_windows_launch_request, should_ignore_sequence,
    system_theme_from_registry, ClipboardPrivacyFlags, CopyPoll, CopyShortcut, CopyWait,
    MouseEvent, MouseGestureTracker, MouseThresholds, ReaderCompatRule, SelectionBackend,
    UiaOutcome, MAX_CLIPBOARD_BYTES,
};
use crate::cli::LaunchRequest;
use crate::clipboard::{
    run_trailing_debounce, DebounceInput, EchoGuard, SelectionReadError, SelectionSource,
    WatchCapability, WatchEvent, WatchMode, WatchUpdate, MAX_WATCH_CHARS, SELECT_DEBOUNCE,
};
use crate::theme::SystemTheme;
use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationTextPattern, UIA_GridPatternId,
    UIA_SelectionPatternId, UIA_TextPatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_C, VK_CONTROL,
    VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT,
    VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetCursorInfo, GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowThreadProcessId, LoadCursorW, PeekMessageW, PostMessageW, PostQuitMessage,
    PostThreadMessageW, RegisterClassW, SetWindowLongPtrW, SetWindowsHookExW, UnhookWindowsHookEx,
    CURSORINFO, CURSOR_SHOWING, GWLP_USERDATA, HCURSOR, HWND_MESSAGE, IDC_IBEAM, MSG,
    MSLLHOOKSTRUCT, PM_NOREMOVE, SM_CXDOUBLECLK, SM_CXDRAG, SM_CYDOUBLECLK, SM_CYDRAG, WH_MOUSE_LL,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_QUIT, WNDCLASSW,
};

const CLIPBOARD_CLASS_NAME: PCWSTR = w!("GlossaClipboardWatcher");
const OPEN_CLIPBOARD_RETRIES: usize = 8;
const OPEN_CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(12);
const UIA_TIMEOUT: Duration = Duration::from_millis(250);
const UIA_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_UIA_ANCESTOR_DEPTH: usize = 12;
const COPY_FALLBACK_POLL_STEP: Duration = Duration::from_millis(10);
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

/// `Send` wrapper for a Win32 window handle stored inside watcher state.
#[derive(Clone, Copy)]
struct SendHwnd(HWND);
// SAFETY: `PostMessageW` accepts an `HWND` created on another thread.
unsafe impl Send for SendHwnd {}

/// `Send` wrapper for a shared Win32 cursor handle (`IDC_IBEAM`).
#[derive(Clone, Copy)]
struct SendCursor(HCURSOR);
// SAFETY: Standard system cursor handles loaded via `LoadCursorW(None, ...)`
// are immutable process-wide handles safe to share across threads.
unsafe impl Send for SendCursor {}

enum WatchResources {
    Copy {
        hwnd: Option<SendHwnd>,
        thread: Option<JoinHandle<()>>,
    },
    Select {
        hook_tid: Option<u32>,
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
            WatchResources::Copy { hwnd, thread } => {
                if let Some(SendHwnd(window)) = hwnd.take() {
                    unsafe {
                        let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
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
                if let Some(tid) = hook_tid.take() {
                    unsafe {
                        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
                    }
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

pub(super) fn watch_capability() -> WatchCapability {
    if super::watch_disabled() {
        WatchCapability::DisabledByEnv
    } else {
        WatchCapability::Available
    }
}

pub(super) fn read_selection(
    source: SelectionSource,
) -> Result<Option<String>, SelectionReadError> {
    let text = match source {
        SelectionSource::Clipboard => read_clipboard_text(None),
        SelectionSource::Selection => {
            let uia = UiaClient::new();
            capture_foreground_selection(&|| false, uia.as_ref(), None, true)
        }
    };
    Ok(text)
}

pub(super) fn prepare_launch_request(
    request: LaunchRequest,
    raw_args: Vec<String>,
) -> (LaunchRequest, Vec<String>) {
    rewrite_windows_launch_request(request, raw_args, || {
        read_selection(SelectionSource::Selection).ok().flatten()
    })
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
    if super::watch_disabled() {
        if initial_trigger == Some(SelectionSource::Clipboard) {
            let _ = thread::Builder::new()
                .name("glossa-win-clipboard-once".into())
                .spawn(move || {
                    if let Some(text) = read_clipboard_text(None) {
                        emit_watch_event(&on_event, &wake, text, None);
                    }
                });
        }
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

pub(super) fn should_float_on_open() -> bool {
    false
}

pub(super) fn run_frame_stdin() -> io::Result<()> {
    Ok(())
}

fn emit_watch_event(
    on_event: &Sender<WatchUpdate>,
    wake: &(impl Fn() + ?Sized),
    text: String,
    seen_generation: Option<u64>,
) {
    let event = WatchEvent {
        text,
        seen_generation,
    };
    if on_event.send(WatchUpdate::Event(event)).is_ok() {
        wake();
    }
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
    fn try_acquire() -> Option<Self> {
        unsafe { OpenClipboard(None) }.ok().map(|()| Self)
    }

    fn acquire(stop: Option<&AtomicBool>) -> Option<Self> {
        for attempt in 0..OPEN_CLIPBOARD_RETRIES {
            if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return None;
            }
            if let Some(lock) = Self::try_acquire() {
                return Some(lock);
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

/// Safely reads normalized plain text from the Windows clipboard without
/// triggering delayed rendering of non-text formats and while honoring standard
/// password-manager and transient-paste exclusion markers.
fn read_clipboard_text(stop: Option<&AtomicBool>) -> Option<String> {
    let cf_unicode = u32::from(CF_UNICODETEXT.0);
    // Cheap metadata check before taking the clipboard lock so image/file
    // copies never incur lock contention or delayed rendering.
    if unsafe { IsClipboardFormatAvailable(cf_unicode) }.is_err() {
        return None;
    }

    read_clipboard_text_locked(&ClipboardLock::acquire(stop)?)
}

fn read_clipboard_text_locked(_lock: &ClipboardLock) -> Option<String> {
    let cf_unicode = u32::from(CF_UNICODETEXT.0);
    if unsafe { IsClipboardFormatAvailable(cf_unicode) }.is_err() {
        return None;
    }

    let flags = inspect_privacy_flags_locked();
    if flags.should_skip() {
        crate::debug_log!("windows clipboard: skipped sensitive or excluded entry");
        return None;
    }

    let handle = unsafe { GetClipboardData(cf_unicode) }.ok()?;
    let hmem = HGLOBAL(handle.0);
    if hmem.is_invalid() {
        return None;
    }

    let byte_len = unsafe { GlobalSize(hmem) };
    if byte_len < 2 {
        return None;
    }

    let guard = unsafe { GlobalLockGuard::lock(hmem) }?;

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

    decode_utf16_clipboard_units(&units, truncated_allocation, MAX_CLIPBOARD_BYTES)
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
    last_seq: u32,
    on_event: Sender<WatchUpdate>,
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

        let Some(raw) = read_clipboard_text(Some(&self.stop_flag)) else {
            return;
        };
        let focused = self.window_focused.load(Ordering::Relaxed);
        let accepted = self.echo_guard.lock().ok().and_then(|mut guard| {
            guard.accept_watch_event(WatchMode::Copy, &raw, focused, Instant::now())
        });
        if let Some(text) = accepted {
            emit_watch_event(&self.on_event, &*self.wake, text, None);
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
    on_event: Sender<WatchUpdate>,
    wake: Box<dyn Fn() + Send + 'static>,
) -> Option<WatchHandle> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop_flag);
    let (ready_tx, ready_rx) = mpsc::channel::<Option<SendHwnd>>();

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

            // `AddClipboardFormatListener` never emits a synthetic initial
            // `WM_CLIPBOARDUPDATE`, so recording `initial_seq` suppresses
            // pre-existing clipboard contents without eagerly reading
            // `CF_UNICODETEXT` (which can trigger delayed rendering in Office).
            let initial_seq = unsafe { GetClipboardSequenceNumber() };

            if initial_trigger == Some(SelectionSource::Clipboard) {
                if let Some(text) = read_clipboard_text(Some(&stop_thread)) {
                    if !stop_thread.load(Ordering::Acquire) {
                        emit_watch_event(&on_event, &*wake, text, None);
                    }
                }
            }

            let state = Box::new(CopyWatcherState {
                stop_flag: Arc::clone(&stop_thread),
                echo_guard,
                window_focused,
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

            let _ = ready_tx.send(Some(SendHwnd(hwnd)));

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
        Ok(Some(hwnd)) => Some(WatchHandle {
            stop_flag,
            resources: Mutex::new(WatchResources::Copy {
                hwnd: Some(hwnd),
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
// Selection capture (UIA-first + atomic synthetic copy fallback)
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

struct ResetFlagOnDrop<'a>(&'a AtomicBool);

impl Drop for ResetFlagOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct SignalDoneOnDrop(Sender<()>);

impl Drop for SignalDoneOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// Scoped UI Automation client owning a dedicated COM MTA worker thread.
///
/// Enters `COINIT_MULTITHREADED` on spawn and runs `CoUninitialize` on clean
/// shutdown while detaching without hanging if a COM call is wedged.
struct UiaClient {
    tx: Option<Sender<Sender<UiaOutcome>>>,
    in_flight: Arc<AtomicBool>,
    done_rx: mpsc::Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl UiaClient {
    fn new() -> Option<Self> {
        let (tx, rx) = mpsc::channel::<Sender<UiaOutcome>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let in_flight = Arc::new(AtomicBool::new(false));
        let in_flight_thread = Arc::clone(&in_flight);
        let thread = thread::Builder::new()
            .name("glossa-win-uia".into())
            .spawn(move || {
                // Declare `_done` before `_com` so `CoUninitialize` completes
                // before shutdown completion is signalled.
                let _done = SignalDoneOnDrop(done_tx);
                let _com = ComMtaGuard::enter();
                let uia: Option<IUIAutomation> =
                    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
                while let Ok(reply) = rx.recv() {
                    let outcome = {
                        let _reset = ResetFlagOnDrop(&in_flight_thread);
                        match &uia {
                            Some(client) => query_uia_focused_selection(client),
                            None => UiaOutcome::Unavailable,
                        }
                    };
                    let _ = reply.send(outcome);
                }
            })
            .ok()?;
        Some(Self {
            tx: Some(tx),
            in_flight,
            done_rx,
            thread: Some(thread),
        })
    }

    fn query(&self) -> UiaOutcome {
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return UiaOutcome::Busy;
        }
        let Some(tx) = &self.tx else {
            self.in_flight.store(false, Ordering::Release);
            return UiaOutcome::Unavailable;
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx.send(reply_tx).is_err() {
            self.in_flight.store(false, Ordering::Release);
            return UiaOutcome::Unavailable;
        }
        match reply_rx.recv_timeout(UIA_TIMEOUT) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Timeout) => {
                // Keep `in_flight` set so concurrent callers immediately return
                // `UiaOutcome::Busy` while the wedged COM call is still active.
                UiaOutcome::Unavailable
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.in_flight.store(false, Ordering::Release);
                UiaOutcome::Unavailable
            }
        }
    }
}

impl Drop for UiaClient {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.thread.take() {
            match self.done_rx.recv_timeout(UIA_SHUTDOWN_TIMEOUT) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                    let _ = handle.join();
                }
                Err(RecvTimeoutError::Timeout) => {
                    // COM is wedged; detach rather than blocking shutdown indefinitely.
                }
            }
        }
    }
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
    let mut saw_text_pattern = false;

    for _ in 0..MAX_UIA_ANCESTOR_DEPTH {
        let Some(element) = current.take() else {
            break;
        };

        if let Ok(text_pattern) =
            unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
        {
            if let Ok(ranges) = unsafe { text_pattern.GetSelection() } {
                saw_text_pattern = true;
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
                            if combined.chars().count() > MAX_WATCH_CHARS
                                && matches!(
                                    classify_uia_selection(&combined),
                                    Some(UiaOutcome::Oversized)
                                )
                            {
                                return UiaOutcome::Oversized;
                            }
                        }
                    }
                    if let Some(outcome) = classify_uia_selection(&combined) {
                        return outcome;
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

    if saw_text_pattern {
        UiaOutcome::Empty
    } else {
        UiaOutcome::Unavailable
    }
}

fn window_pid(hwnd: HWND) -> Option<u32> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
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

fn release_key_flags(vk: VIRTUAL_KEY) -> KEYBD_EVENT_FLAGS {
    if matches!(vk, VK_RCONTROL | VK_RMENU | VK_LWIN | VK_RWIN) {
        KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY
    } else {
        KEYEVENTF_KEYUP
    }
}

struct ProcessHandleGuard(HANDLE);

impl Drop for ProcessHandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn foreground_process_name(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _guard = ProcessHandleGuard(handle);
    let mut buf = vec![0u16; 512];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Sends an atomic copy chord (`Ctrl+Insert` by default with
/// `KEYEVENTF_EXTENDEDKEY` so terminals never receive `SIGINT`, or opt-in
/// `Ctrl+C` for verified non-terminal readers such as Darkline).
fn dispatch_atomic_copy(shortcut: CopyShortcut) -> bool {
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
            inputs.push(key_input(vk, release_key_flags(vk)));
        }
    }

    inputs.push(key_input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)));
    match shortcut {
        CopyShortcut::CtrlInsert => {
            inputs.push(key_input(VK_INSERT, KEYEVENTF_EXTENDEDKEY));
            inputs.push(key_input(
                VK_INSERT,
                KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
            ));
        }
        CopyShortcut::CtrlC => {
            inputs.push(key_input(VK_C, KEYBD_EVENT_FLAGS(0)));
            inputs.push(key_input(VK_C, KEYEVENTF_KEYUP));
        }
    }
    inputs.push(key_input(VK_CONTROL, KEYEVENTF_KEYUP));

    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) as usize == inputs.len() }
}

struct WinSelectionBackend<'a> {
    cancelled: &'a dyn Fn() -> bool,
    uia: Option<&'a UiaClient>,
    foreground: HWND,
    pid: u32,
    allow_fallback: bool,
    rule: ReaderCompatRule,
}

impl SelectionBackend for WinSelectionBackend<'_> {
    fn is_foreground_self(&self) -> bool {
        self.pid == unsafe { GetCurrentProcessId() }
    }

    fn allow_copy_fallback(&self) -> bool {
        self.allow_fallback
    }

    fn capture_is_current(&self) -> bool {
        !(self.cancelled)()
            && unsafe { GetForegroundWindow() } == self.foreground
            && window_pid(self.foreground) == Some(self.pid)
    }

    fn read_uia_selection(&mut self) -> UiaOutcome {
        match self.uia {
            Some(client) => client.query(),
            None => UiaOutcome::Unavailable,
        }
    }

    fn read_via_copy_fallback(&mut self) -> Option<String> {
        let before_seq = unsafe { GetClipboardSequenceNumber() };
        // Without a baseline we cannot distinguish a fresh copy from stale text.
        if before_seq == 0 || !dispatch_atomic_copy(self.rule.copy_shortcut) {
            return None;
        }
        let started = Instant::now();
        let mut wait = CopyWait::default();
        loop {
            thread::sleep(COPY_FALLBACK_POLL_STEP);
            if !self.capture_is_current() {
                return None;
            }
            let seq = unsafe { GetClipboardSequenceNumber() };
            if seq == 0 {
                return None;
            }
            let changed = seq != before_seq;
            let ready = changed
                && unsafe { IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT.0)) }.is_ok();
            match wait.poll(started.elapsed(), changed, ready) {
                CopyPoll::Wait => continue,
                CopyPoll::Abort => return None,
                CopyPoll::Read => {}
            }

            // Retry a busy clipboard on the same cancellable budget. Never hold
            // it open while waiting for another stage of the writer's copy.
            let Some(lock) = ClipboardLock::try_acquire() else {
                continue;
            };
            if unsafe { GetClipboardSequenceNumber() } != seq {
                continue;
            }
            let owner_pid = unsafe { GetClipboardOwner() }.ok().and_then(window_pid);
            if !wait.accepts_owner(self.pid, owner_pid) || !self.capture_is_current() {
                return None;
            }
            let text = read_clipboard_text_locked(&lock)?;
            // Delayed rendering can advance the sequence. Sample under the
            // same lock so a later user copy can never be marked as ours.
            let final_seq = unsafe { GetClipboardSequenceNumber() };
            if final_seq != 0 {
                SELF_WRITTEN_CLIPBOARD_SEQ.store(final_seq, Ordering::Release);
            }
            return Some(text);
        }
    }
}

fn capture_foreground_selection(
    cancelled: &dyn Fn() -> bool,
    uia: Option<&UiaClient>,
    expected_foreground: Option<isize>,
    force_allow_fallback: bool,
) -> Option<String> {
    let foreground = unsafe { GetForegroundWindow() };
    if !can_send_copy_fallback_to_foreground(foreground.0 as isize, expected_foreground) {
        return None;
    }
    let pid = window_pid(foreground)?;
    let exe_name = foreground_process_name(pid);
    let rule = reader_compat_for_process(exe_name.as_deref());
    let allow_fallback = allow_copy_fallback_for_gesture(force_allow_fallback, rule);
    let mut backend = WinSelectionBackend {
        cancelled,
        uia,
        foreground,
        pid,
        allow_fallback,
        rule,
    };
    capture_selection_with_backend(&mut backend)
}

// ---------------------------------------------------------------------------
// Window-scoped WH_MOUSE_LL live Select watcher
// ---------------------------------------------------------------------------

struct MouseHookContext {
    tracker: MouseGestureTracker,
    ibeam_cursor: Option<SendCursor>,
    latest_generation: Arc<AtomicU64>,
    gesture_id: Arc<AtomicU64>,
    debounce_tx: Sender<DebounceInput>,
}

static ACTIVE_MOUSE_HOOK: Mutex<Option<MouseHookContext>> = Mutex::new(None);

fn clear_active_mouse_hook() {
    if let Ok(mut slot) = ACTIVE_MOUSE_HOOK.lock() {
        *slot = None;
    }
}

fn current_cursor_is_ibeam(ibeam_cursor: Option<SendCursor>) -> bool {
    let Some(SendCursor(ibeam)) = ibeam_cursor else {
        return false;
    };
    let mut info = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetCursorInfo(&mut info) }.is_err() {
        return false;
    }
    (info.flags.0 & CURSOR_SHOWING.0) != 0 && info.hCursor == ibeam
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
                        // Cancel the old selection as soon as a new drag starts,
                        // even before its mouse-up and trailing debounce.
                        if msg == WM_LBUTTONDOWN {
                            ctx.gesture_id.fetch_add(1, Ordering::Relaxed);
                        }
                        let is_ibeam = current_cursor_is_ibeam(ctx.ibeam_cursor);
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
                        if let Some(kind) = ctx.tracker.on_event(ev) {
                            let generation = ctx.latest_generation.load(Ordering::Relaxed);
                            let gesture_hwnd = GetForegroundWindow().0 as isize;
                            let _ = ctx.debounce_tx.send(DebounceInput::Text {
                                text: encode_gesture_token(
                                    gesture_hwnd,
                                    kind,
                                    ctx.gesture_id.load(Ordering::Relaxed),
                                ),
                                generation,
                            });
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
    on_event: Sender<WatchUpdate>,
    wake: Box<dyn Fn() + Send + 'static>,
) -> Option<WatchHandle> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let (debounce_tx, debounce_rx) = mpsc::channel::<DebounceInput>();
    let gesture_id = Arc::new(AtomicU64::new(0));
    let ibeam_cursor = unsafe { LoadCursorW(None, IDC_IBEAM) }.ok().map(SendCursor);

    {
        let Ok(mut slot) = ACTIVE_MOUSE_HOOK.lock() else {
            return None;
        };
        *slot = Some(MouseHookContext {
            tracker: MouseGestureTracker::new(system_mouse_thresholds()),
            ibeam_cursor,
            latest_generation: Arc::clone(&latest_generation),
            gesture_id: Arc::clone(&gesture_id),
            debounce_tx,
        });
    }

    let stop_worker = Arc::clone(&stop_flag);
    let latest_gen_worker = Arc::clone(&latest_generation);
    let worker_thread = match thread::Builder::new()
        .name("glossa-win-select-worker".into())
        .spawn(move || {
            let uia = UiaClient::new();
            run_trailing_debounce(debounce_rx, SELECT_DEBOUNCE, |gesture_token, seen_gen| {
                let Some((hwnd, saw_ibeam, id)) = decode_gesture_token(&gesture_token) else {
                    return;
                };
                let cancelled = || {
                    stop_worker.load(Ordering::Acquire)
                        || latest_gen_worker.load(Ordering::Relaxed) != seen_gen
                        || gesture_id.load(Ordering::Relaxed) != id
                        || window_focused.load(Ordering::Relaxed)
                };
                if cancelled() {
                    return;
                }
                let Some(raw) =
                    capture_foreground_selection(&cancelled, uia.as_ref(), Some(hwnd), saw_ibeam)
                else {
                    return;
                };
                let accepted = echo_guard.lock().ok().and_then(|mut guard| {
                    if cancelled() {
                        return None;
                    }
                    guard.accept_watch_event(WatchMode::Select, &raw, false, Instant::now())
                });
                if let Some(text) = accepted {
                    if !cancelled() {
                        emit_watch_event(&on_event, &*wake, text, Some(seen_gen));
                    }
                }
            });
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
                hook_tid: Some(hook_tid),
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
