use futures_channel::mpsc;
use futures_util::StreamExt;
use gtk4::prelude::*;
use gtk4::{
    Application, ApplicationWindow, Box as GtkBox, Button, Entry, HeaderBar, Image, Label,
    Orientation, ScrolledWindow,
};
use std::cell::RefCell;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

mod translator;

use translator::{translate, Translated, TranslationService};

const APP_ID: &str = "han.translator";

fn main() {
    let app = Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_ui);
    app.run();
}

fn build_ui(app: &Application) {
    // Strict single-instance: re-activation only focuses the existing window.
    if let Some(win) = app.windows().into_iter().next() {
        win.present();
        return;
    }

    // Load CSS (scoped, theme-aware)
    load_css();

    // Create main window
    let window = ApplicationWindow::builder()
        .application(app)
        .title("TRANSLATOR")
        .default_width(300)
        .default_height(400)
        .build();
    window.add_css_class("translator-window");

    // Set window to be floating (always on top)
    // Note: In GTK4, always-on-top behavior should be configured in the window manager
    // For niri, add window rules in niri config:
    // window-rule { match app-id="han.translator"; open-floating true; }
    window.set_decorated(true);

    // Standard GTK4 HeaderBar so title/close buttons follow the system theme.
    let header = HeaderBar::builder().show_title_buttons(true).build();
    // Keep window controls on the right; app icon is packed on the left.
    header.set_decoration_layout(Some(":close"));

    let title_icon = titlebar_icon();
    title_icon.add_css_class("translator-title-icon");
    header.pack_start(&title_icon);

    let title_label = Label::new(Some("TRANSLATOR"));
    title_label.add_css_class("translator-title");
    header.set_title_widget(Some(&title_label));
    window.set_titlebar(Some(&header));
    // Best-effort window icon for taskbars / overview (theme-installed name).
    window.set_icon_name(Some("han.translator"));

    // Main vertical box
    let vbox = GtkBox::new(Orientation::Vertical, 0);
    vbox.add_css_class("translator-content");

    // Top: Label for translation results (scrollable)
    let scrolled = ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .build();

    let result_label = Label::builder()
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::Word)
        .selectable(false)
        .xalign(0.0)
        .yalign(0.0)
        .margin_start(10)
        .margin_end(10)
        .margin_top(10)
        .margin_bottom(10)
        .build();
    result_label.add_css_class("translator-result");
    result_label.set_text("");

    scrolled.set_child(Some(&result_label));
    vbox.append(&scrolled);

    // Bottom: status light + controls
    // Layout: ● [Google] [input] [copy]
    let hbox = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(5)
        .margin_start(10)
        .margin_end(10)
        .margin_top(5)
        .margin_bottom(10)
        .build();
    hbox.add_css_class("translator-controls");

    let status_dot = Label::new(Some("●"));
    status_dot.add_css_class("translator-status-dot");
    status_dot.set_valign(gtk4::Align::Center);
    apply_status(&status_dot, StatusKind::Waiting);
    hbox.append(&status_dot);

    // Service switcher: fixed-width chip.
    // Left = service name (changes), right = stacked ▴/▾ indicator (fixed).
    // Whole chip is one control: click/scroll cycles providers.
    let service_button = Button::new();
    service_button.add_css_class("translator-service");
    // Fixed 70px width; do not grow/shrink with the window.
    service_button.set_hexpand(false);
    service_button.set_size_request(70, -1);

    let service_inner = GtkBox::new(Orientation::Horizontal, 4);
    service_inner.set_hexpand(true);

    let service_name_label = Label::builder()
        .label(service_name(TranslationService::Google))
        .halign(gtk4::Align::Start)
        .hexpand(true)
        .xalign(0.0)
        .build();
    service_name_label.add_css_class("translator-service-name");
    service_inner.append(&service_name_label);

    let service_arrows = GtkBox::new(Orientation::Vertical, 0);
    service_arrows.set_valign(gtk4::Align::Center);
    service_arrows.add_css_class("translator-service-arrows");

    let arrow_up = Label::new(Some("▴"));
    arrow_up.add_css_class("translator-service-arrow");
    let arrow_down = Label::new(Some("▾"));
    arrow_down.add_css_class("translator-service-arrow");
    service_arrows.append(&arrow_up);
    service_arrows.append(&arrow_down);
    service_inner.append(&service_arrows);

    service_button.set_child(Some(&service_inner));
    hbox.append(&service_button);

    // Input entry
    let entry = Entry::builder().hexpand(true).placeholder_text("").build();
    entry.add_css_class("translator-entry");
    hbox.append(&entry);

    // Copy button
    let copy_button = Button::builder().label("⧉").build();
    copy_button.add_css_class("translator-copy");
    hbox.append(&copy_button);

    vbox.append(&hbox);
    window.set_child(Some(&vbox));

    // State management
    let last_translation = Rc::new(RefCell::new(String::new()));
    let dedupe_state = Arc::new(Mutex::new(DedupeState::new()));
    let current_service = Arc::new(Mutex::new(TranslationService::Google));
    let watch_event_count = Arc::new(AtomicU64::new(0));
    let translate_req_count = Arc::new(AtomicU64::new(0));

    // Create channel for status/results to send to UI thread
    let (sender, receiver) = mpsc::unbounded::<UiUpdate>();
    // Channel from clipboard watcher to translation worker
    let (translate_tx, translate_rx) = std::sync::mpsc::channel::<(u64, String)>();
    let latest_request_id = Arc::new(AtomicU64::new(0));

    // Setup clipboard listener via wl-paste --watch (event-driven, no polling).
    let watch_stop = Arc::new(AtomicBool::new(false));
    let watch_child = Arc::new(Mutex::new(None::<std::process::Child>));
    if std::env::var("TRANSLATOR_NO_WATCH").ok().as_deref() != Some("1") {
        start_clipboard_watch(
            Arc::clone(&watch_stop),
            Arc::clone(&watch_child),
            Arc::clone(&latest_request_id),
            Arc::clone(&dedupe_state),
            translate_tx.clone(),
            Arc::clone(&watch_event_count),
            Arc::clone(&translate_req_count),
        );
    }

    // Translation worker: always translate the latest queued request.
    let sender_for_worker = sender.clone();
    let current_service_for_worker = Arc::clone(&current_service);
    let latest_request_id_for_worker = Arc::clone(&latest_request_id);
    thread::spawn(move || {
        while let Ok((mut request_id, mut text)) = translate_rx.recv() {
            // Drain queued requests and keep only the latest.
            while let Ok((next_id, next_text)) = translate_rx.try_recv() {
                request_id = next_id;
                text = next_text;
            }

            let service = *current_service_for_worker.lock().unwrap();
            if let Ok(mut log) = OpenOptions::new()
                .create(true)
                .append(true)
                .open("/tmp/translator-clipboard-watch.log")
            {
                let preview: String = text.chars().take(80).collect();
                let _ = writeln!(
                    log,
                    "translate start: service={:?} text={}",
                    service, preview
                );
            }
            // Notify UI that work started (covers clipboard-triggered jobs too).
            if request_id == latest_request_id_for_worker.load(Ordering::Relaxed) {
                let _ = sender_for_worker.unbounded_send(UiUpdate::Working);
            }

            let update = match translate(&text, service) {
                Ok(result) => {
                    if let Ok(mut log) = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open("/tmp/translator-clipboard-watch.log")
                    {
                        let preview: String = result.plain.chars().take(80).collect();
                        let _ = writeln!(log, "translate ok: {} chars: {}", result.plain.len(), preview);
                    }
                    UiUpdate::Done { result }
                }
                Err(e) => {
                    if let Ok(mut log) = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open("/tmp/translator-clipboard-watch.log")
                    {
                        let _ = writeln!(log, "translate error: {}", e);
                    }
                    UiUpdate::Failed {
                        text: format!("Failed: {}", e),
                    }
                }
            };

            if request_id == latest_request_id_for_worker.load(Ordering::Relaxed) {
                if let Ok(mut log) = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open("/tmp/translator-clipboard-watch.log")
                {
                    let _ = writeln!(log, "translate send to UI");
                }
                let _ = sender_for_worker.unbounded_send(update);
            }
        }
    });

    let app_for_close = app.clone();
    let watch_stop_for_close = Arc::clone(&watch_stop);
    let watch_child_for_close = Arc::clone(&watch_child);
    window.connect_close_request(move |_| {
        watch_stop_for_close.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = watch_child_for_close.lock() {
            if let Some(child) = guard.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        app_for_close.quit();
        glib::Propagation::Proceed
    });

    // Attach receiver to main context (event-driven, no polling)
    let result_label_for_receiver = result_label.clone();
    let status_dot_for_receiver = status_dot.clone();
    let last_translation_for_receiver = Rc::clone(&last_translation);
    let dedupe_for_receiver = Arc::clone(&dedupe_state);
    glib::MainContext::default().spawn_local(async move {
        let mut receiver = receiver;
        while let Some(update) = receiver.next().await {
            match update {
                UiUpdate::Working => {
                    apply_status(&status_dot_for_receiver, StatusKind::Working);
                }
                UiUpdate::Done { result } => {
                    result_label_for_receiver.set_markup(&result.display);
                    *last_translation_for_receiver.borrow_mut() = result.plain.clone();
                    if let Ok(mut guard) = dedupe_for_receiver.lock() {
                        guard.set_last_translation(result.plain);
                    }
                    apply_status(&status_dot_for_receiver, StatusKind::Done);
                }
                UiUpdate::Failed { text } => {
                    result_label_for_receiver.set_text(&text);
                    apply_status(&status_dot_for_receiver, StatusKind::Failed);
                }
            }
        }
    });

    // Connect signals for manual input.
    // Never call blocking network translate() on the GTK UI thread — that freezes
    // (and can appear to crash) the window. Reuse the background worker queue.
    let status_dot_for_entry = status_dot.clone();
    let latest_request_id_for_entry = Arc::clone(&latest_request_id);
    let translate_tx_for_entry = translate_tx.clone();
    entry.connect_activate(move |entry| {
        let text = entry.text().to_string().trim().to_string();
        if text.is_empty() {
            return;
        }

        // Immediate light feedback; keep previous result text until new result arrives.
        apply_status(&status_dot_for_entry, StatusKind::Working);

        let request_id = latest_request_id_for_entry.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = translate_tx_for_entry.send((request_id, text));
    });

    // Click service chip: cycle to next provider.
    let current_service_for_click = Arc::clone(&current_service);
    let service_name_for_click = service_name_label.clone();
    service_button.connect_clicked(move |_| {
        let mut guard = current_service_for_click.lock().unwrap();
        *guard = next_service(*guard);
        service_name_for_click.set_text(service_name(*guard));
    });

    // Scroll on service chip: wheel up = previous, wheel down = next.
    let scroll = gtk4::EventControllerScroll::new(
        gtk4::EventControllerScrollFlags::VERTICAL | gtk4::EventControllerScrollFlags::DISCRETE,
    );
    let current_service_for_scroll = Arc::clone(&current_service);
    let service_name_for_scroll = service_name_label.clone();
    scroll.connect_scroll(move |_, _dx, dy| {
        if dy == 0.0 {
            return glib::Propagation::Proceed;
        }
        let mut guard = current_service_for_scroll.lock().unwrap();
        *guard = if dy < 0.0 {
            prev_service(*guard)
        } else {
            next_service(*guard)
        };
        service_name_for_scroll.set_text(service_name(*guard));
        glib::Propagation::Stop
    });
    service_button.add_controller(scroll);

    // Copy button handler
    let dedupe_for_copy = Arc::clone(&dedupe_state);
    copy_button.connect_clicked(move |_| {
        let translation = last_translation.borrow().clone();
        if !translation.is_empty() {
            let display = gtk4::gdk::Display::default().expect("Could not get default display");
            let clipboard = display.clipboard();
            clipboard.set_text(&translation);
            if let Ok(mut guard) = dedupe_for_copy.lock() {
                guard.set_last_translation(translation);
            }
        }
    });

    window.present();

    // Optional runtime profiling to verify lag causes.
    if std::env::var("TRANSLATOR_PROFILE").ok().as_deref() == Some("1") {
        enable_runtime_profile(
            &result_label,
            Arc::clone(&watch_event_count),
            Arc::clone(&translate_req_count),
        );
    }
}

#[derive(Debug, Clone, Copy)]
enum StatusKind {
    Waiting,
    Working,
    Done,
    Failed,
}

#[derive(Debug, Clone)]
enum UiUpdate {
    Working,
    Done { result: Translated },
    Failed { text: String },
}

fn service_name(service: TranslationService) -> &'static str {
    match service {
        TranslationService::DeepLX => "DeepLX",
        TranslationService::Google => "Google",
        TranslationService::Baidu => "Baidu",
    }
}

fn next_service(service: TranslationService) -> TranslationService {
    match service {
        TranslationService::DeepLX => TranslationService::Google,
        TranslationService::Google => TranslationService::Baidu,
        TranslationService::Baidu => TranslationService::DeepLX,
    }
}

fn prev_service(service: TranslationService) -> TranslationService {
    match service {
        TranslationService::DeepLX => TranslationService::Baidu,
        TranslationService::Google => TranslationService::DeepLX,
        TranslationService::Baidu => TranslationService::Google,
    }
}

fn apply_status(status_dot: &Label, kind: StatusKind) {
    for class in [
        "translator-status-waiting",
        "translator-status-working",
        "translator-status-done",
        "translator-status-failed",
    ] {
        status_dot.remove_css_class(class);
    }

    let class = match kind {
        StatusKind::Waiting => "translator-status-waiting",
        StatusKind::Working => "translator-status-working",
        StatusKind::Done => "translator-status-done",
        StatusKind::Failed => "translator-status-failed",
    };
    status_dot.add_css_class(class);
}

struct DedupeState {
    last_text: String,
    last_text_at: Instant,
    last_translation: String,
}

impl DedupeState {
    fn new() -> Self {
        Self {
            last_text: String::new(),
            last_text_at: Instant::now() - Duration::from_secs(3600),
            last_translation: String::new(),
        }
    }

    fn set_last_translation(&mut self, text: String) {
        self.last_translation = normalize_text(&text);
    }

    fn should_translate(&mut self, text: &str) -> bool {
        let now = Instant::now();
        if !self.last_translation.is_empty() && text == self.last_translation {
            return false;
        }
        if text == self.last_text
            && now.duration_since(self.last_text_at) < Duration::from_millis(1200)
        {
            return false;
        }
        self.last_text = text.to_string();
        self.last_text_at = now;
        true
    }
}

fn normalize_text(input: &str) -> String {
    input.split_whitespace().collect::<Vec<&str>>().join(" ")
}

fn start_clipboard_watch(
    stop: Arc<AtomicBool>,
    child_slot: Arc<Mutex<Option<std::process::Child>>>,
    latest_request_id: Arc<AtomicU64>,
    dedupe_state: Arc<Mutex<DedupeState>>,
    translate_tx: std::sync::mpsc::Sender<(u64, String)>,
    watch_event_count: Arc<AtomicU64>,
    translate_req_count: Arc<AtomicU64>,
) {
    thread::spawn(move || {
        let log_path = "/tmp/translator-clipboard-watch.log";
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .ok();

        let wl_paste = find_wl_paste_path();
        let Some(wl_paste) = wl_paste else {
            if let Some(ref mut log) = log {
                let _ = writeln!(log, "wl-paste not found in PATH or known locations");
            }
            return;
        };
        if let Some(ref mut log) = log {
            let _ = writeln!(log, "starting wl-paste watcher: {wl_paste}");
        }

        // Note: --watch consumes the remaining args as the command, so keep it last.
        let mut child = match Command::new(wl_paste)
            .args([
                "--watch",
                "/bin/sh",
                "-c",
                "echo \"state=$CLIPBOARD_STATE\" >&2; tmp=$(mktemp); cat > \"$tmp\"; n=$(wc -c < \"$tmp\"); printf \"%s\\n\" \"$n\"; cat \"$tmp\"; rm -f \"$tmp\"",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                if let Some(ref mut log) = log {
                    let _ = writeln!(log, "failed to spawn wl-paste: {err}");
                }
                return;
            }
        };
        if let Some(ref mut log) = log {
            let _ = writeln!(log, "wl-paste spawned");
        }

        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => return,
        };
        let mut stderr = child.stderr.take();
        if let Some(mut err) = stderr.take() {
            let log_path = log_path.to_string();
            thread::spawn(move || {
                let mut err_buf = [0u8; 512];
                loop {
                    let n = match std::io::Read::read(&mut err, &mut err_buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    if let Ok(mut log) =
                        OpenOptions::new().create(true).append(true).open(&log_path)
                    {
                        let _ = writeln!(
                            log,
                            "wl-paste stderr: {}",
                            String::from_utf8_lossy(&err_buf[..n])
                        );
                    }
                }
            });
        }

        if let Ok(mut guard) = child_slot.lock() {
            *guard = Some(child);
        }

        let mut reader = BufReader::new(stdout);
        let mut len_line = String::new();
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            len_line.clear();
            match reader.read_line(&mut len_line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => break,
            }
            let len = match len_line.trim().parse::<usize>() {
                Ok(len) => len,
                Err(_) => {
                    if let Ok(mut log) = OpenOptions::new().create(true).append(true).open(log_path)
                    {
                        let _ = writeln!(log, "invalid length line: {}", len_line.trim());
                    }
                    continue;
                }
            };
            let mut chunk = vec![0u8; len];
            if len > 0 {
                if reader.read_exact(&mut chunk).is_err() {
                    if let Ok(mut log) = OpenOptions::new().create(true).append(true).open(log_path)
                    {
                        let _ = writeln!(log, "failed to read {} bytes", len);
                    }
                    break;
                }
            }
            let text = String::from_utf8_lossy(&chunk).to_string();
            let normalized = normalize_text(&text);
            watch_event_count.fetch_add(1, Ordering::Relaxed);
            if let Some(ref mut log) = log {
                let preview_raw: String = text.chars().take(80).collect();
                let preview_norm: String = normalized.chars().take(80).collect();
                let _ = writeln!(
                    log,
                    "event raw={} norm={} raw_preview={} norm_preview={}",
                    text.len(),
                    normalized.len(),
                    preview_raw,
                    preview_norm
                );
            }
            if normalized.is_empty() {
                if let Some(ref mut log) = log {
                    let _ = writeln!(log, "skip: normalized empty");
                }
                continue;
            }
            if let Ok(mut guard) = dedupe_state.lock() {
                if !guard.should_translate(&normalized) {
                    if let Some(ref mut log) = log {
                        let _ = writeln!(log, "skip: dedupe");
                    }
                    continue;
                }
            }
            translate_req_count.fetch_add(1, Ordering::Relaxed);
            if let Some(ref mut log) = log {
                let preview: String = normalized.chars().take(80).collect();
                let _ = writeln!(log, "sending translate request: {}", preview);
            }
            let request_id = latest_request_id.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = translate_tx.send((request_id, normalized));
        }

        if let Some(ref mut err) = stderr {
            let mut err_buf = [0u8; 512];
            if let Ok(n) = std::io::Read::read(err, &mut err_buf) {
                if n > 0 {
                    if let Some(ref mut log) = log {
                        let _ = writeln!(
                            log,
                            "wl-paste stderr: {}",
                            String::from_utf8_lossy(&err_buf[..n])
                        );
                    }
                }
            }
        }
    });
}

fn enable_runtime_profile(
    label: &Label,
    watch_event_count: Arc<AtomicU64>,
    translate_req_count: Arc<AtomicU64>,
) {
    let log_path = "/tmp/translator-runtime-profile.log";
    let dragging = Arc::new(AtomicBool::new(false));

    let drag = gtk4::GestureDrag::new();
    let dragging_for_begin = Arc::clone(&dragging);
    drag.connect_drag_begin(move |_, _, _| {
        dragging_for_begin.store(true, Ordering::Relaxed);
    });
    let dragging_for_end = Arc::clone(&dragging);
    drag.connect_drag_end(move |_, _, _| {
        dragging_for_end.store(false, Ordering::Relaxed);
    });
    label.add_controller(drag);

    let last_watch = Rc::new(RefCell::new(0u64));
    let last_translate = Rc::new(RefCell::new(0u64));
    let dragging_for_tick = Arc::clone(&dragging);
    glib::timeout_add_local(Duration::from_millis(200), move || {
        let watch_now = watch_event_count.load(Ordering::Relaxed);
        let translate_now = translate_req_count.load(Ordering::Relaxed);
        let mut last_w = last_watch.borrow_mut();
        let mut last_t = last_translate.borrow_mut();
        let dw = watch_now.saturating_sub(*last_w);
        let dt = translate_now.saturating_sub(*last_t);
        *last_w = watch_now;
        *last_t = translate_now;
        if let Ok(mut log) = OpenOptions::new().create(true).append(true).open(log_path) {
            let _ = writeln!(
                log,
                "tick drag={} watch_events={} translate_reqs={}",
                dragging_for_tick.load(Ordering::Relaxed),
                dw,
                dt
            );
        }
        glib::ControlFlow::Continue
    });
}

fn find_wl_paste_path() -> Option<&'static str> {
    // Prefer system path; fallback to common Nix locations.
    if Command::new("wl-paste").arg("--version").output().is_ok() {
        return Some("wl-paste");
    }
    for path in [
        "/run/current-system/sw/bin/wl-paste",
        "/home/han/.nix-profile/bin/wl-paste",
    ] {
        if Command::new(path).arg("--version").output().is_ok() {
            return Some(path);
        }
    }
    None
}

fn titlebar_icon() -> Image {
    const ICON_NAME: &str = "han.translator";
    const ICON_SIZE: i32 = 18;

    // Prefer themed icon after Nix/home-manager install.
    if let Some(display) = gtk4::gdk::Display::default() {
        let theme = gtk4::IconTheme::for_display(&display);
        if theme.has_icon(ICON_NAME) {
            let image = Image::from_icon_name(ICON_NAME);
            image.set_pixel_size(ICON_SIZE);
            return image;
        }
    }

    // Dev fallback: load package asset next to Cargo.toml.
    let asset = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("han.translator.svg");
    let image = Image::from_file(asset);
    image.set_pixel_size(ICON_SIZE);
    image
}

fn load_css() {
    let provider = gtk4::CssProvider::new();
    // Keep styles scoped to app classes only.
    // Do not override global `button`/`label` — that breaks HeaderBar title and
    // window controls under light themes.
    provider.load_from_data(
        r#"
        .translator-window {
            background-color: alpha(@theme_bg_color, 0.95);
        }

        .translator-result {
            font-family: "LXGW WenKai Screen", "LXGW WenKai", sans-serif;
            font-size: 16px;
            color: @theme_fg_color;
            background: transparent;
            border: none;
        }

        .translator-title {
            font-family: "Maple Mono NF", sans-serif;
            font-weight: 700;
            font-size: 14px;
            color: @theme_fg_color;
        }

        .translator-title-icon {
            margin-left: 4px;
            margin-right: 2px;
        }

        .translator-entry {
            background: transparent;
            border: none;
            border-radius: 4px;
            padding: 4px 8px;
            font-size: 14px;
            color: @theme_fg_color;
        }

        .translator-entry:hover,
        .translator-entry:focus {
            background: alpha(@theme_fg_color, 0.08);
        }

        .translator-service {
            background: transparent;
            border: none;
            border-radius: 4px;
            padding: 2px 4px;
            /* Fixed 70px; independent of window size and label text. */
            min-width: 70px;
            max-width: 70px;
            color: @theme_fg_color;
        }

        .translator-service:hover {
            background: alpha(@theme_fg_color, 0.08);
        }

        .translator-service-name {
            font-size: 13px;
            color: @theme_fg_color;
        }

        .translator-service-arrows {
            min-width: 12px;
            /* Pull the two glyphs into a compact stack. */
            margin-top: -2px;
            margin-bottom: -2px;
        }

        .translator-service-arrow {
            font-size: 20px;
            /* Font metrics leave a large gap at 20px; compress vertically. */
            line-height: 0.55;
            padding: 0;
            margin: 0;
            min-height: 0;
            color: alpha(@theme_fg_color, 0.75);
        }

        .translator-service-arrow + .translator-service-arrow {
            margin-top: -5px;
        }

        .translator-copy {
            background: transparent;
            border: none;
            border-radius: 4px;
            padding: 4px 8px;
            font-size: 16px;
            color: alpha(@theme_fg_color, 0.75);
        }

        .translator-copy:hover {
            background: alpha(@theme_fg_color, 0.08);
            color: @theme_fg_color;
        }

        .translator-status-dot {
            font-size: 12px;
            min-width: 14px;
            padding: 0 2px;
        }

        .translator-status-waiting {
            color: #9aa0a6;
        }

        .translator-status-working {
            color: #4a9eff;
        }

        .translator-status-done {
            color: #3dd68c;
        }

        .translator-status-failed {
            color: #f07178;
        }
        "#,
    );

    gtk4::style_context_add_provider_for_display(
        &gtk4::gdk::Display::default().expect("Could not connect to a display."),
        &provider,
        gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}
