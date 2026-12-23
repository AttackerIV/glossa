# translator-gtk Design Agreement

This document captures the design decisions agreed upon before extracting and refactoring `translator-gtk` from `AttackerIV/nix-config`.

## 1. Repository & Identity
- **Repository**: Public GitHub repository under `AttackerIV` (`translator-gtk`), MIT license, fresh git history (no legacy secrets).
- **Binary / App ID**: `translator-gtk`, `APP_ID = "io.github.attackeriv.translator-gtk"`.
- **Target Platforms**: `x86_64-linux` and `aarch64-linux`.

## 2. Translation Architecture (Minimal, Direct-Access, Reliable)
- **No third-party personal mirrors**: All built-in endpoints connect directly to official vendor domains; users may optionally override `base_url` in config.
- **Two HTTP adapters only** (legacy Google sentence translation, Baidu, and DeepLX removed):
  1. **Microsoft Edge** (`https://edge.microsoft.com/translate/translatetext`) — default zero-key direct-access MT engine.
  2. **OpenAI-compatible** (`/v1/chat/completions`) — ships with a zero-key preset for **Bilibili `Index-Translate-35B-A3B`** (`https://index-translate.bilibili.com/v1/chat/completions`) and supports arbitrary user-defined LLM profiles in `config.toml` (e.g., `magpie`, DeepSeek, Ollama).
- **Ordered fallback**: Lightweight in-memory sequential fallback (~30 LOC) — on timeout or non-200 error, try the next enabled engine and apply a 60s cooldown to the failed engine; surface the engine actually used in status/tooltip.

## 3. Word Lookup / Dictionary Layer (Decoupled from Text Translation)
- **Decoupled from Google**: Single English word lookup queries:
  1. **Youdao Dict JSON** (`https://dict.youdao.com/jsonapi_s?doctype=json&jsonversion=4&q=<word>&le=eng`) — fast direct-access phonetics + part-of-speech + Chinese definitions.
  2. **Free Dictionary API** (`https://api.dictionaryapi.dev/api/v2/entries/en/<word>`) — bounded concurrent lookup (2s total budget) to enrich with English definitions without blocking the main card.
- **In-memory LRU cache**: ~128 entries; cache only successful hits (never negative-cache transient network failures).
- **Fallback & toggle**: If dictionary lookup misses or times out, fall back transparently to the text translation pipeline. Controlled via `dictionary.enable` in `config.toml`.

## 4. Configuration, State & Secrets
- **Declarative config**: `$XDG_CONFIG_HOME/translator-gtk/config.toml` (enabled engines, custom LLM profiles, dictionary toggle, optional debug/UI preferences).
- **Mutable runtime state**: `$XDG_STATE_HOME/translator-gtk/state.toml` (last selected engine), kept separate so read-only Home Manager `config.toml` files never break UI state persistence.
- **Secrets never in `/nix/store`**: API keys support `api_key_file` (compatible with `sops-nix` `/run/secrets/...`) and environment variables, taking precedence over inline values.

## 5. Engineering & UX Improvements
- **HTTP client**: Reuse a single shared `reqwest` client with `rustls` (drop `openssl` dependency); validate HTTP status codes consistently.
- **Clipboard watcher**: Replace `/bin/sh -c "mktemp; cat; wc; rm"` with `wl-paste --type text/plain;charset=utf-8 --watch translator-gtk --frame-stdin` (bounded length-prefixed framing in Rust, zero temp files, zero `coreutils` dependency, remove hardcoded `/home/han/.nix-profile/...` path; Nix wrapper puts `wl-clipboard` on `PATH`).
- **Privacy & logging**: Remove unconditional `/tmp/translator-clipboard-watch.log`; emit diagnostic logs only to `stderr` when `TRANSLATOR_DEBUG=1`.
- **UI polish**: `selectable(true)` on result label, re-translate current text on engine switch, close window on `Esc`, fix dead code and font fallback, add unit tests for parsers, renderers, fallback cooldown, and deduplication.

## 6. Nix Flake & Zero-Local-Build Release Flow
- **GitHub Actions CI**: On tagged releases, build `x86_64-linux` and `aarch64-linux` binaries (on a conservative glibc base for GTK4 dynamic-link compatibility), publish release tarballs to GitHub Releases, and update `nix/sources.json` (version + per-arch sha256).
- **Flake outputs**:
  - `packages.<system>.default`: prebuilt Release binary packaged with `autoPatchelfHook` + `wrapGAppsHook4` (including `wl-clipboard` in `PATH`, desktop entry with `$out/bin/translator-gtk`, icon).
  - `packages.<system>.from-source`: source build via `rustPlatform.buildRustPackage` with `lib.fileset` filtering and reasonable release profile.
  - `overlays.default` and `homeManagerModules.default` (`programs.translator-gtk.{enable, package, settings}`).
- **Consumer (`nix-config`)**: Consumes flake with `inputs.nixpkgs.follows = "nixpkgs"`, updates via `just upp translator-gtk` with zero local compilation. After first release, update Niri `keybindings.kdl` & `windowrules.kdl`, document in `home/linux/gui/base/README.md`, and remove `home/linux/gui/base/scripts/translate-tool/`.
