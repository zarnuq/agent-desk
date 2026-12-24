//! `agent-desk pane`: a persistent window onto the agent desktops. A tab per
//! session, each with its live view (its own RFB client on the private view
//! socket), the agent's status and controls (Take over / Hand back, Stop /
//! Resume, desktop on/off), the activity history the supervisor records, and the
//! session logs. Grid shows every running session, Compare two of them with
//! their differences marked, and there one person's input can drive both.
//!
//! The pane never talks to the host desktop. Input goes to the private desktop
//! only while the supervisor reports manual control (after Take over), and the
//! pane stays connected across take-over, hand-back and desktop restarts.

mod apps;
mod icons;
pub mod rfb;
mod theme;

use crate::util::{base_of, check_name, home, runtime, session_names, session_of, session_root, supervisor_alive, write_json, MAIN};
use theme::theme;

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Weak, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, text::LayoutJob, Color32, CornerRadius, EventFilter, FontId, Key, Pos2, Rect, RichText,
    Sense, Stroke, TextFormat, TextureHandle, TextureOptions, Vec2,
};
use serde_json::{json, Value};

/// Apps menu icons: drawn at ICON_SIZE points, rendered at twice that for HiDPI.
const ICON_SIZE: f32 = 18.0;
const ICON_PX: u32 = 36;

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

/// One pane for all sessions: the supervisor's `view` checks this lock before launching one.
fn single_instance(base: &Path) -> Option<File> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(base).ok()?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(base.join("pane.lock"))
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
fn note_worker() -> mpsc::Sender<(PathBuf, String)> {
    let (tx, rx) = mpsc::channel::<(PathBuf, String)>();
    thread::spawn(move || {
        for (root, text) in rx {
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

/// What a session's supervisor last pushed; None while it is stopped or too old to push,
/// and status.json is read instead.
#[derive(Default)]
struct Pushed {
    status: Mutex<Option<Value>>,
    fresh: AtomicBool,
}

/// Follow a session until its tab is gone (`pushed` dropped), across stops and starts.
fn follow(root: PathBuf, pushed: Weak<Pushed>, ctx: egui::Context) {
    thread::spawn(move || {
        let put = |status: Option<Value>| {
            let Some(p) = pushed.upgrade() else { return false };
            let mut held = p.status.lock().unwrap();
            if held.is_some() || status.is_some() {
                *held = status;
                p.fresh.store(true, Ordering::SeqCst);
                ctx.request_repaint();
            }
            true
        };
        loop {
            if let Ok(Some(mut feed)) = crate::watch::Feed::open(&root) {
                while let Ok(state) = feed.next(1.0) {
                    if state.as_ref().is_some_and(|s| s["ok"].as_bool() != Some(true)) {
                        break; // refused: status.json, and ask again
                    }
                    if !(if state.is_some() { put(state) } else { pushed.strong_count() > 0 }) {
                        return;
                    }
                }
            }
            if !put(None) {
                return;
            }
            thread::sleep(Duration::from_millis(500));
        }
    });
}

/// One agent desktop: a tab.
struct Session {
    name: String,
    root: PathBuf,
    vnc: Arc<rfb::Shared>,
    texture: Option<TextureHandle>,
    /// Counts uploaded frames, so Compare knows when to look again.
    generation: u64,
    pushed: Arc<Pushed>,
    status: Value,
    running: bool,
    manual: bool,
    /// When Hand back was clicked: the supervisor answers `resume` before it rewrites
    /// status.json, so a poll in between still says manual and would hand control back.
    handed_back: Option<Instant>,
    activity: Vec<Activity>,
    activity_stamp: Option<(u64, SystemTime)>,
}

impl Session {
    fn new(base: &Path, name: &str, ctx: &egui::Context) -> Self {
        let root = session_root(base, name);
        let vnc = rfb::Shared::new();
        let repaint = ctx.clone();
        rfb::spawn(root.join("view.vnc"), vnc.clone(), move || repaint.request_repaint());
        let pushed = Arc::new(Pushed::default());
        follow(root.clone(), Arc::downgrade(&pushed), ctx.clone());
        Self {
            name: name.to_owned(),
            root,
            vnc,
            texture: None,
            generation: 0,
            pushed,
            status: Value::Null,
            running: false,
            manual: false,
            handed_back: None,
            activity: Vec::new(),
            activity_stamp: None,
        }
    }

    fn poll(&mut self, action_failed: bool) {
        self.pushed.fresh.store(false, Ordering::SeqCst); // before the read: a push after it polls again
        let pushed = self.pushed.status.lock().unwrap().clone();
        self.status = pushed.unwrap_or_else(|| crate::util::read_json(&self.root.join("status.json")).unwrap_or(Value::Null));
        self.running = self.status["running"].as_bool() == Some(true) && supervisor_alive(&self.root);
        let reported = self.running && self.status["manual"].as_bool() == Some(true);
        let (manual, keep) = effective_manual(reported, self.handed_back.map(|at| at.elapsed()), action_failed);
        if !keep {
            self.handed_back = None;
        }
        self.manual = manual;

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

    fn paused(&self) -> bool {
        self.status["paused"].as_bool() == Some(true)
    }

    fn windows(&self) -> Vec<Window> {
        let list = self.status["windows"].as_array().map(Vec::as_slice).unwrap_or_default();
        list.iter()
            .filter_map(|w| {
                let title = w["title"].as_str().filter(|t| !t.is_empty()).or(w["appId"].as_str()).unwrap_or("window");
                Some(Window {
                    id: w["id"].as_i64()?,
                    title: clip(title, 28),
                    focused: w["focused"].as_bool() == Some(true),
                    desktop: w["desktop"].as_i64().unwrap_or(1),
                })
            })
            .collect()
    }

    /// The desktop on screen, if known: a supervisor from before sessions doesn't
    /// report it, nor does an older Reach for an empty one.
    fn desktop(&self) -> Option<i64> {
        self.status["desktop"].as_i64().or_else(|| {
            let list = self.status["windows"].as_array().map(Vec::as_slice).unwrap_or_default();
            list.iter().find(|w| w["visible"] == true).and_then(|w| w["desktop"].as_i64())
        })
    }

    fn agent_name(&self) -> String {
        self.status["claim"]["name"].as_str().map(str::to_owned).unwrap_or_else(|| "Claude".into())
    }

    fn working(&self) -> bool {
        self.last_action().is_some_and(|a| now_epoch() - a.t < WORKING_FOR)
    }

    /// The tab's dot: the headline's state in one colour.
    fn color(&self) -> Color32 {
        if !self.running {
            theme().overlay0
        } else if self.manual {
            theme().mauve
        } else if self.paused() {
            theme().peach
        } else if self.working() {
            theme().green
        } else {
            theme().blue
        }
    }

    fn headline(&self) -> (String, Color32) {
        if !self.running {
            return ("Agent desktop is off".into(), theme().overlay1);
        }
        if self.manual {
            return ("You have control".into(), theme().mauve);
        }
        if self.paused() {
            return (format!("{} is stopped", self.agent_name()), theme().peach);
        }
        match self.last_action() {
            Some(a) if self.working() => {
                let who = clip(&a.by.clone().unwrap_or_else(|| self.agent_name()), 24);
                (format!("{who} is working \u{b7} {}", clip(&a.text, 60)), theme().green)
            }
            Some(a) => (format!("{} is idle \u{b7} {}: {}", self.agent_name(), ago(now_epoch() - a.t), clip(&a.text, 48)), theme().text),
            None => (format!("{} is idle", self.agent_name()), theme().text),
        }
    }

    fn last_action(&self) -> Option<&Activity> {
        self.activity.iter().rev().find(|a| a.who == "agent")
    }

    /// Bring the texture up to date; the desktop's size, or None while disconnected.
    fn upload_frame(&mut self, ctx: &egui::Context) -> Option<[usize; 2]> {
        let mut frame = self.vnc.frame.lock().unwrap();
        if !frame.connected || frame.width == 0 {
            return None;
        }
        let size = [frame.width, frame.height];
        if frame.resized || self.texture.is_none() {
            let image = egui::ColorImage::new(size, frame.pixels.clone());
            match &mut self.texture {
                Some(tex) => tex.set(image, SCREEN),
                None => self.texture = Some(ctx.load_texture(format!("screen-{}", self.name), image, SCREEN)),
            }
            frame.resized = false;
            frame.dirty = None;
            self.generation += 1;
        } else if let Some([x0, y0, x1, y1]) = frame.dirty.take() {
            let (w, h) = (x1 - x0, y1 - y0);
            if w > 0 && h > 0 {
                let mut pixels = Vec::with_capacity(w * h);
                for row in y0..y1 {
                    pixels.extend_from_slice(&frame.pixels[row * size[0] + x0..row * size[0] + x1]);
                }
                if let Some(tex) = &mut self.texture {
                    tex.set_partial([x0, y0], egui::ColorImage::new([w, h], pixels), SCREEN);
                }
                self.generation += 1;
            }
        }
        Some(size)
    }

    /// Paint the screen as large as `area` allows; where it went, its size and scale.
    fn paint(&mut self, ui: &egui::Ui, area: Rect) -> Option<Screen> {
        let Some(size) = self.upload_frame(ui.ctx()) else {
            let error = self.vnc.frame.lock().unwrap().error.clone();
            let text = if !self.running {
                "This desktop is off. Turn it on with the switch above.".to_owned()
            } else {
                match error {
                    Some(e) => format!("Connecting to the agent desktop… ({e})"),
                    None => "Connecting to the agent desktop…".to_owned(),
                }
            };
            ui.painter().text(area.center(), egui::Align2::CENTER_CENTER, text, FontId::proportional(15.0), theme().overlay1);
            return None;
        };
        let scale = (area.width() / size[0] as f32).min(area.height() / size[1] as f32).max(0.01);
        let rect = Rect::from_center_size(area.center(), Vec2::new(size[0] as f32, size[1] as f32) * scale);
        if let Some(tex) = &self.texture {
            ui.painter().image(tex.id(), rect, FULL_UV, Color32::WHITE);
        }
        Some(Screen { rect, size, scale })
    }
}

struct Window {
    id: i64,
    title: String,
    focused: bool,
    desktop: i64,
}

#[derive(Clone, Copy)]
struct Screen {
    rect: Rect,
    size: [usize; 2],
    scale: f32,
}

const SCREEN: TextureOptions = TextureOptions::LINEAR;
const FULL_UV: Rect = Rect { min: Pos2::ZERO, max: Pos2::new(1.0, 1.0) };

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Single,
    Grid,
    Compare,
}

/// Compare's result for one pair of frames.
struct Difference {
    /// Sessions and frame generations it was made from.
    of: (String, u64, String, u64),
    at: Instant,
    /// None: the desktops have different sizes.
    share: Option<f64>,
    /// x0, y0, x1, y1 around every differing pixel.
    bounds: Option<[usize; 4]>,
    /// Red where they differ, transparent elsewhere.
    overlay: Option<TextureHandle>,
}

struct App {
    base: PathBuf,
    /// Main first, then the named ones; `cur` is the open tab (Compare's left side).
    sessions: Vec<Session>,
    cur: usize,
    mode: Mode,
    /// Compare's right side.
    other: String,
    show_diff: bool,
    /// Compare: take over and drive both sides at once.
    mirror: bool,
    difference: Option<Difference>,
    new_name: String,
    /// A session just asked for: its tab opens once it exists.
    open_next: Option<String>,
    /// The open tab as last written to pane.json, which the host's bar follows.
    published: String,
    next_poll: Instant,
    show_history: bool,
    run_text: String,
    /// The Apps menu: .desktop entries, read when the menu opens.
    apps: Vec<apps::DesktopApp>,
    app_filter: String,
    /// Icon name -> texture (None: not found or unreadable), filled a few per frame.
    app_icons: HashMap<String, Option<egui::TextureHandle>>,
    icon_themes: Vec<String>,
    /// The user's style.css as last applied.
    css: Option<String>,
    /// Windows (session, id) whose close was asked, dimmed until they leave the list (or 5 s pass).
    closing: HashMap<(String, i64), Instant>,
    show_logs: bool,
    log_name: String,
    log_text: String,
    next_log_poll: Instant,
    busy: Arc<AtomicBool>,
    action_error: Arc<Mutex<Option<String>>>,
    notes: mpsc::Sender<(PathBuf, String)>,
    last_note: Option<(String, Instant)>,
    // Input state under manual control.
    /// The sessions input goes to right now; everything held down is held in all of them.
    driving: Vec<(PathBuf, Arc<rfb::Shared>)>,
    sent_pos: Option<(u16, u16)>,
    sent_mask: u8,
    captured: bool,
    /// Which of the screens in view input was last placed on; a drag keeps it.
    on_screen: usize,
    scroll_acc: Vec2,
    /// Keysym sent for each pressed key, so its release matches whatever modifiers are up then.
    held_keys: HashMap<Key, u32>,
    held_mods: [bool; 3],
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, base: PathBuf, first: String) -> Self {
        let css = theme::read_user();
        theme::apply(css.as_deref());
        style(&cc.egui_ctx);
        Self {
            css,
            sessions: vec![Session::new(&base, MAIN, &cc.egui_ctx)],
            base,
            cur: 0,
            mode: Mode::Single,
            other: String::new(),
            show_diff: true,
            mirror: false,
            difference: None,
            new_name: String::new(),
            open_next: Some(first),
            published: String::new(),
            next_poll: Instant::now(),
            show_history: true,
            run_text: String::new(),
            apps: Vec::new(),
            app_filter: String::new(),
            app_icons: HashMap::new(),
            icon_themes: Vec::new(),
            closing: HashMap::new(),
            show_logs: false,
            log_name: "supervisor.log".into(),
            log_text: String::new(),
            next_log_poll: Instant::now(),
            busy: Arc::new(AtomicBool::new(false)),
            action_error: Arc::new(Mutex::new(None)),
            notes: note_worker(),
            last_note: None,
            driving: Vec::new(),
            sent_pos: None,
            sent_mask: 0,
            captured: false,
            on_screen: 0,
            scroll_acc: Vec2::ZERO,
            held_keys: HashMap::new(),
            held_mods: [false; 3],
        }
    }

    fn session(&self) -> &Session {
        &self.sessions[self.cur]
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.sessions.iter().position(|s| s.name == name)
    }

    /// Compare's right side: the chosen session, else another one, running first.
    fn other_index(&self) -> Option<usize> {
        self.index_of(&self.other).filter(|&i| i != self.cur).or_else(|| {
            let mut rest: Vec<usize> = (0..self.sessions.len()).filter(|&i| i != self.cur).collect();
            rest.sort_by_key(|&i| !self.sessions[i].running);
            rest.first().copied()
        })
    }

    /// The sessions Take over acts on: the open one, or both sides when mirrored and
    /// the other one runs (a stopped one can't be taken over, nor handed back).
    fn controlled(&self) -> Vec<usize> {
        match self.other_index() {
            Some(other) if self.mode == Mode::Compare && self.mirror && self.sessions[other].running => vec![self.cur, other],
            _ => vec![self.cur],
        }
    }

    fn in_control(&self) -> bool {
        self.controlled().iter().all(|&i| self.sessions[i].manual)
    }

    fn poll(&mut self, ctx: &egui::Context) {
        // At once on a push; on a timer for what isn't one (tabs, `view`, older supervisors).
        if Instant::now() < self.next_poll && !self.sessions.iter().any(|s| s.pushed.fresh.load(Ordering::SeqCst)) {
            return;
        }
        self.next_poll = Instant::now() + Duration::from_millis(500);
        self.sync_sessions(ctx);
        self.sync_style(ctx);
        let failed = self.action_error.lock().unwrap().is_some();
        for s in &mut self.sessions {
            s.poll(failed);
        }
        // `agent-desk -s NAME view` names the tab it wants, but never takes the one
        // being typed into away from under the person.
        let asked = self.base.join("pane.show");
        if let Ok(name) = fs::read_to_string(&asked) {
            let _ = fs::remove_file(&asked);
            if !self.in_control() {
                self.open_next = Some(name.trim().to_owned());
            }
        }
        if let Some(i) = self.open_next.as_deref().and_then(|n| self.index_of(n)) {
            self.open_next = None;
            self.select(i);
        }
        let open = &self.session().name;
        if *open != self.published && write_json(&self.base.join("pane.json"), &json!({"session": open})).is_ok() {
            self.published = open.clone();
        }
    }

    /// The look follows style.css: edited, replaced or removed.
    fn sync_style(&mut self, ctx: &egui::Context) {
        let css = theme::read_user();
        if css != self.css {
            theme::apply(css.as_deref());
            style(ctx);
            self.difference = None; // its marks are painted in the old red
            self.css = css;
        }
    }

    /// Tabs follow the session directories, whoever made or removed them.
    fn sync_sessions(&mut self, ctx: &egui::Context) {
        let names = session_names(&self.base);
        if names.iter().eq(self.sessions.iter().map(|s| &s.name)) {
            return;
        }
        let open = self.session().name.clone();
        let mut old: HashMap<String, Session> = self.sessions.drain(..).map(|s| (s.name.clone(), s)).collect();
        self.sessions = names.iter().map(|n| old.remove(n).unwrap_or_else(|| Session::new(&self.base, n, ctx))).collect();
        for gone in old.values() {
            gone.vnc.quit();
        }
        self.cur = self.index_of(&open).unwrap_or(0);
    }

    fn select(&mut self, i: usize) {
        if i != self.cur && self.mode == Mode::Compare && self.other_index() == Some(i) {
            self.other = self.session().name.clone(); // its other side was picked: swap them
        }
        self.cur = i;
        if self.mode == Mode::Grid {
            self.mode = Mode::Single;
        }
    }

    /// `agent-desk ARGS` for the open session.
    fn run_action<S: AsRef<str>>(&self, ctx: &egui::Context, args: &[S], as_user: bool) {
        self.run_in(ctx, &self.session().name, args, as_user);
    }

    /// `agent-desk -s SESSIONS ARGS` in the background. `as_user`: the runner's own run/close/focus.
    fn run_in<S: AsRef<str>>(&self, ctx: &egui::Context, sessions: &str, args: &[S], as_user: bool) {
        let args: Vec<String> = args.iter().map(|a| a.as_ref().to_owned()).collect();
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        *self.action_error.lock().unwrap() = None;
        let (busy, error, ctx) = (self.busy.clone(), self.action_error.clone(), ctx.clone());
        let cmd = agent_desk_command();
        let (base, sessions) = (self.base.clone(), sessions.to_owned());
        thread::spawn(move || {
            let mut command = Command::new(&cmd);
            command.arg("-s").arg(sessions).args(&args).env("AGENT_DESK_RUNTIME", &base).env_remove("AGENT_DESK_CLAIM");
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
        if self.mode == Mode::Grid {
            self.mode = Mode::Single; // tiles take no input: show what is being taken over
        }
        let controlled = self.controlled();
        let names = controlled.iter().map(|&i| self.sessions[i].name.as_str()).collect::<Vec<_>>().join(",");
        if self.in_control() {
            self.release_input(); // also lets go of the Ctrl+Alt the chord held
            for i in controlled {
                self.sessions[i].manual = false; // stop forwarding now, not at the next status poll
                self.sessions[i].handed_back = Some(Instant::now());
            }
            self.run_in(ctx, &names, &["resume"], false);
        } else {
            self.run_in(ctx, &names, &["view", "--control", "--no-open"], false);
        }
    }

    fn note(&mut self, text: &str, every: Duration) {
        if let Some((last, at)) = &self.last_note {
            if last == text && at.elapsed() < every {
                return;
            }
        }
        self.last_note = Some((text.to_owned(), Instant::now()));
        for (root, _) in &self.driving {
            let _ = self.notes.send((root.clone(), text.to_owned()));
        }
    }

    // ---- input forwarding (manual control only) ----

    fn key(&self, down: bool, sym: u32) {
        for (_, vnc) in &self.driving {
            vnc.key(down, sym);
        }
    }

    fn pointer(&self, mask: u8, x: u16, y: u16) {
        for (_, vnc) in &self.driving {
            vnc.pointer(mask, x, y);
        }
    }

    /// Point input at the sessions under the person's control. Whatever is held is
    /// let go in the old ones first, so no key stays down behind a closed tab.
    fn retarget(&mut self) {
        let want: Vec<(PathBuf, Arc<rfb::Shared>)> = if self.mode != Mode::Grid && self.in_control() {
            self.controlled().into_iter().map(|i| (self.sessions[i].root.clone(), self.sessions[i].vnc.clone())).collect()
        } else {
            Vec::new()
        };
        if want.len() != self.driving.len() || want.iter().zip(&self.driving).any(|(a, b)| !Arc::ptr_eq(&a.1, &b.1)) {
            self.release_input();
            self.sent_pos = None;
            self.driving = want;
        }
    }

    fn release_input(&mut self) {
        for (_, sym) in std::mem::take(&mut self.held_keys) {
            self.key(false, sym);
        }
        for (i, sym) in [SHIFT_L, CONTROL_L, ALT_L].into_iter().enumerate() {
            if std::mem::take(&mut self.held_mods[i]) {
                self.key(false, sym);
            }
        }
        if self.sent_mask != 0 {
            let (x, y) = self.sent_pos.unwrap_or((0, 0));
            self.pointer(0, x, y);
            self.sent_mask = 0;
        }
        self.captured = false;
    }

    fn sync_mods(&mut self, m: egui::Modifiers) {
        for (i, (want, sym)) in [(m.shift, SHIFT_L), (m.ctrl, CONTROL_L), (m.alt, ALT_L)].into_iter().enumerate() {
            if self.held_mods[i] != want {
                self.key(want, sym);
                self.held_mods[i] = want;
            }
        }
    }

    fn forward_input(&mut self, ctx: &egui::Context, layer: egui::LayerId, screen: Screen, keys: bool) {
        let Screen { rect, size: fb, scale } = screen;
        // An open menu over the view takes its own clicks and wheel.
        let uncovered = |p: Pos2| rect.contains(p) && ctx.layer_id_at(p).is_none_or(|l| l == layer);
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
        let inside = hover.is_some_and(uncovered);

        // Pointer, replayed event by event so a press and release in one frame (a tap)
        // still clicks. A press that starts on the view is captured until all buttons
        // are up, so a drag may leave the view; presses on the toolbar never reach it.
        for event in &events {
            match *event {
                egui::Event::PointerMoved(p) if rect.contains(p) || self.captured => {
                    let pos = to_fb(p);
                    if Some(pos) != self.sent_pos {
                        self.pointer(self.sent_mask, pos.0, pos.1);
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
                    if pressed && (uncovered(pos) || self.captured) {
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
                    self.pointer(self.sent_mask, at.0, at.1);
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
                        self.pointer(self.sent_mask | button, x, y);
                        self.pointer(self.sent_mask, x, y);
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
                            self.key(true, sym);
                            self.key(false, sym);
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
                            self.key(false, sym);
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
                            self.key(false, old); // auto-repeat after a modifier change
                        }
                    }
                    self.key(true, sym);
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
                self.key(false, sym);
            }
            self.sync_mods(egui::Modifiers::NONE);
        }
        if typed {
            self.note("typed", Duration::from_secs(5));
        }
    }

    /// Literal text on the private display through wtype, as `agent-desk type` does.
    fn type_unicode(&self, text: &str) {
        for (root, _) in &self.driving {
            let Ok(env) = crate::util::read_json(&root.join("environment.json")) else { continue };
            let (Some(display), Some(runtime)) = (env["WAYLAND_DISPLAY"].as_str(), env["XDG_RUNTIME_DIR"].as_str()) else {
                continue;
            };
            let _ = Command::new("wtype")
                .args(["-d", "2", "--", text])
                .env("WAYLAND_DISPLAY", display)
                .env("XDG_RUNTIME_DIR", runtime)
                .status();
        }
    }

    // ---- UI pieces ----

    fn view(&mut self, ui: &mut egui::Ui) {
        let other = self.other_index();
        for (i, s) in self.sessions.iter().enumerate() {
            s.vnc.set_visible(match self.mode {
                Mode::Single => i == self.cur,
                Mode::Grid => true,
                Mode::Compare => i == self.cur || Some(i) == other,
            });
        }
        self.retarget();
        match (self.mode, other) {
            (Mode::Grid, _) => self.grid(ui),
            (Mode::Compare, Some(other)) => self.compare(ui, other),
            (Mode::Compare, None) => {
                let at = ui.available_rect_before_wrap().center();
                ui.painter().text(at, egui::Align2::CENTER_CENTER, "Start a second session with + to compare it with this one.", FontId::proportional(15.0), theme().overlay1);
            }
            (Mode::Single, _) => {
                let area = ui.available_rect_before_wrap();
                let screen = self.sessions[self.cur].paint(ui, area);
                self.drive(ui, &screen.into_iter().collect::<Vec<_>>());
            }
        }
    }

    /// Outline the screens under the person's control and forward input over them.
    fn drive(&mut self, ui: &mut egui::Ui, screens: &[Screen]) {
        if self.driving.is_empty() {
            return;
        }
        // Input is placed by the screen under the pointer; a drag stays with the one it began on.
        let ctx = ui.ctx().clone();
        let pointer = ctx.input(|i| i.pointer.latest_pos());
        let (mut hovered, mut keys) = (false, false);
        for (i, s) in screens.iter().enumerate() {
            let response = ui.interact(s.rect, ui.scope_id().with(("screen", i)), Sense::click_and_drag());
            ui.painter().rect_stroke(s.rect.expand(1.0), CornerRadius::ZERO, Stroke::new(2.0, theme().mauve), egui::StrokeKind::Outside);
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
            keys |= ctx.memory(|m| m.has_focus(response.id)) || pressed;
            hovered |= response.hovered();
            if !self.captured && pointer.is_some_and(|p| s.rect.contains(p)) {
                self.on_screen = i;
            }
        }
        let Some(screen) = screens.get(self.on_screen).or(screens.first()).copied() else {
            self.release_input();
            return;
        };
        if hovered {
            ctx.set_cursor_icon(egui::CursorIcon::None); // the desktop draws its own cursor
        }
        self.forward_input(&ctx, ui.layer_id(), screen, keys);
    }

    /// Every running session, live. A click opens its tab.
    fn grid(&mut self, ui: &mut egui::Ui) {
        let live: Vec<usize> = (0..self.sessions.len()).filter(|&i| self.sessions[i].running).collect();
        let area = ui.available_rect_before_wrap();
        if live.is_empty() {
            ui.painter().text(area.center(), egui::Align2::CENTER_CENTER, "No session is running. Start one with +.", FontId::proportional(15.0), theme().overlay1);
            return;
        }
        let columns = (live.len() as f32).sqrt().ceil() as usize;
        let rows = live.len().div_ceil(columns);
        let cell = Vec2::new(area.width() / columns as f32, area.height() / rows as f32);
        let mut open = None;
        for (n, i) in live.into_iter().enumerate() {
            let at = area.min + Vec2::new((n % columns) as f32 * cell.x, (n / columns) as f32 * cell.y);
            let tile = Rect::from_min_size(at, cell).shrink(6.0);
            let response = ui.interact(tile, ui.scope_id().with(("tile", i)), Sense::click());
            let s = &mut self.sessions[i];
            ui.painter().rect_filled(tile, CornerRadius::ZERO, theme().mantle);
            let (headline, _) = s.headline();
            let caption = Rect::from_min_size(tile.min, Vec2::new(tile.width(), CAPTION));
            caption_text(ui, caption, s.color(), &s.name, &headline);
            s.paint(ui, Rect::from_min_max(Pos2::new(tile.min.x, caption.max.y), tile.max).shrink(4.0));
            let edge = if response.hovered() { theme().mauve } else { theme().surface1 };
            ui.painter().rect_stroke(tile, CornerRadius::ZERO, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
            if response.clicked() {
                open = Some(i);
            }
        }
        if let Some(i) = open {
            self.select(i);
        }
    }

    /// Two sessions side by side (stacked in a tall pane), their differences marked on both.
    fn compare(&mut self, ui: &mut egui::Ui, other: usize) {
        let area = ui.available_rect_before_wrap();
        let (left, right) = if area.width() >= area.height() {
            area.split_left_right_at_fraction(0.5)
        } else {
            area.split_top_bottom_at_fraction(0.5)
        };
        let mut screens = Vec::new();
        for (i, half) in [(self.cur, left.shrink(4.0)), (other, right.shrink(4.0))] {
            let s = &mut self.sessions[i];
            let caption = Rect::from_min_size(half.min, Vec2::new(half.width(), CAPTION));
            let (headline, _) = s.headline();
            caption_text(ui, caption, s.color(), &s.name, &headline);
            screens.extend(s.paint(ui, Rect::from_min_max(Pos2::new(half.min.x, caption.max.y), half.max)));
        }
        if screens.len() == 2 {
            self.update_difference(ui.ctx(), other);
            if let Some(d) = self.difference.as_ref().filter(|_| self.show_diff) {
                for s in &screens {
                    if let Some(tex) = &d.overlay {
                        ui.painter().image(tex.id(), s.rect, FULL_UV, Color32::WHITE);
                    }
                    if let Some([x0, y0, x1, y1]) = d.bounds {
                        let at = |x: usize, y: usize| s.rect.min + Vec2::new(x as f32, y as f32) * s.scale;
                        let bounds = Rect::from_min_max(at(x0, y0), at(x1, y1)).expand(3.0);
                        ui.painter().rect_stroke(bounds, CornerRadius::ZERO, Stroke::new(1.5, theme().red), egui::StrokeKind::Outside);
                    }
                }
            }
        } else {
            self.difference = None;
        }
        self.drive(ui, &screens);
    }

    /// Compare again when either screen changed, at most ten times a second.
    fn update_difference(&mut self, ctx: &egui::Context, other: usize) {
        let (a, b) = (&self.sessions[self.cur], &self.sessions[other]);
        let of = (a.name.clone(), a.generation, b.name.clone(), b.generation);
        if let Some(d) = &self.difference {
            if d.of == of {
                return;
            }
            let same_pair = d.of.0 == of.0 && d.of.2 == of.2;
            if let Some(wait) = Duration::from_millis(100).checked_sub(d.at.elapsed()).filter(|_| same_pair) {
                ctx.request_repaint_after(wait);
                return;
            }
        }
        let found = {
            let (fa, fb) = (a.vnc.frame.lock().unwrap(), b.vnc.frame.lock().unwrap());
            (fa.width == fb.width && fa.height == fb.height).then(|| (difference(&fa.pixels, &fb.pixels, fa.width), [fa.width, fa.height]))
        };
        let old = self.difference.take().and_then(|d| d.overlay);
        self.difference = Some(match found {
            None => Difference { of, at: Instant::now(), share: None, bounds: None, overlay: None },
            Some(((count, bounds, pixels), size)) => {
                let image = egui::ColorImage::new(size, pixels);
                let overlay = match old {
                    Some(mut tex) => {
                        tex.set(image, SCREEN);
                        tex
                    }
                    None => ctx.load_texture("difference", image, SCREEN),
                };
                let share = count as f64 / (size[0] * size[1]).max(1) as f64;
                Difference { of, at: Instant::now(), share: Some(share), bounds, overlay: Some(overlay) }
            }
        });
    }

    /// Compare's controls and verdict.
    fn compare_bar(&mut self, ui: &mut egui::Ui) {
        let Some(other) = self.other_index() else { return };
        ui.label(RichText::new(format!("{} with", self.session().name)).color(theme().subtext0));
        let mut chosen = self.sessions[other].name.clone();
        egui::ComboBox::from_id_salt("compare-with").selected_text(&chosen).show_ui(ui, |ui| {
            for (_, s) in self.sessions.iter().enumerate().filter(|(i, _)| *i != self.cur) {
                ui.selectable_value(&mut chosen, s.name.clone(), &s.name);
            }
        });
        if chosen != self.sessions[other].name {
            self.other = chosen; // only a choice sticks; the automatic pick follows what runs
        }
        ui.toggle_value(&mut self.show_diff, "Mark differences");
        ui.toggle_value(&mut self.mirror, "Drive both")
            .on_hover_text("Take over both sessions and send your mouse and keyboard to each");
        let verdict = match self.difference.as_ref() {
            None => ("not connected".into(), theme().overlay1),
            Some(d) => match d.share {
                None => ("different desktop sizes".into(), theme().peach),
                Some(0.0) => ("identical".into(), theme().green),
                Some(x) => (format!("{} of pixels differ", percent(x)), theme().red),
            },
        };
        ui.label(RichText::new(verdict.0).strong().color(verdict.1));
    }

    fn tabs(&mut self, ui: &mut egui::Ui, busy: bool) {
        let ctx = ui.ctx().clone();
        let (mut open, mut remove) = (None, None);
        for (i, s) in self.sessions.iter().enumerate() {
            let selected = i == self.cur && self.mode != Mode::Grid;
            egui::Frame::new().fill(if selected { theme().surface1 } else { theme().surface0 }).inner_margin(egui::Margin::symmetric(8, 3)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                ui.painter().rect_filled(dot, CornerRadius::ZERO, s.color());
                let color = if selected { theme().text } else if s.running { theme().subtext0 } else { theme().overlay0 };
                let tab = ui.add(egui::Button::new(RichText::new(&s.name).color(color)).frame(false));
                let key = if i < 9 { format!("\nCtrl+Alt+{}", i + 1) } else { String::new() };
                if tab.on_hover_text(format!("{}{key}", s.headline().0)).clicked() {
                    open = Some(i);
                }
                if !s.running && s.name != MAIN {
                    let gone = egui::Button::new(RichText::new("\u{d7}").color(theme().overlay1)).frame(false);
                    if ui.add_enabled(!busy, gone).on_hover_text("Remove this stopped session and its logs (browser profiles stay)").clicked() {
                        remove = Some(s.name.clone());
                    }
                }
            });
        }
        if let Some(i) = open {
            self.select(i);
        }
        if let Some(name) = remove {
            self.run_in(&ctx, &name, &["remove"], false);
        }
        ui.add_enabled_ui(!busy, |ui| {
            let menu = ui.menu_button("+", |ui| {
                ui.label(RichText::new("New session").strong());
                let field = ui.add(egui::TextEdit::singleline(&mut self.new_name).hint_text("name").desired_width(180.0));
                field.request_focus();
                let name = self.new_name.trim().to_owned();
                let problem = check_name(&name).err().map(|_| "a-z 0-9 - _, at most 24").or(self.index_of(&name).map(|_| "already there"));
                if let Some(p) = problem.filter(|_| !name.is_empty()) {
                    ui.label(RichText::new(p).color(theme().peach));
                }
                let go = ui.add_enabled(problem.is_none(), egui::Button::new("Start")).clicked();
                if problem.is_none() && (go || ui.input(|i| i.key_pressed(Key::Enter))) {
                    self.run_in(&ctx, &name, &["start"], false);
                    self.open_next = Some(name);
                    ui.close();
                }
            });
            if menu.response.on_hover_text("New session").clicked() {
                self.new_name = (2..).map(|n| format!("s{n}")).find(|n| self.index_of(n).is_none()).unwrap_or_default();
            }
        });
    }

    /// The open session's desktops in use, each with its windows. A desktop's number
    /// shows it; a window's chip focuses it, × asks it to close (terminals and other
    /// apps with no close button of their own), and a right click sends it elsewhere.
    fn windows_row(&mut self, ui: &mut egui::Ui, busy: bool) {
        let ctx = ui.ctx().clone();
        let s = self.session();
        let (name, current, live) = (s.name.clone(), s.desktop(), s.running && !busy);
        let windows = if s.running { s.windows() } else { Vec::new() };
        self.closing.retain(|(of, id), at| at.elapsed() < Duration::from_secs(5) && (*of != name || windows.iter().any(|w| w.id == *id)));
        let mut action: Option<Vec<String>> = None;
        let mut act = |parts: &[&str]| action = Some(parts.iter().map(|p| p.to_string()).collect());
        for desktop in desktops_shown(&windows, current) {
            let here = Some(desktop) == current;
            let number = egui::Button::new(RichText::new(desktop.to_string()).strong().color(if here { theme().base } else { theme().subtext0 }))
                .fill(if here { theme().mauve } else { theme().mantle })
                .small();
            if ui.add_enabled(live, number).on_hover_text(format!("Show desktop {desktop}")).clicked() {
                act(&["desktop", &desktop.to_string()]);
            }
            for w in windows.iter().filter(|w| w.desktop == desktop) {
                let key = (name.clone(), w.id);
                let closing = self.closing.contains_key(&key);
                egui::Frame::new().fill(theme().surface0).inner_margin(egui::Margin::symmetric(6, 2)).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let color = if closing || !here { theme().overlay1 } else if w.focused { theme().mauve } else { theme().subtext0 };
                    let title = if closing { format!("{} (closing…)", w.title) } else { w.title.clone() };
                    let label = ui.add_enabled(live, egui::Button::new(RichText::new(title).color(color)).frame(false));
                    label.context_menu(|ui| {
                        for to in (1..=9).filter(|d| *d != desktop) {
                            if ui.button(format!("Send to desktop {to}")).clicked() {
                                act(&["send", &w.id.to_string(), &to.to_string()]);
                                ui.close();
                            }
                        }
                    });
                    if label.on_hover_text("Focus this window; right click to send it to another desktop").clicked() {
                        act(&["focus", &w.id.to_string()]);
                    }
                    let close = egui::Button::new(RichText::new("\u{d7}").color(theme().overlay1)).frame(false);
                    if ui.add_enabled(live && !closing, close).on_hover_text("Close this window").clicked() {
                        self.closing.insert(key, Instant::now());
                        act(&["close", &w.id.to_string()]);
                    }
                });
            }
            ui.add_space(6.0);
        }
        if let Some(args) = action {
            self.run_action(&ctx, &args, true);
        }
    }

    fn history(&self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(RichText::new("What the agent did").strong().size(15.0));
        ui.add_space(6.0);
        if self.session().activity.is_empty() {
            ui.label(RichText::new("Nothing yet.").color(theme().overlay1));
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let font = FontId::proportional(13.5);
            for a in self.session().activity.iter().rev() {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(local_time(a.t)).monospace().color(theme().overlay1));
                    let mut job = LayoutJob::default();
                    let fmt = |color| TextFormat { font_id: font.clone(), color, ..Default::default() };
                    match a.who.as_str() {
                        "you" => {
                            job.append("You ", 0.0, fmt(theme().blue));
                            job.append(&a.text, 0.0, fmt(theme().text));
                        }
                        "system" => job.append(&a.text, 0.0, fmt(theme().overlay1)),
                        _ => job.append(&a.text, 0.0, fmt(theme().text)),
                    }
                    if let Some(e) = &a.error {
                        job.append(&format!("  refused: {e}"), 0.0, fmt(theme().red));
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
        let mut names: Vec<String> = fs::read_dir(&self.session().root)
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
            ui.label(RichText::new(self.session().root.join(&self.log_name).display().to_string()).color(theme().overlay0).small());
        });
        if before != self.log_name || Instant::now() >= self.next_log_poll {
            self.log_text = tail(&self.session().root.join(&self.log_name), 64 * 1024);
            self.next_log_poll = Instant::now() + Duration::from_secs(1);
        }
        egui::ScrollArea::both().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            ui.label(RichText::new(if self.log_text.is_empty() { "(empty)" } else { &self.log_text }).monospace().color(theme().subtext0));
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        ctx.request_repaint_after(Duration::from_millis(500));
        let busy = self.busy.load(Ordering::SeqCst);
        let paused = self.session().paused();
        let on = self.session().running;
        // Consumed before the view forwards input, so the chord never reaches the desktop.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::ALT, Key::Space)) && on && !busy {
            self.toggle_control(&ctx);
        }
        for (i, key) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9].into_iter().enumerate() {
            if i < self.sessions.len() && ctx.input_mut(|input| input.consume_key(egui::Modifiers::CTRL | egui::Modifiers::ALT, key)) {
                self.select(i);
            }
        }

        egui::Panel::top("title").frame(egui::Frame::new().fill(theme().mantle).inner_margin(egui::Margin::symmetric(12, 8))).show(ui, |ui| {
            ui.spacing_mut().interact_size.y = ROW;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Agent desk").strong().size(16.0).color(theme().text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let toggle = ui.add_enabled(!busy, Toggle(on)).on_hover_text(if on { "Stop this session's desktop" } else { "Start this session's desktop" });
                    if toggle.clicked() {
                        self.run_action(&ctx, if on { &["stop"] } else { &["start"] }, false);
                    }
                    ui.label(RichText::new(format!("{} {}", self.session().name, if on { "on" } else { "off" })).color(theme().text));
                    if busy {
                        ui.spinner();
                    }
                    ui.add_space(8.0);
                    for (mode, label, hint) in [
                        (Mode::Compare, "Compare", "Two sessions side by side, differences marked"),
                        (Mode::Grid, "Grid", "Every running session at once"),
                        (Mode::Single, "Single", "One session"),
                    ] {
                        ui.selectable_value(&mut self.mode, mode, label).on_hover_text(hint);
                    }
                    ui.add_space(8.0);
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        egui::ScrollArea::horizontal().show(ui, |ui| ui.horizontal(|ui| self.tabs(ui, busy)));
                    });
                });
            });
        });

        if self.mode != Mode::Grid {
            egui::Panel::top("windows").frame(egui::Frame::new().fill(theme().mantle).inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 8 })).show(ui, |ui| {
                ui.spacing_mut().interact_size.y = ROW;
                egui::ScrollArea::horizontal().show(ui, |ui| ui.horizontal(|ui| self.windows_row(ui, busy)));
            });
        }

        egui::Panel::top("toolbar").frame(egui::Frame::new().fill(theme().base).inner_margin(egui::Margin::symmetric(12, 8))).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (headline, color) = self.session().headline();
                let label = ui.label(RichText::new(headline).strong().size(15.0).color(color));
                if let Some(last) = self.session().last_action() {
                    label.on_hover_text(&last.text);
                }
                ui.add_space(12.0);
                let field = ui.add_enabled(
                    on,
                    egui::TextEdit::singleline(&mut self.run_text).hint_text("Run in agent desktop, e.g. kitty").desired_width(240.0),
                );
                let submit = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let run = ui.add_enabled(on && !busy && !self.run_text.trim().is_empty(), egui::Button::new("Run"));
                if (submit || run.clicked()) && !self.run_text.trim().is_empty() && !busy {
                    let line = std::mem::take(&mut self.run_text);
                    self.run_action(&ctx, &["run", "--", "sh", "-c", line.trim()], true);
                }
                // Installed apps by name, from their .desktop entries; picking one runs
                // its Exec the same way the field does.
                let menu = ui.add_enabled_ui(on && !busy, |ui| {
                    ui.menu_button("Apps…", |ui| {
                        if self.apps.is_empty() {
                            self.apps = apps::load();
                            self.icon_themes = icons::theme_chain();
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
                        let mut budget = 6; // icon decodes per frame, so opening the menu never stalls
                        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                            if shown.is_empty() {
                                ui.label(RichText::new("no matching apps").color(theme().overlay0));
                            }
                            for app in &shown {
                                if !self.app_icons.contains_key(&app.icon) && budget > 0 {
                                    budget -= 1;
                                    let tex = icons::find(&app.icon, &self.icon_themes)
                                        .and_then(|p| icons::render(&p, ICON_PX))
                                        .map(|rgba| {
                                            let img = egui::ColorImage::from_rgba_unmultiplied([ICON_PX as usize; 2], &rgba);
                                            ui.ctx().load_texture(format!("app-icon-{}", app.icon), img, egui::TextureOptions::LINEAR)
                                        });
                                    self.app_icons.insert(app.icon.clone(), tex);
                                }
                                let hover = if app.comment.is_empty() { app.command.clone() } else { format!("{}\n{}", app.comment, app.command) };
                                // no icon: a transparent square of the same size keeps the names aligned
                                let blank = self
                                    .app_icons
                                    .entry("\0blank".into())
                                    .or_insert_with(|| {
                                        Some(ui.ctx().load_texture("app-icon-blank", egui::ColorImage::filled([1, 1], Color32::TRANSPARENT), egui::TextureOptions::LINEAR))
                                    })
                                    .clone();
                                let tex = self.app_icons.get(&app.icon).cloned().flatten().or(blank).expect("blank texture");
                                let button = egui::Button::image_and_text(
                                    egui::Image::new(&tex).fit_to_exact_size(egui::vec2(ICON_SIZE, ICON_SIZE)),
                                    &app.name,
                                );
                                if ui.add(button.frame(false)).on_hover_text(hover).clicked() {
                                    chosen = Some(app.clone());
                                }
                            }
                        });
                        if budget == 0 {
                            ui.ctx().request_repaint(); // more icons to decode
                        }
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
                    ui.label(RichText::new(e).color(theme().red));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let live = on && !busy;
                    if self.in_control() {
                        let hand_back = egui::Button::new(RichText::new("Hand back").color(theme().base).strong()).fill(theme().mauve);
                        if ui.add_enabled(live, hand_back).on_hover_text("Stop sending your input and resume the agent (Ctrl+Alt+Space)").clicked() {
                            self.toggle_control(&ctx);
                        }
                    } else {
                        let take = egui::Button::new(RichText::new("Take over").color(theme().base).strong()).fill(theme().mauve);
                        if ui.add_enabled(live, take).on_hover_text("Pause the agent and use the desktop yourself (Ctrl+Alt+Space)").clicked() {
                            self.toggle_control(&ctx);
                        }
                    }
                    if paused && !self.in_control() {
                        if ui.add_enabled(live, egui::Button::new("Resume agent")).clicked() {
                            self.run_action(&ctx, &["resume"], false);
                        }
                    } else if ui
                        .add_enabled(live && !self.in_control(), egui::Button::new("Stop agent"))
                        .on_hover_text("Refuse the agent's input until you resume it")
                        .clicked()
                    {
                        self.run_action(&ctx, &["pause"], false);
                    }
                    ui.toggle_value(&mut self.show_logs, "Logs");
                    ui.add_enabled_ui(self.mode == Mode::Single, |ui| ui.toggle_value(&mut self.show_history, "History"));
                });
            });
        });

        if self.mode == Mode::Compare {
            egui::Panel::top("compare").frame(egui::Frame::new().fill(theme().base).inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 8 })).show(ui, |ui| {
                ui.spacing_mut().interact_size.y = ROW;
                ui.horizontal(|ui| self.compare_bar(ui));
            });
        }
        if self.show_history && self.mode == Mode::Single {
            egui::Panel::right("history")
                .resizable(true)
                .default_size(330.0)
                .min_size(280.0)
                .frame(egui::Frame::new().fill(theme().mantle).inner_margin(egui::Margin::symmetric(14, 8)))
                .show(ui, |ui| self.history(ui));
        }
        if self.show_logs {
            egui::Panel::bottom("logs")
                .resizable(true)
                .default_size(220.0)
                .frame(egui::Frame::new().fill(theme().crust).inner_margin(egui::Margin::symmetric(12, 8)))
                .show(ui, |ui| self.logs(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme().crust).inner_margin(egui::Margin::same(8)))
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
            let track = if self.0 { theme().mauve } else { theme().surface1 };
            ui.painter().rect_filled(rect, CornerRadius::ZERO, if response.hovered() { track.gamma_multiply(1.1) } else { track });
            let knob = Rect::from_min_size(
                Pos2::new(egui::lerp((rect.left() + 3.0)..=(rect.right() - 17.0), t), rect.top() + 3.0),
                Vec2::splat(14.0),
            );
            ui.painter().rect_filled(knob, CornerRadius::ZERO, if self.0 { theme().base } else { theme().text });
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
    v.panel_fill = theme().base;
    v.window_fill = theme().base;
    v.extreme_bg_color = theme().crust;
    v.faint_bg_color = theme().surface0;
    v.text_edit_bg_color = Some(theme().mantle);
    v.hyperlink_color = theme().blue;
    v.warn_fg_color = theme().peach;
    v.error_fg_color = theme().red;
    v.window_corner_radius = theme().radius;
    v.menu_corner_radius = theme().radius;
    v.window_stroke = Stroke::new(1.0, theme().surface1);
    v.selection.bg_fill = theme().surface1;
    v.selection.stroke = Stroke::new(1.0, theme().mauve);
    for (w, fill, stroke) in [
        (&mut v.widgets.noninteractive, theme().base, theme().surface1),
        (&mut v.widgets.inactive, theme().surface0, theme().surface0),
        (&mut v.widgets.hovered, theme().surface1, theme().surface1),
        (&mut v.widgets.active, theme().surface1, theme().mauve),
        (&mut v.widgets.open, theme().surface0, theme().mauve),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0, stroke);
        w.fg_stroke = Stroke::new(1.0, theme().text);
        w.corner_radius = theme().radius;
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
    let base = base_of(&runtime());
    let first = session_of(&runtime());
    // The runner starts apps in the pane's directory: a real one, wherever it was launched.
    let _ = std::env::set_current_dir(home());
    let Some(_lock) = single_instance(&base) else {
        if first != MAIN {
            fs::write(base.join("pane.show"), &first)?;
        }
        eprintln!("agent-desk pane: already open for {}", base.display());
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
    eframe::run_native("Agent desk", options, Box::new(|cc| Ok(Box::new(App::new(cc, base, first)))))
        .map_err(|e| anyhow::anyhow!("{e}"))
}

const CAPTION: f32 = 26.0;
/// Height of the tab and window rows: the first item is centred in it, before taller ones come.
const ROW: f32 = 28.0;

/// A session's name and state above its screen.
fn caption_text(ui: &egui::Ui, area: Rect, color: Color32, name: &str, state: &str) {
    let painter = ui.painter().with_clip_rect(area);
    let left = area.left_center() + Vec2::new(8.0, 0.0);
    painter.rect_filled(Rect::from_center_size(left + Vec2::new(4.0, 0.0), Vec2::splat(8.0)), CornerRadius::ZERO, color);
    let named = painter.text(left + Vec2::new(14.0, 0.0), egui::Align2::LEFT_CENTER, name, FontId::proportional(14.0), theme().text);
    painter.text(named.right_center() + Vec2::new(10.0, 0.0), egui::Align2::LEFT_CENTER, state, FontId::proportional(12.5), theme().overlay1);
}

/// Desktops worth a button: those with windows, the current one, and the next free one.
fn desktops_shown(windows: &[Window], current: Option<i64>) -> Vec<i64> {
    let used = |d: &i64| Some(*d) == current || windows.iter().any(|w| w.desktop == *d);
    let free = (1..=9).find(|d| !used(d));
    (1..=9).filter(|d| used(d) || Some(*d) == free).collect()
}

/// How many pixels of two equally large screens differ (any channel by more than
/// `compare`'s default level), the box around them, and an overlay marking them.
fn difference(a: &[Color32], b: &[Color32], width: usize) -> (usize, Option<[usize; 4]>, Vec<Color32>) {
    let red = theme().red;
    let mark = Color32::from_rgba_unmultiplied(red.r(), red.g(), red.b(), 0xb0);
    let mut count = 0;
    let mut bounds: Option<[usize; 4]> = None;
    let mut overlay = vec![Color32::TRANSPARENT; a.len()];
    for (y, (row_a, row_b)) in a.chunks(width).zip(b.chunks(width)).enumerate() {
        if row_a == row_b {
            continue; // most rows, most of the time
        }
        for (x, (p, q)) in row_a.iter().zip(row_b).enumerate() {
            if (0..3).any(|c| p[c].abs_diff(q[c]) > 24) {
                count += 1;
                overlay[y * width + x] = mark;
                let f = bounds.get_or_insert([x, y, x + 1, y + 1]);
                *f = [f[0].min(x), f[1].min(y), f[2].max(x + 1), f[3].max(y + 1)];
            }
        }
    }
    (count, bounds, overlay)
}

/// A share as a percentage that never rounds a real difference to zero.
fn percent(share: f64) -> String {
    match share * 100.0 {
        p if p < 0.01 => "under 0.01%".into(),
        p if p < 1.0 => format!("{p:.2}%"),
        p => format!("{p:.1}%"),
    }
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
    use super::{ago, clip, desktops_shown, difference, effective_manual, percent, Color32, Window};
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
    fn difference_counts_marks_and_bounds() {
        let a = vec![Color32::BLACK; 12]; // 4 x 3
        let mut b = a.clone();
        assert_eq!((difference(&a, &b, 4).0, difference(&a, &b, 4).1), (0, None));
        b[1] = Color32::WHITE;
        b[7] = Color32::WHITE;
        b[8] = Color32::from_rgb(10, 0, 0); // antialiasing noise
        let (count, bounds, overlay) = difference(&a, &b, 4);
        assert_eq!((count, bounds), (2, Some([1, 0, 4, 2])));
        assert_eq!(overlay.iter().filter(|p| **p != Color32::TRANSPARENT).count(), 2);
        assert_eq!(percent(0.000001), "under 0.01%");
        assert_eq!(percent(0.5), "50.0%");
    }

    #[test]
    fn desktops_in_use_plus_one_free() {
        let on = |desktop| Window { id: 1, title: String::new(), focused: false, desktop };
        assert_eq!(desktops_shown(&[], Some(1)), [1, 2]);
        assert_eq!(desktops_shown(&[on(1), on(4)], Some(1)), [1, 2, 4]);
        assert_eq!(desktops_shown(&[on(1)], Some(9)), [1, 2, 9]);
        assert_eq!(desktops_shown(&(1..=9).map(on).collect::<Vec<_>>(), None).len(), 9);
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
