//! Optional stderr diagnostic logging gated by `GLOSSA_DEBUG=1`.

use std::fmt;
use std::sync::OnceLock;

static DEBUG_ENABLED: OnceLock<bool> = OnceLock::new();

/// Returns whether debug logging to `stderr` is enabled via `GLOSSA_DEBUG`.
pub fn is_enabled() -> bool {
    *DEBUG_ENABLED.get_or_init(|| {
        matches!(
            std::env::var("GLOSSA_DEBUG").ok().as_deref(),
            Some("1" | "true" | "TRUE" | "yes")
        )
    })
}

/// Emits a diagnostic line to `stderr` when `GLOSSA_DEBUG=1` is set.
pub fn log(args: fmt::Arguments<'_>) {
    if is_enabled() {
        eprintln!("[glossa] {args}");
    }
}

#[macro_export]
macro_rules! debug_log {
    ($($arg:tt)*) => {
        $crate::debug::log(format_args!($($arg)*))
    };
}
