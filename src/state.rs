//! Automatically persisted visual preferences (**App State**).
//!
//! File location is resolved through [`crate::platform::state_file_path`] so
//! users never manage a configuration file.

use crate::clipboard::WatchMode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const DEFAULT_WINDOW_WIDTH: f32 = 340.0;
pub const DEFAULT_WINDOW_HEIGHT: f32 = 420.0;
pub const DEFAULT_FONT_SIZE: f32 = 16.0;

pub const MIN_WINDOW_WIDTH: f32 = 260.0;
pub const MAX_WINDOW_WIDTH: f32 = 1600.0;
pub const MIN_WINDOW_HEIGHT: f32 = 220.0;
pub const MAX_WINDOW_HEIGHT: f32 = 1400.0;
pub const MIN_FONT_SIZE: f32 = 11.0;
pub const MAX_FONT_SIZE: f32 = 28.0;

/// Automatically saved floating window preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    pub width: f32,
    pub height: f32,
    pub font_size: f32,
    pub watch_mode: WatchMode,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            width: DEFAULT_WINDOW_WIDTH,
            height: DEFAULT_WINDOW_HEIGHT,
            font_size: DEFAULT_FONT_SIZE,
            watch_mode: WatchMode::Copy,
        }
    }
}

impl AppState {
    /// Clamps persisted values into safe display bounds.
    pub fn clamped(self) -> Self {
        Self {
            width: clamp_finite(
                self.width,
                MIN_WINDOW_WIDTH,
                MAX_WINDOW_WIDTH,
                DEFAULT_WINDOW_WIDTH,
            ),
            height: clamp_finite(
                self.height,
                MIN_WINDOW_HEIGHT,
                MAX_WINDOW_HEIGHT,
                DEFAULT_WINDOW_HEIGHT,
            ),
            font_size: clamp_finite(
                self.font_size,
                MIN_FONT_SIZE,
                MAX_FONT_SIZE,
                DEFAULT_FONT_SIZE,
            ),
            watch_mode: self.watch_mode,
        }
    }

    /// Toggles between `Copy` and `Select` live watch modes and returns the new mode.
    pub fn toggle_watch_mode(&mut self) -> WatchMode {
        self.watch_mode = self.watch_mode.toggled();
        self.watch_mode
    }

    /// Increases font size by one step, returning `true` if the value changed.
    pub fn zoom_in(&mut self) -> bool {
        let next = (self.font_size + 1.0).min(MAX_FONT_SIZE);
        let changed = (next - self.font_size).abs() > f32::EPSILON;
        self.font_size = next;
        changed
    }

    /// Decreases font size by one step, returning `true` if the value changed.
    pub fn zoom_out(&mut self) -> bool {
        let next = (self.font_size - 1.0).max(MIN_FONT_SIZE);
        let changed = (next - self.font_size).abs() > f32::EPSILON;
        self.font_size = next;
        changed
    }

    /// Resets font size to the default, returning `true` if the value changed.
    pub fn zoom_reset(&mut self) -> bool {
        let changed = (DEFAULT_FONT_SIZE - self.font_size).abs() > f32::EPSILON;
        self.font_size = DEFAULT_FONT_SIZE;
        changed
    }

    /// Updates saved window dimensions if they differ meaningfully from the stored ones.
    pub fn set_window_size(&mut self, width: f32, height: f32) -> bool {
        let w = clamp_finite(
            width,
            MIN_WINDOW_WIDTH,
            MAX_WINDOW_WIDTH,
            DEFAULT_WINDOW_WIDTH,
        );
        let h = clamp_finite(
            height,
            MIN_WINDOW_HEIGHT,
            MAX_WINDOW_HEIGHT,
            DEFAULT_WINDOW_HEIGHT,
        );
        let changed = (w - self.width).abs() >= 2.0 || (h - self.height).abs() >= 2.0;
        if changed {
            self.width = w.round();
            self.height = h.round();
        }
        changed
    }

    /// Loads state from the platform state file, returning defaults if missing or invalid.
    pub fn load() -> Self {
        let Some(path) = crate::platform::state_file_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    /// Saves state atomically to the platform state file, logging errors only in debug mode.
    pub fn save(&self) {
        let Some(path) = crate::platform::state_file_path() else {
            return;
        };
        if let Err(err) = self.save_to(&path) {
            crate::debug_log!("failed to save state to {}: {err}", path.display());
        }
    }

    /// Loads state from a specific path (useful for deterministic unit tests).
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        match toml::from_str::<Self>(&raw) {
            Ok(state) => state.clamped(),
            Err(err) => {
                crate::debug_log!("ignoring malformed state file {}: {err}", path.display());
                Self::default()
            }
        }
    }

    /// Writes state atomically via a temporary sibling file and rename.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body =
            toml::to_string_pretty(&self.clone().clamped()).map_err(std::io::Error::other)?;
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("state.toml"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        fs::write(&tmp_path, body)?;
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(())
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_state_path(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!("glossa-state-test-{tag}-{nanos}"))
            .join("state.toml")
    }

    #[test]
    fn round_trip_persists_and_clamps_values() {
        let path = temp_state_path("roundtrip");
        let mut state = AppState::default();
        assert!(state.zoom_in());
        assert!(state.set_window_size(480.0, 560.0));
        assert_eq!(state.toggle_watch_mode(), WatchMode::Select);
        state.save_to(&path).expect("save_to succeeds");

        let loaded = AppState::load_from(&path);
        assert_eq!(loaded.width, 480.0);
        assert_eq!(loaded.height, 560.0);
        assert_eq!(loaded.font_size, 17.0);
        assert_eq!(loaded.watch_mode, WatchMode::Select);

        // Repeated overwrite succeeds cleanly.
        state.zoom_out();
        state.save_to(&path).expect("overwrite save_to succeeds");
        assert_eq!(AppState::load_from(&path).font_size, 16.0);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn failed_rename_cleans_up_temporary_sibling_file() {
        let dir = temp_state_path("rename-fail");
        // Create a directory at the target file path so `fs::rename` fails.
        fs::create_dir_all(&dir).unwrap();
        let err = AppState::default().save_to(&dir);
        assert!(err.is_err());

        let parent = dir.parent().unwrap();
        let leftover_temps: Vec<_> = fs::read_dir(parent)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            leftover_temps.is_empty(),
            "temporary file leaked: {leftover_temps:?}"
        );
        let _ = fs::remove_dir_all(parent);
    }

    #[test]
    fn legacy_state_without_watch_mode_defaults_to_copy() {
        let path = temp_state_path("legacy");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "width = 360.0\nheight = 440.0\nfont_size = 15.0\n").unwrap();

        let loaded = AppState::load_from(&path);
        assert_eq!(loaded.width, 360.0);
        assert_eq!(loaded.watch_mode, WatchMode::Copy);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn malformed_or_out_of_range_state_recovers_safely() {
        let path = temp_state_path("malformed");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "not valid toml = = =").unwrap();
        assert_eq!(AppState::load_from(&path), AppState::default());

        fs::write(&path, "width = 99999.0\nheight = 10.0\nfont_size = 2.0\n").unwrap();
        let clamped = AppState::load_from(&path);
        assert_eq!(clamped.width, MAX_WINDOW_WIDTH);
        assert_eq!(clamped.height, MIN_WINDOW_HEIGHT);
        assert_eq!(clamped.font_size, MIN_FONT_SIZE);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn zoom_helpers_respect_bounds() {
        let mut state = AppState {
            font_size: MAX_FONT_SIZE,
            ..AppState::default()
        };
        assert!(!state.zoom_in());
        assert!(state.zoom_out());
        assert_eq!(state.font_size, MAX_FONT_SIZE - 1.0);
        assert!(state.zoom_reset());
        assert_eq!(state.font_size, DEFAULT_FONT_SIZE);
        assert!(!state.zoom_reset());
    }
}
