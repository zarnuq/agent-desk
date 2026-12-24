//! What the pane has `agent-desk` do, in the background and one at a time, and the toolbar
//! that asks for it: the runner, the Apps menu, Take over and Stop agent.

use super::session::{tail, Session};
use super::theme::theme;
use super::{row, App, Mode, NARROW};
use crate::util::exe;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Button, Key, Label, Layout, RichText, TextEdit};

/// An app the person started, watched for a moment: one that dies at once shows no window.
struct Launch {
    session: String,
    pid: i64,
    line: String,
    at: Instant,
}

#[derive(Default)]
struct State {
    busy: bool,
    /// Why the last one failed.
    error: Option<String>,
    launch: Option<Launch>,
}

pub struct Commands {
    /// As it was at the start: after an update /proc/self/exe names a deleted file.
    exe: PathBuf,
    state: Arc<Mutex<State>>,
}

impl Commands {
    pub fn new() -> Self {
        Self { exe: exe(), state: Default::default() }
    }

    pub fn busy(&self) -> bool {
        self.state.lock().unwrap().busy
    }

    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap().error.clone()
    }

    pub fn dismiss(&self) {
        self.state.lock().unwrap().error = None;
    }

    /// Say how the last app started here ended, if it failed right away.
    pub fn check_launch(&self, sessions: &[Session]) {
        let mut state = self.state.lock().unwrap();
        let Some(l) = &state.launch else { return };
        let session = sessions.iter().find(|s| s.name == l.session);
        let Some((s, code)) = session.and_then(|s| Some((s, s.exit_code(l.pid)?))) else {
            if l.at.elapsed() > Duration::from_secs(10) {
                state.launch = None;
            }
            return;
        };
        if code != 0 {
            let log = tail(&s.root.join(format!("app-{}.log", l.pid)), 4096);
            let why = log.lines().rev().find(|x| !x.trim().is_empty()).map(|x| format!(": {}", x.trim())).unwrap_or_default();
            state.error = Some(format!("{}: {} ended with code {code}{why}", l.session, l.line));
        }
        state.launch = None;
    }

    /// `agent-desk -s SESSIONS ARGS`. `as_user`: the runner's own run/close/focus.
    pub fn run<S: AsRef<str>>(&self, ctx: &egui::Context, base: &Path, sessions: &str, args: &[S], as_user: bool) {
        {
            let mut state = self.state.lock().unwrap();
            if state.busy {
                return;
            }
            *state = State { busy: true, ..Default::default() };
        }
        let mut command = Command::new(&self.exe);
        command.args(["-s", sessions]).args(args.iter().map(AsRef::as_ref)).env("AGENT_DESK_RUNTIME", base);
        // An agent may have opened this pane: what the person does isn't in its name.
        command.env_remove("AGENT_DESK_CLAIM").env_remove("AGENT_DESK_AS");
        if as_user {
            command.env("AGENT_DESK_AS_USER", "1");
        } else {
            command.env_remove("AGENT_DESK_AS_USER");
        }
        let (state, ctx, session, exe) = (self.state.clone(), ctx.clone(), sessions.to_owned(), self.exe.clone());
        let line = args.last().map(|a| a.as_ref().to_owned()).filter(|_| args[0].as_ref() == "run");
        thread::spawn(move || {
            let (mut error, mut launch) = (None, None);
            match command.output() {
                Ok(o) if o.status.success() => {
                    let pid = String::from_utf8_lossy(&o.stdout).trim().parse().ok();
                    launch = line.zip(pid).map(|(line, pid)| Launch { session, pid, line, at: Instant::now() });
                }
                Ok(o) => {
                    let text = String::from_utf8_lossy(&o.stderr);
                    error = Some(format!("{session}: {}", text.trim().trim_start_matches("agent-desk: ")));
                }
                Err(e) => error = Some(format!("{}: {e}", exe.display())),
            }
            *state.lock().unwrap() = State { busy: false, error, launch };
            ctx.request_repaint();
        });
    }
}

impl App {
    /// `agent-desk ARGS` for the open session.
    pub(super) fn act<S: AsRef<str>>(&self, ctx: &egui::Context, args: &[S], as_user: bool) {
        self.commands.run(ctx, &self.base, &self.session().name, args, as_user);
    }

    /// Start what was typed or picked, through a shell.
    fn launch(&self, ctx: &egui::Context, line: &str) {
        self.act(ctx, &["run", "--", "sh", "-c", line], true);
    }

    /// Take over, or Hand back when the person already has control.
    pub(super) fn toggle_control(&mut self, ctx: &egui::Context) {
        if self.mode == Mode::Grid {
            self.mode = Mode::Single; // tiles take no input: show what is being taken over
        }
        let controlled = self.controlled();
        let names = controlled.iter().map(|&i| self.sessions[i].name.as_str()).collect::<Vec<_>>().join(",");
        if self.in_control() {
            self.input.release(); // also lets go of the Ctrl+Alt the chord held
            for i in controlled {
                self.sessions[i].hand_back();
            }
            self.commands.run(ctx, &self.base, &names, &["resume"], false);
        } else {
            self.commands.run(ctx, &self.base, &names, &["view", "--control", "--no-open"], false);
        }
    }

    /// The agent's state and the runner on the left, what holds or drives it on the right,
    /// which is laid out first: a narrow pane cuts the state short, never those.
    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui, busy: bool) {
        let ctx = ui.ctx().clone();
        let live = self.session().running && !busy;
        let narrow = ui.available_width() < NARROW;
        row(ui, 28.0, Layout::right_to_left(Align::Center), |ui| {
            let driving = self.in_control();
            let (label, hint) = if driving {
                ("Hand back", "Stop sending your input and resume the agent (Ctrl+Alt+Space)")
            } else {
                ("Take over", "Pause the agent and use the desktop yourself (Ctrl+Alt+Space)")
            };
            let control = Button::new(RichText::new(label).color(theme().base).strong()).fill(theme().mauve);
            if ui.add_enabled(live, control).on_hover_text(hint).clicked() {
                self.toggle_control(&ctx);
            }
            if self.session().paused() && !driving {
                if ui.add_enabled(live, Button::new("Resume agent")).clicked() {
                    self.act(&ctx, &["resume"], false);
                }
            } else if ui
                .add_enabled(live && !driving, Button::new("Stop agent"))
                .on_hover_text("Refuse the agent's input until you resume it")
                .clicked()
            {
                self.act(&ctx, &["pause"], false);
            }
            if !narrow {
                ui.toggle_value(&mut self.logs.shown, "Logs");
                ui.add_enabled_ui(self.mode == Mode::Single, |ui| ui.toggle_value(&mut self.show_history, "History"));
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| self.runner(ui, live));
        });
    }

    fn runner(&mut self, ui: &mut egui::Ui, live: bool) {
        let ctx = ui.ctx().clone();
        let width = ui.available_width();
        let (field, button) = if width >= 500.0 { (240.0, true) } else { (100.0, false) }; // Enter runs it too
        let shown = width >= 300.0;
        let (headline, color) = self.session().headline();
        let label = ui.scope(|ui| {
            // Always as wide, or the field would move under the pointer with every action.
            ui.set_width(if shown { width - field - if button { 170.0 } else { 100.0 } } else { width });
            ui.add(Label::new(RichText::new(headline).strong().size(15.0).color(color)).truncate())
        });
        if let Some(last) = self.session().last_action() {
            label.inner.on_hover_text(&last.text);
        }
        if !shown {
            return;
        }
        ui.add_space(12.0);
        let on = self.session().running;
        let edit = TextEdit::singleline(&mut self.run_text).hint_text("Run in agent desktop, e.g. kitty").desired_width(field);
        let submit = ui.add_enabled(on, edit).lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let ready = live && !self.run_text.trim().is_empty();
        if (button && ui.add_enabled(ready, Button::new("Run")).clicked()) || (submit && ready) {
            let line = std::mem::take(&mut self.run_text);
            self.launch(&ctx, line.trim());
        }
        // Installed apps by name, from their .desktop entries; picking one runs
        // its Exec the same way the field does.
        if let Some(command) = ui.add_enabled_ui(live, |ui| self.apps.button(ui)).inner {
            self.launch(&ctx, &command);
        }
    }
}
