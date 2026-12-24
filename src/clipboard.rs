//! Pure, platform-agnostic clipboard text normalization and **Echo Suppression**.
//!
//! OS-specific clipboard capture and selection reads live under [`crate::platform`].

use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Maximum normalized character length accepted by live **Clipboard Watch**
/// and **One-Shot Trigger** reads (prevents accidentally feeding huge dumps into remote engines).
pub const MAX_WATCH_CHARS: usize = 4000;
/// Debounce window for identical clipboard bursts.
const DUPLICATE_WINDOW: Duration = Duration::from_millis(1200);
/// Trailing-edge settle delay for live `Select` mode (absorbs drag-selection churn).
pub const SELECT_DEBOUNCE: Duration = Duration::from_millis(250);

/// Source buffer for a **One-Shot Trigger** selection read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionSource {
    Clipboard,
    Selection,
}

/// Active live-capture mode while the window is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WatchMode {
    /// Translates explicit clipboard copies (`Ctrl+C`).
    #[default]
    Copy,
    /// Translates highlighted text selections (when supported by the platform).
    Select,
}

impl WatchMode {
    /// Returns the selection buffer watched in this mode.
    pub fn selection_source(self) -> SelectionSource {
        match self {
            Self::Copy => SelectionSource::Clipboard,
            Self::Select => SelectionSource::Selection,
        }
    }

    /// Returns the opposite live-capture mode.
    pub fn toggled(self) -> Self {
        match self {
            Self::Copy => Self::Select,
            Self::Select => Self::Copy,
        }
    }

    /// Returns `true` when live selection-to-translate is enabled.
    pub fn is_select(self) -> bool {
        matches!(self, Self::Select)
    }
}

/// Normalizes whitespace runs to single spaces and trims ends.
pub fn normalize_text(input: &str) -> String {
    input.split_whitespace().collect::<Vec<&str>>().join(" ")
}

/// Event emitted by a live clipboard/selection watcher to the UI shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    pub text: String,
    /// Translation generation observed when this selection arrived. Present for
    /// debounced `Select` events so newer explicit requests always supersede
    /// unsettled older selections.
    pub seen_generation: Option<u64>,
}

/// Event fed into [`run_trailing_debounce`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebounceInput {
    /// Candidate selection text waiting to settle, stamped with the request
    /// generation observed when the selection arrived.
    Text { text: String, generation: u64 },
    /// Invalidates any unsettled pending selection (clear, sensitive, or oversize).
    Cancel,
}

/// Coalesces rapid bursts of selection events, emitting only the latest value
/// once `delay` elapses with no newer input. `DebounceInput::Cancel` discards
/// any unsettled fragment immediately. Blocks with zero CPU while idle, and
/// drops any unsettled pending value when the sender disconnects.
pub fn run_trailing_debounce(
    rx: Receiver<DebounceInput>,
    delay: Duration,
    mut on_ready: impl FnMut(String, u64),
) {
    let mut pending: Option<(String, u64)> = None;
    loop {
        match pending.take() {
            None => match rx.recv() {
                Ok(DebounceInput::Text { text, generation }) => {
                    if delay.is_zero() {
                        on_ready(text, generation);
                    } else {
                        pending = Some((text, generation));
                    }
                }
                Ok(DebounceInput::Cancel) => {}
                Err(_) => break,
            },
            Some((current, generation)) => match rx.recv_timeout(delay) {
                Ok(DebounceInput::Text {
                    text: newer,
                    generation: newer_gen,
                }) => pending = Some((newer, newer_gen)),
                Ok(DebounceInput::Cancel) => {}
                Err(RecvTimeoutError::Timeout) => on_ready(current, generation),
                Err(RecvTimeoutError::Disconnected) => break,
            },
        }
    }
}

/// Watcher-local startup seed that suppresses one watcher's synthetic initial
/// dump without sharing mutable seed state across mode switches.
#[derive(Debug, Default)]
pub struct StartupSeed {
    expected: Option<String>,
}

impl StartupSeed {
    pub fn from_raw(raw_text: Option<&str>) -> Self {
        let expected = raw_text.map(normalize_text).filter(|s| !s.is_empty());
        Self { expected }
    }

    /// Retires any unconsumed startup seed (e.g., after a selection clear/reject
    /// proves the pre-existing startup contents are gone).
    pub fn clear(&mut self) {
        self.expected = None;
    }

    /// Consumes the seed only if `normalized` matches it (used for ignored
    /// focused events in `Select` mode so unrelated drags cannot clear the seed).
    pub fn consume_if_matches(&mut self, normalized: &str) -> bool {
        if self.expected.as_deref() == Some(normalized) {
            self.expected = None;
            return true;
        }
        false
    }

    /// Consumes the seed (if any) and returns `true` if `normalized` matched it.
    pub fn take_and_matches(&mut self, normalized: &str) -> bool {
        self.expected.take().is_some_and(|seed| seed == normalized)
    }
}

/// Filters duplicate clipboard/selection events and blocks self-triggered copy
/// or selection loops across watcher restarts.
#[derive(Debug)]
pub struct EchoGuard {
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
            last_text: String::new(),
            last_text_at: None,
            last_output: String::new(),
        }
    }

    /// Records the latest displayed translation output so copying it does not
    /// trigger a reverse translation loop.
    pub fn record_output(&mut self, output_plain: &str) {
        self.last_output = normalize_text(output_plain);
    }

    /// Returns normalized text if `raw_text` should trigger a fresh translation.
    pub fn accept_watch_event(
        &mut self,
        mode: WatchMode,
        raw_text: &str,
        window_focused: bool,
        now: Instant,
    ) -> Option<String> {
        let normalized = normalize_text(raw_text);
        if normalized.is_empty() || normalized.chars().count() > MAX_WATCH_CHARS {
            return None;
        }
        if mode.is_select() && window_focused {
            return None;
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
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn watch_mode_maps_to_platform_neutral_selection_sources() {
        assert_eq!(
            WatchMode::Copy.selection_source(),
            SelectionSource::Clipboard
        );
        assert_eq!(
            WatchMode::Select.selection_source(),
            SelectionSource::Selection
        );
    }

    #[test]
    fn echo_guard_blocks_full_and_focused_partial_self_copies_without_blocking_external_words() {
        let mut guard = EchoGuard::new();
        let t0 = Instant::now();

        assert_eq!(
            guard.accept_watch_event(WatchMode::Copy, "  hello   world ", false, t0),
            Some("hello world".into())
        );
        assert_eq!(
            guard.accept_watch_event(
                WatchMode::Copy,
                "hello world",
                false,
                t0 + Duration::from_millis(200)
            ),
            None
        );
        assert_eq!(
            guard.accept_watch_event(
                WatchMode::Copy,
                "hello world",
                false,
                t0 + Duration::from_secs(2)
            ),
            Some("hello world".into())
        );

        guard.record_output("conserve  1. Protect from harm or destruction.");
        // Full output copy is always suppressed regardless of window focus.
        assert_eq!(
            guard.accept_watch_event(
                WatchMode::Copy,
                "conserve 1. Protect from harm or destruction.",
                false,
                t0 + Duration::from_secs(4)
            ),
            None
        );
        // Partial drag-select copy while glossa is focused is suppressed indefinitely.
        assert_eq!(
            guard.accept_watch_event(WatchMode::Copy, "harm", true, t0 + Duration::from_secs(120)),
            None
        );
        // Copying the same common word in another unfocused app is NOT swallowed.
        assert_eq!(
            guard.accept_watch_event(
                WatchMode::Copy,
                "harm",
                false,
                t0 + Duration::from_secs(121)
            ),
            Some("harm".into())
        );
    }

    #[test]
    fn startup_seed_suppresses_delayed_dump_and_unrelated_focused_drags() {
        let mut seed = StartupSeed::from_raw(Some("  stale   selection "));

        // Focused internal drag does not clear the seed.
        assert!(!seed.consume_if_matches("inside glossa"));
        // Delayed synthetic startup dump matches and consumes the seed.
        assert!(seed.consume_if_matches("stale selection"));
        // Subsequent external selection of the same text is not suppressed.
        assert!(!seed.take_and_matches("stale selection"));

        // A genuinely new external selection clears any unconsumed seed.
        let mut seed2 = StartupSeed::from_raw(Some("old"));
        assert!(!seed2.take_and_matches("conserve"));
        assert!(!seed2.take_and_matches("old"));

        // Clearing retires an obsolete seed (e.g. consumed `--paste-once` startup selection).
        let mut seed3 = StartupSeed::from_raw(Some("once"));
        seed3.clear();
        assert!(!seed3.take_and_matches("once"));
    }

    #[test]
    fn trailing_debounce_coalesces_bursts_cancels_obsolete_and_drops_on_disconnect() {
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut out = Vec::new();
            run_trailing_debounce(rx, Duration::from_millis(35), |item, gen| {
                out.push((item, gen))
            });
            out
        });

        // Rapid burst emits only final settled value with its generation stamp.
        tx.send(DebounceInput::Text {
            text: "m".into(),
            generation: 1,
        })
        .unwrap();
        thread::sleep(Duration::from_millis(10));
        tx.send(DebounceInput::Text {
            text: "marg".into(),
            generation: 1,
        })
        .unwrap();
        thread::sleep(Duration::from_millis(10));
        tx.send(DebounceInput::Text {
            text: "marginalia".into(),
            generation: 2,
        })
        .unwrap();
        thread::sleep(Duration::from_millis(70));

        // Fragment followed by Cancel (selection cleared or oversized) emits nothing.
        tx.send(DebounceInput::Text {
            text: "partial text".into(),
            generation: 2,
        })
        .unwrap();
        thread::sleep(Duration::from_millis(10));
        tx.send(DebounceInput::Cancel).unwrap();
        thread::sleep(Duration::from_millis(70));

        // Event immediately followed by disconnect is dropped instead of firing late.
        tx.send(DebounceInput::Text {
            text: "aborted".into(),
            generation: 3,
        })
        .unwrap();
        drop(tx);

        let emitted = handle.join().unwrap();
        assert_eq!(emitted, vec![("marginalia".to_string(), 2)]);
    }
}
