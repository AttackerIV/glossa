# glossa

**English** · [简体中文](README.zh-CN.md)

`glossa` (Greek *γλῶσσα*, a marginal gloss) is a minimal English-Chinese translator built for reading. Copy a word for a dictionary card, copy a sentence for a translation, or type directly, then dismiss it with `Esc`. No settings dialog, no API keys, and no background daemon.

<p align="center">
  <img src="docs/screenshots/word-card.png" alt="glossa word card for being" width="380" />
  <img src="docs/screenshots/prose.png" alt="glossa prose translation" width="380" />
</p>

## What glossa does

- Translates sentences and paragraphs with Bilibili `Index-Translate-9B` first under a length-scaled timeout (2.5 to 12 seconds), then falls back to Microsoft Edge under a 5-minute in-memory cooldown.
- Looks up single English words concurrently against Youdao Dict JSON and Free Dictionary API within a 2-second budget, caches up to 128 successful word cards by exact case, and falls back to prose translation on a miss or timeout.
- Renders on the CPU with `cpui`, so it requires no GPU context, no GTK4 runtime, and no OpenSSL.
- Follows Linux GTK4 or GTK3 desktop colors and UI font when present, and follows Windows light/dark mode, DWM accent color, ClearType, and CJK fallback on Windows.
- Watches clipboard (`Copy` mode) or highlighted text selection (`Select` mode) strictly while the window is open on both Linux Wayland and Windows, ignores pre-existing contents on launch or mode switch, skips sensitive/excluded clipboard entries (`CLIPBOARD_STATE=sensitive` on Wayland; standard monitor/history exclusion formats on Windows), and suppresses self-copy loops.
- Saves resized window dimensions, font size, and `Copy` or `Select` watch mode automatically in `$XDG_STATE_HOME/glossa/state.toml` (Linux) or `%LOCALAPPDATA%\glossa\state.toml` (Windows).
- Honors system HTTP/SOCKS proxies automatically over built-in `rustls` (`webpki-roots`).

## Install on Linux

### With Nix

Add the flake input to your configuration.

```nix
{
	inputs = {
		nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
		glossa = {
			url = "github:AttackerIV/glossa";
			inputs.nixpkgs.follows = "nixpkgs";
		};
	};
}
```

Enable the Home Manager module.

```nix
{
	imports = [ inputs.glossa.homeManagerModules.default ];
	programs.glossa.enable = true;
}
```

You can also run the package directly without installing it.

```bash
nix run github:AttackerIV/glossa
```

### Other Linux distributions (Wayland)

Download `glossa-<version>-<arch>-linux.tar.gz` from [GitHub Releases](https://github.com/AttackerIV/glossa/releases) (`glibc >= 2.35`), extract `glossa` into your `PATH` (for example `~/.local/bin`), and install `wl-clipboard` from your distribution package manager.

- Live `Copy` and `Select` watching requires a Wayland compositor implementing `wlr-data-control` or `ext-data-control-v1` (such as Niri, Sway, Hyprland, COSMIC, or KDE Plasma 6 with `wl-clipboard >= 2.3.0`).
- On GNOME Wayland, Mutter blocks unfocused background clipboard watching; use manual input or bind `--from-selection` / `--from-clipboard` in your system shortcuts.

## Install on Windows

Download `glossa-<version>-x86_64-windows.zip` from [GitHub Releases](https://github.com/AttackerIV/glossa/releases), extract `glossa.exe`, and run it directly. No installer or background daemon is required.

`glossa.exe` is currently unsigned, so Windows Defender SmartScreen may prompt on first launch (*More info* → *Run anyway*). Release binaries are built directly by public GitHub Actions workflows, or you can build from source with `cargo build --release`.

## Use glossa

Launch the floating window in wait mode. Plain launches start on the empty view and translate only new clipboard copies or manual input.

```bash
glossa
```

Trigger a single lookup from the command line or your OS/window manager's own shortcut tool. Running `glossa` while a window is already open forwards the request to the existing window and focuses it. On tiling Wayland compositors, match `app-id` `io.github.attackeriv.glossa` if you want the window to open floating.

```bash
glossa --from-selection
glossa --from-clipboard
glossa --text "conserve"
```

Pass `GLOSSA_DEBUG=1` to write diagnostic logs to `stderr`. `glossa` never writes log files under `/tmp`.

```bash
GLOSSA_DEBUG=1 glossa
```

Set `GLOSSA_NO_WATCH=1` to disable live clipboard watching while the window is open.

### Window shortcuts

- Press `Enter` in the bottom input slot to translate typed text.
- Press `Ctrl+=`, `Ctrl+-`, or `Ctrl+0` to increase, decrease, or reset the text size.
- Drag-select text in any translation or word card, then press `Ctrl+C` or right-click to copy.
- Click the text-selection icon next to the copy button to toggle between `Copy` mode and live `Select` (highlight-to-translate) mode.
- Click the bottom-right copy button to copy the full plain-text translation or structured word card.
- Press `Esc` to close the window. While an input method is composing preedit text, `Esc` cancels composition instead of closing the window.

## Develop locally

Enter the development shell and run the full check suite.

```bash
nix develop
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
nix flake check
```

Run the opt-in live network smoke test against Youdao, Free Dictionary API, `Index`, and `Edge`.

```bash
cargo test -- --ignored
```

Commits follow [Conventional Commits](https://www.conventionalcommits.org/) (enforced in CI).

## Upstream services

`glossa` is built for low-volume personal reading on a single desktop. It sends only the text you translate directly to these upstream services, with no proxies, no scraping, and no bundled credentials. Live clipboard watching skips sensitive/excluded entries locally (`CLIPBOARD_STATE=sensitive` on Wayland; monitor/history exclusion formats and UIA password fields on Windows), and no logs are written under `/tmp`.

- [Bilibili Index-Translate](https://index-translate.bilibili.com/) for primary prose translation.
- [Microsoft Translator](https://www.microsoft.com/en-us/translator/) (Edge endpoint) for fallback prose translation.
- [Youdao Dictionary](https://dict.youdao.com/) for English-to-Chinese word definitions and pronunciation.
- [Free Dictionary API](https://github.com/meetDeveloper/freeDictionaryAPI) for English-to-English word definitions.

`glossa` is not affiliated with these providers, and web endpoints carry no official SLA guarantee. If a service owner requests removal of an endpoint integration, open an issue and it will be removed.

## Acknowledgments

- [cpui](https://github.com/DEEIX-AI/cpui). CPU-rendered Rust UI library powering the window shell.
- [wl-clipboard](https://github.com/bugaevc/wl-clipboard). Wayland clipboard read, write, and watch integration on Linux.
- [FluentRead](https://github.com/Bistutu/FluentRead). Inspiration for direct-access, zero-key translation routing and decoupled dictionary lookup.

## License

MIT. See [LICENSE](LICENSE).
