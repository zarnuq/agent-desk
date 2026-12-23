//! `agent-desk pane`: a persistent window onto the agent desktop. It embeds the
//! live view (its own RFB client on the private view socket), the agent's
//! status and controls (Take over / Hand back, Stop / Resume, desktop on/off),
//! the activity history the supervisor records, and the session logs.
//!
//! The pane never talks to the host desktop. Input goes to the private desktop
//! only while the supervisor reports manual control (after Take over), and the
//! pane stays connected across take-over, hand-back and desktop restarts.

mod apps;
mod rfb;

use crate::util::runtime;

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, text::LayoutJob, Color32, CornerRadius, EventFilter, FontId, Key, Pos2, Rect, RichText,
    Sense, Stroke, TextFormat, TextureHandle, TextureOptions, Vec2,
};
use serde_json::Value;

// Catppuccin Mocha, Mauve accent.
const CRUST: Color32 = Color32::from_rgb(0x11, 0x11, 0x1b);
const MANTLE: Color32 = Color32::from_rgb(0x18, 0x18, 0x25);
const BASE: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x2e);
const SURFACE0: Color32 = Color32::from_rgb(0x31, 0x32, 0x44);
const SURFACE1: Color32 = Color32::from_rgb(0x45, 0x47, 0x5a);
const OVERLAY0: Color32 = Color32::from_rgb(0x6c, 0x70, 0x86);
const OVERLAY1: Color32 = Color32::from_rgb(0x7f, 0x84, 0x9c);
const SUBTEXT0: Color32 = Color32::from_rgb(0xa6, 0xad, 0xc8);
const TEXT: Color32 = Color32::from_rgb(0xcd, 0xd6, 0xf4);
const MAUVE: Color32 = Color32::from_rgb(0xcb, 0xa6, 0xf7);
const BLUE: Color32 = Color32::from_rgb(0x89, 0xb4, 0xfa);
const GREEN: Color32 = Color32::from_rgb(0xa6, 0xe3, 0xa1);
const PEACH: Color32 = Color32::from_rgb(0xfa, 0xb3, 0x87);
const RED: Color32 = Color32::from_rgb(0xf3, 0x8b, 0xa8);

const BUTTON_LEFT: u8 = 1;
const BUTTON_MIDDLE: u8 = 2;
const BUTTON_RIGHT: u8 = 4;
const SHIFT_L: u32 = 0xffe1;
const CONTROL_L: u32 = 0xffe3;
const ALT_L: u32 = 0xffe9;
/// The agent counts as working while its last action is this recent.
const WORKING_FOR: f64 = 5.0;

fn agent_desk_command() -> PathBuf {
    crate::util::exe()
}

/// One pane per runtime: the supervisor's `view` checks this lock before launching one.
fn single_instance(root: &Path) -> Option<File> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(root).ok()?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(root.join("pane.lock"))
        .ok()?;
    // `pane_running` probes with a brief shared lock; retry past that window.
    for _ in 0..20 {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Some(file);
        }
        thread::sleep(Duration::from_millis(50));
    }
    None
}

fn local_time(epoch: f64) -> String {
    let secs = epoch as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return String::new();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

fn now_epoch() -> f64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// The last `max` bytes of a file, from the first full line.
fn tail(path: &Path, max: u64) -> String {
    let Ok(mut file) = File::open(path) else { return String::new() };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0 {
        if let Some(i) = text.find('\n') {
            text.drain(..=i);
        }
    }
    text
}

struct Activity {
    t: f64,
    who: String,
    text: String,
    by: Option<String>,
    error: Option<String>,
}

/// Fire-and-forget `note` requests: the supervisor serializes commands, so a
/// long agent command must not stall the UI.
fn note_worker(root: PathBuf) -> mpsc::Sender<String> {
    let (tx, rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        for text in rx {
            let _ = (|| -> std::io::Result<()> {
                let mut sock = UnixStream::connect(root.join("control.sock"))?;
                sock.set_read_timeout(Some(Duration::from_secs(70)))?;
                sock.set_write_timeout(Some(Duration::from_secs(5)))?;
                let msg = serde_json::json!({"command": "note", "args": [text], "claim": null});
                sock.write_all(format!("{msg}\n").as_bytes())?;
                let mut line = String::new();
                BufReader::new(sock).read_line(&mut line)?;
                Ok(())
            })();
        }
    });
    tx
}

struct App {
    root: PathBuf,
    /// When Hand back was clicked: the supervisor answers `resume` before it rewrites
    /// status.json, so a poll in between still says manual and would hand control back.
    handed_back: Option<Instant>,
    vnc: Arc<rfb::Shared>,
    texture: Option<TextureHandle>,
    status: Value,
    desk_running: bool,
    next_poll: Instant,
    activity: Vec<Activity>,
    activity_stamp: Option<(u64, SystemTime)>,
    show_history: bool,
    run_text: String,
    /// The Apps menu: .desktop entries, read when the menu opens.
    apps: Vec<apps::DesktopApp>,
    app_filter: String,
    /// Windows whose close was asked, dimmed until they leave the list (or 5 s pass).
    closing: HashMap<i64, Instant>,
    show_logs: bool,
    log_name: String,
    log_text: String,
    next_log_poll: Instant,
    busy: Arc<AtomicBool>,
    action_error: Arc<Mutex<Option<String>>>,
    notes: mpsc::Sender<String>,
    last_note: Option<(String, Instant)>,
    // Input state under manual control.
    manual: bool,
    sent_pos: Option<(u16, u16)>,
    sent_mask: u8,
    captured: bool,
    scroll_acc: Vec2,
    /// Keysym sent for each pressed key, so its release matches whatever modifiers are up then.
    held_keys: HashMap<Key, u32>,
    held_mods: [bool; 3],
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        style(&cc.egui_ctx);
        let root = runtime();
        let vnc = rfb::Shared::new();
        rfb::spawn(root.join("view.vnc"), vnc.clone(), cc.egui_ctx.clone());
        let notes = note_worker(root.clone());
        Self {
            root,
            vnc,
            texture: None,
            status: Value::Null,
            desk_running: false,
            next_poll: Instant::now(),
            activity: Vec::new(),
            activity_stamp: None,
            show_history: true,
            run_text: String::new(),
            apps: Vec::new(),
            app_filter: String::new(),
            closing: HashMap::new(),
            show_logs: false,
            log_name: "supervisor.log".into(),
            log_text: String::new(),
            next_log_poll: Instant::now(),
            busy: Arc::new(AtomicBool::new(false)),
            action_error: Arc::new(Mutex::new(None)),
            notes,
            last_note: None,
            manual: false,
            sent_pos: None,
            sent_mask: 0,
            captured: false,
            scroll_acc: Vec2::ZERO,
            held_keys: HashMap::new(),
            held_mods: [false; 3],
            handed_back: None,
        }
    }

    fn poll(&mut self) {
        if Instant::now() < self.next_poll {
            return;
        }
        self.next_poll = Instant::now() + Duration::from_millis(500);
        self.status = fs::read_to_string(self.root.join("status.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        // status.json and control.sock outlive a killed supervisor; its PID does not.
        let supervisor_alive = fs::read_to_string(self.root.join("supervisor.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["pid"].as_i64())
            .is_some_and(|pid| unsafe { libc::kill(pid as libc::pid_t, 0) } == 0);
        self.desk_running = self.status["running"].as_bool() == Some(true) && supervisor_alive;
        let reported = self.desk_running && self.status["manual"].as_bool() == Some(true);
        let failed = self.action_error.lock().unwrap().is_some();
        let (manual, keep) = effective_manual(reported, self.handed_back.map(|at| at.elapsed()), failed);
        if !keep {
            self.handed_back = None;
        }
        if manual != self.manual {
            if !manual {
                self.release_input();
            }
            self.manual = manual;
        }

        let path = self.root.join("activity.jsonl");
        let stamp = fs::metadata(&path).ok().map(|m| (m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
        if stamp != self.activity_stamp {
            self.activity_stamp = stamp;
            self.activity = tail(&path, 256 * 1024)
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .map(|v| Activity {
                    t: v["t"].as_f64().unwrap_or(0.0),
                    who: v["who"].as_str().unwrap_or("agent").to_owned(),
                    text: v["text"].as_str().unwrap_or("").to_owned(),
                    by: v["by"].as_str().map(str::to_owned),
                    error: v["error"].as_str().map(str::to_owned),
                })
                .collect();
            let excess = self.activity.len().saturating_sub(500);
            self.activity.drain(..excess);
        }
    }

    /// `agent-desk ARGS` in the background. `as_user`: the runner's own run/close/focus.
    fn run_action<S: AsRef<str>>(&self, ctx: &egui::Context, args: &[S], as_user: bool) {
        let args: Vec<String> = args.iter().map(|a| a.as_ref().to_owned()).collect();
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        *self.action_error.lock().unwrap() = None;
        let (busy, error, ctx) = (self.busy.clone(), self.action_error.clone(), ctx.clone());
        let cmd = agent_desk_command();
        let root = self.root.clone();
        thread::spawn(move || {
            let mut command = Command::new(&cmd);
            command.args(&args).env("AGENT_DESK_RUNTIME", &root).env_remove("AGENT_DESK_CLAIM");
            if as_user {
                command.env("AGENT_DESK_AS_USER", "1");
            } else {
                command.env_remove("AGENT_DESK_AS_USER");
            }
            let out = command.output();
            let message = match out {
                Ok(o) if o.status.success() => None,
                Ok(o) => Some(String::from_utf8_lossy(&o.stderr).trim().to_owned()),
                Err(e) => Some(format!("{}: {e}", cmd.display())),
            };
            *error.lock().unwrap() = message;
            busy.store(false, Ordering::SeqCst);
            ctx.request_repaint();
        });
    }

    /// Take over, or Hand back when the person already has control.
    fn toggle_control(&mut self, ctx: &egui::Context) {
        if self.manual {
            self.release_input(); // also lets go of the Ctrl+Alt the chord held
            self.manual = false; // stop forwarding now, not at the next status poll
            self.handed_back = Some(Instant::now());
            self.run_action(ctx, &["resume"], false);
        } else {
            self.run_action(ctx, &["view", "--control", "--no-open"], false);
        }
    }

    fn note(&mut self, text: &str, every: Duration) {
        if let Some((last, at)) = &self.last_note {
            if last == text && at.elapsed() < every {
                return;
            }
        }
        self.last_note = Some((text.to_owned(), Instant::now()));
        let _ = self.notes.send(text.to_owned());
    }

    fn agent_name(&self) -> String {
        self.status["claim"]["name"].as_str().map(str::to_owned).unwrap_or_else(|| "Claude".into())
    }

    fn headline(&self) -> (String, Color32) {
        if !self.desk_running {
            return ("Agent desktop is off".into(), OVERLAY1);
        }
        if self.manual {
            return ("You have control".into(), MAUVE);
        }
        if self.status["paused"].as_bool() == Some(true) {
            return (format!("{} is stopped", self.agent_name()), PEACH);
        }
        let last = self.activity.iter().rev().find(|a| a.who == "agent");
        match last {
            Some(a) if now_epoch() - a.t < WORKING_FOR => {
                let who = clip(&a.by.clone().unwrap_or_else(|| self.agent_name()), 24);
                (format!("{who} is working \u{b7} {}", clip(&a.text, 60)), GREEN)
            }
            Some(a) => (format!("{} is idle \u{b7} {}: {}", self.agent_name(), ago(now_epoch() - a.t), clip(&a.text, 48)), TEXT),
            None => (format!("{} is idle", self.agent_name()), TEXT),
        }
    }

    /// The agent's last action in full, for the headline's hover text.
    fn last_action(&self) -> Option<String> {
        self.activity.iter().rev().find(|a| a.who == "agent").map(|a| a.text.clone())
    }

    // ---- input forwarding (manual control only) ----

    fn release_input(&mut self) {
        for (_, sym) in std::mem::take(&mut self.held_keys) {
            self.vnc.key(false, sym);
        }
        for (held, sym) in self.held_mods.iter_mut().zip([SHIFT_L, CONTROL_L, ALT_L]) {
            if *held {
                self.vnc.key(false, sym);
                *held = false;
            }
        }
        if self.sent_mask != 0 {
            let (x, y) = self.sent_pos.unwrap_or((0, 0));
            self.vnc.pointer(0, x, y);
            self.sent_mask = 0;
        }
        self.captured = false;
    }

    fn sync_mods(&mut self, m: egui::Modifiers) {
        for (i, (want, sym)) in [(m.shift, SHIFT_L), (m.ctrl, CONTROL_L), (m.alt, ALT_L)].into_iter().enumerate() {
            if self.held_mods[i] != want {
                self.vnc.key(want, sym);
                self.held_mods[i] = want;
            }
        }
    }

    fn forward_input(&mut self, ctx: &egui::Context, rect: Rect, fb: [usize; 2], scale: f32, keys: bool) {
        let (events, hover, modifiers, focused) =
            ctx.input(|i| (i.events.clone(), i.pointer.latest_pos(), i.modifiers, i.focused));
        if !focused {
            self.release_input();
            return;
        }
        let to_fb = |p: Pos2| -> (u16, u16) {
            let x = ((p.x - rect.min.x) / scale).clamp(0.0, fb[0] as f32 - 1.0);
            let y = ((p.y - rect.min.y) / scale).clamp(0.0, fb[1] as f32 - 1.0);
            (x as u16, y as u16)
        };
        let inside = hover.is_some_and(|p| rect.contains(p));

        // Pointer, replayed event by event so a press and release in one frame (a tap)
        // still clicks. A press that starts on the view is captured until all buttons
        // are up, so a drag may leave the view; presses on the toolbar never reach it.
        for event in &events {
            match *event {
                egui::Event::PointerMoved(p) if rect.contains(p) || self.captured => {
                    let pos = to_fb(p);
                    if Some(pos) != self.sent_pos {
                        self.vnc.pointer(self.sent_mask, pos.0, pos.1);
                        self.sent_pos = Some(pos);
                    }
                }
                egui::Event::PointerButton { pos, button, pressed, .. } => {
                    let bit = match button {
                        egui::PointerButton::Primary => BUTTON_LEFT,
                        egui::PointerButton::Middle => BUTTON_MIDDLE,
                        egui::PointerButton::Secondary => BUTTON_RIGHT,
                        _ => continue,
                    };
                    if pressed && (rect.contains(pos) || self.captured) {
                        if !self.captured {
                            self.note("clicked", Duration::from_millis(1500));
                        }
                        self.captured = true;
                        self.sent_mask |= bit;
                    } else if !pressed && self.sent_mask & bit != 0 {
                        self.sent_mask &= !bit;
                    } else {
                        continue;
                    }
                    let at = to_fb(pos);
                    self.vnc.pointer(self.sent_mask, at.0, at.1);
                    self.sent_pos = Some(at);
                    if self.sent_mask == 0 {
                        self.captured = false;
                    }
                }
                _ => {}
            }
        }

        let mut typed = false;
        let debug = std::env::var_os("AGENT_DESK_PANE_DEBUG").is_some();
        let mut unicode = String::new();
        for (i, event) in events.iter().cloned().enumerate() {
            if debug && !matches!(event, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_)) {
                eprintln!("{event:?}");
            }
            if !unicode.is_empty() && !matches!(event, egui::Event::Text(_)) {
                self.type_unicode(&std::mem::take(&mut unicode));
            }
            if !keys && matches!(event, egui::Event::Text(_) | egui::Event::Key { .. }) {
                continue; // typing into the runner field, not the desktop
            }
            match event {
                egui::Event::MouseWheel { unit, delta, .. } if inside => {
                    let per_notch = match unit {
                        egui::MouseWheelUnit::Point => 50.0,
                        egui::MouseWheelUnit::Line => 1.0,
                        egui::MouseWheelUnit::Page => 0.1,
                    };
                    self.scroll_acc += delta / per_notch;
                    let (x, y) = self.sent_pos.unwrap_or((0, 0));
                    // egui: positive y scrolls up, positive x scrolls left.
                    while self.scroll_acc.y.abs() >= 1.0 || self.scroll_acc.x.abs() >= 1.0 {
                        let button = if self.scroll_acc.y >= 1.0 {
                            self.scroll_acc.y -= 1.0;
                            8
                        } else if self.scroll_acc.y <= -1.0 {
                            self.scroll_acc.y += 1.0;
                            16
                        } else if self.scroll_acc.x >= 1.0 {
                            self.scroll_acc.x -= 1.0;
                            32
                        } else {
                            self.scroll_acc.x += 1.0;
                            64
                        };
                        self.vnc.pointer(self.sent_mask | button, x, y);
                        self.vnc.pointer(self.sent_mask, x, y);
                    }
                }
                egui::Event::Text(text) => {
                    // Ctrl/Alt chords arrive as Key events instead (winit still sends Alt text).
                    if modifiers.ctrl || modifiers.alt {
                        continue;
                    }
                    for ch in text.chars() {
                        // WayVNC maps keysyms through its US keymap and drops the rest;
                        // anything else goes through wtype's generated keymap instead.
                        if ch.is_ascii_graphic() || ch == ' ' {
                            if !unicode.is_empty() {
                                self.type_unicode(&std::mem::take(&mut unicode));
                            }
                            let sym = char_keysym(ch);
                            self.vnc.key(true, sym);
                            self.vnc.key(false, sym);
                        } else {
                            unicode.push(ch);
                        }
                    }
                    typed = true;
                }
                egui::Event::Key { key, pressed, modifiers: m, .. } => {
                    self.sync_mods(m);
                    if !pressed {
                        if let Some(sym) = self.held_keys.remove(&key) {
                            self.vnc.key(false, sym);
                        }
                        continue;
                    }
                    let Some(sym) = key_keysym(key, m) else { continue };
                    // egui reports a key it can't name by its physical key (Tab, Enter…)
                    // and still sends its text; a real Tab/Enter/arrow carries no text.
                    if !(m.ctrl || m.alt) && matches!(events.get(i + 1), Some(egui::Event::Text(_))) {
                        continue;
                    }
                    if let Some(old) = self.held_keys.insert(key, sym) {
                        if old != sym {
                            self.vnc.key(false, old); // auto-repeat after a modifier change
                        }
                    }
                    self.vnc.key(true, sym);
                    typed = true;
                }
                egui::Event::WindowFocused(false) => self.release_input(),
                _ => {}
            }
        }
        if !unicode.is_empty() {
            self.type_unicode(&unicode);
        }
        if keys {
            self.sync_mods(modifiers);
        } else if !self.held_keys.is_empty() || self.held_mods.iter().any(|&m| m) {
            // focus moved to the runner field: let go of anything held in the desktop
            for (_, sym) in std::mem::take(&mut self.held_keys) {
                self.vnc.key(false, sym);
            }
            self.sync_mods(egui::Modifiers::NONE);
        }
        if typed {
            self.note("typed", Duration::from_secs(5));
        }
    }

    /// Literal text on the private display through wtype, as `agent-desk type` does.
    fn type_unicode(&self, text: &str) {
        let Ok(env) = fs::read_to_string(self.root.join("environment.json")) else { return };
        let Ok(env) = serde_json::from_str::<Value>(&env) else { return };
        let (Some(display), Some(runtime)) = (env["WAYLAND_DISPLAY"].as_str(), env["XDG_RUNTIME_DIR"].as_str()) else {
            return;
        };
        let _ = Command::new("wtype")
            .args(["-d", "2", "--", text])
            .env("WAYLAND_DISPLAY", display)
            .env("XDG_RUNTIME_DIR", runtime)
            .status();
    }

    // ---- UI pieces ----

    fn upload_frame(&mut self, ctx: &egui::Context) -> Option<[usize; 2]> {
        let mut frame = self.vnc.frame.lock().unwrap();
        if !frame.connected || frame.width == 0 {
            return None;
        }
        let size = [frame.width, frame.height];
        if frame.resized || self.texture.is_none() {
            let image = egui::ColorImage::new(size, frame.pixels.clone());
            match &mut self.texture {
                Some(tex) => tex.set(image, TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("agent-desktop", image, TextureOptions::LINEAR)),
            }
            frame.resized = false;
            frame.dirty = None;
        } else if let Some([x0, y0, x1, y1]) = frame.dirty.take() {
            let (w, h) = (x1 - x0, y1 - y0);
            if w > 0 && h > 0 {
                let mut pixels = Vec::with_capacity(w * h);
                for row in y0..y1 {
                    pixels.extend_from_slice(&frame.pixels[row * size[0] + x0..row * size[0] + x1]);
                }
                if let Some(tex) = &mut self.texture {
                    tex.set_partial([x0, y0], egui::ColorImage::new([w, h], pixels), TextureOptions::LINEAR);
                }
            }
        }
        Some(size)
    }

    fn view(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let avail = ui.available_rect_before_wrap();
        let Some(fb) = self.upload_frame(&ctx) else {
            let error = self.vnc.frame.lock().unwrap().error.clone();
            let text = if !self.desk_running {
                "The agent desktop is off. Turn it on with the switch above, or run agent-desk start.".to_owned()
            } else {
                match error {
                    Some(e) => format!("Connecting to the agent desktop… ({e})"),
                    None => "Connecting to the agent desktop…".to_owned(),
                }
            };
            ui.painter().text(avail.center(), egui::Align2::CENTER_CENTER, text, FontId::proportional(15.0), OVERLAY1);
            self.release_input();
            return;
        };
        let scale = (avail.width() / fb[0] as f32).min(avail.height() / fb[1] as f32).max(0.01);
        let rect = Rect::from_center_size(avail.center(), Vec2::new(fb[0] as f32, fb[1] as f32) * scale);
        let response = ui.allocate_rect(rect, Sense::click_and_drag());
        if let Some(tex) = &self.texture {
            ui.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        }
        if self.manual {
            ui.painter().rect_stroke(rect.expand(1.0), CornerRadius::ZERO, Stroke::new(2.0, MAUVE), egui::StrokeKind::Outside);
            // Keyboard focus goes to the view when it is pressed or nothing else holds it
            // (the runner field keeps its keys), Tab, arrows and Escape included.
            let pressed = response.is_pointer_button_down_on();
            ctx.memory_mut(|m| {
                if pressed || m.focused().is_none() {
                    m.request_focus(response.id);
                }
                if m.has_focus(response.id) {
                    m.set_focus_lock_filter(
                        response.id,
                        EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                    );
                }
            });
            let keys = ctx.memory(|m| m.has_focus(response.id)) || pressed;
            if response.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::None); // the desktop draws its own cursor
            }
            self.forward_input(&ctx, rect, fb, scale, keys);
        }
    }

    fn history(&self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(RichText::new("What the agent did").strong().size(15.0));
        ui.add_space(6.0);
        if self.activity.is_empty() {
            ui.label(RichText::new("Nothing yet.").color(OVERLAY1));
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let font = FontId::proportional(13.5);
            for a in self.activity.iter().rev() {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(local_time(a.t)).monospace().color(OVERLAY1));
                    let mut job = LayoutJob::default();
                    let fmt = |color| TextFormat { font_id: font.clone(), color, ..Default::default() };
                    match a.who.as_str() {
                        "you" => {
                            job.append("You ", 0.0, fmt(BLUE));
                            job.append(&a.text, 0.0, fmt(TEXT));
                        }
                        "system" => job.append(&a.text, 0.0, fmt(OVERLAY1)),
                        _ => job.append(&a.text, 0.0, fmt(TEXT)),
                    }
                    if let Some(e) = &a.error {
                        job.append(&format!("  refused: {e}"), 0.0, fmt(RED));
                    }
                    job.wrap.max_width = ui.available_width();
                    let label = ui.add(egui::Label::new(job).wrap());
                    if let Some(by) = &a.by {
                        label.on_hover_text(format!("by {by}"));
                    }
                });
                ui.add_space(2.0);
            }
        });
    }

    fn logs(&mut self, ui: &mut egui::Ui) {
        let mut names: Vec<String> = fs::read_dir(&self.root)
            .map(|dir| {
                dir.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.ends_with(".log"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        let before = self.log_name.clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Log").strong());
            egui::ComboBox::from_id_salt("log-file").selected_text(&self.log_name).show_ui(ui, |ui| {
                for name in &names {
                    ui.selectable_value(&mut self.log_name, name.clone(), name);
                }
            });
            ui.label(RichText::new(self.root.join(&self.log_name).display().to_string()).color(OVERLAY0).small());
        });
        if before != self.log_name || Instant::now() >= self.next_log_poll {
            self.log_text = tail(&self.root.join(&self.log_name), 64 * 1024);
            self.next_log_poll = Instant::now() + Duration::from_secs(1);
        }
        egui::ScrollArea::both().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            ui.label(RichText::new(if self.log_text.is_empty() { "(empty)" } else { &self.log_text }).monospace().color(SUBTEXT0));
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        ctx.request_repaint_after(Duration::from_millis(500));
        let busy = self.busy.load(Ordering::SeqCst);
        let paused = self.status["paused"].as_bool() == Some(true);
        // Consumed before the view forwards input, so the chord never reaches the desktop.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::ALT, Key::Space)) && self.desk_running && !busy {
            self.toggle_control(&ctx);
        }

        egui::Panel::top("title").frame(egui::Frame::new().fill(MANTLE).inner_margin(egui::Margin::symmetric(12, 8))).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Agent desk").strong().size(16.0).color(TEXT));
                ui.add_space(12.0);
                // One chip per window: click focuses it, × asks it to close (terminals
                // and other apps with no close button of their own).
                let windows: Vec<(i64, String, bool)> = self.status["windows"]
                    .as_array()
                    .map(|ws| {
                        ws.iter()
                            .filter_map(|w| {
                                let title = w["title"].as_str().filter(|t| !t.is_empty()).or(w["appId"].as_str()).unwrap_or("window");
                                Some((w["id"].as_i64()?, title.chars().take(28).collect(), w["focused"].as_bool() == Some(true)))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let live = self.desk_running && !busy;
                self.closing.retain(|id, at| at.elapsed() < Duration::from_secs(5) && windows.iter().any(|w| w.0 == *id));
                for (id, title, focused) in windows.into_iter().take(10) {
                    let closing = self.closing.contains_key(&id);
                    egui::Frame::new().fill(SURFACE0).inner_margin(egui::Margin::symmetric(6, 2)).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let color = if closing { OVERLAY0 } else if focused { MAUVE } else { SUBTEXT0 };
                        let label = egui::Button::new(RichText::new(if closing { format!("{title} (closing…)") } else { title }).color(color)).frame(false);
                        if ui.add_enabled(live, label).on_hover_text("Focus this window").clicked() {
                            self.run_action(&ctx, &["focus".to_owned(), id.to_string()], true);
                        }
                        let close = egui::Button::new(RichText::new("\u{d7}").color(OVERLAY1)).frame(false);
                        if ui.add_enabled(live && !closing, close).on_hover_text("Close this window").clicked() {
                            self.closing.insert(id, Instant::now());
                            self.run_action(&ctx, &["close".to_owned(), id.to_string()], true);
                        }
                    });
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let on = self.desk_running;
                    let toggle = ui.add_enabled(!busy, Toggle(on)).on_hover_text(if on { "Stop the agent desktop" } else { "Start the agent desktop" });
                    if toggle.clicked() {
                        self.run_action(&ctx, if on { &["stop"] } else { &["start"] }, false);
                    }
                    ui.label(RichText::new(if on { "Agent desktop on" } else { "Agent desktop off" }).color(TEXT));
                    if busy {
                        ui.spinner();
                    }
                });
            });
        });

        egui::Panel::top("toolbar").frame(egui::Frame::new().fill(BASE).inner_margin(egui::Margin::symmetric(12, 8))).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (headline, color) = self.headline();
                let label = ui.label(RichText::new(headline).strong().size(15.0).color(color));
                if let Some(full) = self.last_action() {
                    label.on_hover_text(full);
                }
                ui.add_space(12.0);
                let field = ui.add_enabled(
                    self.desk_running,
                    egui::TextEdit::singleline(&mut self.run_text).hint_text("Run in agent desktop, e.g. kitty").desired_width(240.0),
                );
                let submit = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let run = ui.add_enabled(self.desk_running && !busy && !self.run_text.trim().is_empty(), egui::Button::new("Run"));
                if (submit || run.clicked()) && !self.run_text.trim().is_empty() && !busy {
                    let line = std::mem::take(&mut self.run_text);
                    self.run_action(&ctx, &["run", "--", "sh", "-c", line.trim()], true);
                }
                // Installed apps by name, from their .desktop entries; picking one runs
                // its Exec the same way the field does.
                let menu = ui.add_enabled_ui(self.desk_running && !busy, |ui| {
                    ui.menu_button("Apps…", |ui| {
                        if self.apps.is_empty() {
                            self.apps = apps::load();
                        }
                        let filter = ui.add(egui::TextEdit::singleline(&mut self.app_filter).hint_text("Filter").desired_width(260.0));
                        filter.request_focus();
                        // Name matches before command-only ones ("kitty" lists kitty before btop's `kitty -e`).
                        let q = self.app_filter.trim().to_lowercase();
                        let mut shown: Vec<apps::DesktopApp> =
                            self.apps.iter().filter(|a| apps::matches(a, &self.app_filter)).cloned().collect();
                        shown.sort_by_key(|a| !a.name.to_lowercase().contains(&q));
                        // The filter holds focus while the menu is open, so Enter is meant for it.
                        let enter = ui.input(|i| i.key_pressed(Key::Enter));
                        let mut chosen = if enter { shown.first().cloned() } else { None };
                        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                            if shown.is_empty() {
                                ui.label(RichText::new("no matching apps").color(OVERLAY0));
                            }
                            for app in &shown {
                                let hover = if app.comment.is_empty() { app.command.clone() } else { format!("{}\n{}", app.comment, app.command) };
                                if ui.add(egui::Button::new(&app.name).frame(false)).on_hover_text(hover).clicked() {
                                    chosen = Some(app.clone());
                                }
                            }
                        });
                        if let Some(app) = chosen {
                            self.run_action(&ctx, &["run", "--", "sh", "-c", app.command.as_str()], true);
                            self.app_filter.clear();
                            ui.close();
                        }
                    })
                });
                if menu.inner.response.clicked() {
                    self.apps.clear(); // re-read on every open: new installs show up
                }
                if let Some(e) = self.action_error.lock().unwrap().clone() {
                    ui.label(RichText::new(e).color(RED));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let live = self.desk_running && !busy;
                    if self.manual {
                        let hand_back = egui::Button::new(RichText::new("Hand back").color(BASE).strong()).fill(MAUVE);
                        if ui.add_enabled(live, hand_back).on_hover_text("Stop sending your input and resume the agent (Ctrl+Alt+Space)").clicked() {
                            self.toggle_control(&ctx);
                        }
                    } else {
                        let take = egui::Button::new(RichText::new("Take over").color(BASE).strong()).fill(MAUVE);
                        if ui.add_enabled(live, take).on_hover_text("Pause the agent and use the desktop yourself (Ctrl+Alt+Space)").clicked() {
                            self.toggle_control(&ctx);
                        }
                    }
                    if paused && !self.manual {
                        if ui.add_enabled(live, egui::Button::new("Resume agent")).clicked() {
                            self.run_action(&ctx, &["resume"], false);
                        }
                    } else if ui
                        .add_enabled(live && !self.manual, egui::Button::new("Stop agent"))
                        .on_hover_text("Refuse the agent's input until you resume it")
                        .clicked()
                    {
                        self.run_action(&ctx, &["pause"], false);
                    }
                    ui.toggle_value(&mut self.show_logs, "Logs");
                    ui.toggle_value(&mut self.show_history, "History");
                });
            });
        });

        if self.show_history {
            egui::Panel::right("history")
                .resizable(true)
                .default_size(330.0)
                .min_size(280.0)
                .frame(egui::Frame::new().fill(MANTLE).inner_margin(egui::Margin::symmetric(14, 8)))
                .show(ui, |ui| self.history(ui));
        }
        if self.show_logs {
            egui::Panel::bottom("logs")
                .resizable(true)
                .default_size(220.0)
                .frame(egui::Frame::new().fill(CRUST).inner_margin(egui::Margin::symmetric(12, 8)))
                .show(ui, |ui| self.logs(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(CRUST).inner_margin(egui::Margin::same(8)))
            .show(ui, |ui| self.view(ui));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.release_input();
    }
}

/// A flat on/off switch (no rounding, like the rest of the desktop).
struct Toggle(bool);

impl egui::Widget for Toggle {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(Vec2::new(38.0, 20.0), Sense::click());
        if ui.is_rect_visible(rect) {
            let t = ui.ctx().animate_bool(response.id, self.0);
            let track = if self.0 { MAUVE } else { SURFACE1 };
            ui.painter().rect_filled(rect, CornerRadius::ZERO, if response.hovered() { track.gamma_multiply(1.1) } else { track });
            let knob = Rect::from_min_size(
                Pos2::new(egui::lerp((rect.left() + 3.0)..=(rect.right() - 17.0), t), rect.top() + 3.0),
                Vec2::splat(14.0),
            );
            ui.painter().rect_filled(knob, CornerRadius::ZERO, if self.0 { BASE } else { TEXT });
        }
        response
    }
}

/// Only printable ASCII reaches here, whose keysyms equal their code points.
fn char_keysym(ch: char) -> u32 {
    ch as u32
}

/// The US Shift level of a chord's key, as agent-desk's SHIFTED: Ctrl+Shift+1 sends `!`.
fn shifted(c: char) -> char {
    const BASE: &str = "1234567890-=[]\\;'`,./";
    const UP: &str = "!@#$%^&*()_+{}|:\"~<>?";
    match BASE.chars().position(|b| b == c) {
        Some(i) => UP.chars().nth(i).unwrap_or(c),
        None => c.to_ascii_uppercase(),
    }
}

/// Keys egui does not deliver as text, plus character keys of Ctrl/Alt chords.
fn key_keysym(key: Key, m: egui::Modifiers) -> Option<u32> {
    Some(match key {
        Key::Escape => 0xff1b,
        // WayVNC rewrites modifiers to the keysym's level, so Shift+Tab must be ISO_Left_Tab.
        Key::Tab if m.shift => 0xfe20,
        Key::Tab => 0xff09,
        Key::Backspace => 0xff08,
        Key::Enter => 0xff0d,
        Key::Insert => 0xff63,
        Key::Delete => 0xffff,
        Key::Home => 0xff50,
        Key::End => 0xff57,
        Key::PageUp => 0xff55,
        Key::PageDown => 0xff56,
        Key::ArrowLeft => 0xff51,
        Key::ArrowUp => 0xff52,
        Key::ArrowRight => 0xff53,
        Key::ArrowDown => 0xff54,
        Key::F1 => 0xffbe,
        Key::F2 => 0xffbf,
        Key::F3 => 0xffc0,
        Key::F4 => 0xffc1,
        Key::F5 => 0xffc2,
        Key::F6 => 0xffc3,
        Key::F7 => 0xffc4,
        Key::F8 => 0xffc5,
        Key::F9 => 0xffc6,
        Key::F10 => 0xffc7,
        Key::F11 => 0xffc8,
        Key::F12 => 0xffc9,
        _ if !(m.ctrl || m.alt) => return None, // plain character keys arrive as Text
        Key::Space => 0x20,
        _ => {
            let mut chars = key.symbol_or_name().chars();
            let (Some(c), None) = (chars.next(), chars.next()) else { return None };
            // Level-matched keysym, as agent-desk `key` does: Ctrl+Shift+z sends Z.
            let c = if m.shift { shifted(c.to_ascii_lowercase()) } else { c.to_ascii_lowercase() };
            if !c.is_ascii_graphic() {
                return None;
            }
            char_keysym(c)
        }
    })
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BASE;
    v.window_fill = BASE;
    v.extreme_bg_color = CRUST;
    v.faint_bg_color = SURFACE0;
    v.text_edit_bg_color = Some(MANTLE);
    v.hyperlink_color = BLUE;
    v.warn_fg_color = PEACH;
    v.error_fg_color = RED;
    v.window_corner_radius = CornerRadius::ZERO;
    v.menu_corner_radius = CornerRadius::ZERO;
    v.window_stroke = Stroke::new(1.0, SURFACE1);
    v.selection.bg_fill = SURFACE1;
    v.selection.stroke = Stroke::new(1.0, MAUVE);
    for (w, fill, stroke) in [
        (&mut v.widgets.noninteractive, BASE, SURFACE1),
        (&mut v.widgets.inactive, SURFACE0, SURFACE0),
        (&mut v.widgets.hovered, SURFACE1, SURFACE1),
        (&mut v.widgets.active, SURFACE1, MAUVE),
        (&mut v.widgets.open, SURFACE0, MAUVE),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0, stroke);
        w.fg_stroke = Stroke::new(1.0, TEXT);
        w.corner_radius = CornerRadius::ZERO;
        w.expansion = 0.0;
    }
    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = Vec2::new(12.0, 6.0);
        s.spacing.item_spacing = Vec2::new(8.0, 6.0);
    });
    // Ctrl+plus/minus belong to the desktop under manual control, not egui's zoom.
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
}

pub fn run() -> anyhow::Result<()> {
    let root = runtime();
    let Some(_lock) = single_instance(&root) else {
        eprintln!("agent-desk pane: already open for {}", root.display());
        return Ok(());
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Agent desk")
            .with_decorations(false) // Reach tiles it; winit's fallback titlebar is noise
            .with_app_id("agent-desk-pane")
            .with_inner_size([1280.0, 860.0])
            .with_min_inner_size([640.0, 420.0]),
        // Ctrl+C/X/V must reach the desktop as keys, not become host clipboard events.
        clipboard_shortcuts: false,
        ..Default::default()
    };
    eframe::run_native("Agent desk", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// At most `max` characters, with an ellipsis when cut (on a char boundary).
fn clip(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    one_line.chars().take(max.saturating_sub(1)).collect::<String>() + "\u{2026}"
}

/// "just now", "45s ago", "3m ago", "2h ago", "4d ago" (a clock that ran back counts as just now).
fn ago(secs: f64) -> String {
    match secs.max(0.0) as u64 {
        s if s < 10 => "just now".into(),
        s if s < 60 => format!("{s}s ago"),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86400),
    }
}

/// Whether the person has control, from what status.json reports and how long
/// ago they clicked Hand back (if they did): a stale "manual" is ignored for up
/// to 3 s after Hand back unless the resume failed. Returns the state and
/// whether to keep remembering the click.
fn effective_manual(reported: bool, since_hand_back: Option<Duration>, failed: bool) -> (bool, bool) {
    match since_hand_back {
        Some(t) if reported && !failed && t < Duration::from_secs(3) => (false, true),
        _ => (reported, false),
    }
}

#[cfg(test)]
mod tests {
    use super::{ago, clip, effective_manual};
    use std::time::Duration;

    #[test]
    fn headline_text_helpers() {
        assert_eq!(clip("Typed  \"hi\"\nthere", 60), "Typed \"hi\" there");
        assert_eq!(clip("\u{e9}".repeat(70).as_str(), 10).chars().count(), 10);
        assert!(clip(&"x".repeat(70), 10).ends_with('\u{2026}'));
        assert_eq!(ago(-5.0), "just now");
        assert_eq!(ago(45.0), "45s ago");
        assert_eq!(ago(200.0), "3m ago");
        assert_eq!(ago(7300.0), "2h ago");
        assert_eq!(ago(200000.0), "2d ago");
    }

    #[test]
    fn hand_back_outlasts_a_stale_status() {
        let ms = Duration::from_millis;
        assert_eq!(effective_manual(true, Some(ms(200)), false), (false, true), "stale manual ignored");
        assert_eq!(effective_manual(false, Some(ms(200)), false), (false, false), "status caught up");
        assert_eq!(effective_manual(true, Some(ms(3500)), false), (true, false), "a manual that persists wins");
        assert_eq!(effective_manual(true, Some(ms(200)), true), (true, false), "a failed resume doesn't lie");
        assert_eq!(effective_manual(true, None, false), (true, false), "take over by status");
    }
}
