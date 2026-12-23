# Zero-config inline UX, decoupled CPUI shell, and Wayland-first scope

`glossa` separates its pure Rust core (**Text Translation**, **Word Lookup**, **App State**, and **Clipboard Watch** abstraction) from a thin UI shell built with `cpui` (CPU-rendered Rust UI) + `cpui-desktop` (single-instance argument handoff). It ships with no user-edited `config.toml`, no preferences dialog, no visible engine switcher, and no background daemon; runtime preferences (window size, result font size) are adjusted directly inside the floating window and persisted automatically to `$XDG_STATE_HOME/glossa/state.toml`. Until `DEEIX-AI/cpui` lands native Wayland clipboard support upstream, we pin a one-commit fork (`AttackerIV/cpui`) via `[patch.crates-io]` that uses `wl-copy`/`wl-paste` when `WAYLAND_DISPLAY` is set and falls back to X11 otherwise.

## Considered Options

- **Keep GTK4 (`gtk4-rs`)**: Mature native Linux theming and Wayland clipboard, but couples the project to GTK4/GLib runtime packaging (`wrapGAppsHook4`) and makes future macOS/Windows portability require a full UI rewrite.
- **GPUI (Zed)**: Heavy GPU/Vulkan pipeline, 15–40 MB binaries, multi-minute cold builds, and fragile NixOS Vulkan library wrapping — overkill for a tiny floating text window.
- **Declarative `config.toml` + custom LLM profiles + visible engine switcher**: Rejected because built-in zero-key `Index` + `Edge` with automatic fallback eliminate manual config/secret management and keep the bottom bar minimal (`● [input] [copy]`).
- **General-purpose desktop translator (settings GUI, tray daemon, OCR, history/wordbook, TTS)**: Rejected as explicit non-goals to preserve instant startup, minimal footprint, and UNIX-pipe composability.

## Consequences

- Packaging drops GTK4, GLib, OpenSSL, `pkg-config`, and `wrapGAppsHook4` entirely; Linux runtime only needs `wayland`, `libxkbcommon`, `fontconfig`, and `wl-clipboard` on `PATH`.
- `wl-copy` forks to retain clipboard ownership after closing the window with `Esc`, avoiding lost copied text on Wayland.
- The Home Manager module simplifies to `programs.glossa.{enable, package}` with no generated config file.
- When upstream `cpui` adds native Wayland clipboard support, dropping the patch is a two-line removal in `Cargo.toml`.
