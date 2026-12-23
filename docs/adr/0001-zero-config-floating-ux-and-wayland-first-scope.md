# Zero-config inline UX, decoupled CPUI shell, and Wayland-first scope

`glossa` separates its platform-independent Rust core (`translate/`, `state.rs`, `clipboard.rs`, `theme.rs`, `cli.rs`) from a static compile-time platform boundary (`src/platform/`) and a thin CPU-rendered `cpui` UI shell (`src/ui.rs`, `src/brand.rs`, `src/main.rs`).

The application ships with no user-edited `config.toml`, no preferences dialog, no visible engine switcher, and no background daemon. Runtime visual preferences (window dimensions and result font size) are adjusted inside the window and saved automatically to `$XDG_STATE_HOME/glossa/state.toml`.

Until upstream `DEEIX-AI/cpui` adds native Wayland clipboard support and selectable `RichText` context menus, `Cargo.toml` pins a two-commit fork (`AttackerIV/cpui`) via `[patch.crates-io]`.

## Considered options

- **GTK4 (`gtk4-rs`).** Mature Linux theming and Wayland clipboard support, but it couples builds and packaging to GTK4, GLib, and `wrapGAppsHook4`. Porting to macOS or Windows later would require rewriting the UI layer.
- **GPUI (Zed).** Requires a GPU and Vulkan pipeline, produces much larger binaries, increases build time, and adds NixOS graphics wrapping overhead for a small floating text window.
- **Declarative `config.toml` with custom LLM profiles and an engine switcher.** Rejected because built-in zero-key `Index` and `Edge` routing removes manual credential setup and keeps the bottom dock minimal.
- **Full-featured desktop translator (tray daemon, settings window, OCR, history, wordbook, TTS).** Rejected as v1 non-goals to preserve fast startup, low memory use, and clean CLI composition.

## Consequences

- Packaging drops GTK4, GLib, OpenSSL, `pkg-config`, and `wrapGAppsHook4`. Linux runtime wrapping requires only `wayland`, `libxkbcommon`, `fontconfig.lib`, and `wl-clipboard` on `PATH`.
- `wl-copy` retains clipboard ownership after the user closes the window with `Esc`, so copied translations stay available on Wayland.
- Linux desktop integration stays isolated in `src/platform/linux.rs`, which reads optional GTK4 or GTK3 `@define-color` and `gtk-font-name` values without linking to GTK.
- The Home Manager module exposes only `programs.glossa.enable` and `programs.glossa.package`, with no generated configuration file.
- Dropping the temporary `cpui` fork patch requires deleting only the `[patch.crates-io]` block in `Cargo.toml` and updating `Cargo.lock` and `flake.nix`.
