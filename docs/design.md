# glossa design specification

This document is the single source of truth for the architecture, UI grammar, and release packaging of `glossa`. See [GLOSSARY.md](../GLOSSARY.md) for domain terms and [docs/adr/](adr/) for recorded architectural decisions.

## 1. Repository, positioning, and identity

- **Repository.** Public GitHub repository `AttackerIV/glossa` under the MIT license with a clean commit history and no secrets.
- **Binary and application ID.** The binary name is `glossa`, the desktop app ID is `io.github.attackeriv.glossa`, and the window title is `GLOSSA`.
- **Target platforms.** v1 targets `x86_64-linux` and `aarch64-linux` on Wayland. OS-specific code lives behind `src/platform/` so macOS and Windows adapters can be added without modifying the core or UI shell.
- **Positioning.** A zero-config floating translator for English and Chinese lookup and prose translation. All runtime adjustments happen inline inside the window with no background daemon.
- **Non-goals for v1.** No `config.toml` or custom API keys. No preferences dialog. No visible engine switcher. No screenshot OCR, persistent history, wordbook, Anki export, TTS audio, or side-by-side multi-engine view.

## 2. Architecture and boundaries

- **Core library (`src/lib.rs`).** Platform-independent and UI-independent Rust modules (`translate/`, `state.rs`, `clipboard.rs`, `theme.rs`, `cli.rs`, `debug.rs`). These modules do not import `cpui` and contain no Linux, Wayland, or GTK logic.
- **Static platform layer (`src/platform/`).** Compile-time `#[cfg]` boundary split into `mod.rs`, `linux.rs`, and `fallback.rs`. `linux.rs` owns XDG path resolution, Wayland `wl-paste` selection reads and clipboard watching, `--frame-stdin` length-prefixed framing, and optional GTK4 or GTK3 `@define-color` and `gtk-font-name` discovery. Non-Linux builds use `fallback.rs` until platform adapters exist.
- **UI shell (`src/ui.rs`, `src/brand.rs`, `src/main.rs`).** Immediate-mode `cpui 0.4` and `cpui-desktop 0.4` frontend that calls only `platform::*` and core modules. `src/brand.rs` draws the font-independent 4.8-degree Book-Lift `glossa` wordmark, the subpixel animated status dot, the input slot click ripple, and the conditional right-edge incipit fade through `cpui::Painter`.
- **Temporary `cpui` patch.** `Cargo.toml` pins `AttackerIV/cpui` (`1885abcc`) via `[patch.crates-io]` on top of `cpui 0.4.3` to add Wayland `wl-copy` and `wl-paste` clipboard support and the selectable `RichText` context menu. Remove the patch once upstream `DEEIX-AI/cpui` includes both fixes.

## 3. Text translation

- **Zero-key direct endpoints.** Built-in **Translation Engines** call official vendor domains directly with no user credentials and no third-party proxies.
- **Built-in engines.** Both engines render whole results without streaming.
  1. `Index` (`https://index-translate.bilibili.com/v1/chat/completions`, model `Index-Translate-9B`) runs first with `temperature: 0.0`, `stream: false`, `chat_template_kwargs: {"enable_thinking": false}`, and a length-scaled timeout (`2.5s` up to 120 chars, `4.5s` up to 500 chars, `8s` up to 1500 chars, and `12s` above 1500 chars).
  2. `Edge` (`https://edge.microsoft.com/translate/translatetext`) runs as fallback with direct zero-auth requests.
- **Fallback Chain.** Requests route to `Index` first. On a network error, timeout, or non-2xx HTTP status, the failed engine enters a 5-minute in-memory cooldown and the request falls back to `Edge`. If both engines are in cooldown, both remain eligible so the user is never locked out. Engine provenance logs only to `stderr` when `GLOSSA_DEBUG=1` is set.
- **Language direction.** There are no language dropdowns. Input containing Japanese kana routes to Simplified Chinese. Other input containing CJK ideographs routes to English. All remaining non-Chinese input routes to Simplified Chinese.

## 4. Word lookup and dictionary layer

- **Scope.** Only single ASCII English **Headwords** qualify for **Word Lookup**. Outer sentence delimiters and quotes are stripped while keeping leading hyphens intact so CLI flags are rejected. Consecutive internal hyphens or apostrophes and Unicode combining marks are rejected. Chinese words and non-English words route directly to **Text Translation**.
- **Bounded concurrent merge.** **Word Lookup** queries both dictionary sources concurrently under a 2-second total budget.
  1. Youdao Dict JSON (`https://dict.youdao.com/jsonapi?q=<word>&le=eng`) supplies IPA pronunciation, parts of speech, and Chinese glosses, rejecting responses whose echoed `input` does not match the queried headword.
  2. Free Dictionary API (`https://api.dictionaryapi.dev/api/v2/entries/en/<word>`) supplies English definitions and fallback IPA.
- **Case-preserving LRU cache.** A 128-entry in-memory LRU cache stores only successful **Word Cards** keyed by exact case so pairs such as `US` and `us` or `Polish` and `polish` do not collide. Transient misses and timeouts are never cached.
- **Transparent fallback.** When **Word Lookup** misses or times out, the request falls back to **Text Translation**.

## 5. Interaction model, UI grammar, and app state

- **Clipboard Watch.** While the floating window is open, `glossa` runs `wl-paste --type text/plain;charset=utf-8 --watch <self> --frame-stdin` on a background thread in `Copy` mode (default), or adds `--primary` in `Select` mode (toggled via the bottom-dock selection icon on platforms where `platform::supports_selection_watch()` is true). `Select` mode applies a 250ms trailing-edge debounce so drag-selections emit only the final settled text and ignores primary events while the `glossa` window has focus. Framing caps payloads at 64 KiB, enforces UTF-8, caps normalized watch text at 4000 characters, and skips `CLIPBOARD_STATE=clear`, `nil`, and `sensitive`. Before spawning the watcher, the background thread snapshots the watched buffer once into `EchoGuard` so plain launches and mode switches never translate stale contents. Full copies of the displayed result are always suppressed, and partial drag-select copies of the displayed result are suppressed while the `glossa` window has focus.
- **One-Shot Triggers.** Single-instance `cpui-desktop` handoff supports `--from-primary`, `--from-clipboard`, and `--text <TEXT>`. Selection reads run off the UI thread, explicitly request `text/plain;charset=utf-8`, and cap reads at 64 KiB. When an initial one-shot trigger targets the same buffer as the active watch mode, one background read feeds both the translation and the watcher seed so `wl-copy --paste-once` selections are never consumed twice.
- **Frameless header and brand mark.** The draggable top bar shows the pure-vector 4.8-degree `glossa` wordmark on the left and a single close button on the right. Non-interactive header regions (the wordmark and empty drag space) stay quiet on hover, while the close button brightens independently on hover. The wordmark adapts to the active desktop theme colors (`foreground` and `accent`) and plays a one-shot 0.65s sunlit page sheen on launch and on each completed translation before stopping cleanly for 0% idle CPU. The static desktop icon `assets/io.github.attackeriv.glossa.svg` uses the companion spine-free two-plane book silhouette.
- **Book-Spine viewport grammar.** All interface copy is in English, with no decorative pills and no tooltips anywhere.
  - Empty view. Centered `Type or Copy` (or `Type or Select` when `Select` mode is active) with frameless `Esc close · Ctrl ± size` hints.
  - Word view. Bold headword and frameless muted IPA above a 1px divider, followed by uppercase accent part-of-speech headers and 2px Margin-Rule sense blocks layering Chinese primary glosses over numbered English definitions. Full-card copy writes structured plain text (`headword  /ipa/`, blank line, title-cased part of speech, two-space indented Chinese and numbered English glosses).
  - Prose view. Single-line muted incipit with a right-edge alpha fade that activates only when text overflows the width, a 1px divider, and the 2px Margin-Rule translation with script-appropriate line height.
- **Whisper bottom dock.** Left subpixel animated status dot (non-interactive on hover), center blank input slot (zero placeholder text, smooth lift to `surface` on its own hover or focus, one-shot expanding focus ripple on click), optional `Select` mode toggle icon (highlighted word block + I-beam cursor, lit in `accent` when active, hidden on platforms without selection watch), and rightmost ghost copy button (independent hover only when copyable). Each interactive control responds only to its own hover with explicit repaint handoff on state transitions; animations stop cleanly after settling for 0% idle CPU.
- **Shortcuts and App State.** `Esc` closes the window and stops the watcher unless an IME preedit is active. Resized window dimensions, `Ctrl+=`, `Ctrl+-`, and `Ctrl+0` font zoom, and `watch_mode` (`copy` or `select`) save atomically to `$XDG_STATE_HOME/glossa/state.toml`.
- **Logging.** Diagnostics write only to `stderr` when `GLOSSA_DEBUG=1` is set. No files are written under `/tmp`.

## 6. Engineering, CI, and Nix packaging

- **HTTP client and cancellable worker.** A single-owner async `reqwest::Client` (`rustls-tls`, `gzip`, `socks`, bounded idle pool per host; zero OpenSSL, GTK4, or GLib dependencies) runs on one dedicated current-thread Tokio worker thread fed by a `tokio::sync::watch` latest-value mailbox. Newer lookups race and drop any in-flight HTTP or concurrent dictionary futures immediately via `futures_util::select_biased!`, discarding staged cooldown updates for superseded jobs so stale slow requests never block fresh lookups or poison the **Fallback Chain**.
- **Release profile.** `opt-level = 2`, `lto = "thin"`, `strip = true`.
- **CI workflow (`.github/workflows/ci.yml`).** Runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `nix flake check` on pushes to `main` and pull requests.
- **Release workflow (`.github/workflows/release.yml`).** On `v*` tags, builds `x86_64-linux` and `aarch64-linux` release tarballs, publishes a GitHub Release, and updates `nix/sources.json` with versioned URLs and SRI hashes.
- **Flake outputs (`flake.nix`).**
  - `packages.<system>.from-source` builds with `rustPlatform.buildRustPackage`, `lib.fileset` filtering, and shared desktop and wrapper installation from `nix/install-desktop.nix`.
  - `packages.<system>.prebuilt` (exported once `nix/sources.json` contains a hash for `<system>`) packages the GitHub Release binary with `autoPatchelfHook` and `nix/install-desktop.nix`.
  - `packages.<system>.default` selects `prebuilt` when `nix/sources.json` has a hash for `<system>` and falls back to `from-source` before the first release.
  - `devShells.<system>.default` provides the Rust toolchain, `wl-clipboard`, and `LD_LIBRARY_PATH` for `wayland`, `libxkbcommon`, and `fontconfig.lib`.
  - `overlays.default` and `homeManagerModules.default` expose `glossa` and `programs.glossa.{enable, package}`.
