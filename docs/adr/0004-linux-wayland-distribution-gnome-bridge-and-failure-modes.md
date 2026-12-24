# Wayland-only Linux distribution, optional GNOME bridge extension, and three-tier failure modes

`glossa` keeps Linux strictly **Wayland-only** (no X11 backend) and stays distro-neutral in official releases: **Nix Flake** plus universal `x86_64-linux` and `aarch64-linux` `.tar.gz` archives (built against `glibc 2.35` with only `libc`, `libm`, and `libgcc_s` as `DT_NEEDED`, bundling the binary, `.desktop` entry, and `.svg` icon). Compositors supporting `wlr-data-control` or `ext-data-control-v1` (Niri, Sway, Hyprland, KDE Plasma 6 with `wl-clipboard >= 2.3.0`, COSMIC) run live **Clipboard Watch** natively through `wl-paste --watch`.

Because GNOME's Mutter intentionally omits `wlr-data-control` and `ext-data-control-v1` while representing a large Linux desktop ecosystem, `glossa` supports GNOME Wayland natively for **One-Shot Triggers** (`--from-selection` / `--from-clipboard` via standard core Wayland protocols) and plans an optional, zero-dependency companion **GNOME Shell Extension** (`contrib/gnome-extension/`, two plain files: `metadata.json` + ~55-line ESM `extension.js` bridging `Meta.Selection` / `St.Clipboard` over session D-Bus) so GNOME users can opt into identical live `Copy` and `Select` behavior without adding daemon or Node/npm dependencies to `glossa`.

To avoid silent degradation or inconsistent error handling as platform capabilities grow, all runtime failures follow a uniform **three-tier failure contract**:
1. **Fatal Startup** (invalid CLI flags, single-instance IPC failure, window init failure): print a single-line error to `stderr` (attaching the parent console on Windows) and exit non-zero (`2` for CLI arguments, `1` otherwise).
2. **Degraded Capability** (missing `wl-clipboard`, GNOME Wayland without the companion extension, non-Wayland session): never refuse to open (preventing silent no-op crashes from desktop shortcuts while preserving manual typing); hide unavailable live-watch controls, show one concise remediation line under the Empty View prompt, print to `stderr`, and keep the status dot neutral (`Waiting`) rather than red so the dot remains strictly scoped to translation task state.
3. **Action Error** (all **Translation Engines** failed, worker failure, or explicit `--from-selection` / `--from-clipboard` failing due to missing `wl-clipboard` or capture failure): keep the window open, turn the status dot `danger` red, and render the selectable failure + remediation message in the `danger` 2px Margin-Rule error block, clearing automatically on the next successful lookup.

## Considered options

- **Flatpak distribution.** Rejected because Wayland compositors withhold privileged `wlr-data-control` and `ext-data-control-v1` protocols from Flatpak sandboxes, breaking live `Copy` and `Select` watching.
- **AppImage distribution.** Rejected because the release binary already links only `libc`/`libm`/`libgcc_s` (`GLIBC_2.35`); wrapping it in an AppImage adds FUSE2 (`libfuse2`, absent by default on Ubuntu 22.04/24.04) friction without solving a library dependency problem.
- **Official `.deb` / `.rpm` / AUR packages in CI.** Deferred to keep releases distro-neutral and avoid multi-format packaging maintenance while the single `.tar.gz` already runs across modern distros.
- **Dropping GNOME Wayland live watch permanently.** Rejected because a ~55-line zero-dependency GNOME Shell extension is lightweight enough to maintain reactively across GNOME releases and achieves full `Copy`/`Select` parity for Ubuntu and Fedora default desktops.
- **Fail-fast exit on missing `wl-clipboard` or turning the status dot red on degraded capability.** Rejected because GUI/shortcut launches hide `stderr` (making fail-fast look like a silent crash), and a permanently red status dot on an idle empty window confuses capability hints with failed translation actions.

## Consequences

- Release `.tar.gz` archives should bundle the `.desktop` entry and `.svg` icon alongside the `glossa` binary (while keeping `nix/package-prebuilt.nix` extraction compatible).
- The Linux adapter will distinguish capability status (missing `wl-paste`, GNOME without bridge extension, active `wl-paste --watch`, active GNOME bridge) and surface structured degradation hints to the UI shell without introducing dialogs or notifications.
- GNOME Shell extension maintenance is reactive: bump `shell-version` in `metadata.json` (and adjust `Meta.Selection` / `St.Clipboard` calls if needed) when newer GNOME releases break compatibility, and retire the bridge cleanly if Mutter later adopts `ext-data-control-v1`.
