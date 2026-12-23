# glossa Design Agreement

This document is the single source of truth for refactoring and releasing `glossa` as a standalone repository. See [GLOSSARY.md](../GLOSSARY.md) for canonical domain terms and [docs/adr/](adr/) for key architectural trade-offs.

## 1. Repository, Positioning & Identity
- **Repository**: Public GitHub repository under `AttackerIV` (`glossa`), MIT license, fresh git history (no legacy secrets).
- **Binary / App ID**: `glossa`, `APP_ID = "io.github.attackeriv.glossa"`, window title `GLOSSA`.
- **Target Platforms**: `x86_64-linux` and `aarch64-linux` in v1 (Wayland-first, with clipboard capture isolated behind a clean module boundary and a CPU-rendered `cpui` UI shell ready for future macOS/Windows support).
- **Positioning**: A minimal, zero-config floating translator for English–Chinese lookup and prose translation—fast startup, inline interaction over settings pages, zero background daemon, UNIX-pipe friendly.
- **Explicit Non-Goals (v1)**: User-edited `config.toml` / custom API keys, preferences dialog, visible engine switcher, screenshot OCR (compose via external tools), persistent history / wordbook / Anki, TTS audio, multi-engine side-by-side comparison.

## 2. Architecture: UI-Agnostic Core + Thin CPUI Shell
- **Core library (`src/lib.rs`)**: 100% UI-independent Rust modules (`translate/`, `state.rs`, `clipboard.rs`) with zero `cpui` imports.
- **UI shell (`src/ui.rs`, `src/main.rs`)**: Thin immediate-mode `cpui 0.4` + `cpui-desktop 0.4` frontend (~300 LOC).
- **Temporary CPUI Wayland clipboard patch**: Pinned via `[patch.crates-io]` to a one-commit fork (`AttackerIV/cpui`) adding Wayland `wl-copy` / `wl-paste` support when `WAYLAND_DISPLAY` is set (falling back to X11 `x11rb` otherwise). Drop once upstream `DEEIX-AI/cpui` ships native Wayland clipboard support.

## 3. Text Translation Architecture (Zero-Key, Direct-Access, Quality-First)
- **No third-party personal mirrors & no user credentials**: Built-in **Translation Engines** connect directly to official vendor domains with zero API keys (legacy Google sentence translation, Baidu, DeepLX, and custom LLM config removed).
- **Two built-in engines, uniform non-streaming rendering**:
  1. **Primary — `Index`** (`https://index-translate.bilibili.com/v1/chat/completions`, model `Index-Translate-35B-A3B`): OpenAI-compatible request with `temperature: 0.0`, `stream: false`, `chat_template_kwargs: {"enable_thinking": false}`, using upstream direct-translation prompts for high-quality prose translation.
  2. **Fallback — `Edge`** (`https://edge.microsoft.com/translate/translatetext`): Direct zero-auth Microsoft Edge endpoint (~0.8s latency) for fast, reliable fallback.
- **Automatic Fallback Chain**: Lightweight in-memory sequential fallback (~30 LOC) — always route to `Index` first; on network error, timeout (10s), or non-2xx response, apply a 60s in-memory cooldown to the failed engine and transparently fall back to `Edge` (and vice versa). Surface the engine actually used (e.g., `Index` or `Fallback: Edge`) in the status dot tooltip.
- **Language direction**: Zero UI language dropdowns. Chinese input (CJK ideographs without Japanese kana) translates to English; English and any other non-Chinese input auto-translates to Simplified Chinese (explicit product promise is English ↔ Chinese; other languages still translate best-effort without claiming multi-language dictionary cards).

## 4. Word Lookup / Dictionary Layer (Decoupled, English-Only Cards)
- **Scope**: Triggered only for single English **Headwords** (ASCII letters with optional internal `'` or `-`, surrounding punctuation trimmed). Chinese words and non-English foreign words bypass dictionary lookup and route directly to **Text Translation**.
- **Bounded concurrent merge (2s total budget)**:
  1. **Youdao Dict JSON** (`https://dict.youdao.com/jsonapi_s?doctype=json&jsonversion=4&q=<word>&le=eng`) — fast direct-access IPA phonetics, parts of speech, and Chinese definitions.
  2. **Free Dictionary API** (`https://api.dictionaryapi.dev/api/v2/entries/en/<word>`) — concurrent enrichment with English definitions without blocking the main card.
- **In-memory LRU cache**: ~128 entries; cache only successful **Word Card** hits (never negative-cache transient network failures).
- **Fallback**: If **Word Lookup** misses or times out, fall back transparently to **Text Translation**.

## 5. Interaction Model & Zero-Config App State
- **Triggering**:
  - **Clipboard Watch**: While the floating window is open, watch desktop clipboard (`Ctrl+C`) via `wl-paste --type text/plain;charset=utf-8 --watch <self> --frame-stdin` (bounded length-prefixed framing in Rust, skipping `CLIPBOARD_STATE=clear|sensitive`, zero temp files, zero `/bin/sh` or `coreutils`, no hardcoded `/home/han/.nix-profile/...` path). Suppress self-triggered echoes both on full copy (`⧉`) and on partial drag-select `Ctrl+C` inside the result area.
  - **One-Shot Trigger**: Single-instance `cpui-desktop` handoff (`--from-primary`, `--from-clipboard`, `--text "..."`) so WM hotkeys can translate a selection in one keypress without keeping a background daemon running.
  - **Manual input**: Bottom entry box submits on Enter.
- **Minimal UI & Inline Controls**:
  - Bottom bar simplified to `● [input] [copy]` (status dot with engine/fallback tooltip, entry, copy button).
  - Result area uses `cpui` rich text / text with `.selectable()` for mouse drag selection and `Ctrl+C`.
  - `Esc` closes the window cleanly and terminates the clipboard watcher child process.
  - Inline visual adjustments persisted automatically to `$XDG_STATE_HOME/glossa/state.toml` (**App State**): window width/height on resize, and result font size via `Ctrl+=` / `Ctrl+-` / `Ctrl+0` (`mod-=` / `mod--` / `mod-0`).
- **Privacy & logging**: Remove all `/tmp/translator-*.log` writes; emit diagnostic logs only to `stderr` when `GLOSSA_DEBUG=1`.

## 6. Engineering & Packaging
- **HTTP client**: Single shared `reqwest::blocking::Client` using `rustls-tls` (with `gzip`/`socks`, dropping `openssl`, `md5`, `rand`, `gtk4`, `glib`); validate HTTP status codes consistently.
- **Release profile**: Balanced release build (`opt-level = 2`, `lto = "thin"`, `strip = true`).
- **Verification**: Unit tests for parsers (Index, Edge, Youdao, FreeDict), **Word Card** rendering, language/headword detection, **Fallback Chain** 60s cooldown, LRU cache, framing, and clipboard deduplication; plus `#[ignore]` live network integration tests.
- **GitHub Actions CI/Release**:
  - CI checks `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test`, and `nix flake check`.
  - Tagged releases build `x86_64-linux` and `aarch64-linux` tarballs on a conservative glibc base, publish to GitHub Releases, and update `nix/sources.json` (version + per-arch SRI hash).
- **Flake outputs**:
  - `packages.<system>.default`: points to `from-source` prior to the first `v0.1.0` Release (so `nix flake check` passes before publishing), then switches to prebuilt Release packaging (`autoPatchelfHook` + `runtimeDependencies` for `wayland`/`libxkbcommon`/`fontconfig` + `makeWrapper` putting `wl-clipboard` on `PATH`, desktop entry with `$out/bin/glossa`, icon `io.github.attackeriv.glossa.svg`) once `nix/sources.json` is populated.
  - `packages.<system>.from-source`: `rustPlatform.buildRustPackage` with `lib.fileset` filtering, `wayland`/`libxkbcommon`/`fontconfig` runtime libs, and `wl-clipboard` wrapped into `PATH`.
  - `devShells.<system>.default`: Rust + `wl-clipboard` + `LD_LIBRARY_PATH` providing `wayland`/`libxkbcommon`/`fontconfig`.
  - `overlays.default` and `homeManagerModules.default` (`programs.glossa.{enable, package}`).
- **Consumer (`nix-config`)**: Consumes flake with `inputs.nixpkgs.follows = "nixpkgs"`, updates via `just upp glossa` with zero local compilation. After first release, update Niri `keybindings.kdl` & `windowrules.kdl`, document in `home/linux/gui/base/README.md`, and remove `home/linux/gui/base/scripts/translate-tool/`.
