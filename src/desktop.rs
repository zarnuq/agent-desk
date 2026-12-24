//! The supervisor: owns the private river/Reach session, its WayVNC servers and
//! the apps it launched, and serves the control socket. Commands are serialized.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::keys::{chord_symbols, press, us_chord, Rfb};
use crate::util::*;

pub const MUTATIONS: [&str; 18] = [
    "run", "obsidian-cli", "obsidian", "obsidian-reload", "key", "type", "move", "click", "scroll", "drag", "focus", "desktop", "send",
    "geometry", "close", "clip", "release", "kill",
];
const BROWSER: &str = "browser"; // also a mutation: its gate shares the claim and pause checks
const CLAIM_TTL: u64 = 300; // idle seconds before an unreleased claim lapses
pub const SESSION_KEYS: [&str; 13] = [
    "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "AGENT_DESK_RUNTIME",
    "WAYLAND_DISPLAY", "DISPLAY", "AT_SPI_BUS_ADDRESS", "DBUS_SESSION_BUS_ADDRESS", "REACH_AGENT_SOCKET",
    "XDG_SESSION_TYPE", "XDG_CURRENT_DESKTOP", "PATH",
];
const SESSION_DATA_DIRS: &str = "XDG_DATA_DIRS";
const HOST_ENDPOINTS: [&str; 16] = [
    "DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DBUS_SESSION_BUS_ADDRESS", "AT_SPI_BUS_ADDRESS", "SWAYSOCK",
    "REACH_AGENT_SOCKET", "YDOTOOL_SOCKET", "DBUS_STARTER_ADDRESS", "DBUS_STARTER_BUS_TYPE", "SESSION_MANAGER",
    "XAUTHORITY", "DESKTOP_STARTUP_ID", "XDG_ACTIVATION_TOKEN", "QT_IM_MODULE", "GTK_IM_MODULE",
];

/// What the user may do from the pane's runner whatever the agent's claim or pause.
const USER_COMMANDS: [&str; 6] = ["run", "close", "focus", "kill", "desktop", "send"];

fn is_mutation(command: &str) -> bool {
    MUTATIONS.contains(&command) || command == BROWSER
}

pub fn session_keys() -> impl Iterator<Item = &'static str> {
    SESSION_KEYS.into_iter().chain([SESSION_DATA_DIRS])
}

/// Private Obsidian opens the real vault (files 1:1) with its own config folder,
/// a per-device override, so the host app's workspace and plugin builds are
/// never touched.
/// The vault the private Obsidian opens: `$AGENT_DESK_VAULT`, else the one the
/// host Obsidian has open (its obsidian.json), else its most recent, else ~/notes.
fn notes() -> PathBuf {
    if let Some(v) = std::env::var("AGENT_DESK_VAULT").ok().filter(|v| !v.is_empty()) {
        return expand_user(&v);
    }
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    vault_from(&read_json(&config.join("obsidian/obsidian.json")).unwrap_or_default()).unwrap_or_else(|| home().join("notes"))
}

/// The open vault in an obsidian.json, else the most recently opened one.
fn vault_from(config: &Value) -> Option<PathBuf> {
    let vaults = config["vaults"].as_object()?;
    let path = |v: &Value| v["path"].as_str().map(PathBuf::from);
    vaults
        .values()
        .find(|v| v["open"].as_bool() == Some(true))
        .and_then(path)
        .or_else(|| vaults.values().max_by_key(|v| v["ts"].as_i64().unwrap_or(0)).and_then(path))
}
/// Per session: two Obsidians on one config folder would overwrite each other's
/// workspace and plugin build, so a comparison would compare one build with itself.
fn agent_config(root: &Path) -> String {
    match session_of(root).as_str() {
        MAIN => ".obsidian-agent".into(),
        name => format!(".obsidian-agent-{name}"),
    }
}

pub fn host_env() -> Env {
    std::env::vars().collect()
}

pub fn base_env() -> Env {
    let mut env = host_env();
    for key in HOST_ENDPOINTS {
        env.remove(key);
    }
    env.remove("AGENT_DESK_SESSION"); // would outrank the AGENT_DESK_RUNTIME apps get
    for (k, v) in [
        ("XDG_SESSION_TYPE", "wayland"),
        ("XDG_CURRENT_DESKTOP", "river"),
        ("QT_QPA_PLATFORM", "wayland"),
        ("GDK_BACKEND", "wayland"),
        ("ELECTRON_OZONE_PLATFORM_HINT", "wayland"),
    ] {
        env.insert(k.into(), v.into());
    }
    env
}

/// Is the pane open? One pane shows every session and holds the base dir's pane.lock.
pub fn pane_running(root: &Path) -> bool {
    let Ok(file) = File::open(base_of(root).join("pane.lock")) else { return false };
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
        return false; // closing the file drops the probe lock
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK)
}

/// An owned child: its own session and process group.
struct Proc {
    child: Child,
    program: String,
}

impl Proc {
    fn pid(&self) -> i32 {
        self.child.id() as i32
    }
    fn exit(&mut self) -> Option<i32> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(status.code().unwrap_or_else(|| -std::os::unix::process::ExitStatusExt::signal(&status).unwrap_or(0))),
            Ok(None) => None,
            Err(_) => Some(-1),
        }
    }
    fn alive(&mut self) -> bool {
        self.exit().is_none()
    }
}

fn wait_for(child: &mut Child, timeout: f64) -> bool {
    let deadline = monotonic() + timeout;
    while monotonic() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return true;
        }
        sleep(0.02);
    }
    matches!(child.try_wait(), Ok(Some(_)))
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
    apps: Vec<i32>, // pids of processes started by run/obsidian: the only ones `kill` may end
    procs: Vec<Proc>,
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
    list_retry: f64,     // monotonic time before which a failed reach isn't asked again
}

struct Claim {
    name: String,
    token: String,
    ttl: u64,
    last: f64,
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
            apps: Vec::new(),
            procs: Vec::new(),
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
            list_retry: 0.0,
        }
    }

    fn spawn(&mut self, args: &[String], env: &Env, name: &str) -> Result<usize> {
        self.spawn_in(args, env, name, &home())
    }

    fn spawn_in(&mut self, args: &[String], env: &Env, name: &str, cwd: &Path) -> Result<usize> {
        let log = OpenOptions::new().create(true).append(true).mode(0o600).open(self.root.join(format!("{name}.log")))?;
        let mut cmd = Command::new(&args[0]);
        cmd.args(&args[1..])
            .env_clear()
            .envs(env)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        new_session(&mut cmd);
        let child = cmd.spawn().map_err(|e| anyhow!("{}: {e}", args[0]))?;
        self.procs.push(Proc { child, program: args[0].clone() });
        Ok(self.procs.len() - 1)
    }

    fn alive(&mut self, idx: Option<usize>) -> bool {
        idx.is_some_and(|i| self.procs[i].alive())
    }

    fn terminate(&mut self, idx: Option<usize>) {
        let Some(i) = idx else { return };
        let proc = &mut self.procs[i];
        if !proc.alive() {
            return;
        }
        let pid = proc.pid();
        unsafe { libc::killpg(pid, libc::SIGTERM) };
        if !wait_for(&mut proc.child, 3.0) {
            unsafe { libc::killpg(pid, libc::SIGKILL) };
            wait_for(&mut proc.child, 3.0);
        }
    }

    fn rfb(&mut self) -> Result<&mut Rfb> {
        self.rfb.as_mut().ok_or_else(|| anyhow!("agent desktop input is not connected"))
    }

    pub fn release_input(&mut self) {
        if let Some(rfb) = self.rfb.as_mut() {
            let _ = rfb.release();
        }
    }

    /// Sync text between the host clipboard and the private one while Miles has control.
    /// Direct Wayland-to-Wayland: the VNC clipboard depends on the host's Xwayland bridge,
    /// which doesn't serve the selection here.
    fn set_clip_bridge(&mut self, on: bool) -> Result<()> {
        if !on {
            for i in std::mem::take(&mut self.clip_bridge) {
                self.terminate(Some(i));
            }
            return Ok(());
        }
        let bridge = self.clip_bridge.clone();
        if bridge.into_iter().any(|i| self.procs[i].alive()) {
            return Ok(());
        }
        // wl-paste --watch runs this per change with the new text on stdin; copy it to the other
        // side only if it differs, so the reverse watcher's echo stops there.
        let sync = "new=$(cat; printf x); \
            cur=$(WAYLAND_DISPLAY=\"$DST_WD\" XDG_RUNTIME_DIR=\"$DST_RT\" wl-paste -n --type text 2>/dev/null; printf x); \
            [ \"$new\" = \"$cur\" ] && exit 0; \
            printf %s \"${new%x}\" | WAYLAND_DISPLAY=\"$DST_WD\" XDG_RUNTIME_DIR=\"$DST_RT\" wl-copy --type text/plain";
        let host = host_env();
        let private = self.env.clone();
        for (name, src, dst, delay) in [("clip-in", &host, &private, "0"), ("clip-out", &private, &host, "1")] {
            let mut env = src.clone();
            env.insert("DST_WD".into(), dst.get("WAYLAND_DISPLAY").cloned().unwrap_or_default());
            env.insert("DST_RT".into(), dst.get("XDG_RUNTIME_DIR").cloned().unwrap_or_default());
            // The outbound watcher starts a second later, so its first event sees the synced value.
            let script = format!("sleep {delay}; exec wl-paste --type text --watch sh -c '{sync}'");
            let i = self.spawn(&strings(&["sh", "-c", &script]), &env, name)?;
            self.clip_bridge.push(i);
        }
        Ok(())
    }

    fn wait_file(&mut self, path: &Path, idx: usize, timeout: f64) -> Result<()> {
        let deadline = monotonic() + timeout;
        while monotonic() < deadline {
            if let Some(code) = self.procs[idx].exit() {
                bail!("{} exited {code}; see {}", self.procs[idx].program, self.root.display());
            }
            if path.exists() {
                return Ok(());
            }
            sleep(0.05);
        }
        bail!("timed out waiting for {}; see {}", path.display(), self.root.display())
    }

    pub fn start(&mut self) -> Result<()> {
        for program in ["river", "grim", "dbus-run-session", "wlr-randr", "wtype"] {
            if which(program, None).is_none() {
                bail!("missing {program}");
            }
        }
        if !is_executable(&self.reach) {
            bail!("Reach is not executable: {}", self.reach.display());
        }
        // Each session starts with fresh logs (they used to append across
        // sessions, so an old session's lines read like the current one's).
        for entry in fs::read_dir(&self.root)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stale = (name.ends_with(".log") && name != "supervisor.log") // the client truncated that one
                || name.starts_with("capture-") || name.starts_with("ocr-") || name == "activity.jsonl";
            if stale {
                let _ = fs::remove_file(entry.path());
            }
        }
        let config = self.root.join("config/reach");
        if config.exists() {
            fs::remove_dir_all(&config)?;
        }
        fs::create_dir_all(&config)?;
        // The real session's top-level *.zon (Reach merges them by name), so its binds
        // decide which chords reach apps, as on the host. monitors.zon names physical
        // heads; the headless output ignores it. Brightness binds drive the host's real
        // backlight, which Reach opens even when headless. A reload would re-read
        // config from the host XDG_CONFIG_HOME that .env below hands to Reach's children.
        let host = PathBuf::from(app_dirs()[0].1.clone()).join("reach");
        if let Ok(dir) = fs::read_dir(&host) {
            for entry in dir.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".zon") || name == "monitors.zon" {
                    continue;
                }
                let text = fs::read_to_string(entry.path())?;
                let kept: String = text
                    .split_inclusive('\n')
                    .filter(|l| !l.contains(".action = .{ .brightness") && !l.contains(".action = .reload"))
                    .collect();
                fs::write(config.join(&name), kept)?;
            }
        }
        // Loaded last ("zz"): drop what would reach the host session. .env names the
        // host bus and BROWSER (a second Zen on its profile); autostart starts runsvdir
        // and loads host dconf; shake reads host /dev/input; headless outputs have no
        // gamma LUT. Agent defaults (not with --real-config): focus moves only on click
        // or `focus` (a parked pointer must not steal it), apps open on the current
        // desktop, windows fill the output with no gap or border offset.
        let agent = if self.real_config {
            ""
        } else {
            " .sloppy_focus = false, .rules = .{},\n .outer_gap = 0, .inner_gap = 0, .border_thickness = 0,\n"
        };
        let dirs: String = app_dirs()
            .iter()
            .map(|(k, v)| format!("  .{{ \"{k}\", {} }},\n", serde_json::to_string(v).unwrap()))
            .collect();
        fs::write(
            config.join("zz-agent-desk.zon"),
            format!(
                ".{{\n .env = .{{\n  .{{ \"XDG_CURRENT_DESKTOP\", \"river\" }}, .{{ \"XDG_SESSION_TYPE\", \"wayland\" }},\n  .{{ \"QT_QPA_PLATFORM\", \"wayland\" }},\n{dirs} }},\n .autostart = .{{}},\n .gamma = .{{ .temperature = 6500 }},\n .cursor = .{{ .shake = .{{ .enabled = false }} }},\n{agent}}}\n"
            ),
        )?;
        private_dir(&self.root.join("session"))?;
        let root = self.root.display().to_string();
        let mut env = base_env();
        env.insert("XDG_RUNTIME_DIR".into(), format!("{root}/session"));
        env.insert("XDG_CONFIG_HOME".into(), format!("{root}/config"));
        env.insert("XDG_CACHE_HOME".into(), format!("{root}/cache"));
        env.insert("REACH_AGENT_SOCKET".into(), format!("{root}/session/agent.sock"));
        env.insert("AGENT_DESK_RUNTIME".into(), root.clone());
        env.insert("WLR_BACKENDS".into(), "headless".into());
        env.insert("WLR_HEADLESS_OUTPUTS".into(), "1".into());
        // Prevent stale inherited renderer/backend options from adding devices.
        env.remove("WLR_DRM_DEVICES");
        env.remove("WLR_RENDER_DRM_DEVICE");
        let init = [exe().display().to_string(), "_init".into(), root.clone(), self.reach.display().to_string()]
            .iter()
            .map(|w| shell_quote(w))
            .collect::<Vec<_>>()
            .join(" ");
        let river = self.spawn(&strings(&["dbus-run-session", "--", "river", "-log-level", "info", "-c", &init]), &env, "river")?;
        self.river = Some(river);
        self.wait_file(&self.root.join("environment.json"), river, 12.0)?;
        self.env = base_env();
        if let Value::Object(map) = read_json(&self.root.join("environment.json"))? {
            for (k, v) in map {
                self.env.insert(k, v.as_str().unwrap_or_default().to_owned());
            }
        }
        let agent_sock = PathBuf::from(self.env.get("REACH_AGENT_SOCKET").cloned().unwrap_or_default());
        self.wait_file(&agent_sock, river, 12.0)?;
        let bus = run_checked(
            Command::new("gdbus")
                .args(["call", "--session", "--dest", "org.a11y.Bus", "--object-path", "/org/a11y/bus", "--method", "org.a11y.Bus.GetAddress"])
                .env_clear()
                .envs(&self.env),
            Duration::from_secs(8),
        )?;
        // gdbus prints a GVariant tuple: ('unix:path=…,guid=…',)
        let text = String::from_utf8_lossy(&bus.stdout);
        let address = text.split('\'').nth(1).ok_or_else(|| anyhow!("unexpected a11y bus reply {text:?}"))?;
        self.env.insert("AT_SPI_BUS_ADDRESS".into(), address.to_owned());
        let published: serde_json::Map<String, Value> =
            session_keys().filter_map(|k| self.env.get(k).map(|v| (k.to_owned(), Value::from(v.clone())))).collect();
        write_json(&self.root.join("environment.json"), &Value::Object(published))?;
        let info = reach_request(&self.env, "list")?;
        if info["protocol"].as_i64() != Some(1) {
            bail!("Reach agent protocol 1 is required");
        }
        self.reach_pid = info["pid"].as_i64().unwrap_or(0);
        self.reach_identity = process_identity(self.reach_pid)?;
        self.reach_sha256 = hex(&Sha256::digest(fs::read(&self.reach)?));
        run_checked(
            Command::new("wlr-randr")
                .args(["--output", "HEADLESS-1", "--custom-mode", &format!("{}x{}@60Hz", self.width, self.height), "--scale", "1"])
                .env_clear()
                .envs(&self.env),
            Duration::from_secs(8),
        )?;
        fs::write(self.root.join("wayvnc.conf"), "enable_auth=false\nxkb_layout=us\n")?;
        self.vnc = Some(self.start_vnc("input")?);
        let rfb = Rfb::connect(&self.root.join("input.vnc"))?;
        if (rfb.width as u32, rfb.height as u32) != (self.width, self.height) {
            bail!("virtual output did not reach the requested size");
        }
        self.rfb = Some(rfb);
        // One writable view server for the whole session: taking control used to restart
        // it read-write, which dropped every viewer. The pane sends no input unless manual.
        // The input server is already an unauthenticated writable socket in this 0700 dir.
        self.viewer_server = Some(self.start_vnc("view")?);
        // $XDG_RUNTIME_DIR is mounted noexec here, so the shim lives in state.
        let bin = shim_dir();
        fs::create_dir_all(&bin)?;
        let shim = bin.join("xdg-open");
        fs::write(&shim, "#!/bin/sh\nprintf '%s\\t%s\\n' \"$(date -Is)\" \"$*\" >> \"$AGENT_DESK_RUNTIME/opened.log\"\n")?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
        if which("xdg-open", self.app_env().get("PATH").map(String::as_str)) != Some(shim.clone()) {
            bail!("{} is not what apps would run as xdg-open (noexec mount?)", shim.display());
        }
        Ok(())
    }

    fn start_vnc(&mut self, name: &str) -> Result<usize> {
        let path = self.root.join(format!("{name}.vnc"));
        let ctl = self.root.join(format!("{name}.ctl"));
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&ctl);
        // The viewer gets 60 fps; wayvnc encodes only damaged frames over a local
        // socket, so an idle desktop costs nothing. The input server streams no frames.
        let fps = if name == "view" { "60" } else { "15" };
        let args = strings(&[
            &self.wayvnc.display().to_string(),
            "-r",
            "-C",
            &self.root.join("wayvnc.conf").display().to_string(),
            "-S",
            &ctl.display().to_string(),
            "-R",
            "-f",
            fps,
            "-o",
            "HEADLESS-1",
            "-n",
            "Agent desktop",
            "-u",
            &path.display().to_string(),
        ]);
        let mut env = self.env.clone();
        env.insert("WAYVNC_NO_CURSOR_CAPTURE".into(), "1".into());
        let idx = self.spawn(&args, &env, name)?;
        self.wait_file(&path, idx, 12.0)?;
        Ok(idx)
    }

    pub fn healthy(&mut self) -> bool {
        let (river, vnc, view) = (self.river, self.vnc, self.viewer_server);
        self.alive(river)
            && self.alive(vnc)
            && self.alive(view)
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
        let recorder = self.recorder;
        let recording = self.alive(recorder);
        let processes: Vec<Value> = self
            .procs
            .iter_mut()
            .map(|p| {
                let command = Path::new(&p.program).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                json!({"pid": p.pid(), "command": command, "exit": p.exit()})
            })
            .collect();
        Ok(json!({
            "ok": true, "session": session_of(&self.root), "desktop": self.desktop, "running": running, "paused": self.paused, "manual": self.manual,
            "windows": windows, "runtime": self.root.display().to_string(),
            "width": self.width, "height": self.height, "reach": self.reach.display().to_string(),
            "reach_pid": self.reach_pid, "reach_starttime": self.reach_identity, "reach_sha256": self.reach_sha256,
            "real_config": self.real_config, "claim": claim, "recording": recording,
            "processes": processes, "viewer": pane_running(&self.root), "stale": stale,
        }))
    }

    /// Environment for apps: private display/bus/runtime, the host's config and cache
    /// dirs, and an xdg-open that only logs (links must not open host browsers on
    /// their real profiles).
    fn app_env(&self) -> Env {
        let mut env = self.env.clone();
        for (k, v) in app_dirs() {
            env.insert(k.into(), v);
        }
        let path = env.get("PATH").cloned().unwrap_or_default();
        env.insert("PATH".into(), format!("{}:{path}", shim_dir().display()));
        env
    }

    fn owned_obsidian(&mut self) -> Vec<i32> {
        let apps = self.apps.clone();
        self.procs
            .iter_mut()
            .filter(|p| Path::new(&p.program).file_name().is_some_and(|n| n == "obsidian") && apps.contains(&p.pid()))
            .filter_map(|p| if p.alive() { Some(p.pid()) } else { None })
            .collect()
    }

    fn obsidian_cli(&mut self, args: &[String], cwd: &Path, owners: &[i32]) -> Result<String> {
        let path = PathBuf::from(self.env.get("XDG_RUNTIME_DIR").cloned().unwrap_or_default()).join(".obsidian-cli.sock");
        let mut cli = UnixStream::connect(&path)?;
        cli.set_read_timeout(Some(Duration::from_secs(15)))?;
        cli.set_write_timeout(Some(Duration::from_secs(15)))?;
        let (peer, uid) = peer_cred(cli.as_raw_fd())?;
        // Electron rewrites its process title/environment memory, so /proc/PID/environ
        // is not a reliable instance identity.
        if uid != unsafe { libc::getuid() } || !owners.contains(&unsafe { libc::getpgid(peer) }) {
            bail!("Obsidian CLI peer is not an owned private-session process");
        }
        let msg = json!({"argv": args, "tty": false, "cwd": cwd.display().to_string()});
        cli.write_all(format!("{msg}\n").as_bytes())?;
        let mut chunks = Vec::new();
        let mut block = [0u8; 65536];
        loop {
            let n = cli.read(&mut block)?;
            if n == 0 {
                break;
            }
            chunks.extend_from_slice(&block[..n]);
            if chunks.len() > 1024 * 1024 {
                bail!("Obsidian CLI output exceeds 1 MiB");
            }
        }
        let output = String::from_utf8(chunks)?;
        if ["Error:", "Command line interface is not enabled.", "Vault not found."].iter().any(|p| output.starts_with(p)) {
            bail!("{}", output.trim());
        }
        Ok(output)
    }

    fn obsidian_args(profile: &Path, vault: &Path) -> Vec<String> {
        strings(&[
            "obsidian",
            &format!("--user-data-dir={}", profile.display()),
            "--ozone-platform=wayland",
            "--enable-features=UseOzonePlatform",
            "--force-renderer-accessibility",
            &vault.display().to_string(),
        ])
    }

    /// Make sure the vault's per-device config folder and plugin trust are in the
    /// profile's localStorage before the vault opens: without them Obsidian uses (and
    /// writes) the real .obsidian. Checked from the scratch vault on every launch
    /// (~4 s); written only when missing, then read back by a fresh process, since a
    /// killed renderer loses unflushed localStorage.
    fn obsidian_override(&mut self, profile: &Path, scratch: &Path, notes_id: &str) -> Result<()> {
        let keys = [(format!("{notes_id}-config"), agent_config(&self.root)), (format!("enable-plugin-{notes_id}"), "true".to_owned())];
        let read = format!(
            "JSON.stringify([{}])",
            keys.iter().map(|(k, _)| format!("localStorage.getItem({})", Value::from(k.clone()))).collect::<Vec<_>>().join(",")
        );
        let write: String = keys
            .iter()
            .map(|(k, v)| format!("localStorage.setItem({},{});", Value::from(k.clone()), Value::from(v.clone())))
            .collect();
        let expected: Vec<Value> = keys.iter().map(|(_, v)| Value::from(v.clone())).collect();
        for attempt in ["check", "write", "verify"] {
            let env = self.app_env();
            let idx = self.spawn(&Self::obsidian_args(profile, scratch), &env, "app")?;
            let pid = self.procs[idx].pid();
            let mut result = Ok(false);
            let mut output = String::new();
            let deadline = monotonic() + 25.0;
            while monotonic() < deadline {
                let code = format!("code={}{read}", if attempt == "write" { write.as_str() } else { "" });
                match self.obsidian_cli(&strings(&["eval", &code]), scratch, &[pid]) {
                    Ok(out) => {
                        output = out;
                        break;
                    }
                    Err(_) => sleep(0.5),
                }
            }
            let parsed: Option<Value> = serde_json::from_str(output.strip_prefix("=> ").unwrap_or(&output)).ok();
            let ok = parsed.as_ref().and_then(Value::as_array).is_some_and(|a| *a == expected);
            // a clean quit flushes localStorage to disk
            let _ = self.obsidian_cli(&strings(&["eval", "code=window.close()"]), scratch, &[pid]);
            if !wait_for(&mut self.procs[idx].child, 10.0) {
                result = Err(anyhow!("scratch Obsidian did not quit; see app.log"));
            }
            self.terminate(Some(idx));
            result?;
            if ok && attempt != "write" {
                return Ok(());
            }
            if !ok && attempt != "check" {
                bail!("private Obsidian config override failed to {attempt}: {output:?}");
            }
        }
        Ok(())
    }

    fn claim_info(&mut self) -> Value {
        if let Some(c) = &self.claim {
            if monotonic() - c.last > c.ttl as f64 {
                self.claim = None;
            }
        }
        match &self.claim {
            None => Value::Null,
            Some(c) => json!({"name": c.name, "expires_in": (c.ttl as f64 - (monotonic() - c.last)).round() as i64}),
        }
    }

    /// One line of activity.jsonl, the pane's History. Fresh per session.
    pub fn log_activity(&self, who: &str, text: &str, by: Option<&str>, error: Option<&str>) -> Result<()> {
        let mut entry = json!({"t": (epoch() * 1000.0).round() / 1000.0, "who": who, "text": text});
        if let Some(by) = by {
            entry["by"] = by.into();
        }
        if let Some(e) = error {
            entry["error"] = e.chars().take(200).collect::<String>().into();
        }
        let mut log = OpenOptions::new().create(true).append(true).mode(0o600).open(self.root.join("activity.jsonl"))?;
        log.write_all(format!("{entry}\n").as_bytes())?;
        Ok(())
    }

    /// (who, text, by) for a request's activity line, or None for reads and pointer
    /// moves. Called before handle: unclaim drops the claim name and resume clears
    /// manual. Attribution follows the command, not the caller.
    pub fn describe(&mut self, command: &str, args: &[String], user: bool) -> Option<(String, String, Option<String>)> {
        if user && USER_COMMANDS.contains(&command) {
            let (_, text, _) = self.describe(command, args, false)?;
            let mut chars = text.chars();
            let lower = chars.next().map(|c| c.to_lowercase().chain(chars).collect()).unwrap_or_default();
            return Some(("you".into(), lower, None));
        }
        let you = |t: &str| Some(("you".to_owned(), t.to_owned(), None));
        match command {
            "note" => return args.first().map(|a| ("you".to_owned(), a.chars().take(120).collect(), None)),
            "pause" => return you("stopped the agent"),
            "resume" => return you(if self.manual { "handed back" } else { "resumed the agent" }),
            "view" => {
                if args.iter().any(|a| a == "--control") {
                    return you("took over");
                }
                if self.manual {
                    return you("switched to view only"); // plain view drops manual; the agent stays paused
                }
                return if args.iter().any(|a| a == "--no-open") { None } else { you("opened the viewer") };
            }
            "stop" => return Some(("system".into(), "Agent desktop stopped".into(), None)),
            "move" => {
                self.last_move = Some(args.iter().take(2).cloned().collect());
                return None;
            }
            _ => {}
        }
        let text = match command {
            "type" => {
                let (_, rest) = leading_options(args, &["--keycodes"], &["--hold", "--delay"]).ok()?;
                let typed = rest.first().cloned().unwrap_or_default();
                let shown: String = typed.chars().take(60).collect::<String>().replace('\n', " \u{23ce} ");
                let more = if typed.chars().count() > 60 { "\u{2026}" } else { "" };
                Some(format!("Typed \"{shown}{more}\""))
            }
            "key" => {
                let (opts, rest) = leading_options(args, &["--down", "--up"], &["--hold", "--delay", "--repeat"]).ok()?;
                let verb = if opts.contains_key("--down") { "Held" } else if opts.contains_key("--up") { "Released" } else { "Pressed" };
                let times = opts.get("--repeat").map(|r| format!(" \u{d7}{r}")).unwrap_or_default();
                Some(format!("{verb} {}{times}", rest.join(" ")))
            }
            "click" => {
                let at = match &self.last_move {
                    Some(m) if m.len() == 2 => format!(" at {}, {}", m[0], m[1]),
                    _ => String::new(),
                };
                Some(format!("Clicked {}{at}", args.first().map(String::as_str).unwrap_or("left")))
            }
            "scroll" => Some(format!("Scrolled {}", args.join(" "))),
            "drag" if args.len() == 4 => Some(format!("Dragged from {}, {} to {}, {}", args[0], args[1], args[2], args[3])),
            "run" => {
                let mut rest = if args.first().map(String::as_str) == Some("--") { &args[1..] } else { args };
                // `env VAR=x … prog`: name the program, not the environment.
                if rest.first().map(String::as_str) == Some("env") {
                    let skip = 1 + rest[1..].iter().take_while(|a| a.contains('=') || a.starts_with('-')).count();
                    rest = &rest[skip.min(rest.len())..];
                }
                if rest.len() == 3 && rest[0] == "sh" && rest[1] == "-c" {
                    let line: String = rest[2].chars().take(80).collect();
                    return Some(("agent".into(), format!("Opened {}", line.trim()), self.claim_info()["name"].as_str().map(str::to_owned)));
                }
                rest.first().map(|p| {
                    let name = Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let line: String = format!("{name} {}", rest[1..].join(" ")).chars().take(80).collect();
                    format!("Opened {}", line.trim())
                })
            }
            "obsidian" => Some("Opened Obsidian".into()),
            "obsidian-reload" => Some("Reloaded the Obsidian plugin".into()),
            "obsidian-cli" => Some(format!("Ran Obsidian command {}", args.first().map(String::as_str).unwrap_or(""))),
            "send" if args.len() == 2 => Some(format!("Sent window {} to desktop {}", args[0], args[1])),
            "focus" | "close" | "geometry" | "kill" | "desktop" if !args.is_empty() => Some(format!(
                "{}{}",
                match command {
                    "focus" => "Focused window ",
                    "close" => "Closed window ",
                    "geometry" => "Placed window ",
                    "kill" => "Ended app ",
                    _ => "Switched to desktop ",
                },
                args[0]
            )),
            "clip" => args.iter().find_map(|a| match a.as_str() {
                "set" => Some("Set the clipboard".to_owned()),
                "get" => Some("Read the clipboard".to_owned()),
                "clear" => Some("Cleared the clipboard".to_owned()),
                _ => None,
            }),
            "shot" => {
                // wait-idle and OCR poll shots; one line per 10 s is enough.
                if monotonic() - self.last_shot_logged < 10.0 {
                    return None;
                }
                self.last_shot_logged = monotonic();
                Some("Looked at the screen".into())
            }
            "record" => Some(if args.first().map(String::as_str) == Some("start") { "Started recording" } else { "Stopped recording" }.into()),
            // The helper sends [verb, description]; the description is built from
            // names only (no typed text or values) and capped here as well.
            "browser" => Some(match (args.first(), args.get(1)) {
                (_, Some(text)) if !text.trim().is_empty() => text.chars().filter(|c| !c.is_control()).take(100).collect(),
                (Some(verb), _) => format!("Used the browser ({verb})"),
                _ => "Used the browser".into(),
            }),
            "a11y" => Some("Read the accessibility tree".into()),
            "claim" if !args.is_empty() => Some(format!("{} claimed the desktop", args[0])),
            "unclaim" => {
                if self.claim_info().is_null() {
                    None
                } else {
                    Some("Released the desktop".into())
                }
            }
            _ => None,
        }?;
        let by = self.claim_info()["name"].as_str().map(str::to_owned);
        Some(("agent".into(), text, by))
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
        if command == "status" {
            return self.status();
        }
        if command == "note" {
            if args.len() != 1 || args[0].chars().count() > 200 {
                bail!("note requires one text of at most 200 characters");
            }
            return Ok(json!({"ok": true}));
        }
        if command == "claim" {
            if args.is_empty() || args.len() > 2 {
                bail!("claim requires NAME [IDLE_SECONDS]");
            }
            let held = self.claim_info();
            let holder = self.claim.as_ref().map(|c| c.token.clone());
            if !held.is_null() && token != holder.as_deref() {
                bail!("claimed by {} (lapses in {} s idle)", held["name"].as_str().unwrap_or(""), held["expires_in"]);
            }
            let ttl: u64 = if args.len() == 2 { args[1].parse().map_err(|_| anyhow!("claim idle time must be 10..3600 s"))? } else { CLAIM_TTL };
            if !(10..=3600).contains(&ttl) {
                bail!("claim idle time must be 10..3600 s");
            }
            let token = if held.is_null() { new_token()? } else { holder.unwrap_or_default() };
            self.claim = Some(Claim { name: args[0].clone(), token: token.clone(), ttl, last: monotonic() });
            return Ok(json!({"ok": true, "token": token}));
        }
        if command == "unclaim" {
            if !self.claim_info().is_null() && token != self.claim.as_ref().map(|c| c.token.as_str()) {
                bail!("claimed by {}; only its holder can release it", self.claim.as_ref().map(|c| c.name.as_str()).unwrap_or(""));
            }
            self.claim = None;
            return Ok(json!({"ok": true}));
        }
        // The user's own controls (view, pause, resume, stop) are never gated.
        // A look at another desktop switches to it for a moment: that takes the claim too.
        let switches = command == "shot" && args.iter().any(|a| a == "--desktop");
        if (is_mutation(command) || switches || command == "record") && !user {
            let held = self.claim_info();
            if !held.is_null() {
                if token != self.claim.as_ref().map(|c| c.token.as_str()) {
                    bail!(
                        "agent desktop is claimed by {}; set AGENT_DESK_CLAIM or wait ({} s idle left)",
                        held["name"].as_str().unwrap_or(""),
                        held["expires_in"]
                    );
                }
                if let Some(c) = self.claim.as_mut() {
                    c.last = monotonic();
                }
            }
        }
        if command == "stop" {
            self.running = false;
            return Ok(json!({"ok": true}));
        }
        if !self.healthy() {
            bail!("agent desktop is unhealthy; stop and start it again");
        }
        // Under manual control Miles uses clip himself to paste into the desktop.
        if (is_mutation(command) || switches) && self.paused && !user && !(command == "clip" && self.manual) {
            bail!("agent input is paused; resume explicitly before acting");
        }
        match command {
            "pause" | "resume" => {
                self.rfb()?.release()?;
                self.paused = command == "pause";
                if command == "resume" && self.manual {
                    self.manual = false; // the pane just stops sending
                    self.set_clip_bridge(false)?;
                }
                Ok(json!({"ok": true, "paused": self.paused}))
            }
            "view" => {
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
            "shot" => self.shot(args),
            "record" => self.record(args),
            "clip" => self.clip(args),
            // The browser client talks to Firefox itself; this is its gate: the claim
            // and pause checks above refuse it like any input.
            "browser" => Ok(json!({"ok": true})),
            "windows" => reach_request(&self.env, "list"),
            "send" if args.len() != 2 => bail!("send requires WINDOW_ID DESKTOP"),
            "focus" | "desktop" | "send" | "geometry" | "close" => {
                let line = [command].iter().map(|s| s.to_string()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
                reach_request(&self.env, &line)
                    .map_err(|e| if command == "send" && e.to_string() == "invalid command or arguments" { anyhow!("{e} (desktops are 1-9; a Reach from before 2026-12-23 has no `send`)") } else { e })
            }
            "obsidian-reload" => {
                // The edit-build-test loop without a restart: copy the build again and
                // turn the plugin off and on in the running private Obsidian.
                let owners = self.owned_obsidian();
                if owners.is_empty() {
                    bail!("no private Obsidian is running; start it with `agent-desk obsidian`");
                }
                let plugin =
                    plugin_dir(args, "obsidian-reload", &session_state(&self.root))?.ok_or_else(|| anyhow!("no plugin to reload; pass --plugin-dir PATH"))?;
                let build = install_plugin(&plugin, &notes().join(agent_config(&self.root)), &session_state(&self.root), &notes())?;
                let id = get_str(&build, "id").to_owned();
                let code = format!(
                    "(async () => {{ const p = app.plugins; await p.disablePlugin({id:?}); await p.loadManifests(); await p.enablePlugin({id:?}); \
                     return p.plugins[{id:?}] ? 'loaded ' + p.plugins[{id:?}].manifest.version : 'not loaded'; }})()"
                );
                let output = self.obsidian_cli(&["eval".into(), format!("code={code}")], &notes(), &owners)?;
                if !output.contains("loaded ") || output.contains("not loaded") {
                    bail!("{id} did not load after the reload: {}", output.trim());
                }
                Ok(json!({"ok": true, "id": id, "output": format!("reloaded {id}: {}\n", output.trim().trim_start_matches("=> "))}))
            }
            "obsidian-cli" => {
                if args.is_empty() {
                    bail!("obsidian-cli requires a command");
                }
                let owners = self.owned_obsidian();
                Ok(json!({"ok": true, "output": self.obsidian_cli(args, &notes(), &owners)?}))
            }
            "a11y" => {
                let helper = crate::helpers::path("a11y.py")?;
                let out = run_checked(
                    Command::new("/usr/bin/python3").arg(helper).args(args).env_clear().envs(&self.env),
                    Duration::from_secs(12),
                )?;
                Ok(json!({"ok": true, "accessibility": serde_json::from_slice::<Value>(&out.stdout)?}))
            }
            "run" | "obsidian" => self.run_app(command, args, cwd),
            "kill" => {
                // `close` only asks a window to close; an app can answer with a dialog.
                // Windows carry no PID, so this ends a launched app by the PID
                // `run`/`obsidian` printed (its whole process group).
                if args.len() != 1 {
                    bail!("kill requires a PID printed by run/obsidian");
                }
                let pid: i32 = args[0].parse().map_err(|_| anyhow!("{} is not a running app this desktop launched", args[0]))?;
                let idx = self.procs.iter_mut().position(|p| p.pid() == pid && p.alive());
                match idx {
                    Some(i) if self.apps.contains(&pid) => {
                        self.terminate(Some(i));
                        Ok(json!({"ok": true}))
                    }
                    _ => bail!("{} is not a running app this desktop launched", args[0]),
                }
            }
            _ => {
                self.input(command, args)?;
                Ok(json!({"ok": true}))
            }
        }
    }

    /// Screenshot another desktop without leaving this one: requests are serialized,
    /// so nothing else runs while it is up.
    fn shot(&mut self, args: &[String]) -> Result<Value> {
        let Some(i) = args.iter().position(|a| a == "--desktop") else { return self.shot_here(args) };
        let wanted = int(args.get(i + 1).ok_or_else(|| anyhow!("--desktop needs a number"))?)?;
        let mut args = args.to_vec();
        args.drain(i..i + 2);
        let list = reach_request(&self.env, "list")?;
        let Some(current) = current_desktop(&list) else {
            bail!("this Reach doesn't say which empty desktop is on screen, so there is no way back to it; use `desktop N` and `shot`");
        };
        if wanted == current {
            return self.shot_here(&args);
        }
        reach_request(&self.env, &format!("desktop {wanted}"))?;
        sleep(0.15); // river presents the switch, windows keep their last frame
        let result = self.shot_here(&args);
        let back = reach_request(&self.env, &format!("desktop {current}"));
        // `desktop` focuses the top window, which need not be the one that had focus.
        if let Some(id) = list["windows"].as_array().and_then(|ws| ws.iter().find(|w| w["focused"] == true)).and_then(|w| w["id"].as_i64()) {
            let _ = reach_request(&self.env, &format!("focus {id}"));
        }
        back?;
        result
    }

    fn shot_here(&mut self, args: &[String]) -> Result<Value> {
        let cursor = args.iter().any(|a| a == "--cursor");
        let mut args: Vec<String> = args.iter().filter(|a| *a != "--cursor").cloned().collect();
        let mut region = strings(&["-o", "HEADLESS-1"]);
        let mut scale = Vec::new();
        if args.first().map(String::as_str) == Some("--scale") && args.len() > 1 {
            let s: f64 = args[1].parse().map_err(|_| anyhow!("--scale needs a number"))?;
            scale = vec!["-s".to_owned(), py_float(s)];
            args.drain(..2);
        }
        if args.first().map(String::as_str) == Some("--region") && args.len() > 4 {
            let v: Vec<i64> = args[1..5].iter().map(|a| a.parse()).collect::<Result<_, _>>().map_err(|_| anyhow!("--region needs X Y W H"))?;
            region = vec!["-g".into(), format!("{},{} {}x{}", v[0], v[1], v[2], v[3])];
            args.drain(..5);
        }
        if args.first().map(String::as_str) == Some("--window") && args.len() > 1 {
            let wid: i64 = args[1].parse().map_err(|_| anyhow!("--window needs an id"))?;
            args.drain(..2);
            let list = reach_request(&self.env, "list")?;
            let w = list["windows"].as_array().and_then(|ws| ws.iter().find(|w| w["id"].as_i64() == Some(wid)).cloned());
            match w {
                Some(w) if w["visible"].as_bool() == Some(true) => {
                    region = vec!["-g".into(), format!("{},{} {}x{}", w["x"], w["y"], w["width"], w["height"])];
                }
                _ => bail!("window {wid} is not visible; focus it first"),
            }
        }
        if args.len() != 1 {
            bail!("shot requires one PNG path");
        }
        let target = std::path::absolute(PathBuf::from(&args[0]))?.display().to_string();
        let mut cmd = Command::new("grim");
        if cursor {
            cmd.arg("-c");
        }
        if target.ends_with(".ppm") {
            cmd.args(["-t", "ppm"]); // uncompressed: fast for polling
        }
        cmd.args(&scale).args(&region).arg(&target).env_clear().envs(&self.env);
        run_checked(&mut cmd, Duration::from_secs(10))?;
        Ok(json!({"ok": true, "path": target}))
    }

    fn record(&mut self, args: &[String]) -> Result<Value> {
        if args.len() == 2 && args[0] == "start" {
            let recorder = self.recorder;
            if self.alive(recorder) {
                bail!("already recording; record stop first");
            }
            let target = std::path::absolute(PathBuf::from(&args[1]))?.display().to_string();
            let env = self.env.clone();
            let idx = self.spawn(&strings(&["wf-recorder", "-y", "-o", "HEADLESS-1", "-f", &target]), &env, "record")?;
            self.recorder = Some(idx);
            sleep(0.5);
            if !self.procs[idx].alive() {
                bail!("wf-recorder exited; see record.log");
            }
            self.recording_path = target.clone();
            return Ok(json!({"ok": true, "path": target}));
        }
        if args == ["stop"] {
            let recorder = self.recorder;
            if !self.alive(recorder) {
                bail!("not recording");
            }
            let i = recorder.unwrap();
            unsafe { libc::killpg(self.procs[i].pid(), libc::SIGINT) }; // lets it finish the file
            if !wait_for(&mut self.procs[i].child, 15.0) {
                self.terminate(Some(i));
            }
            return Ok(json!({"ok": true, "path": self.recording_path}));
        }
        bail!("record start PATH | record stop")
    }

    fn clip(&mut self, args: &[String]) -> Result<Value> {
        // The private desktop's own clipboard; never bridged to the host's.
        let mut mime = "text/plain;charset=utf-8".to_owned();
        // Options come before '--'; everything after it is literal text.
        let (mut head, text): (Vec<String>, Vec<String>) = match args.iter().position(|a| a == "--") {
            Some(i) => (args[..i].to_vec(), args[i + 1..].to_vec()),
            None => (args.to_vec(), Vec::new()),
        };
        if let Some(i) = head.iter().position(|a| a == "--type") {
            mime = head.get(i + 1).cloned().ok_or_else(|| anyhow!("--type needs a MIME type"))?;
            head.drain(i..i + 2);
        }
        let args: Vec<String> = head.into_iter().chain(text).collect();
        let base = mime.split(';').next().unwrap_or("").to_owned();
        match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["set", value] => {
                let value = value.to_string();
                let old = self.clip_proc;
                self.terminate(old);
                let env = self.env.clone();
                self.clip_proc = Some(self.spawn(&strings(&["wl-copy", "--foreground", "--type", &mime, "--", &value]), &env, "clip")?);
                let deadline = monotonic() + 3.0;
                loop {
                    let types = run_timeout(Command::new("wl-paste").arg("--list-types").env_clear().envs(&self.env), Duration::from_secs(3))?;
                    if String::from_utf8_lossy(&types.stdout).split_whitespace().any(|t| t.starts_with(&base)) {
                        break;
                    }
                    let alive = self.alive(self.clip_proc);
                    if monotonic() > deadline || !alive {
                        bail!("clipboard did not take the text; see clip.log");
                    }
                    sleep(0.05);
                }
                Ok(json!({"ok": true}))
            }
            ["get"] => {
                let out = run_timeout(
                    Command::new("wl-paste").args(["--no-newline", "--type", &mime]).env_clear().envs(&self.env),
                    Duration::from_secs(5),
                )?;
                if !out.status.success() {
                    let e = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                    bail!("{}", if e.is_empty() { "clipboard is empty".to_owned() } else { e });
                }
                Ok(json!({"ok": true, "output": String::from_utf8_lossy(&out.stdout)}))
            }
            ["types"] => {
                let out = run_timeout(Command::new("wl-paste").arg("--list-types").env_clear().envs(&self.env), Duration::from_secs(5))?;
                Ok(json!({"ok": true, "output": String::from_utf8_lossy(&out.stdout)}))
            }
            ["clear"] => {
                let old = self.clip_proc;
                self.terminate(old);
                let _ = run_timeout(Command::new("wl-copy").arg("--clear").env_clear().envs(&self.env), Duration::from_secs(5));
                Ok(json!({"ok": true}))
            }
            _ => bail!("clip set TEXT | get | types | clear  [--type MIME]"),
        }
    }

    fn run_app(&mut self, command: &str, args: &[String], cwd: Option<&Path>) -> Result<Value> {
        let mut argv: Vec<String> = args.to_vec();
        if command == "obsidian" {
            let state = session_state(&self.root);
            let plugin = plugin_dir(args, "obsidian", &state)?;
            private_dir(&state)?;
            let scratch = state.join("vault"); // only to bootstrap the profile
            fs::create_dir_all(scratch.join(".obsidian"))?;
            let profile = state.join("obsidian");
            fs::create_dir_all(&profile)?;
            let profile_config = profile.join("obsidian.json");
            let mut settings = if profile_config.exists() { read_json(&profile_config)? } else { json!({}) };
            if !settings.is_object() {
                settings = json!({});
            }
            let notes = notes();
            let mut ids = BTreeMap::new();
            {
                let vaults = settings.as_object_mut().unwrap().entry("vaults").or_insert_with(|| json!({}));
                for vault in [&scratch, &notes] {
                    let id = hex(&Sha256::digest(vault.display().to_string().as_bytes()))[..16].to_owned();
                    if let Some(map) = vaults.as_object_mut() {
                        map.entry(id.clone())
                            .or_insert_with(|| json!({"path": vault.display().to_string(), "ts": (epoch() * 1000.0) as i64}));
                    }
                    ids.insert(vault.clone(), id);
                }
            }
            settings["cli"] = true.into();
            settings["updateDisabled"] = true.into();
            write_json(&profile_config, &settings)?;
            let config = notes.join(agent_config(&self.root));
            let running = !self.owned_obsidian().is_empty();
            if !running {
                // The real settings, theme, snippets, hotkeys and plugins as they are now;
                // workspace stays the agent's own. Symlinked dev plugins are copied so
                // their data.json writes stay here.
                copy_tree(&notes.join(".obsidian"), &config)?;
            }
            if let Some(plugin) = &plugin {
                install_plugin(plugin, &config, &state, &notes)?;
            }
            if !running {
                self.obsidian_override(&profile, &scratch, &ids[&notes])?;
            }
            argv = Self::obsidian_args(&profile, &notes);
        }
        if argv.first().map(String::as_str) == Some("--") {
            argv.remove(0);
        }
        if argv.is_empty() {
            bail!("run requires a command");
        }
        let env = self.app_env();
        // The caller's directory, as a shell would; one that is gone would stop
        // sandboxed apps from starting at all.
        let cwd = cwd.filter(|d| d.is_dir()).map(Path::to_path_buf).unwrap_or_else(home);
        let idx = self.spawn_in(&argv, &env, "app-new", &cwd)?;
        let pid = self.procs[idx].pid();
        // One log per launch, named by the PID `run` prints. Commands are serialized,
        // so no other launch can be writing app-new.log.
        fs::rename(self.root.join("app-new.log"), self.root.join(format!("app-{pid}.log")))?;
        self.apps.push(pid);
        Ok(json!({"ok": true, "pid": pid}))
    }

    fn input(&mut self, command: &str, args: &[String]) -> Result<()> {
        match command {
            "type" => {
                let (opts, rest) = leading_options(args, &["--keycodes"], &["--hold", "--delay"])?;
                if rest.len() != 1 || rest[0].chars().count() > 4000 {
                    bail!("type requires one literal string, at most 4000 characters");
                }
                let rfb = self.rfb()?;
                if !rfb.keys.is_empty() || rfb.buttons != 0 {
                    bail!("release held input before typing text");
                }
                if opts.contains_key("--keycodes") {
                    let chords: Vec<Vec<u32>> =
                        rest[0].chars().map(|c| us_chord(c).and_then(|ch| chord_symbols(&ch))).collect::<Result<_>>()?; // all checked before any key
                    let (hold, delay) = timing(&opts, chords.len())?;
                    for symbols in chords {
                        press(rfb, &symbols, hold)?;
                        sleep(delay);
                    }
                    return Ok(());
                }
                if !opts.is_empty() {
                    bail!("--hold/--delay apply to type --keycodes only");
                }
                // Seed an unheld Escape release so Chromium doesn't discard a leading
                // space assigned to wtype's first generated keycode.
                run_checked(
                    Command::new("wtype").args(["-p", "Escape", "-d", "2", "--", &rest[0]]).env_clear().envs(&self.env),
                    Duration::from_secs(20),
                )?;
            }
            "key" => {
                let (opts, rest) = leading_options(args, &["--down", "--up"], &["--hold", "--delay", "--repeat"])?;
                let repeat: i64 = opts.get("--repeat").map(|r| r.parse()).transpose().map_err(|_| anyhow!("--repeat needs a number"))?.unwrap_or(1);
                if rest.is_empty() || !(1..=100).contains(&repeat) {
                    bail!("key requires chords, e.g. Ctrl+Shift+p Return; --repeat 1..100");
                }
                let edge = opts.contains_key("--down") || opts.contains_key("--up");
                if edge && (opts.len() > 1 || rest.len() > 1) {
                    bail!("key --down/--up take one chord and no other option");
                }
                let one: Vec<Vec<u32>> = rest.iter().map(|c| chord_symbols(c)).collect::<Result<_>>()?;
                let chords: Vec<Vec<u32>> = (0..repeat).flat_map(|_| one.clone()).collect();
                let rfb = self.rfb()?;
                if opts.contains_key("--down") {
                    for &s in &chords[0] {
                        rfb.key(s, true)?;
                    }
                } else if opts.contains_key("--up") {
                    for &s in chords[0].iter().rev() {
                        rfb.key(s, false)?;
                    }
                } else {
                    let (hold, delay) = timing(&opts, chords.len())?;
                    for (i, symbols) in chords.iter().enumerate() {
                        press(rfb, symbols, hold)?;
                        if i + 1 < chords.len() {
                            sleep(delay);
                        }
                    }
                }
            }
            "move" => {
                if args.len() != 2 {
                    bail!("move requires X Y");
                }
                let (x, y) = (int(&args[0])?, int(&args[1])?);
                self.rfb()?.pointer(Some(x), Some(y), None)?;
            }
            "click" => {
                let button = match args.first().map(String::as_str).unwrap_or("left") {
                    "left" => 1,
                    "middle" => 2,
                    "right" => 4,
                    other => bail!("unknown button {other:?}; left|middle|right"),
                };
                let rfb = self.rfb()?;
                rfb.pointer(None, None, Some(button))?;
                sleep(0.035);
                rfb.pointer(None, None, Some(0))?;
            }
            "scroll" => {
                if args.is_empty() || args.len() > 2 {
                    bail!("scroll requires up|down|left|right [count]");
                }
                let button = match args[0].as_str() {
                    "up" => 8,
                    "down" => 16,
                    "left" => 32,
                    "right" => 64,
                    other => bail!("unknown scroll direction {other:?}"),
                };
                let count = if args.len() == 2 { int(&args[1])? } else { 1 };
                if !(1..=100).contains(&count) {
                    bail!("scroll count must be 1..100");
                }
                let rfb = self.rfb()?;
                for _ in 0..count {
                    rfb.pointer(None, None, Some(button))?;
                    rfb.pointer(None, None, Some(0))?;
                    sleep(0.01);
                }
            }
            "drag" => {
                if args.len() != 4 {
                    bail!("drag requires X1 Y1 X2 Y2");
                }
                let v: Vec<i64> = args.iter().map(|a| int(a)).collect::<Result<_>>()?;
                let (x1, y1, x2, y2) = (v[0], v[1], v[2], v[3]);
                let rfb = self.rfb()?;
                if !((0..rfb.width as i64).contains(&x2) && (0..rfb.height as i64).contains(&y2)) {
                    bail!("drag endpoint is outside the virtual output");
                }
                rfb.pointer(Some(x1), Some(y1), Some(0))?;
                rfb.pointer(None, None, Some(1))?;
                let mut result = Ok(());
                for i in 1..=20 {
                    let x = (x1 as f64 + (x2 - x1) as f64 * i as f64 / 20.0).round() as i64;
                    let y = (y1 as f64 + (y2 - y1) as f64 * i as f64 / 20.0).round() as i64;
                    if let Err(e) = rfb.pointer(Some(x), Some(y), None) {
                        result = Err(e);
                        break;
                    }
                    sleep(0.015);
                }
                rfb.pointer(None, None, Some(0))?;
                result?;
            }
            "release" => self.rfb()?.release()?,
            other => bail!("unknown command {other}"),
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(rfb) = self.rfb.as_mut() {
            rfb.close();
        }
        for i in (0..self.procs.len()).rev() {
            self.terminate(Some(i));
        }
    }
}

/// The desktop on screen: a Reach that says so, else the one a visible window is on.
fn current_desktop(list: &Value) -> Option<i64> {
    list["desktop"].as_i64().or_else(|| {
        list["windows"].as_array()?.iter().find(|w| w["visible"] == true)?["desktop"].as_i64()
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn int(s: &str) -> Result<i64> {
    s.parse().map_err(|_| anyhow!("invalid literal for int(): {s:?}"))
}

fn expand_user(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

fn shim_dir() -> PathBuf {
    state_dir().join("bin")
}

fn new_token() -> Result<String> {
    let mut bytes = [0u8; 12];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// copytree(symlinks=False, dirs_exist_ok=True) without workspace*.json and sync conflicts.
fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if (name.starts_with("workspace") && name.ends_with(".json")) || name.contains(".sync-conflict-") {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if fs::metadata(&from)?.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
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

/// --hold/--delay in ms (delay defaults to 15). zq: a long sequence blocks the
/// single-threaded supervisor (pause/stop wait for it) and the client's 90 s socket
/// timeout, so one call is capped at 60 s; a cancellable worker thread would lift that.
fn timing(opts: &BTreeMap<String, String>, count: usize) -> Result<(f64, f64)> {
    let ms = |name: &str, default: f64| -> Result<f64> {
        opts.get(name).map(|v| v.parse::<f64>().map_err(|_| anyhow!("{name} needs a number"))).transpose().map(|v| v.unwrap_or(default) / 1000.0)
    };
    let (hold, delay) = (ms("--hold", 0.0)?, ms("--delay", 15.0)?);
    if !((0.0..=2.0).contains(&hold) && (0.0..=2.0).contains(&delay)) {
        bail!("--hold and --delay must be 0..2000 ms");
    }
    if count as f64 * (hold + delay) > 60.0 {
        bail!("{count} keys at --hold + --delay would take over 60 s; split the call");
    }
    Ok((hold, delay))
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn accept_within(listener: &UnixListener, ms: i32) -> Result<Option<UnixStream>> {
    let mut pfd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let n = unsafe { libc::poll(&mut pfd, 1, ms) };
    if n < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::Interrupted {
            return Ok(None);
        }
        return Err(e.into());
    }
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(listener.accept()?.0))
}

fn handle_connection(desktop: &mut Desktop, conn: &mut UnixStream) -> Value {
    let result = (|| -> Result<(Value, Option<(String, String, Option<String>)>)> {
        let (_, uid) = peer_cred(conn.as_raw_fd())?;
        if uid != unsafe { libc::getuid() } {
            bail!("wrong user");
        }
        // 2 s for the whole request, not per read: the loop serves one client at a time.
        let message = receive_line(&mut Deadline { sock: conn, until: Instant::now() + Duration::from_secs(2) }, 65536)?;
        let command = message["command"].as_str().ok_or_else(|| anyhow!("'command'"))?.to_owned();
        let args: Vec<String> = message["args"]
            .as_array()
            .map(|a| a.iter().map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string())).collect())
            .unwrap_or_default();
        let token = message["claim"].as_str().map(str::to_owned);
        let user = message["user"].as_bool() == Some(true);
        let cwd = message["cwd"].as_str().map(PathBuf::from);
        let entry = desktop.describe(&command, &args, user);
        let result = desktop.handle(&command, &args, token.as_deref(), user, cwd.as_deref());
        Ok((result.unwrap_or_else(|e| { desktop.release_input(); json!({"ok": false, "error": e.to_string()}) }), entry))
    })();
    match result {
        Ok((value, entry)) => {
            if let Some((who, text, by)) = entry {
                let error = if value["ok"].as_bool() == Some(true) { None } else { value["error"].as_str() };
                let _ = desktop.log_activity(&who, &text, by.as_deref(), error);
            }
            value
        }
        Err(e) => {
            desktop.release_input();
            json!({"ok": false, "error": e.to_string()})
        }
    }
}

pub fn serve(root: PathBuf, reach: &str, width: u32, height: u32, wayvnc: &str, options: &Value) -> Result<()> {
    unsafe {
        libc::umask(0o077);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
    let me = std::process::id() as i64;
    let record = json!({"pid": me, "starttime": process_identity(me)?});
    write_json(&root.join("supervisor.json"), &record)?;
    let mut desktop = Desktop::new(root.clone(), reach, width, height, wayvnc, options["real_config"].as_bool() == Some(true));
    let mut failure: Option<String> = None;
    let outcome = (|| -> Result<()> {
        desktop.start()?;
        desktop.log_activity("system", "Agent desktop started", None, None)?;
        let listener = UnixListener::bind(root.join("control.sock"))?;
        write_json(&root.join("supervisor.json"), &record)?;
        let mut last_status = String::new();
        let mut last_refresh = Instant::now() - Duration::from_secs(10);
        // A command's effect on the window list lands just after its reply (a
        // close is a request the app answers), so for 2 s after one the status
        // refreshes every 100 ms: the bar drops a closed window in ~0.1 s, not ~1 s.
        let mut burst_until = Instant::now();
        while desktop.running && !STOP.load(Ordering::SeqCst) {
            let burst = Instant::now() < burst_until;
            let every = if burst { Duration::from_millis(100) } else { Duration::from_secs(1) };
            if last_refresh.elapsed() >= every {
                let snapshot = desktop.status()?.to_string();
                if snapshot != last_status {
                    write_json(&root.join("status.json"), &serde_json::from_str(&snapshot)?)?;
                    last_status = snapshot;
                }
                last_refresh = Instant::now();
            }
            if let Some(rfb) = desktop.rfb.as_mut() {
                if (!rfb.keys.is_empty() || rfb.buttons != 0) && monotonic() - rfb.last_input > 5.0 {
                    if let Err(e) = rfb.release() {
                        // Not worth the session. A timeout may leave the keys down on a live
                        // socket, so keep them held and try again in 5 s; any other error is a
                        // dead socket, where there is nothing left to release.
                        eprintln!("agent-desk supervisor: releasing held input failed: {e}");
                        let timed_out = e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                            matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
                        });
                        if timed_out {
                            rfb.last_input = monotonic();
                        } else {
                            rfb.keys.clear();
                            rfb.buttons = 0;
                        }
                    }
                }
            }
            let Some(mut conn) = accept_within(&listener, if burst { 50 } else { 250 })? else {
                let river = desktop.river;
                if !desktop.alive(river) {
                    bail!("private river exited");
                }
                continue;
            };
            let result = handle_connection(&mut desktop, &mut conn);
            last_refresh = Instant::now() - Duration::from_secs(10);
            burst_until = Instant::now() + Duration::from_secs(2);
            let mut reply = Deadline { sock: &conn, until: Instant::now() + Duration::from_secs(2) };
            let _ = reply.write_all(format!("{result}\n").as_bytes());
        }
        Ok(())
    })();
    if let Err(e) = &outcome {
        failure = Some(e.to_string());
        let _ = write_json(&root.join("error.json"), &json!({"error": e.to_string()}));
        eprintln!("agent-desk supervisor: {e}");
    }
    desktop.stop();
    let _ = write_json(
        &root.join("status.json"),
        &json!({"ok": failure.is_none(), "running": false, "paused": false, "manual": false, "windows": [], "error": failure}),
    );
    let _ = fs::remove_file(root.join("control.sock"));
    let _ = fs::remove_file(root.join("supervisor.json"));
    outcome
}

/// The plugin `obsidian`/`obsidian-reload` install: `--plugin-dir PATH` must be a
/// plugin build (an explicit path that isn't one is an error, not a silent launch
/// without it); with no argument, the last one installed, else none.
fn plugin_dir(args: &[String], command: &str, state: &Path) -> Result<Option<PathBuf>> {
    if args.is_empty() {
        let last = read_json(&state.join("plugin-build.json")).ok().map(|b| PathBuf::from(get_str(&b, "source")));
        return Ok(last.filter(|d| d.join("main.js").is_file() && d.join("manifest.json").is_file()));
    }
    if args.len() != 2 || args[0] != "--plugin-dir" {
        bail!("{command} accepts --plugin-dir PATH");
    }
    let dir = std::path::absolute(expand_user(&args[1]))?;
    for name in ["manifest.json", "main.js"] {
        if !dir.join(name).is_file() {
            bail!("{} has no {name}: not a built Obsidian plugin", dir.display());
        }
    }
    Ok(Some(dir))
}

/// Copy a plugin build into the agent's vault config and enable it; returns what
/// plugin-build.json records. styles.css is optional (many plugins have none).
fn install_plugin(plugin: &Path, config: &Path, state: &Path, notes: &Path) -> Result<Value> {
    let manifest = read_json(&plugin.join("manifest.json"))?;
    let plugin_id = get_str(&manifest, "id").to_owned();
    if plugin_id.is_empty() || !plugin_id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        bail!("invalid plugin id {plugin_id:?} in {}", plugin.join("manifest.json").display());
    }
    let target = config.join("plugins").join(&plugin_id);
    fs::create_dir_all(&target)?;
    let mut hashes = serde_json::Map::new();
    for name in ["main.js", "manifest.json", "styles.css"] {
        match fs::read(plugin.join(name)) {
            Ok(data) => {
                fs::write(target.join(name), &data)?;
                hashes.insert(name.into(), hex(&Sha256::digest(&data)).into());
            }
            Err(e) if name == "styles.css" && e.kind() == std::io::ErrorKind::NotFound => {
                let _ = fs::remove_file(target.join(name)); // not a stale copy of an old build
            }
            Err(e) => return Err(anyhow!("{}: {e}", plugin.join(name).display())),
        }
    }
    let enabled = config.join("community-plugins.json");
    let mut entries: Vec<Value> =
        if enabled.exists() { read_json(&enabled)?.as_array().cloned().unwrap_or_default() } else { Vec::new() };
    if !entries.iter().any(|e| e.as_str() == Some(&plugin_id)) {
        entries.push(plugin_id.clone().into());
    }
    let mut seen = Vec::new();
    entries.retain(|e| if seen.contains(e) { false } else { seen.push(e.clone()); true });
    write_json(&enabled, &Value::Array(entries))?;
    let build = json!({"source": plugin.display().to_string(), "id": plugin_id, "version": manifest["version"],
                       "vault": notes.display().to_string(), "config": config.file_name().map(|n| n.to_string_lossy().into_owned()), "sha256": hashes});
    write_json(&state.join("plugin-build.json"), &build)?;
    Ok(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_prefers_the_open_one() {
        let c = json!({"vaults": {"a": {"path": "/v/old", "ts": 1}, "b": {"path": "/v/new", "ts": 9}, "c": {"path": "/v/open", "ts": 5, "open": true}}});
        assert_eq!(vault_from(&c), Some(PathBuf::from("/v/open")));
        let c = json!({"vaults": {"a": {"path": "/v/old", "ts": 1}, "b": {"path": "/v/new", "ts": 9}}});
        assert_eq!(vault_from(&c), Some(PathBuf::from("/v/new")));
        assert_eq!(vault_from(&json!({})), None);
    }

    #[test]
    fn install_plugin_copies_and_enables_once() {
        let dir = std::env::temp_dir().join(format!("agent-desk-plugin-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (plugin, config, state) = (dir.join("src"), dir.join("cfg"), dir.join("state"));
        for d in [&plugin, &config, &state] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(plugin.join("manifest.json"), r#"{"id": "doc-works", "version": "1.2.3"}"#).unwrap();
        fs::write(plugin.join("main.js"), "module.exports = {}").unwrap();
        fs::write(config.join("community-plugins.json"), r#"["other", "doc-works", "doc-works"]"#).unwrap();
        let build = install_plugin(&plugin, &config, &state, &dir).unwrap();
        assert_eq!(build["id"], "doc-works");
        assert!(config.join("plugins/doc-works/main.js").is_file());
        assert!(!config.join("plugins/doc-works/styles.css").exists(), "styles.css is optional");
        assert_eq!(read_json(&config.join("community-plugins.json")).unwrap(), json!(["other", "doc-works"]));
        fs::write(plugin.join("manifest.json"), r#"{"id": "../evil"}"#).unwrap();
        assert!(install_plugin(&plugin, &config, &state, &dir).is_err());
        assert!(plugin_dir(&["--plugin-dir".into(), dir.join("nope").display().to_string()], "obsidian", &state).is_err());
        assert!(plugin_dir(&["--plugin-dir".into(), config.display().to_string()], "obsidian", &state).is_err(), "no main.js");
        let _ = fs::remove_dir_all(&dir);
    }
}

/// `_init`, run by river inside the private session: publish the session
/// environment, then become Reach.
pub fn init(root: &Path, reach: &str) -> Result<()> {
    let keys: Vec<&str> = session_keys().filter(|k| std::env::var_os(k).is_some()).collect();
    // Update only the private bus created by dbus-run-session so its activated
    // portals know the compositor's generated socket name.
    run_checked(Command::new("dbus-update-activation-environment").args(&keys), Duration::from_secs(5))?;
    let published: serde_json::Map<String, Value> =
        keys.iter().map(|k| (k.to_string(), Value::from(std::env::var(k).unwrap_or_default()))).collect();
    write_json(&root.join("environment.json"), &Value::Object(published))?;
    let err = std::os::unix::process::CommandExt::exec(&mut Command::new(reach));
    Err(anyhow!("cannot exec {reach}: {err}"))
}
