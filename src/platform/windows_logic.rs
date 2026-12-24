//! Pure, platform-agnostic Windows policy, parsing, and state-machine logic.
//!
//! Kept outside `#[cfg(target_os = "windows")]` so every edge case in Windows
//! theme parsing, clipboard privacy filtering, UTF-16 decoding, mouse gesture
//! detection, and UIA-first selection capture runs deterministically under
//! `cargo test` on both Linux and Windows CI.

#![cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]

use crate::clipboard::{normalize_text, MAX_WATCH_CHARS};
use crate::theme::{Rgb, SystemTheme};
use std::ffi::OsStr;
use std::path::PathBuf;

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
    let normalized = normalize_text(&decoded);
    if normalized.is_empty() || normalized.chars().count() > MAX_WATCH_CHARS {
        return None;
    }
    Some(normalized)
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
}
