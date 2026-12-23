//! UI-agnostic core library for `glossa`.
//!
//! Contains **Text Translation**, **Word Lookup**, **App State**, CLI parsing,
//! and **Clipboard Watch** primitives with zero dependency on any UI toolkit.

pub mod cli;
pub mod clipboard;
pub mod debug;
pub mod platform;
pub mod state;
pub mod theme;
pub mod translate;
