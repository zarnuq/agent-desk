//! One session as its tab knows it: the state its supervisor pushes, its history and its screen.

use super::rfb;
use super::theme::theme;
use crate::util::{epoch, read_json, session_root, supervisor_alive};
use crate::words::{cut, squeeze};

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::text::LayoutJob;
use eframe::egui::{self, Align, Color32, ColorImage, FontId, Pos2, Rect, TextureHandle, TextureOptions, Vec2};
use serde_json::Value;

/// The agent counts as working while its last action is this recent.
const WORKING_FOR: f64 = 5.0;
pub const SCREEN: TextureOptions = TextureOptions::LINEAR;
pub const FULL_UV: Rect = Rect { min: Pos2::ZERO, max: Pos2::new(1.0, 1.0) };

/// A line of activity.jsonl.
pub struct Activity {
    pub t: f64,
    pub who: String,
    pub text: String,
    pub by: Option<String>,
    pub error: Option<String>,
}

pub struct Window {
    pub id: i64,
    pub title: String,
    pub focused: bool,
    pub desktop: i64,
}

/// Where a session's screen was painted.
#[derive(Clone, Copy)]
pub struct Screen {
    pub rect: Rect,
    pub size: [usize; 2],
    pub scale: f32,
}

impl Screen {
    /// The desktop's pixel at (or nearest to) `p`.
    pub fn pixel(&self, p: Pos2) -> (u16, u16) {
        let at = (p - self.rect.min) / self.scale;
        let [w, h] = self.size.map(|s| s as f32 - 1.0);
        (at.x.clamp(0.0, w) as u16, at.y.clamp(0.0, h) as u16)
    }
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

pub struct Session {
    pub name: String,
    pub root: PathBuf,
    pub vnc: Arc<rfb::Shared>,
    texture: Option<TextureHandle>,
    /// Counts uploaded frames, so Compare knows when to look again.
    pub generation: u64,
    pushed: Arc<Pushed>,
    status: Value,
    /// supervisor.json of the one that lives, None without one.
    supervisor: Option<Value>,
    pub running: bool,
    /// Its supervisor answers, but something it needs has died: only a stop helps.
    pub broken: bool,
    pub manual: bool,
    /// When Hand back was clicked: the supervisor answers `resume` before it rewrites
    /// status.json, so a poll in between still says manual and would hand control back.
    handed_back: Option<Instant>,
    pub activity: Vec<Activity>,
    activity_stamp: Option<(u64, SystemTime)>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.vnc.quit();
    }
}

impl Session {
    pub fn new(base: &Path, name: &str, ctx: &egui::Context) -> Self {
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
            supervisor: None,
            running: false,
            broken: false,
            manual: false,
            handed_back: None,
            activity: Vec::new(),
            activity_stamp: None,
        }
    }

    /// Something was pushed since the last poll.
    pub fn fresh(&self) -> bool {
        self.pushed.fresh.load(Ordering::SeqCst)
    }

    pub fn poll(&mut self, action_failed: bool) {
        self.pushed.fresh.store(false, Ordering::SeqCst); // before the read: a push after it polls again
        let pushed = self.pushed.status.lock().unwrap().clone();
        self.status = pushed.unwrap_or_else(|| read_json(&self.root.join("status.json")).unwrap_or_default());
        let supervisor = read_json(&self.root.join("supervisor.json")).ok().filter(|_| supervisor_alive(&self.root));
        // One that is still starting has no socket yet, and status.json is from the one before.
        let serving = supervisor.is_some() && self.root.join("control.sock").exists();
        self.running = serving && self.status["running"] == true;
        self.broken = serving && !self.running && self.status["build"].is_string(); // the last words of one that stops have none
        // WayVNC outlives a supervisor that was killed. Hang up on it, or the pane would go on
        // showing, and driving, the old desktop when a new one runs.
        let same = supervisor == self.supervisor;
        self.supervisor = supervisor;
        self.vnc.connect(self.running && same);
        let reported = self.running && self.status["manual"] == true;
        let (manual, keep) = effective_manual(reported, self.handed_back.map(|at| at.elapsed()), action_failed);
        if !keep {
            self.handed_back = None;
        }
        self.manual = manual;

        let path = self.root.join("activity.jsonl");
        let stamp = fs::metadata(&path).ok().map(|m| (m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
        if stamp != self.activity_stamp {
            self.activity_stamp = stamp;
            self.activity = read_activity(&path);
        }
    }

    /// Hand back was clicked: stop forwarding now, not at the next status poll.
    pub fn hand_back(&mut self) {
        self.manual = false;
        self.handed_back = Some(Instant::now());
    }

    pub fn paused(&self) -> bool {
        self.status["paused"] == true
    }

    /// How an app that has ended did.
    pub fn exit_code(&self, pid: i64) -> Option<i64> {
        self.status["processes"].as_array()?.iter().find(|p| p["pid"] == pid)?["exit"].as_i64()
    }

    fn window_list(&self) -> &[Value] {
        self.status["windows"].as_array().map(Vec::as_slice).unwrap_or_default()
    }

    pub fn windows(&self) -> Vec<Window> {
        let window = |w: &Value| {
            let title = w["title"].as_str().filter(|t| !t.is_empty()).or(w["appId"].as_str()).unwrap_or("window");
            Some(Window {
                id: w["id"].as_i64()?,
                title: clip(title, 28),
                focused: w["focused"] == true,
                desktop: w["desktop"].as_i64().unwrap_or(1),
            })
        };
        self.window_list().iter().filter_map(window).collect()
    }

    /// The desktop on screen, if known: a supervisor from before sessions doesn't
    /// report it, nor does an older Reach for an empty one.
    pub fn desktop(&self) -> Option<i64> {
        self.status["desktop"].as_i64().or_else(|| self.window_list().iter().find(|w| w["visible"] == true)?["desktop"].as_i64())
    }

    fn agent_name(&self) -> &str {
        self.status["claim"]["name"].as_str().unwrap_or("Claude")
    }

    pub fn last_action(&self) -> Option<&Activity> {
        self.activity.iter().rev().find(|a| a.who == "agent")
    }

    fn working(&self) -> bool {
        self.last_action().is_some_and(|a| epoch() - a.t < WORKING_FOR)
    }

    /// The tab's dot: the headline's state in one colour.
    pub fn color(&self) -> Color32 {
        if self.broken {
            theme().red
        } else if !self.running {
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

    pub fn headline(&self) -> (String, Color32) {
        if self.broken {
            return ("Agent desktop has broken down".into(), theme().red);
        }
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
                let who = clip(a.by.as_deref().unwrap_or(self.agent_name()), 24);
                (format!("{who} is working \u{b7} {}", clip(&a.text, 60)), theme().green)
            }
            Some(a) => (format!("{} is idle \u{b7} {}: {}", self.agent_name(), ago(epoch() - a.t), clip(&a.text, 48)), theme().text),
            None => (format!("{} is idle", self.agent_name()), theme().text),
        }
    }

    /// Bring the texture up to date; the desktop's size, or None while disconnected.
    fn upload_frame(&mut self, ctx: &egui::Context) -> Option<[usize; 2]> {
        let mut frame = self.vnc.frame.lock().unwrap();
        if !frame.connected || frame.width == 0 {
            return None;
        }
        let size = [frame.width, frame.height];
        let dirty = frame.dirty.take();
        match &mut self.texture {
            Some(tex) if !frame.resized => {
                let Some([x0, y0, x1, y1]) = dirty.filter(|[x0, y0, x1, y1]| x1 > x0 && y1 > y0) else { return Some(size) };
                let mut pixels = Vec::with_capacity((x1 - x0) * (y1 - y0));
                for row in y0..y1 {
                    pixels.extend_from_slice(&frame.pixels[row * size[0] + x0..row * size[0] + x1]);
                }
                tex.set_partial([x0, y0], ColorImage::new([x1 - x0, y1 - y0], pixels), SCREEN);
            }
            tex => {
                let image = ColorImage::new(size, frame.pixels.clone());
                match tex {
                    Some(tex) => tex.set(image, SCREEN),
                    None => *tex = Some(ctx.load_texture(format!("screen-{}", self.name), image, SCREEN)),
                }
                frame.resized = false;
            }
        }
        self.generation += 1;
        Some(size)
    }

    /// Paint the screen as large as `area` allows; where it went, its size and scale.
    pub fn paint(&mut self, ui: &egui::Ui, area: Rect) -> Option<Screen> {
        let Some(size) = self.upload_frame(ui.ctx()).filter(|_| self.running) else {
            let error = self.vnc.frame.lock().unwrap().error.clone();
            message(ui, area, &match (error, self.status["error"].as_str()) {
                _ if self.broken => {
                    let what = self.status["problem"].as_str().unwrap_or("A part of this desktop has died");
                    format!("{what}\nTurn it off and on again with the switch above.")
                }
                (_, Some(why)) if !self.running => format!("This desktop stopped: {why}\nTurn it on with the switch above."),
                _ if !self.running => "This desktop is off. Turn it on with the switch above.".to_owned(),
                (Some(e), _) => format!("Connecting to the agent desktop… ({e})"),
                _ => "Connecting to the agent desktop…".to_owned(),
            });
            return None;
        };
        let desktop = Vec2::new(size[0] as f32, size[1] as f32);
        let scale = (area.size() / desktop).min_elem().max(0.01);
        let rect = Rect::from_center_size(area.center(), desktop * scale);
        if let Some(tex) = &self.texture {
            ui.painter().image(tex.id(), rect, FULL_UV, Color32::WHITE);
        }
        Some(Screen { rect, size, scale })
    }
}

/// What to say where a screen would be.
pub fn message(ui: &egui::Ui, area: Rect, text: &str) {
    let mut job = LayoutJob::simple(text.to_owned(), FontId::proportional(15.0), theme().overlay1, (area.width() * 0.8).min(700.0));
    job.halign = Align::Center;
    let lines = ui.painter().layout_job(job);
    ui.painter().galley(area.center() - Vec2::new(0.0, lines.size().y / 2.0), lines, theme().overlay1);
}

fn read_activity(path: &Path) -> Vec<Activity> {
    let entry = |line: &str| {
        let v: Value = serde_json::from_str(line).ok()?;
        let text = |key: &str| v[key].as_str().map(str::to_owned);
        Some(Activity {
            t: v["t"].as_f64().unwrap_or(0.0),
            who: text("who").unwrap_or_else(|| "agent".into()),
            text: text("text").unwrap_or_default(),
            by: text("by"),
            error: text("error"),
        })
    };
    let mut activity: Vec<Activity> = tail(path, 256 * 1024).lines().filter_map(entry).collect();
    activity.drain(..activity.len().saturating_sub(500));
    activity
}

/// The last `max` bytes of a file, from the first full line.
pub fn tail(path: &Path, max: u64) -> String {
    let mut bytes = Vec::new();
    let mut read = || {
        let mut file = File::open(path)?;
        let start = file.metadata()?.len().saturating_sub(max);
        file.seek(SeekFrom::Start(start))?;
        file.read_to_end(&mut bytes).map(|_| start)
    };
    let start = read().unwrap_or(0);
    let text = String::from_utf8_lossy(&bytes);
    match text.split_once('\n') {
        Some((_, rest)) if start > 0 => rest.to_owned(),
        _ => text.into_owned(),
    }
}

/// On one line and at most `max` characters, with an ellipsis when cut.
pub fn clip(text: &str, max: usize) -> String {
    let line = squeeze(text);
    if line.chars().count() <= max { line } else { format!("{}\u{2026}", cut(&line, max - 1)) }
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
