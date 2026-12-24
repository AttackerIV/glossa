# Wayland-only Linux distribution, in-process responsibility boundary, and three-tier failure modes

`glossa` keeps Linux strictly **Wayland-only** (no X11 backend) and stays distro-neutral in official releases: **Nix Flake** plus universal `x86_64-linux` and `aarch64-linux` `.tar.gz` archives (built against `glibc 2.35` with only `libc`, `libm`, and `libgcc_s` as `DT_NEEDED`, bundling the binary, `.desktop` entry, and `.svg` icon). Compositors supporting `wlr-data-control` or `ext-data-control-v1` (Niri, Sway, Hyprland, KDE Plasma 6 with `wl-clipboard >= 2.3.0`, COSMIC) run live **Clipboard Watch** natively through `wl-paste --watch`.

Responsibility follows a strict in-process boundary across operating systems:
- Anything achievable inside `glossa`'s own process using public OS APIs and cleaned up completely on window close (such as Wayland `wl-paste` watching or Windows UIA/`WH_MOUSE_LL`/`SendInput` selection capture) is owned by `glossa`.
- Standard external system prerequisites (such as `wl-clipboard` on Linux Wayland) are never bundled or silently installed; `glossa` detects their absence and guides the user explicitly.
- Capabilities blocked by a desktop compositor's security policy that can only be bypassed by installing a resident plugin inside the desktop shell (specifically background clipboard watching on GNOME Wayland's Mutter, which intentionally omits `wlr-data-control` and `ext-data-control-v1` and has no universal community D-Bus clipboard standard) are not worked around with a proprietary GNOME Shell extension. On GNOME Wayland, `glossa` supports manual input and **One-Shot Triggers** (`--from-selection` / `--from-clipboard` via standard core Wayland protocols) and surfaces an honest inline hint instead of showing broken live-watch controls.

To keep error handling and remediation consistent across platforms, all runtime failures follow a uniform **three-tier failure contract**:
1. **Fatal Startup** (invalid CLI flags, single-instance IPC failure, window init failure): print a single-line error to `stderr` (attaching the parent console on Windows) and exit non-zero (`2` for CLI arguments, `1` otherwise).
2. **Degraded Capability** (missing `wl-clipboard`, Wayland compositor lacking `data-control` such as GNOME Mutter, non-Wayland session): never refuse to open (preventing silent no-op crashes from desktop shortcuts while preserving manual typing); hide unavailable live-watch controls, show one concise remediation line under the Empty View prompt, print to `stderr`, and keep the status dot neutral (`Waiting`) rather than red so the dot stays strictly scoped to translation task state.
3. **Action Error** (all **Translation Engines** failed, worker failure, or explicit `--from-selection` / `--from-clipboard` failing due to missing `wl-clipboard` or capture failure): keep the window open, turn the status dot `danger` red, and render the selectable failure and remediation message in the `danger` 2px Margin-Rule error block, clearing automatically on the next successful lookup.

Documentation follows the matching boundary: READMEs document unavoidable OS prerequisites and security prompts users hit when following official install steps (such as `wl-clipboard` / compositor requirements on Linux and unsigned SmartScreen prompts on Windows), while omitting OS-specific shortcut tutorials.

## Considered options

- **Shipping a companion GNOME Shell JS extension (`Meta.Selection` / `St.Clipboard` over D-Bus).** Rejected because a GNOME Shell extension runs resident inside Mutter outside `glossa`'s process and lifecycle, requires users to install and enable a desktop plugin (often with a session re-login on Wayland), has no universal community D-Bus standard, and adds per-GNOME-release maintenance. If Mutter later adopts `ext-data-control-v1`, existing `wl-paste --watch` watching will work automatically with zero code changes.
- **Flatpak distribution.** Rejected because Wayland compositors withhold privileged `wlr-data-control` and `ext-data-control-v1` protocols from Flatpak sandboxes, breaking live `Copy` and `Select` watching.
- **AppImage distribution.** Rejected because the release binary already links only `libc`/`libm`/`libgcc_s` (`GLIBC_2.35`); wrapping it in an AppImage adds FUSE2 (`libfuse2`, absent by default on Ubuntu 22.04/24.04) friction without solving a library dependency problem.
- **Official `.deb` / `.rpm` / AUR packages in CI.** Deferred to keep releases distro-neutral and avoid multi-format packaging maintenance while the single `.tar.gz` already runs across modern distros.
- **Fail-fast exit on missing `wl-clipboard` or turning the status dot red on degraded capability.** Rejected because GUI/shortcut launches hide `stderr` (making fail-fast look like a silent crash), and a permanently red status dot on an idle empty window confuses capability hints with failed translation actions.
- **Purchasing an Authenticode code-signing certificate for Windows in `0.x`.** Deferred due to ongoing certificate cost and reputation requirements; instead, READMEs transparently note the unsigned SmartScreen prompt and public CI build provenance.

## Consequences

- Release Linux `.tar.gz` archives bundle the `.desktop` entry and `.svg` icon alongside the `glossa` binary (keeping `nix/package-prebuilt.nix` extraction compatible).
- The Linux adapter distinguishes missing `wl-paste`, unsupported `data-control` (such as GNOME Mutter), non-Wayland sessions, and `GLOSSA_NO_WATCH=1`, surfacing structured degradation hints to the UI shell and typed capture errors for explicit **One-Shot Triggers**.
- READMEs stay concise and platform-neutral, covering only unavoidable install prerequisites (Linux `wl-clipboard` / compositor boundary, Windows unsigned SmartScreen prompt) without compositor- or OS-specific hotkey guides.
