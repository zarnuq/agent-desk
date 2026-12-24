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
mod commands;
mod compare;
mod icons;
mod input;
mod panels;
pub mod rfb;
mod session;
mod tabs;
mod theme;
mod view;

use crate::util::{base_of, home, runtime, session_names, session_of, write_json, MAIN};
use session::Session;
use theme::theme;

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, CentralPanel, Color32, Event, Frame, Key, Label, Layout, Margin, Panel, RichText, ScrollArea, Vec2};
use serde_json::json;

/// Below this width the title, the view modes and the panels' buttons make room.
const NARROW: f32 = 480.0;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Single,
    Grid,
    Compare,
}

struct App {
    base: PathBuf,
    /// Main first, then the named ones; `cur` is the open tab (Compare's left side).
    sessions: Vec<Session>,
    cur: usize,
    /// Another tab was opened: scroll to it.
    reveal: bool,
    mode: Mode,
    compare: compare::Compare,
    new_name: String,
    /// A session just asked for: its tab opens once it exists.
    open_next: Option<String>,
    /// The open tab as last written to pane.json, which the host's bar follows.
    published: String,
    next_poll: Instant,
    show_history: bool,
    logs: panels::Logs,
    run_text: String,
    apps: apps::Menu,
    /// The user's style.css as last applied.
    css: Option<String>,
    /// Windows (session, id) whose close was asked, dimmed until they leave the list (or 5 s pass).
    closing: HashMap<(String, i64), Instant>,
    commands: commands::Commands,
    input: input::Input,
    /// Which of the screens in view input was last placed on; a drag keeps it.
    on_screen: usize,
    /// When it last drew a frame; a visible pane does twice a second.
    shown: Instant,
}

impl App {
    fn new(ctx: &egui::Context, base: PathBuf, first: String) -> Self {
        let css = theme::read_user();
        theme::apply(ctx, css.as_deref());
        Self {
            css,
            sessions: vec![Session::new(&base, MAIN, ctx)],
            base,
            cur: 0,
            reveal: false,
            mode: Mode::Single,
            compare: Default::default(),
            new_name: String::new(),
            open_next: Some(first),
            published: String::new(),
            next_poll: Instant::now(),
            show_history: true,
            logs: Default::default(),
            run_text: String::new(),
            apps: Default::default(),
            closing: HashMap::new(),
            commands: commands::Commands::new(),
            input: input::Input::new(),
            on_screen: 0,
            shown: Instant::now(),
        }
    }

    fn session(&self) -> &Session {
        &self.sessions[self.cur]
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.sessions.iter().position(|s| s.name == name)
    }

    fn poll(&mut self, ctx: &egui::Context) {
        // At once on a push; on a timer for what isn't one (tabs, `view`, older supervisors).
        if Instant::now() < self.next_poll && !self.sessions.iter().any(Session::fresh) {
            return;
        }
        self.next_poll = Instant::now() + Duration::from_millis(500);
        self.sync_sessions(ctx);
        // The look follows style.css: edited, replaced or removed.
        let css = theme::read_user();
        if css != self.css {
            theme::apply(ctx, css.as_deref());
            self.compare.difference = None; // its marks are painted in the old red
            self.css = css;
        }
        let failed = self.commands.error().is_some();
        for s in &mut self.sessions {
            s.poll(failed);
        }
        self.commands.check_launch(&self.sessions);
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

    /// Tabs follow the session directories, whoever made or removed them.
    fn sync_sessions(&mut self, ctx: &egui::Context) {
        let names = session_names(&self.base);
        if names.iter().eq(self.sessions.iter().map(|s| &s.name)) {
            return;
        }
        let open = self.session().name.clone();
        let mut old: HashMap<String, Session> = self.sessions.drain(..).map(|s| (s.name.clone(), s)).collect();
        self.sessions = names.iter().map(|n| old.remove(n).unwrap_or_else(|| Session::new(&self.base, n, ctx))).collect();
        self.cur = self.index_of(&open).unwrap_or(0);
    }

    fn select(&mut self, i: usize) {
        if i != self.cur && self.mode == Mode::Compare && self.other_index() == Some(i) {
            self.compare.other = self.session().name.clone(); // its other side was picked: swap them
        }
        self.cur = i;
        self.reveal = true;
        if self.mode == Mode::Grid {
            self.mode = Mode::Single;
        }
    }
}

/// A row of a known height, so what comes first in it is centred as what follows.
fn row<R>(ui: &mut egui::Ui, height: f32, layout: Layout, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), height), layout, |ui| {
        ui.set_min_height(height);
        add(ui)
    }).inner
}

fn frame(fill: Color32, margin: impl Into<Margin>) -> Frame {
    Frame::new().fill(fill).inner_margin(margin)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        ctx.request_repaint_after(Duration::from_millis(500));
        let busy = self.commands.busy();
        // Consumed before the view forwards input, so the chord never reaches the desktop.
        // Held down it repeats, which would take over and hand back in turns.
        let chord = |wanted| ctx.input_mut(|i| {
            let mut pressed = false;
            i.events.retain(|e| match e {
                Event::Key { key, pressed: true, repeat, modifiers: m, .. } if *key == wanted && m.ctrl && m.alt && !m.shift => {
                    pressed |= !repeat;
                    false
                }
                _ => true,
            });
            pressed
        });
        if chord(Key::Space) && self.session().running && !busy {
            self.toggle_control(&ctx);
        }
        for (key, by) in [(Key::PageUp, self.sessions.len() - 1), (Key::PageDown, 1)] {
            if chord(key) {
                self.select((self.cur + by) % self.sessions.len());
            }
        }
        for (i, key) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9].into_iter().enumerate() {
            if i < self.sessions.len() && chord(key) {
                self.select(i);
            }
        }

        let across = Layout::left_to_right(Align::Center);
        let margin = Margin::symmetric(12, 8);
        let below = Margin { top: 0, ..margin }; // the row above has the space already
        Panel::top("title").frame(frame(theme().mantle, margin)).show(ui, |ui| self.title_row(ui, busy));
        if self.mode != Mode::Grid {
            Panel::top("windows").frame(frame(theme().mantle, below)).show(ui, |ui| {
                ScrollArea::horizontal().show(ui, |ui| row(ui, 28.0, across, |ui| self.windows_row(ui, busy)));
            });
        }
        Panel::top("toolbar").frame(frame(theme().base, margin)).show(ui, |ui| self.toolbar(ui, busy));
        if let Some(e) = self.commands.error() {
            Panel::top("error").frame(frame(theme().base, Margin::symmetric(12, 4))).show(ui, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if ui.button("Dismiss").clicked() {
                        self.commands.dismiss();
                    }
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.add_space(5.0); // level with the button's text
                        ui.add(Label::new(RichText::new(e).color(theme().red)).wrap());
                    });
                });
            });
        }
        if self.mode == Mode::Compare {
            Panel::top("compare").frame(frame(theme().base, margin)).show(ui, |ui| row(ui, 28.0, across, |ui| self.compare_bar(ui)));
        }
        if self.show_history && self.mode == Mode::Single && ui.available_width() >= 560.0 {
            Panel::right("history")
                .resizable(true)
                .default_size(330.0)
                .min_size(280.0)
                .frame(frame(theme().mantle, Margin::symmetric(14, 8)))
                .show(ui, |ui| panels::history(ui, self.session()));
        }
        if self.logs.shown {
            Panel::bottom("logs")
                .resizable(true)
                .default_size(220.0)
                .frame(frame(theme().crust, margin))
                .show(ui, |ui| self.logs.show(ui, &self.sessions[self.cur]));
        }
        CentralPanel::default().frame(frame(theme().crust, 8)).show(ui, |ui| self.view(ui));
        self.shown = Instant::now(); // at the end: a long text on its way through wtype takes a while
    }

    /// Ctrl+C, X and V go to the desktop as keys; in the pane's own fields they are the
    /// clipboard's, which egui is built without here.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // On an empty desktop a hidden pane still gets the keys, and eframe saves them for the
        // next frame: they are not for the agent's desktop, and what was held is let go.
        let hidden = self.shown.elapsed() > Duration::from_secs(1);
        if hidden {
            raw.events.retain(|e| !matches!(e, Event::Key { pressed: true, .. } | Event::Text(_)));
        }
        if hidden || !raw.focused {
            self.input.release();
        }
        if !self.input.keys {
            input::clipboard_events(ctx, &mut raw.events);
        }
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        for command in &output.platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                input::copy(text);
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.input.release();
    }
}

/// One pane for all sessions: the supervisor's `view` checks this lock before launching one.
fn single_instance(base: &Path) -> Option<File> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(base).ok()?;
    let file = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(base.join("pane.lock")).ok()?;
    // `pane_running` probes with a brief shared lock; retry past that window.
    for _ in 0..20 {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Some(file);
        }
        thread::sleep(Duration::from_millis(50));
    }
    None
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
    eframe::run_native("Agent desk", options, Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx, base, first)))))
        .map_err(|e| anyhow::anyhow!("{e}"))
}
