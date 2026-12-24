//! Pure, platform-agnostic Windows policy, parsing, and state-machine logic.
//!
//! Kept outside `#[cfg(target_os = "windows")]` so every edge case in Windows
//! theme parsing, clipboard privacy filtering, UTF-16 decoding, mouse gesture
//! detection, and UIA-first selection capture runs deterministically under
//! `cargo test` on both Linux and Windows CI.

#![cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]

use crate::theme::{Rgb, SystemTheme};
use std::ffi::OsStr;
use std::path::PathBuf;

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
}
