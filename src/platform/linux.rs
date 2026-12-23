//! Linux platform adapters: XDG paths, Wayland `wl-paste` clipboard watch, and
//! progressive GTK4/GTK3 theme/font discovery.

use crate::clipboard::{normalize_text, EchoGuard, SelectionSource, MAX_WATCH_CHARS};
use crate::theme::{Rgb, SystemTheme};
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

/// Hard cap on a single clipboard frame read by `--frame-stdin` (64 KiB).
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// Resolves `$XDG_STATE_HOME/glossa/state.toml` per XDG Base Directory Specification.
pub(super) fn state_file_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("glossa").join("state.toml"));
        }
    }
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("glossa")
            .join("state.toml"),
    )
}

/// Reads optional GTK4 (falling back to GTK3) `@define-color` palette and
/// `gtk-font-name` from `$XDG_CONFIG_HOME` without linking against GTK.
pub(super) fn load_system_theme() -> SystemTheme {
    let Some(config_dir) = xdg_config_home() else {
        return SystemTheme::default();
    };
    let mut theme = SystemTheme::default();

    for sub in ["gtk-4.0", "gtk-3.0"] {
        let dir = config_dir.join(sub);
        if !theme.has_palette() {
            if let Ok(css) = fs::read_to_string(dir.join("gtk.css")) {
                let parsed = parse_gtk_css(&css);
                if parsed.has_palette() {
                    theme.background = parsed.background;
                    theme.foreground = parsed.foreground;
                    theme.surface = parsed.surface;
                    theme.border = parsed.border;
                    theme.accent = parsed.accent;
                    theme.accent_foreground = parsed.accent_foreground;
                    theme.success = parsed.success;
                    theme.warning = parsed.warning;
                    theme.danger = parsed.danger;
                }
            }
        }
        if theme.font_family.is_none() {
            if let Ok(ini) = fs::read_to_string(dir.join("settings.ini")) {
                theme.font_family = parse_gtk_font_family(&ini);
            }
        }
    }

    theme
}

/// Reads the Wayland clipboard or primary selection once via `wl-paste`,
/// explicitly requesting UTF-8 text and capping reads at `MAX_FRAME_BYTES`.
pub(super) fn read_selection(source: SelectionSource) -> Option<String> {
    if !wayland_session() {
        return None;
    }
    let mut cmd = Command::new("wl-paste");
    cmd.args(["--no-newline", "--type", "text/plain;charset=utf-8"]);
    if matches!(source, SelectionSource::Primary) {
        cmd.arg("--primary");
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let mut buf = Vec::new();
    let read_ok = stdout
        .by_ref()
        .take((MAX_FRAME_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_ok();
    drop(stdout);

    if !read_ok || buf.len() > MAX_FRAME_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }

    let status = child.wait().ok()?;
    if !status.success() {
        return None;
    }
    parse_selection_bytes(&buf)
}

fn parse_selection_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > MAX_FRAME_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let normalized = normalize_text(text);
    if normalized.is_empty() || normalized.chars().count() > MAX_WATCH_CHARS {
        return None;
    }
    Some(normalized)
}

/// Bounded length-prefixed framer run via `wl-paste --watch glossa --frame-stdin`.
pub(super) fn run_frame_stdin() -> io::Result<()> {
    let state = std::env::var("CLIPBOARD_STATE").ok();
    frame_stream(io::stdin().lock(), io::stdout().lock(), state.as_deref())
}

/// Linux Wayland `wl-paste --watch` handle.
pub(super) struct WatchHandle {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl WatchHandle {
    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        reap_child(&self.child);
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) fn start_clipboard_watch(
    echo_guard: Arc<Mutex<EchoGuard>>,
    window_focused: Arc<AtomicBool>,
    translate_initial_clipboard: bool,
    on_text: Sender<String>,
    wake: impl Fn() + Send + 'static,
) -> Option<WatchHandle> {
    if !wayland_session() {
        crate::debug_log!("WAYLAND_DISPLAY unset; skipping Wayland clipboard watch");
        return None;
    }
    let watch_disabled = matches!(
        std::env::var("GLOSSA_NO_WATCH").ok().as_deref(),
        Some("1" | "true")
    );
    if watch_disabled && !translate_initial_clipboard {
        return None;
    }
    let exe = std::env::current_exe().ok()?;

    let stop = Arc::new(AtomicBool::new(false));
    let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));

    let stop_thread = Arc::clone(&stop);
    let child_thread = Arc::clone(&child_slot);
    thread::Builder::new()
        .name("glossa-clipboard-watch".into())
        .spawn(move || {
            // Read the pre-existing clipboard off the UI thread at most once:
            // - Always seeds `EchoGuard` so `wl-paste --watch`'s synthetic startup dump
            //   never overwrites an empty view or duplicates `--from-clipboard`.
            // - For `--from-clipboard`, reuses the exact same read so `--paste-once`
            //   selections are never consumed before translation.
            if let Some(existing) = read_selection(SelectionSource::Clipboard) {
                if let Ok(mut guard) = echo_guard.lock() {
                    guard.seed_initial_clipboard(&existing);
                }
                if translate_initial_clipboard && on_text.send(existing).is_ok() {
                    wake();
                }
            }

            if watch_disabled || stop_thread.load(Ordering::Relaxed) {
                return;
            }

            let mut child = match Command::new("wl-paste")
                .args(["--type", "text/plain;charset=utf-8", "--watch"])
                .arg(&exe)
                .arg("--frame-stdin")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => child,
                Err(err) => {
                    crate::debug_log!("failed to spawn wl-paste watcher: {err}");
                    return;
                }
            };

            let Some(stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                return;
            };
            if let Ok(mut slot) = child_thread.lock() {
                if stop_thread.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                *slot = Some(child);
            }

            let mut reader = BufReader::new(stdout);
            while !stop_thread.load(Ordering::Relaxed) {
                match read_frame(&mut reader) {
                    Ok(Some(raw)) => {
                        let focused = window_focused.load(Ordering::Relaxed);
                        let accepted = echo_guard.lock().ok().and_then(|mut guard| {
                            guard.accept_watch_event(&raw, focused, Instant::now())
                        });
                        if let Some(text) = accepted {
                            if on_text.send(text).is_ok() {
                                wake();
                            }
                        }
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            reap_child(&child_thread);
        })
        .ok()?;

    Some(WatchHandle {
        stop,
        child: child_slot,
    })
}

fn wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
}

fn reap_child(slot: &Arc<Mutex<Option<Child>>>) {
    if let Ok(mut guard) = slot.lock() {
        if let Some(mut child) = guard.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn frame_stream<R: Read, W: Write>(
    reader: R,
    mut writer: W,
    clipboard_state: Option<&str>,
) -> io::Result<()> {
    if matches!(clipboard_state, Some("clear" | "nil" | "sensitive")) {
        return Ok(());
    }
    let mut buf = Vec::new();
    reader
        .take((MAX_FRAME_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    if buf.is_empty() || buf.len() > MAX_FRAME_BYTES {
        return Ok(());
    }
    writeln!(writer, "{}", buf.len())?;
    writer.write_all(&buf)?;
    writer.flush()
}

fn read_frame<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    let mut len_line = String::new();
    loop {
        len_line.clear();
        let n = reader.read_line(&mut len_line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = len_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(len) = trimmed.parse::<usize>() else {
            crate::debug_log!("ignoring invalid clipboard frame header: {trimmed}");
            continue;
        };
        if len == 0 || len > MAX_FRAME_BYTES {
            return Ok(Some(String::new()));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
    }
}

fn xdg_config_home() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg));
        }
    }
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".config"))
}

fn parse_gtk_css(css: &str) -> SystemTheme {
    let mut raw: HashMap<String, String> = HashMap::new();
    for line in css.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("@define-color") else {
            continue;
        };
        let rest = rest.trim();
        let Some(split_at) = rest.find(char::is_whitespace) else {
            continue;
        };
        let name = rest[..split_at].trim();
        let value = rest[split_at..].trim().trim_end_matches(';').trim();
        if !name.is_empty() && !value.is_empty() {
            raw.insert(name.to_owned(), value.to_owned());
        }
    }

    let lookup =
        |keys: &[&str]| -> Option<Rgb> { keys.iter().find_map(|key| resolve_color(&raw, key, 0)) };

    SystemTheme {
        background: lookup(&["window_bg_color", "theme_bg_color", "view_bg_color"]),
        foreground: lookup(&["window_fg_color", "theme_fg_color", "view_fg_color"]),
        surface: lookup(&[
            "card_bg_color",
            "headerbar_bg_color",
            "popover_bg_color",
            "view_bg_color",
        ]),
        border: lookup(&["scrollbar_outline_color", "borders", "unfocused_borders"]),
        accent: lookup(&["accent_bg_color", "accent_color", "theme_selected_bg_color"]),
        accent_foreground: lookup(&["accent_fg_color", "theme_selected_fg_color"]),
        success: lookup(&["success_bg_color", "success_color"]),
        warning: lookup(&["warning_bg_color", "warning_color"]),
        danger: lookup(&["destructive_bg_color", "destructive_color", "error_color"]),
        font_family: None,
    }
}

fn parse_gtk_font_family(ini: &str) -> Option<String> {
    for line in ini.lines() {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "gtk-font-name" {
            continue;
        }
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if value.is_empty() {
            return None;
        }
        let mut tokens: Vec<&str> = value.split_whitespace().collect();
        if tokens
            .last()
            .is_some_and(|last| last.parse::<f32>().is_ok())
        {
            tokens.pop();
        }
        let family = tokens.join(" ");
        if !family.is_empty() {
            return Some(family);
        }
    }
    None
}

fn resolve_color(raw: &HashMap<String, String>, key: &str, depth: usize) -> Option<Rgb> {
    if depth > 6 {
        return None;
    }
    let value = raw.get(key)?;
    if let Some(alias) = value.strip_prefix('@') {
        return resolve_color(raw, alias.trim(), depth + 1);
    }
    parse_css_color(value)
}

fn parse_css_color(value: &str) -> Option<Rgb> {
    let trimmed = value.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
        return match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(Rgb::new(r, g, b))
            }
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some(Rgb::new(r, g, b))
            }
            _ => None,
        };
    }

    let inner = trimmed
        .strip_prefix("rgba(")
        .or_else(|| trimmed.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() < 3 {
        return None;
    }
    let r = parse_channel(parts[0])?;
    let g = parse_channel(parts[1])?;
    let b = parse_channel(parts[2])?;
    Some(Rgb::new(r, g, b))
}

fn parse_channel(token: &str) -> Option<u8> {
    let v: f32 = token.parse().ok()?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    if v <= 1.0 && token.contains('.') {
        Some((v * 255.0).round().clamp(0.0, 255.0) as u8)
    } else {
        Some(v.round().clamp(0.0, 255.0) as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_round_trip_handles_utf8_and_skips_sensitive() {
        let mut wire = Vec::new();
        frame_stream(Cursor::new("secret-pw"), &mut wire, Some("sensitive")).unwrap();
        assert!(wire.is_empty());

        frame_stream(Cursor::new("cleared"), &mut wire, Some("clear")).unwrap();
        assert!(wire.is_empty());

        frame_stream(Cursor::new("能量守恒\nhello"), &mut wire, None).unwrap();
        let mut reader = BufReader::new(Cursor::new(wire));
        assert_eq!(
            read_frame(&mut reader).unwrap().as_deref(),
            Some("能量守恒\nhello")
        );
        assert_eq!(read_frame(&mut reader).unwrap(), None);
    }

    #[test]
    fn frame_drops_oversized_payloads() {
        let huge = vec![b'a'; MAX_FRAME_BYTES + 10];
        let mut wire = Vec::new();
        frame_stream(Cursor::new(huge), &mut wire, None).unwrap();
        assert!(wire.is_empty());
    }

    #[test]
    fn parses_gtk4_define_colors_and_aliases() {
        let css = r#"
            @define-color accent_bg_color #907aa9;
            @define-color accent_fg_color #faf4ed;
            @define-color window_bg_color #faf4ed;
            @define-color window_fg_color #575279;
            @define-color card_bg_color @headerbar_bg_color;
            @define-color headerbar_bg_color #fffaf3;
            @define-color success_color #286983;
            @define-color destructive_color #b4637a;
            @define-color warning_color #ea9d34;
            @define-color scrollbar_outline_color #f2e9de;
        "#;
        let theme = parse_gtk_css(css);
        assert!(theme.has_palette());
        assert_eq!(theme.background, Some(Rgb::new(0xfa, 0xf4, 0xed)));
        assert_eq!(theme.foreground, Some(Rgb::new(0x57, 0x52, 0x79)));
        assert_eq!(theme.surface, Some(Rgb::new(0xff, 0xfa, 0xf3)));
        assert_eq!(theme.accent, Some(Rgb::new(0x90, 0x7a, 0xa9)));
        assert!(!theme.background.unwrap().is_dark());
    }

    #[test]
    fn parses_gtk_font_family_without_point_size() {
        let ini = "[Settings]\ngtk-font-name=LXGW WenKai Screen 12\n";
        assert_eq!(
            parse_gtk_font_family(ini).as_deref(),
            Some("LXGW WenKai Screen")
        );
    }

    #[test]
    fn malformed_non_ascii_hex_color_does_not_panic() {
        let css = "@define-color window_bg_color #红;\n@define-color window_fg_color #中文字;\n";
        let theme = parse_gtk_css(css);
        assert!(!theme.has_palette());
    }

    #[test]
    fn selection_parser_rejects_binary_and_oversized_payloads() {
        assert_eq!(parse_selection_bytes(&[0x89, b'P', b'N', b'G', 0xff]), None);
        assert_eq!(
            parse_selection_bytes(&vec![b'a'; MAX_FRAME_BYTES + 1]),
            None
        );
        assert_eq!(
            parse_selection_bytes("  conserve \n".as_bytes()),
            Some("conserve".into())
        );
    }
}
