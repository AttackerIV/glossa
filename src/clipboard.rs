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

/// Normalizes captured clipboard or selection text and enforces `MAX_WATCH_CHARS`.
pub fn normalize_bounded_selection(raw: &str) -> Option<String> {
    let normalized = normalize_text(raw);
    if normalized.is_empty() || normalized.chars().count() > MAX_WATCH_CHARS {
        return None;
    }
    Some(normalized)
}

/// Reason live clipboard watching is unavailable (Tier 2 degraded capability).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DegradedReason {
    NonWaylandSession,
    MissingWlClipboard,
    UnsupportedWaylandDataControl,
    UnsupportedPlatform,
}

impl DegradedReason {
    /// Concise single-line remediation hint shown in the Empty View and `stderr`.
    pub fn hint(self) -> &'static str {
        match self {
            Self::NonWaylandSession => "Wayland session required for live Copy / Select",
            Self::MissingWlClipboard => "Install wl-clipboard for live Copy / Select",
            Self::UnsupportedWaylandDataControl => {
                "Use --from-selection / --from-clipboard shortcuts on this compositor"
            }
            Self::UnsupportedPlatform => "Live clipboard watch is unavailable on this platform",
        }
    }
}

/// Capability of the current platform/session to run a live clipboard watcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchCapability {
    Available,
    DisabledByEnv,
    Degraded(DegradedReason),
}

impl WatchCapability {
    pub fn supports_live_watch(self) -> bool {
        matches!(self, Self::Available)
    }

    pub fn degraded_hint(self) -> Option<&'static str> {
        match self {
            Self::Degraded(reason) => Some(reason.hint()),
            Self::Available | Self::DisabledByEnv => None,
        }
    }
}

/// Message sent over the live watcher channel to the UI shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchUpdate {
    Event(WatchEvent),
    Degraded(DegradedReason),
}

/// Actionable environment failure when an explicit **One-Shot Trigger** reads a selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionReadError {
    MissingWlClipboard,
    NonWaylandSession,
    UnsupportedPlatform,
}

impl std::fmt::Display for SelectionReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let msg = match self {
            Self::MissingWlClipboard => "wl-paste not found — install wl-clipboard",
            Self::NonWaylandSession => "Wayland session required to read selection",
            Self::UnsupportedPlatform => "selection capture is unavailable on this platform",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for SelectionReadError {}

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

    /// Records an accepted input query (for example, a forwarded `--text`
    /// trigger) so a concurrent clipboard update for the same normalized text
    /// within `DUPLICATE_WINDOW` does not emit a second watch event.
    pub fn record_input(&mut self, raw_text: &str, now: Instant) {
        let Some(normalized) = normalize_bounded_selection(raw_text) else {
            return;
        };
        self.last_text = normalized;
        self.last_text_at = Some(now);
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
    fn normalize_bounded_selection_trims_and_enforces_limit() {
        assert_eq!(normalize_bounded_selection(""), None);
        assert_eq!(normalize_bounded_selection("   \t\r\n  "), None);
        assert_eq!(
            normalize_bounded_selection("  hello\t\nworld  "),
            Some("hello world".into())
        );

        let exact = "a".repeat(MAX_WATCH_CHARS);
        assert_eq!(normalize_bounded_selection(&exact), Some(exact.clone()));
        let too_long = format!("{exact}a");
        assert_eq!(normalize_bounded_selection(&too_long), None);
    }

    #[test]
    fn echo_guard_record_input_suppresses_watch_duplicate_within_window() {
        let mut guard = EchoGuard::new();
        let t0 = Instant::now();

        guard.record_input("  marginal   gloss ", t0);
        assert_eq!(
            guard.accept_watch_event(
                WatchMode::Copy,
                "marginal gloss",
                false,
                t0 + Duration::from_millis(200)
            ),
            None
        );
        assert_eq!(
            guard.accept_watch_event(
                WatchMode::Copy,
                "marginal gloss",
                false,
                t0 + DUPLICATE_WINDOW + Duration::from_millis(1)
            ),
            Some("marginal gloss".into())
        );

        // Oversized or empty inputs must not overwrite the previous dedup record.
        guard.record_input("   ", t0 + Duration::from_secs(5));
        guard.record_input(
            &"x".repeat(MAX_WATCH_CHARS + 1),
            t0 + Duration::from_secs(5),
        );
        assert_eq!(
            guard.accept_watch_event(
                WatchMode::Copy,
                "marginal gloss",
                false,
                t0 + DUPLICATE_WINDOW + Duration::from_millis(200)
            ),
            None
        );
    }

    #[test]
    fn selection_read_error_messages_are_actionable_and_specific() {
        assert_eq!(
            SelectionReadError::MissingWlClipboard.to_string(),
            "wl-paste not found — install wl-clipboard"
        );
        assert_eq!(
            SelectionReadError::NonWaylandSession.to_string(),
            "Wayland session required to read selection"
        );
        assert_eq!(
            SelectionReadError::UnsupportedPlatform.to_string(),
            "selection capture is unavailable on this platform"
        );
    }

    #[test]
    fn watch_capability_helpers_distinguish_live_disabled_and_degraded() {
        assert!(WatchCapability::Available.supports_live_watch());
        assert!(!WatchCapability::DisabledByEnv.supports_live_watch());
        assert!(
            !WatchCapability::Degraded(DegradedReason::MissingWlClipboard).supports_live_watch()
        );

        assert_eq!(WatchCapability::Available.degraded_hint(), None);
        assert_eq!(WatchCapability::DisabledByEnv.degraded_hint(), None);
        for reason in [
            DegradedReason::NonWaylandSession,
            DegradedReason::MissingWlClipboard,
            DegradedReason::UnsupportedWaylandDataControl,
            DegradedReason::UnsupportedPlatform,
        ] {
            assert_eq!(
                WatchCapability::Degraded(reason).degraded_hint(),
                Some(reason.hint())
            );
            assert!(!reason.hint().is_empty() && !reason.hint().contains('\n'));
        }
    }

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
