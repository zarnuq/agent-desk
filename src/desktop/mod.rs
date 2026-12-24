//! The supervisor: owns the private river/Reach session, its WayVNC servers and
//! the apps it launched, and serves the control socket. Commands are serialized.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::keys::{chord_symbols, press, us_chord, Rfb};
use crate::throwaway;
use crate::util::*;
use crate::watch::{drain, news, Watcher};

mod apps;
mod boot;
mod capture;
mod claim;
mod clipboard;
mod history;
mod input;
mod native;
mod obsidian;
mod opening;
mod procs;
mod serve;
mod windows;

pub use boot::{host_env, init};
pub use serve::serve;

use claim::Claim;
use obsidian::*;
use opening::{opener_env, shim_dir};
use procs::{Proc, Procs};
use windows::current_desktop;

pub const MUTATIONS: [&str; 20] = [
    "run", "obsidian-cli", "obsidian", "obsidian-reload", "key", "type", "move", "click", "scroll", "drag", "focus", "desktop", "send",
    "geometry", "close", "clip", "release", "kill", "press", "fill",
];
/// What requests this supervisor knows, for a client newer than it. 2: `click` with a count
/// and held keys, `clip` with files, jpeg shots.
pub const API: i64 = 2;
const BROWSER: &str = "browser"; // also a mutation: its gate shares the claim and pause checks
pub const SESSION_KEYS: [&str; 13] = [
    "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "AGENT_DESK_RUNTIME",
    "WAYLAND_DISPLAY", "DISPLAY", "AT_SPI_BUS_ADDRESS", "DBUS_SESSION_BUS_ADDRESS", "REACH_AGENT_SOCKET",
    "XDG_SESSION_TYPE", "XDG_CURRENT_DESKTOP", "PATH",
];
const SESSION_DATA_DIRS: &str = "XDG_DATA_DIRS";

/// What the user may do from the pane's runner whatever the agent's claim or pause.
const USER_COMMANDS: [&str; 6] = ["run", "close", "focus", "kill", "desktop", "send"];

pub fn is_mutation(command: &str) -> bool {
    MUTATIONS.contains(&command) || command == BROWSER
}

pub fn session_keys() -> impl Iterator<Item = &'static str> {
    SESSION_KEYS.into_iter().chain([SESSION_DATA_DIRS])
}

/// Is the pane open? One pane shows every session and holds the base dir's pane.lock.
pub fn pane_running(root: &Path) -> bool {
    let Ok(file) = File::open(base_of(root).join("pane.lock")) else { return false };
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
        return false; // closing the file drops the probe lock
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK)
}

pub struct Desktop {
    root: PathBuf,
    reach: PathBuf,
    width: u32,
    height: u32,
    wayvnc: PathBuf,
    real_config: bool,
    claim: Option<Claim>,
    clip_proc: Option<usize>,
    recorder: Option<usize>,
    recording_path: String,
    clip_bridge: Vec<usize>,
    procs: Procs,
    river: Option<usize>,
    vnc: Option<usize>,
    viewer_server: Option<usize>,
    rfb: Option<Rfb>,
    paused: bool,
    manual: bool,
    pub running: bool,
    env: Env,
    reach_pid: i64,
    reach_identity: String,
    reach_sha256: String,
    last_move: Option<Vec<String>>, // pointer target the next click's activity line names
    last_shot_logged: f64,
    last_windows: Value, // the last window list reach gave, reused while a `list` fails
    desktop: Option<i64>, // the one on screen; an older Reach leaves an empty one unknown
    last_own: f64,       // the same for commands of an agent that were carried out, bar the clipboard
    last_input: f64,     // monotonic time of the last command that acts on the desktop
    build: String,       // this supervisor's own binary, see `outdated`
    activity: u64,       // lines in activity.jsonl, so a watcher knows to read it again
    list_retry: f64,     // monotonic time before which a failed reach isn't asked again
}

impl Desktop {
    pub fn new(root: PathBuf, reach: &str, width: u32, height: u32, wayvnc: &str, real_config: bool) -> Self {
        Self {
            root,
            reach: fs::canonicalize(reach).unwrap_or_else(|_| PathBuf::from(reach)),
            width,
            height,
            wayvnc: PathBuf::from(wayvnc),
            real_config,
            claim: None,
            clip_proc: None,
            recorder: None,
            recording_path: String::new(),
            clip_bridge: Vec::new(),
            procs: Procs::default(),
            river: None,
            vnc: None,
            viewer_server: None,
            rfb: None,
            paused: false,
            manual: false,
            running: true,
            env: Env::new(),
            reach_pid: 0,
            reach_identity: String::new(),
            reach_sha256: String::new(),
            last_move: None,
            last_shot_logged: 0.0,
            last_windows: json!([]),
            desktop: None,
            build: build_of(std::process::id() as i64).unwrap_or_default(),
            activity: 0,
            last_own: 0.0,
            last_input: 0.0,
            list_retry: 0.0,
        }
    }

    pub fn healthy(&mut self) -> bool {
        let (river, vnc, view) = (self.river, self.vnc, self.viewer_server);
        self.procs.alive(river)
            && self.procs.alive(vnc)
            && self.procs.alive(view)
            && process_identity(self.reach_pid).ok().as_deref() == Some(self.reach_identity.as_str())
    }

    pub fn status(&mut self) -> Result<Value> {
        // A `list` that fails (reach busy or mid-reload, 5 s timeout) keeps the last
        // window list and says so; a dead reach is `healthy()`'s and river's to catch.
        // After a failure, wait 10 s before asking again: each attempt at a hung reach
        // costs the 5 s socket timeout, and the loop refreshes every second.
        let mut stale = Value::Null;
        if !self.env.is_empty() {
            if monotonic() < self.list_retry {
                stale = Value::from("window list from before: reach did not answer");
            } else {
                match reach_request(&self.env, "list") {
                    Ok(list) => {
                        self.desktop = current_desktop(&list);
                        self.last_windows = list["windows"].clone();
                    }
                    Err(e) => {
                        self.list_retry = monotonic() + 10.0;
                        stale = Value::from(format!("window list from before: {e}"));
                    }
                }
            }
        }
        let windows = self.last_windows.clone();
        let running = self.healthy();
        let claim = self.claim_info();
        let recording = self.procs.alive(self.recorder);
        let processes: Vec<Value> = self
            .procs
            .iter_mut()
            .map(|p| {
                let command = Path::new(&p.program).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                json!({"pid": p.pid(), "command": command, "exit": p.exit(), "app": p.app})
            })
            .collect();
        self.procs.prune(&[self.river, self.vnc, self.viewer_server]);
        Ok(json!({
            "ok": true, "session": session_of(&self.root), "desktop": self.desktop, "running": running, "paused": self.paused, "manual": self.manual,
            "windows": windows, "runtime": self.root.display().to_string(),
            "width": self.width, "height": self.height, "reach": self.reach.display().to_string(),
            "reach_pid": self.reach_pid, "reach_starttime": self.reach_identity, "reach_sha256": self.reach_sha256,
            "real_config": self.real_config, "claim": claim, "recording": recording,
            "processes": processes, "viewer": pane_running(&self.root), "stale": stale,
            "build": self.build, "api": API, "activity": self.activity,
        }))
    }

    /// The pane (`agent-desk pane`): it stays open across sessions and handoffs.
    fn open_viewer(&mut self) -> Result<()> {
        // An open pane switches to the session named here; a new one starts on it.
        fs::write(base_of(&self.root).join("pane.show"), session_of(&self.root))?;
        if pane_running(&self.root) {
            return Ok(());
        }
        let state = state_dir();
        fs::create_dir_all(&state)?;
        let log = OpenOptions::new().create(true).append(true).open(state.join("pane.log"))?;
        // setsid -f: the pane is nobody's child here, so stop never ends it and its
        // exit leaves no zombie in the supervisor.
        let status = run_timeout(
            Command::new("setsid")
                .arg("-f")
                .arg(exe())
                .arg("pane")
                .env("AGENT_DESK_RUNTIME", &self.root)
                .env_remove("AGENT_DESK_SESSION")
                .stdout(log.try_clone()?)
                .stderr(log),
            Duration::from_secs(5),
        );
        match status {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => bail!("could not start the pane: {}", String::from_utf8_lossy(&out.stderr).trim()),
            Err(e) => Err(e),
        }
    }

    pub fn handle(&mut self, command: &str, args: &[String], token: Option<&str>, user: bool, cwd: Option<&Path>) -> Result<Value> {
        // `-s a,b claim` hands out one variable holding every session's token.
        let ours = self.claim.as_ref().map(|c| c.token.clone());
        let token = token.and_then(|t| t.split(',').find(|t| Some(*t) == ours.as_deref()));
        let user = user && USER_COMMANDS.contains(&command);
        match command {
            "status" | "watch" => return self.status(), // `serve` keeps a watcher's connection
            "look" => {
                self.must_be_healthy()?;
                // The client reads the frames itself. It needs to know how long an app has had to
                // react, and whether this look is the acting agent's or a bystander's.
                let ours = self.claim_info().is_null() || token.is_some();
                return Ok(json!({"ok": true, "since_input": monotonic() - self.last_input, "since_own": monotonic() - self.last_own, "ours": ours}));
            }
            "note" => {
                if args.len() != 1 || args[0].chars().count() > 200 {
                    bail!("note requires one text of at most 200 characters");
                }
                return Ok(json!({"ok": true}));
            }
            "claim" => return self.claim(args, token),
            "unclaim" => return self.unclaim(token),
            _ => {}
        }
        // The user's own controls (view, pause, resume, stop) are never gated.
        // A look at another desktop switches to it for a moment: that takes the claim too.
        let switches = command == "shot" && args.iter().any(|a| a == "--desktop");
        if (is_mutation(command) || switches || command == "record") && !user {
            self.must_hold_claim(token)?;
        }
        if command == "stop" {
            self.running = false;
            return Ok(json!({"ok": true}));
        }
        self.must_be_healthy()?;
        if is_mutation(command) {
            self.last_input = monotonic();
        }
        // Under manual control the user runs clip himself to paste into the desktop.
        if (is_mutation(command) || switches) && self.paused && !user && !(command == "clip" && self.manual) {
            bail!("agent input is paused; resume explicitly before acting");
        }
        if is_mutation(command) && !user && command != "clip" {
            self.last_own = monotonic();
        }
        match command {
            "pause" | "resume" => self.pause(command == "pause"),
            "view" => self.view(args),
            "shot" => self.shot(args),
            "record" => self.record(args),
            "clip" => self.clip(args),
            // The browser client talks to Firefox itself; this is its gate: the claim
            // and pause checks above refuse it like any input.
            "browser" => Ok(json!({"ok": true})),
            "windows" => reach_request(&self.env, "list"),
            "focus" | "desktop" | "send" | "geometry" | "close" => self.window_command(command, args),
            "obsidian-reload" => self.reload_plugin(args),
            "obsidian-cli" => {
                if args.is_empty() {
                    bail!("obsidian-cli requires a command");
                }
                let owners = self.owned_obsidian();
                if owners.is_empty() {
                    bail!("no private Obsidian is running; start it with `agent-desk obsidian`");
                }
                Ok(json!({"ok": true, "output": self.obsidian_cli(args, &notes(), &owners)?}))
            }
            "controls" | "press" | "fill" => self.controls(command, args),
            "text" => self.terminal_text(args),
            "a11y" => self.a11y(args),
            "run" | "obsidian" => self.run_app(command, args, cwd),
            "kill" => {
                // `close` only asks a window to close; an app can answer with a dialog.
                // Windows carry no PID, so this ends a launched app by the PID
                // `run`/`obsidian` printed (its whole process group).
                let [pid] = args else { bail!("kill requires a PID printed by run/obsidian") };
                let app = pid.parse().ok().and_then(|pid| self.procs.app(pid));
                app.ok_or_else(|| anyhow!("{pid} is not a running app this desktop launched"))?.terminate();
                Ok(json!({"ok": true}))
            }
            _ => {
                self.input(command, args)?;
                Ok(json!({"ok": true}))
            }
        }
    }

    fn must_be_healthy(&mut self) -> Result<()> {
        if !self.healthy() {
            bail!("agent desktop is unhealthy; stop and start it again");
        }
        Ok(())
    }

    fn pause(&mut self, pause: bool) -> Result<Value> {
        self.rfb()?.release()?;
        self.paused = pause;
        if !pause && self.manual {
            self.manual = false; // the pane just stops sending
            self.set_clip_bridge(false)?;
        }
        Ok(json!({"ok": true, "paused": self.paused}))
    }

    fn view(&mut self, args: &[String]) -> Result<Value> {
        let no_open = args.iter().any(|a| a == "--no-open");
        let control = args.iter().any(|a| a == "--control");
        if control {
            self.rfb()?.release()?;
            self.paused = true;
        }
        // The view server stays up, so an open pane keeps its connection.
        self.manual = control;
        self.set_clip_bridge(self.manual)?;
        if !no_open {
            self.open_viewer()?;
        }
        Ok(json!({"ok": true, "manual": self.manual, "socket": self.root.join("view.vnc").display().to_string(), "viewer": if no_open { Value::Null } else { "pane".into() }}))
    }

    pub fn stop(&mut self) {
        if let Some(rfb) = self.rfb.as_mut() {
            rfb.close();
        }
        self.procs.terminate_all();
        throwaway::clear(&self.root);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn int(s: &str) -> Result<i64> {
    s.parse().map_err(|_| anyhow!("{s:?} is not a whole number"))
}

fn expand_user(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

/// Options a request carries before its operands, then an optional '--'.
pub fn leading_options(args: &[String], flags: &[&str], values: &[&str]) -> Result<(BTreeMap<String, String>, Vec<String>)> {
    let mut opts = BTreeMap::new();
    let mut i = 0;
    while i < args.len() && (flags.contains(&args[i].as_str()) || values.contains(&args[i].as_str())) {
        if flags.contains(&args[i].as_str()) {
            opts.insert(args[i].clone(), String::new());
            i += 1;
        } else if i + 1 >= args.len() {
            bail!("{} needs a value", args[i]);
        } else {
            opts.insert(args[i].clone(), args[i + 1].clone());
            i += 2;
        }
    }
    let rest = if args.get(i).map(String::as_str) == Some("--") { &args[i + 1..] } else { &args[i..] };
    Ok((opts, rest.to_vec()))
}
