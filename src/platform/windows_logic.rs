//! Pure, platform-agnostic Windows policy, parsing, and state-machine logic.
//!
//! Kept outside `#[cfg(target_os = "windows")]` so every edge case in Windows
//! theme parsing, clipboard privacy filtering, UTF-16 decoding, mouse gesture
//! detection, and UIA-first selection capture runs deterministically under
//! `cargo test` on both Linux and Windows CI.

#![cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]

use crate::cli::LaunchRequest;
use crate::clipboard::{normalize_bounded_selection, normalize_text, MAX_WATCH_CHARS};
use crate::theme::{Rgb, SystemTheme};
use std::ffi::OsStr;
use std::path::PathBuf;
use std::time::Duration;

/// Maximum raw UTF-16 byte payload accepted from the Windows clipboard (64 KiB).
pub(crate) const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;

/// Resolves `%LOCALAPPDATA%\glossa\state.toml` from an environment value.
pub(crate) fn resolve_local_app_data_state_path(local_app_data: Option<&OsStr>) -> Option<PathBuf> {
    let dir = local_app_data?;
    if dir.is_empty() {
        return None;
    }
    Some(PathBuf::from(dir).join("glossa").join("state.toml"))
}

/// Converts a Windows DWM `AccentColor` `DWORD` (`0xAABBGGRR`, little-endian ABGR)
/// into an [`Rgb`] value.
pub(crate) const fn parse_dwm_accent_abgr(abgr: u32) -> Rgb {
    Rgb::new(
        (abgr & 0xFF) as u8,
        ((abgr >> 8) & 0xFF) as u8,
        ((abgr >> 16) & 0xFF) as u8,
    )
}

/// Maps Windows registry values (`AppsUseLightTheme` and `DWM\AccentColor`)
/// into a [`SystemTheme`].
///
/// `AppsUseLightTheme == 0` indicates dark mode; non-zero indicates light mode.
pub(crate) fn system_theme_from_registry(
    apps_use_light_theme: Option<u32>,
    dwm_accent_abgr: Option<u32>,
) -> SystemTheme {
    SystemTheme {
        dark_mode: apps_use_light_theme.map(|v| v == 0),
        accent: dwm_accent_abgr.map(parse_dwm_accent_abgr),
        ..SystemTheme::default()
    }
}

/// Privacy and transient clipboard exclusion flags inspected on Windows.
///
/// - `ExcludeClipboardContentFromMonitorProcessing` and `Clipboard Viewer Ignore`
///   suppress monitoring by mere format presence.
/// - `CanIncludeInClipboardHistory` and `CanUploadToCloudClipboard` suppress
///   monitoring only when their 4-byte `DWORD` value equals `0` (a value of `1`
///   explicitly allows history/cloud sync).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ClipboardPrivacyFlags {
    pub exclude_monitor_processing: bool,
    pub clipboard_viewer_ignore: bool,
    pub can_include_in_history: Option<u32>,
    pub can_upload_to_cloud: Option<u32>,
}

impl ClipboardPrivacyFlags {
    pub(crate) const fn should_skip(&self) -> bool {
        self.exclude_monitor_processing
            || self.clipboard_viewer_ignore
            || matches!(self.can_include_in_history, Some(0))
            || matches!(self.can_upload_to_cloud, Some(0))
    }
}

/// Returns `true` when `seq` is a non-zero sequence number matching either the
/// last already-processed update or a sequence written by `glossa`'s own fallback.
///
/// A sequence number of `0` means Windows denied sequence access and must NOT
/// suppress reading.
pub(crate) const fn should_ignore_sequence(seq: u32, last_seen: u32, self_written: u32) -> bool {
    seq != 0 && (seq == last_seen || seq == self_written)
}

/// Decodes a bounded UTF-16 slice read from `CF_UNICODETEXT`, stopping at the
/// first `0` code unit and enforcing both the raw byte cap (`max_bytes`) and
/// `MAX_WATCH_CHARS`.
///
/// `truncated_allocation` should be `true` when `GlobalSize(hmem)` exceeded the
/// bounded slice length passed in; if no NUL terminator appears within
/// `max_bytes / 2` code units, the payload genuinely exceeds `max_bytes` and is
/// rejected (`None`).
pub(crate) fn decode_utf16_clipboard_units(
    units: &[u16],
    truncated_allocation: bool,
    max_bytes: usize,
) -> Option<String> {
    let max_units = max_bytes / 2;
    let search_len = units.len().min(max_units);
    let slice = match units[..search_len].iter().position(|&unit| unit == 0) {
        Some(nul_idx) => &units[..nul_idx],
        None => {
            if truncated_allocation || units.len() > max_units {
                return None;
            }
            units
        }
    };

    if slice.is_empty() {
        return None;
    }

    let decoded = String::from_utf16_lossy(slice);
    normalize_bounded_selection(&decoded)
}

/// Classifies raw text retrieved from UI Automation into a [`UiaOutcome`].
///
/// Returns `None` when the text normalizes to empty so callers can decide
/// whether to continue inspecting ancestors. Returns `Some(UiaOutcome::Oversized)`
/// when normalized length exceeds `MAX_WATCH_CHARS` so callers abort instead of
/// falling back to `SendInput(Ctrl+C)`.
pub(crate) fn classify_uia_selection(raw: &str) -> Option<UiaOutcome> {
    let normalized = normalize_text(raw);
    if normalized.is_empty() {
        None
    } else if normalized.chars().count() > MAX_WATCH_CHARS {
        Some(UiaOutcome::Oversized)
    } else {
        Some(UiaOutcome::Text(normalized))
    }
}

/// Rewrites a Windows `--from-selection` launch request after pre-focus capture
/// so both cold starts and warm single-instance activations carry the captured
/// text without re-reading after `glossa` steals foreground focus.
pub(crate) fn rewrite_windows_launch_request(
    request: LaunchRequest,
    raw_args: Vec<String>,
    capture_selection: impl FnOnce() -> Option<String>,
) -> (LaunchRequest, Vec<String>) {
    match request {
        LaunchRequest::FromSelection => match capture_selection() {
            Some(captured) => (
                LaunchRequest::Text(captured.clone()),
                vec!["--text".to_owned(), captured],
            ),
            None => (LaunchRequest::Open, Vec::new()),
        },
        other => (other, raw_args),
    }
}

/// System mouse drag and double-click thresholds (`SM_CXDRAG`, `SM_CYDRAG`,
/// `SM_CXDOUBLECLK`, `SM_CYDOUBLECLK`, `GetDoubleClickTime`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MouseThresholds {
    pub drag_x: i32,
    pub drag_y: i32,
    pub dblclick_x: i32,
    pub dblclick_y: i32,
    pub dblclick_ms: u32,
}

impl Default for MouseThresholds {
    fn default() -> Self {
        Self {
            drag_x: 4,
            drag_y: 4,
            dblclick_x: 4,
            dblclick_y: 4,
            dblclick_ms: 500,
        }
    }
}

/// Lightweight event fed from `WH_MOUSE_LL` into [`MouseGestureTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseEvent {
    LeftDown {
        x: i32,
        y: i32,
        time_ms: u32,
        is_ibeam: bool,
    },
    Move {
        x: i32,
        y: i32,
        is_ibeam: bool,
    },
    LeftUp {
        x: i32,
        y: i32,
        time_ms: u32,
        is_ibeam: bool,
    },
}

#[derive(Debug, Clone, Copy)]
struct ActivePress {
    down_x: i32,
    down_y: i32,
    saw_ibeam: bool,
    dragged: bool,
}

#[derive(Debug, Clone, Copy)]
struct LastClick {
    x: i32,
    y: i32,
    time_ms: u32,
}

/// Copy key chord used by the Windows selection capture fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyShortcut {
    /// Default safe chord across standard Windows apps and terminals (never sends `SIGINT`).
    CtrlInsert,
    /// Explicit opt-in for verified non-terminal readers that bind only `Ctrl+C`.
    CtrlC,
}

/// Built-in, zero-config compatibility policy for verified Windows readers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReaderCompatRule {
    /// Allows drag/double-click fallback capture even when the cursor is not `IDC_IBEAM`.
    pub cursor_exempt: bool,
    /// Copy chord dispatched after UIA returns `Unavailable`.
    pub copy_shortcut: CopyShortcut,
}

impl Default for ReaderCompatRule {
    fn default() -> Self {
        Self {
            cursor_exempt: false,
            copy_shortcut: CopyShortcut::CtrlInsert,
        }
    }
}

/// Resolves the built-in compatibility policy for a foreground executable path or name.
///
/// Only evidence-backed readers are listed here; every unlisted process (including
/// unknown terminals) defaults to `IDC_IBEAM` gating and `Ctrl+Insert` fallback.
pub(crate) fn reader_compat_for_process(exe_name: Option<&str>) -> ReaderCompatRule {
    let Some(raw) = exe_name else {
        return ReaderCompatRule::default();
    };
    let base = raw.rsplit(['\\', '/']).next().unwrap_or(raw);
    let lower = base.to_ascii_lowercase();
    let copy_shortcut = match lower.as_str() {
        "acrobat.exe" | "acrord32.exe" | "foxitphantom.exe" => CopyShortcut::CtrlInsert,
        "wps.exe" | "wpspdf.exe" | "wpsoffice.exe" => CopyShortcut::CtrlC,
        "darkline.exe" | "darkline-desktop.exe" | "reader-desktop.exe" => CopyShortcut::CtrlC,
        name if is_darkline_release(name) => CopyShortcut::CtrlC,
        _ => return ReaderCompatRule::default(),
    };
    ReaderCompatRule {
        cursor_exempt: true,
        copy_shortcut,
    }
}

// Only release basenames qualify for Ctrl+C. A broad darkline-* glob would
// also match installers, unrelated tools and arbitrary renamed executables.
fn is_darkline_release(name: &str) -> bool {
    let Some((version, suffix)) = name
        .strip_prefix("darkline-")
        .and_then(|rest| rest.split_once("-windows-"))
    else {
        return false;
    };
    let Some(arch) = suffix.strip_suffix(".exe") else {
        return false;
    };
    let arch = arch.strip_suffix("-portable").unwrap_or(arch);
    matches!(arch, "x64" | "arm64")
        && version.split('.').count() == 3
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Both deadlines run from the same copy chord. Only a timely sequence
/// change with missing text can extend the wait beyond the first deadline.
#[derive(Default)]
pub(crate) struct CopyWait {
    waiting_for_text: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CopyPoll {
    Wait,
    Read,
    Abort,
}

impl CopyWait {
    pub(crate) fn poll(
        &mut self,
        elapsed: Duration,
        sequence_changed: bool,
        text_available: bool,
    ) -> CopyPoll {
        if elapsed > Duration::from_millis(700)
            || (!self.waiting_for_text && elapsed > Duration::from_millis(220))
        {
            return CopyPoll::Abort;
        }
        if !sequence_changed {
            return CopyPoll::Wait;
        }
        if text_available {
            CopyPoll::Read
        } else {
            self.waiting_for_text = true;
            CopyPoll::Wait
        }
    }

    /// Eager writers such as Rune destroy their temporary owner HWND after
    /// closing the clipboard. Once we wait for a later write, require positive
    /// attribution before consuming text from that longer window.
    pub(crate) fn accepts_owner(&self, target_pid: u32, owner_pid: Option<u32>) -> bool {
        match owner_pid {
            Some(pid) => pid == target_pid,
            None => !self.waiting_for_text,
        }
    }
}

/// Classification of a completed mouse drag or double-click gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GestureKind {
    /// Standard `IDC_IBEAM` cursor was observed during the gesture.
    TextCursor,
    /// Only non-`IDC_IBEAM` cursors were observed; eligible for UIA-only probing
    /// unless the foreground reader is explicitly cursor-exempt.
    NonTextCursor,
}

/// Keep the gesture ID separate from the UI request generation. Two drags
/// can occur before the first one has produced a translation request.
pub(crate) fn encode_gesture_token(hwnd: isize, kind: GestureKind, id: u64) -> String {
    let flag = u8::from(kind == GestureKind::TextCursor);
    format!("{hwnd}:{flag}:{id}")
}

pub(crate) fn decode_gesture_token(token: &str) -> Option<(isize, bool, u64)> {
    let (hwnd, rest) = token.split_once(':')?;
    let hwnd = hwnd.parse::<isize>().ok().filter(|&h| h != 0)?;
    let (flag, id) = rest.split_once(':')?;
    let saw_ibeam = match flag {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    Some((hwnd, saw_ibeam, id.parse().ok()?))
}

/// Returns `true` when a completed mouse gesture may invoke synthetic copy fallback.
pub(crate) const fn allow_copy_fallback_for_gesture(
    saw_ibeam: bool,
    rule: ReaderCompatRule,
) -> bool {
    saw_ibeam || rule.cursor_exempt
}

/// Lock-free state machine that classifies drag-select and double-click gestures
/// by whether `IDC_IBEAM` was observed, while ignoring ordinary single clicks.
#[derive(Debug, Clone)]
pub(crate) struct MouseGestureTracker {
    thresholds: MouseThresholds,
    press: Option<ActivePress>,
    last_click: Option<LastClick>,
}

impl MouseGestureTracker {
    pub(crate) fn new(thresholds: MouseThresholds) -> Self {
        Self {
            thresholds: MouseThresholds {
                drag_x: thresholds.drag_x.max(1),
                drag_y: thresholds.drag_y.max(1),
                dblclick_x: thresholds.dblclick_x.max(1),
                dblclick_y: thresholds.dblclick_y.max(1),
                dblclick_ms: thresholds.dblclick_ms.max(1),
            },
            press: None,
            last_click: None,
        }
    }

    /// Processes one mouse event and returns the completed [`GestureKind`] on a
    /// drag or double-click, or `None` while tracking or on an ordinary click.
    pub(crate) fn on_event(&mut self, event: MouseEvent) -> Option<GestureKind> {
        match event {
            MouseEvent::LeftDown { x, y, is_ibeam, .. } => {
                self.press = Some(ActivePress {
                    down_x: x,
                    down_y: y,
                    saw_ibeam: is_ibeam,
                    dragged: false,
                });
                None
            }
            MouseEvent::Move { x, y, is_ibeam } => {
                if let Some(press) = &mut self.press {
                    press.saw_ibeam |= is_ibeam;
                    if (x - press.down_x).abs() >= self.thresholds.drag_x
                        || (y - press.down_y).abs() >= self.thresholds.drag_y
                    {
                        press.dragged = true;
                    }
                }
                None
            }
            MouseEvent::LeftUp {
                x,
                y,
                time_ms,
                is_ibeam,
            } => {
                let mut press = self.press.take()?;
                press.saw_ibeam |= is_ibeam;

                let is_drag = press.dragged
                    || (x - press.down_x).abs() >= self.thresholds.drag_x
                    || (y - press.down_y).abs() >= self.thresholds.drag_y;
                if is_drag {
                    self.last_click = None;
                    return Some(if press.saw_ibeam {
                        GestureKind::TextCursor
                    } else {
                        GestureKind::NonTextCursor
                    });
                }

                let is_double_click = self.last_click.is_some_and(|prev| {
                    time_ms.wrapping_sub(prev.time_ms) <= self.thresholds.dblclick_ms
                        && (x - prev.x).abs() <= self.thresholds.dblclick_x
                        && (y - prev.y).abs() <= self.thresholds.dblclick_y
                });
                if is_double_click {
                    self.last_click = None;
                    return Some(if press.saw_ibeam {
                        GestureKind::TextCursor
                    } else {
                        GestureKind::NonTextCursor
                    });
                }

                self.last_click = Some(LastClick { x, y, time_ms });
                None
            }
        }
    }
}

/// Outcome of attempting Windows UI Automation text-selection retrieval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UiaOutcome {
    /// UIA returned selected text directly without touching the clipboard.
    Text(String),
    /// A focused or ancestor control exposed `TextPattern::GetSelection` and
    /// succeeded with an empty selection; abort without sending fallback input.
    Empty,
    /// The focused control declared `CurrentIsPassword == true`; abort without
    /// falling back to synthetic copy input.
    PasswordField,
    /// UIA found selected text exceeding `MAX_WATCH_CHARS`; abort without
    /// falling back to synthetic copy input.
    Oversized,
    /// A prior UIA call is still in flight or wedged; abort without queuing
    /// or falling back to synthetic copy input.
    Busy,
    /// UIA timed out or no inspected control exposed a working `TextPattern`.
    Unavailable,
}

/// Evaluates whether the current foreground window may safely receive a
/// synthetic `Ctrl+Insert` fallback without relying on any app/class denylist.
///
/// Rejects null handles and foreground window changes that occurred after a
/// mouse gesture (e.g. a double-click that just opened a new window).
pub(crate) fn can_send_copy_fallback_to_foreground(
    foreground_hwnd: isize,
    expected_foreground: Option<isize>,
) -> bool {
    if foreground_hwnd == 0 {
        return false;
    }
    if let Some(expected) = expected_foreground {
        if expected != 0 && foreground_hwnd != expected {
            return false;
        }
    }
    true
}

/// High-level OS boundary for Windows selection capture so UIA-first orchestration
/// and structural guards are unit-tested without COM or synthetic input hardware.
pub(crate) trait SelectionBackend {
    fn is_foreground_self(&self) -> bool;
    fn allow_copy_fallback(&self) -> bool;
    fn capture_is_current(&self) -> bool;
    fn read_uia_selection(&mut self) -> UiaOutcome;
    fn read_via_copy_fallback(&mut self) -> Option<String>;
}

/// Orchestrates ADR-0003's UIA-first selection capture with atomic synthetic
/// copy fallback (default `Ctrl+Insert`, opt-in `Ctrl+C` for verified readers)
/// and structural guards (self-window skip, UIA empty/password/oversized/busy
/// short-circuits, cursor/policy gating, and foreground stability check).
pub(crate) fn capture_selection_with_backend(
    backend: &mut impl SelectionBackend,
) -> Option<String> {
    if backend.is_foreground_self() {
        return None;
    }

    let raw = match backend.read_uia_selection() {
        UiaOutcome::Text(raw) => raw,
        UiaOutcome::Unavailable => {
            if !backend.allow_copy_fallback()
                || backend.is_foreground_self()
                || !backend.capture_is_current()
            {
                return None;
            }
            backend.read_via_copy_fallback()?
        }
        UiaOutcome::Empty
        | UiaOutcome::PasswordField
        | UiaOutcome::Oversized
        | UiaOutcome::Busy => return None,
    };
    if !backend.capture_is_current() {
        return None;
    }
    normalize_bounded_selection(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_local_app_data_state_path_and_rejects_empty() {
        assert_eq!(resolve_local_app_data_state_path(None), None);
        assert_eq!(
            resolve_local_app_data_state_path(Some(OsStr::new(""))),
            None
        );
        assert_eq!(
            resolve_local_app_data_state_path(Some(OsStr::new("C:\\Users\\han\\AppData\\Local"))),
            Some(
                PathBuf::from("C:\\Users\\han\\AppData\\Local")
                    .join("glossa")
                    .join("state.toml")
            )
        );
    }

    #[test]
    fn parses_dwm_abgr_accent_and_apps_use_light_theme() {
        // Windows DWM AccentColor stores 0xAABBGGRR:
        // R=0x00, G=0x78, B=0xD4 (Windows blue #0078D4) -> 0xFFD47800.
        assert_eq!(
            parse_dwm_accent_abgr(0xFF_D4_78_00),
            Rgb::new(0x00, 0x78, 0xD4)
        );

        let dark = system_theme_from_registry(Some(0), Some(0xFF_D4_78_00));
        assert_eq!(dark.dark_mode, Some(true));
        assert_eq!(dark.accent, Some(Rgb::new(0x00, 0x78, 0xD4)));
        assert!(!dark.has_palette());

        let light = system_theme_from_registry(Some(1), Some(0xFF_5C_52_90));
        assert_eq!(light.dark_mode, Some(false));
        assert_eq!(light.accent, Some(Rgb::new(0x90, 0x52, 0x5C)));

        let empty = system_theme_from_registry(None, None);
        assert_eq!(empty, SystemTheme::default());
    }

    #[test]
    fn privacy_flags_distinguish_presence_formats_from_dword_zero_formats() {
        assert!(!ClipboardPrivacyFlags::default().should_skip());

        // Presence-based formats always skip.
        assert!(ClipboardPrivacyFlags {
            exclude_monitor_processing: true,
            ..Default::default()
        }
        .should_skip());
        assert!(ClipboardPrivacyFlags {
            clipboard_viewer_ignore: true,
            ..Default::default()
        }
        .should_skip());

        // History/cloud formats skip ONLY on DWORD == 0 (Bitwarden, Chromium, hex).
        assert!(ClipboardPrivacyFlags {
            can_include_in_history: Some(0),
            ..Default::default()
        }
        .should_skip());
        assert!(ClipboardPrivacyFlags {
            can_upload_to_cloud: Some(0),
            ..Default::default()
        }
        .should_skip());

        // DWORD == 1 explicitly allows history/cloud sync and must NOT be skipped.
        assert!(!ClipboardPrivacyFlags {
            can_include_in_history: Some(1),
            can_upload_to_cloud: Some(1),
            ..Default::default()
        }
        .should_skip());
    }

    #[test]
    fn sequence_deduplication_ignores_duplicates_and_self_writes_but_not_zero() {
        assert!(!should_ignore_sequence(0, 0, 0));
        assert!(!should_ignore_sequence(0, 42, 42));
        assert!(should_ignore_sequence(42, 42, 0));
        assert!(should_ignore_sequence(99, 42, 99));
        assert!(!should_ignore_sequence(43, 42, 99));
    }

    #[test]
    fn utf16_decoder_stops_at_first_nul_and_enforces_byte_and_char_caps() {
        // GlobalSize over-allocation with trailing garbage after NUL still decodes cleanly.
        let mut padded: Vec<u16> = "  hello\t世界  ".encode_utf16().collect();
        padded.push(0);
        padded.extend("trailing garbage".encode_utf16());
        assert_eq!(
            decode_utf16_clipboard_units(&padded, true, MAX_CLIPBOARD_BYTES),
            Some("hello 世界".to_owned())
        );

        // Missing NUL inside a truncated oversized allocation is rejected.
        let oversized = vec![b'a' as u16; 16];
        assert_eq!(decode_utf16_clipboard_units(&oversized, true, 16), None);
        assert_eq!(decode_utf16_clipboard_units(&oversized, false, 16), None);

        // Exact-fit NUL-terminated string within max_bytes succeeds.
        let mut exact: Vec<u16> = "ok".encode_utf16().collect();
        exact.push(0);
        assert_eq!(
            decode_utf16_clipboard_units(&exact, false, 6),
            Some("ok".to_owned())
        );

        // Whitespace-only or empty payload returns None.
        assert_eq!(decode_utf16_clipboard_units(&[0], false, 64), None);
        let spaces: Vec<u16> = "   \r\n\t ".encode_utf16().chain([0]).collect();
        assert_eq!(decode_utf16_clipboard_units(&spaces, false, 64), None);

        // Exceeding MAX_WATCH_CHARS is rejected even when under MAX_CLIPBOARD_BYTES.
        let too_long: Vec<u16> = vec![b'x' as u16; MAX_WATCH_CHARS + 1]
            .into_iter()
            .chain([0])
            .collect();
        assert_eq!(
            decode_utf16_clipboard_units(&too_long, false, MAX_CLIPBOARD_BYTES),
            None
        );
    }

    #[test]
    fn mouse_gesture_tracker_classifies_drag_and_double_click_by_cursor() {
        let mut tracker = MouseGestureTracker::new(MouseThresholds {
            drag_x: 4,
            drag_y: 4,
            dblclick_x: 4,
            dblclick_y: 4,
            dblclick_ms: 400,
        });

        // Non-I-beam drag emits NonTextCursor (eligible for UIA-only probe or cursor-exempt readers).
        assert_eq!(
            tracker.on_event(MouseEvent::LeftDown {
                x: 10,
                y: 10,
                time_ms: 100,
                is_ibeam: false,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::Move {
                x: 80,
                y: 10,
                is_ibeam: false,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::LeftUp {
                x: 80,
                y: 10,
                time_ms: 200,
                is_ibeam: false,
            }),
            Some(GestureKind::NonTextCursor)
        );

        // I-beam drag past threshold emits TextCursor on LeftUp.
        assert_eq!(
            tracker.on_event(MouseEvent::LeftDown {
                x: 10,
                y: 10,
                time_ms: 500,
                is_ibeam: true,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::Move {
                x: 50,
                y: 12,
                is_ibeam: true,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::LeftUp {
                x: 50,
                y: 12,
                time_ms: 620,
                is_ibeam: false,
            }),
            Some(GestureKind::TextCursor)
        );

        // Single click without drag does NOT trigger; second click within
        // double-click window & bounds triggers with its cursor classification.
        assert_eq!(
            tracker.on_event(MouseEvent::LeftDown {
                x: 100,
                y: 100,
                time_ms: 1000,
                is_ibeam: true,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::LeftUp {
                x: 101,
                y: 100,
                time_ms: 1030,
                is_ibeam: true,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::LeftDown {
                x: 102,
                y: 101,
                time_ms: 1200,
                is_ibeam: true,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::LeftUp {
                x: 102,
                y: 101,
                time_ms: 1230,
                is_ibeam: true,
            }),
            Some(GestureKind::TextCursor)
        );

        // Clicks separated by more than dblclick_ms do not trigger.
        assert_eq!(
            tracker.on_event(MouseEvent::LeftDown {
                x: 200,
                y: 200,
                time_ms: 2000,
                is_ibeam: true,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::LeftUp {
                x: 200,
                y: 200,
                time_ms: 2020,
                is_ibeam: true,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::LeftDown {
                x: 200,
                y: 200,
                time_ms: 2600,
                is_ibeam: true,
            }),
            None
        );
        assert_eq!(
            tracker.on_event(MouseEvent::LeftUp {
                x: 200,
                y: 200,
                time_ms: 2620,
                is_ibeam: true,
            }),
            None
        );
    }

    #[test]
    fn reader_compat_table_is_minimal_and_defaults_safely_to_ctrl_insert() {
        for path in [
            r"C:\Program Files\Adobe\Acrobat\Acrobat.exe",
            r"C:\Program Files (x86)\Adobe\AcroRd32.exe",
            r"C:\Program Files\Foxit\FoxitPhantom.exe",
        ] {
            let rule = reader_compat_for_process(Some(path));
            assert!(rule.cursor_exempt, "expected cursor_exempt for {path}");
            assert_eq!(rule.copy_shortcut, CopyShortcut::CtrlInsert);
        }

        for path in [
            r"C:\Program Files\WPS Office\wps.exe",
            r"C:\Program Files\WPS Office\WPSPDF.EXE",
            "wpsoffice.exe",
            "darkline.exe",
            r"C:\Downloads\darkline-1.7.7-windows-x64-portable.exe",
            "Downloads/Darkline-1.7.9-windows-arm64.exe",
            r"C:\Program Files\Darkline\darkline-desktop.exe",
            r"D:\dev\target\reader-desktop.exe",
        ] {
            let rule = reader_compat_for_process(Some(path));
            assert!(rule.cursor_exempt, "expected cursor_exempt for {path}");
            assert_eq!(rule.copy_shortcut, CopyShortcut::CtrlC);
        }

        for unknown in [
            None,
            Some(""),
            Some(r"C:\Windows\System32\cmd.exe"),
            Some("WindowsTerminal.exe"),
            Some("darkline-setup-1.7.9-windows-x64.exe"),
            Some("darkline-terminal.exe"),
            Some("darkline-1..7-windows-x64.exe"),
            Some("darkline-1.7.9-windows-x64-setup.exe"),
            Some("darkline-1.7.9-windows-x64.exe.bak"),
            Some("herdr-app.exe"),
            Some("zotero.exe"),
            Some("chrome.exe"),
        ] {
            assert_eq!(
                reader_compat_for_process(unknown),
                ReaderCompatRule::default(),
                "unexpected rule for {unknown:?}"
            );
        }

        assert!(allow_copy_fallback_for_gesture(
            true,
            ReaderCompatRule::default()
        ));
        assert!(!allow_copy_fallback_for_gesture(
            false,
            ReaderCompatRule::default()
        ));
        assert!(allow_copy_fallback_for_gesture(
            false,
            reader_compat_for_process(Some("wpspdf.exe"))
        ));
        assert!(allow_copy_fallback_for_gesture(
            false,
            reader_compat_for_process(Some("darkline-desktop.exe"))
        ));
    }

    #[test]
    fn gesture_token_round_trips_and_rejects_missing_context() {
        for kind in [GestureKind::TextCursor, GestureKind::NonTextCursor] {
            let token = encode_gesture_token(42, kind, 7);
            assert_eq!(
                decode_gesture_token(&token),
                Some((42, kind == GestureKind::TextCursor, 7))
            );
        }
        for invalid in ["0:1:7", "bad", "99", "42:1", "42:2:7", "42:1:bad"] {
            assert_eq!(decode_gesture_token(invalid), None);
        }
    }

    #[test]
    fn copy_wait_ignores_old_text_and_reads_fresh_text_immediately() {
        let mut wait = CopyWait::default();
        assert_eq!(
            wait.poll(Duration::from_millis(10), false, true),
            CopyPoll::Wait
        );
        assert_eq!(
            wait.poll(Duration::from_millis(20), true, true),
            CopyPoll::Read
        );
    }

    #[test]
    fn copy_wait_extends_only_for_a_timely_change_and_never_restarts_the_budget() {
        let ms = Duration::from_millis;
        let mut wait = CopyWait::default();
        assert_eq!(wait.poll(ms(221), false, true), CopyPoll::Abort);
        assert_eq!(wait.poll(ms(221), true, true), CopyPoll::Abort);

        let mut delayed = CopyWait::default();
        assert_eq!(delayed.poll(ms(10), true, false), CopyPoll::Wait);
        assert_eq!(delayed.poll(ms(320), true, true), CopyPoll::Read);

        let mut timeout = CopyWait::default();
        assert_eq!(timeout.poll(ms(200), true, false), CopyPoll::Wait);
        assert_eq!(timeout.poll(ms(690), true, false), CopyPoll::Wait);
        assert_eq!(timeout.poll(ms(701), true, true), CopyPoll::Abort);
    }

    #[test]
    fn copy_wait_rejects_foreign_writers_and_requires_an_owner_after_a_gap() {
        let mut wait = CopyWait::default();
        assert!(wait.accepts_owner(12, None));
        assert!(!wait.accepts_owner(12, Some(34)));
        assert_eq!(
            wait.poll(Duration::from_millis(10), true, false),
            CopyPoll::Wait
        );
        assert!(!wait.accepts_owner(12, None));
        assert!(!wait.accepts_owner(12, Some(34)));
        assert!(wait.accepts_owner(12, Some(12)));
    }

    struct FakeSelectionBackend {
        self_foreground: bool,
        allow_fallback: bool,
        current: bool,
        cancel_during_copy: bool,
        uia: UiaOutcome,
        fallback: Option<String>,
        uia_calls: usize,
        fallback_calls: usize,
    }

    impl SelectionBackend for FakeSelectionBackend {
        fn is_foreground_self(&self) -> bool {
            self.self_foreground
        }

        fn allow_copy_fallback(&self) -> bool {
            self.allow_fallback
        }

        fn capture_is_current(&self) -> bool {
            self.current
        }

        fn read_uia_selection(&mut self) -> UiaOutcome {
            self.uia_calls += 1;
            self.uia.clone()
        }

        fn read_via_copy_fallback(&mut self) -> Option<String> {
            self.fallback_calls += 1;
            if self.cancel_during_copy {
                self.current = false;
            }
            self.fallback.clone()
        }
    }

    #[test]
    fn selection_orchestrator_prefers_uia_and_enforces_structural_guards() {
        // 1. UIA hit returns text and never triggers synthetic fallback.
        let mut backend = FakeSelectionBackend {
            self_foreground: false,
            allow_fallback: false,
            current: true,
            cancel_during_copy: false,
            uia: UiaOutcome::Text("  conserve  ".into()),
            fallback: Some("should not run".into()),
            uia_calls: 0,
            fallback_calls: 0,
        };
        assert_eq!(
            capture_selection_with_backend(&mut backend),
            Some("conserve".into())
        );
        assert_eq!(backend.uia_calls, 1);
        assert_eq!(backend.fallback_calls, 0);

        backend.current = false;
        assert_eq!(capture_selection_with_backend(&mut backend), None);
        assert_eq!(backend.fallback_calls, 0);

        // 2. Password field aborts immediately without falling back.
        let mut pw_backend = FakeSelectionBackend {
            self_foreground: false,
            allow_fallback: true,
            current: true,
            cancel_during_copy: false,
            uia: UiaOutcome::PasswordField,
            fallback: Some("leaked".into()),
            uia_calls: 0,
            fallback_calls: 0,
        };
        assert_eq!(capture_selection_with_backend(&mut pw_backend), None);
        assert_eq!(pw_backend.uia_calls, 1);
        assert_eq!(pw_backend.fallback_calls, 0);

        // 3. UIA unavailable falls back to synthetic copy when policy and foreground allow.
        let mut fb_backend = FakeSelectionBackend {
            self_foreground: false,
            allow_fallback: true,
            current: true,
            cancel_during_copy: false,
            uia: UiaOutcome::Unavailable,
            fallback: Some("  marginal   gloss ".into()),
            uia_calls: 0,
            fallback_calls: 0,
        };
        assert_eq!(
            capture_selection_with_backend(&mut fb_backend),
            Some("marginal gloss".into())
        );
        assert_eq!(fb_backend.uia_calls, 1);
        assert_eq!(fb_backend.fallback_calls, 1);

        // A new gesture or a foreground change also invalidates an in-flight copy.
        fb_backend.cancel_during_copy = true;
        assert_eq!(capture_selection_with_backend(&mut fb_backend), None);
        assert_eq!(fb_backend.fallback_calls, 2);

        // 4. UIA unavailable with unstable/null foreground aborts instead of sending fallback.
        let mut changed_backend = FakeSelectionBackend {
            self_foreground: false,
            allow_fallback: true,
            current: false,
            cancel_during_copy: false,
            uia: UiaOutcome::Unavailable,
            fallback: Some("should not run".into()),
            uia_calls: 0,
            fallback_calls: 0,
        };
        assert_eq!(capture_selection_with_backend(&mut changed_backend), None);
        assert_eq!(changed_backend.uia_calls, 1);
        assert_eq!(changed_backend.fallback_calls, 0);

        // 5. Self-window foreground skips both UIA and fallback.
        let mut self_backend = FakeSelectionBackend {
            self_foreground: true,
            allow_fallback: true,
            current: true,
            cancel_during_copy: false,
            uia: UiaOutcome::Text("self".into()),
            fallback: Some("self".into()),
            uia_calls: 0,
            fallback_calls: 0,
        };
        assert_eq!(capture_selection_with_backend(&mut self_backend), None);
        assert_eq!(self_backend.uia_calls, 0);
        assert_eq!(self_backend.fallback_calls, 0);

        // 6. Empty UIA TextPattern selection, Oversized, Busy, and blank Text abort without fallback.
        for outcome in [
            UiaOutcome::Empty,
            UiaOutcome::Oversized,
            UiaOutcome::Busy,
            UiaOutcome::Text("   \r\n\t ".into()),
        ] {
            let mut backend = FakeSelectionBackend {
                self_foreground: false,
                allow_fallback: true,
                current: true,
                cancel_during_copy: false,
                uia: outcome,
                fallback: Some("should not run".into()),
                uia_calls: 0,
                fallback_calls: 0,
            };
            assert_eq!(capture_selection_with_backend(&mut backend), None);
            assert_eq!(backend.uia_calls, 1);
            assert_eq!(backend.fallback_calls, 0);
        }

        // 7. Non-I-beam UIA-only probe never invokes synthetic copy fallback when UIA is unavailable.
        let mut uia_only_backend = FakeSelectionBackend {
            self_foreground: false,
            allow_fallback: false,
            current: true,
            cancel_during_copy: false,
            uia: UiaOutcome::Unavailable,
            fallback: Some("should not run".into()),
            uia_calls: 0,
            fallback_calls: 0,
        };
        assert_eq!(capture_selection_with_backend(&mut uia_only_backend), None);
        assert_eq!(uia_only_backend.uia_calls, 1);
        assert_eq!(uia_only_backend.fallback_calls, 0);
    }

    #[test]
    fn copy_fallback_foreground_guard_checks_null_and_focus_stability() {
        assert!(can_send_copy_fallback_to_foreground(42, Some(42)));
        assert!(can_send_copy_fallback_to_foreground(42, None));
        assert!(can_send_copy_fallback_to_foreground(42, Some(0)));

        // Null handle or foreground change after gesture are blocked.
        assert!(!can_send_copy_fallback_to_foreground(0, None));
        assert!(!can_send_copy_fallback_to_foreground(0, Some(0)));
        assert!(!can_send_copy_fallback_to_foreground(99, Some(42)));
    }

    #[test]
    fn classify_uia_selection_distinguishes_empty_valid_and_oversized() {
        assert_eq!(classify_uia_selection(""), None);
        assert_eq!(classify_uia_selection("   \n\t "), None);
        assert_eq!(
            classify_uia_selection("  gloss  entry "),
            Some(UiaOutcome::Text("gloss entry".into()))
        );

        let exact = "a".repeat(MAX_WATCH_CHARS);
        assert_eq!(
            classify_uia_selection(&exact),
            Some(UiaOutcome::Text(exact))
        );
        let too_long = "a".repeat(MAX_WATCH_CHARS + 1);
        assert_eq!(
            classify_uia_selection(&too_long),
            Some(UiaOutcome::Oversized)
        );
    }

    #[test]
    fn windows_launch_request_rewrites_from_selection_before_single_instance_handoff() {
        let (req, args) = rewrite_windows_launch_request(
            LaunchRequest::FromSelection,
            vec!["--from-selection".into()],
            || Some("marginalia".into()),
        );
        assert_eq!(req, LaunchRequest::Text("marginalia".into()));
        assert_eq!(args, vec!["--text", "marginalia"]);

        let (empty_req, empty_args) = rewrite_windows_launch_request(
            LaunchRequest::FromSelection,
            vec!["--from-selection".into()],
            || None,
        );
        assert_eq!(empty_req, LaunchRequest::Open);
        assert!(empty_args.is_empty());

        let (clip_req, clip_args) = rewrite_windows_launch_request(
            LaunchRequest::FromClipboard,
            vec!["--from-clipboard".into()],
            || panic!("should not capture selection for --from-clipboard"),
        );
        assert_eq!(clip_req, LaunchRequest::FromClipboard);
        assert_eq!(clip_args, vec!["--from-clipboard"]);
    }
}
