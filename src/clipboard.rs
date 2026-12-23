//! Pure, platform-agnostic clipboard text normalization and **Echo Suppression**.
//!
//! OS-specific clipboard capture and selection reads live under [`crate::platform`].

use std::time::{Duration, Instant};

/// Maximum normalized character length accepted by live **Clipboard Watch**
/// and **One-Shot Trigger** reads (prevents accidentally feeding huge dumps into remote engines).
pub const MAX_WATCH_CHARS: usize = 4000;
/// Debounce window for identical clipboard bursts.
const DUPLICATE_WINDOW: Duration = Duration::from_millis(1200);

/// Source buffer for a **One-Shot Trigger** selection read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionSource {
    Clipboard,
    Primary,
}

/// Normalizes whitespace runs to single spaces and trims ends.
pub fn normalize_text(input: &str) -> String {
    input.split_whitespace().collect::<Vec<&str>>().join(" ")
}

/// Filters duplicate clipboard events, suppresses synthetic startup watcher dumps,
/// and blocks self-triggered copy loops (full copy anywhere; partial drag-select
/// copy while the `glossa` window is focused).
#[derive(Debug)]
pub struct EchoGuard {
    pending_startup_seed: Option<String>,
    last_text: String,
    last_text_at: Option<Instant>,
    last_output: String,
}

impl Default for EchoGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoGuard {
    pub fn new() -> Self {
        Self {
            pending_startup_seed: None,
            last_text: String::new(),
            last_text_at: None,
            last_output: String::new(),
        }
    }

    /// Seeds the pre-existing desktop clipboard text when starting **Clipboard Watch**
    /// so a watcher's synthetic initial startup event does not overwrite the empty view,
    /// regardless of startup delay.
    pub fn seed_initial_clipboard(&mut self, raw_text: &str) {
        let normalized = normalize_text(raw_text);
        if !normalized.is_empty() {
            self.pending_startup_seed = Some(normalized);
        }
    }

    /// Records the latest displayed translation output so copying it does not
    /// trigger a reverse translation loop.
    pub fn record_output(&mut self, output_plain: &str) {
        self.last_output = normalize_text(output_plain);
    }

    /// Returns normalized text if `raw_text` should trigger a fresh translation from **Clipboard Watch**.
    pub fn accept_watch_event(
        &mut self,
        raw_text: &str,
        window_focused: bool,
        now: Instant,
    ) -> Option<String> {
        let normalized = normalize_text(raw_text);
        if normalized.is_empty() || normalized.chars().count() > MAX_WATCH_CHARS {
            return None;
        }
        if let Some(seed) = self.pending_startup_seed.take() {
            if normalized == seed {
                return None;
            }
        }
        if !self.last_output.is_empty() {
            if normalized == self.last_output {
                return None;
            }
            if window_focused && self.last_output.contains(&normalized) {
                return None;
            }
        }
        if normalized == self.last_text {
            if let Some(prev_at) = self.last_text_at {
                if now.duration_since(prev_at) < DUPLICATE_WINDOW {
                    return None;
                }
            }
        }
        self.last_text = normalized.clone();
        self.last_text_at = Some(now);
        Some(normalized)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_guard_blocks_full_and_focused_partial_self_copies_without_blocking_external_words() {
        let mut guard = EchoGuard::new();
        let t0 = Instant::now();

        assert_eq!(
            guard.accept_watch_event("  hello   world ", false, t0),
            Some("hello world".into())
        );
        assert_eq!(
            guard.accept_watch_event("hello world", false, t0 + Duration::from_millis(200)),
            None
        );
        assert_eq!(
            guard.accept_watch_event("hello world", false, t0 + Duration::from_secs(2)),
            Some("hello world".into())
        );

        guard.record_output("conserve  1. Protect from harm or destruction.");
        // Full output copy is always suppressed regardless of window focus.
        assert_eq!(
            guard.accept_watch_event(
                "conserve 1. Protect from harm or destruction.",
                false,
                t0 + Duration::from_secs(4)
            ),
            None
        );
        // Partial drag-select copy while glossa is focused is suppressed indefinitely.
        assert_eq!(
            guard.accept_watch_event("harm", true, t0 + Duration::from_secs(120)),
            None
        );
        // Copying the same common word in another unfocused app is NOT swallowed.
        assert_eq!(
            guard.accept_watch_event("harm", false, t0 + Duration::from_secs(121)),
            Some("harm".into())
        );
    }

    #[test]
    fn startup_seed_suppresses_delayed_initial_dump_without_dropping_new_copies() {
        let mut guard = EchoGuard::new();
        let t0 = Instant::now();
        guard.seed_initial_clipboard("stale clipboard text");

        // Even a 3-second delayed synthetic startup emission is suppressed.
        assert_eq!(
            guard.accept_watch_event("stale clipboard text", true, t0 + Duration::from_secs(3)),
            None
        );
        // Actively re-copying the same text afterwards works.
        assert_eq!(
            guard.accept_watch_event("stale clipboard text", false, t0 + Duration::from_secs(4)),
            Some("stale clipboard text".into())
        );

        // If a brand-new copy arrives first, the seed is cleared and the copy is accepted.
        let mut guard2 = EchoGuard::new();
        guard2.seed_initial_clipboard("old");
        assert_eq!(
            guard2.accept_watch_event("conserve", false, t0 + Duration::from_millis(50)),
            Some("conserve".into())
        );
    }
}
