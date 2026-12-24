//! Sessions from the outside: which ones a command is for, running it in several at once,
//! starting and forgetting them.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::cli::{self, usage};
use crate::util::*;
use crate::waits::state_word;
use crate::{desktop, look, throwaway};

/// `-s NAMES`, else `$AGENT_DESK_SESSION`; what is left is the command. `None`:
/// no session was named, so `$AGENT_DESK_RUNTIME` or main decides. The flag: fan
/// out, also for an `all` that is one session today.
pub fn take_sessions(argv: &mut Vec<String>) -> Result<Option<(Vec<String>, bool)>> {
    let spec = match argv.first().map(String::as_str) {
        Some("-s" | "--session") => {
            if argv.len() < 2 {
                return usage(format!("{} needs a session name", argv[0]));
            }
            argv.remove(0);
            argv.remove(0)
        }
        _ => match std::env::var("AGENT_DESK_SESSION").ok().filter(|v| !v.is_empty()) {
            Some(v) => v,
            None => return Ok(None),
        },
    };
    if spec == "all" {
        let base = base_of(&runtime());
        let live: Vec<String> = session_names(&base).into_iter().filter(|n| supervisor_alive(&session_root(&base, n))).collect();
        if live.is_empty() {
            bail!("no session is running");
        }
        return Ok(Some((live, true)));
    }
    let mut names: Vec<String> = Vec::new();
    for name in spec.split(',') {
        check_name(name)?;
        if names.iter().any(|n| n == name) {
            return usage(format!("session {name} is named twice"));
        }
        names.push(name.to_owned());
    }
    let many = names.len() > 1;
    Ok(Some((names, many)))
}

/// One command in several sessions at once, each line of output prefixed with its
/// session. The exit code is the highest any of them returned.
pub fn fan_out(names: &[String], argv: &[String]) -> Result<i32> {
    let command = argv.first().map(String::as_str).unwrap_or("");
    if matches!(command, "pane" | "sessions" | "diff" | "watch" | "help" | "completions" | "doctor" | "_serve" | "_init") {
        return usage(format!("{command} doesn't take a list of sessions"));
    }
    let writes_file = |step: &[String]| match step.first().map(String::as_str) {
        Some(name @ ("shot" | "look")) => cli::find(name).and_then(|c| c.parse(&step[1..]).ok()).is_some_and(|p| !p.rest.is_empty()),
        Some("record") => step.get(1).map(String::as_str) == Some("start"),
        Some("clip") => step.iter().any(|a| a == "--out" || a.starts_with("--out=")),
        _ => false,
    };
    let steps: Vec<&[String]> = if command == "do" { argv[1..].split(|a| a == ",").collect() } else { vec![argv] };
    if let Some(step) = steps.iter().find(|s| writes_file(s) && !s.iter().any(|a| a.contains("{}"))) {
        let command = &step[0];
        return usage(format!("{command} would write one file {} times; put {{}} in the path (it becomes the session's name)", names.len()));
    }
    let jobs: Vec<_> = names
        .iter()
        .map(|name| {
            let args: Vec<String> = argv.iter().map(|a| a.replace("{}", name)).collect();
            let name = name.clone();
            std::thread::spawn(move || Command::new(exe()).arg("-s").arg(&name).args(&args).stdin(Stdio::null()).output())
        })
        .collect();
    let mut code = 0;
    let mut tokens: Vec<String> = Vec::new();
    for (name, job) in names.iter().zip(jobs) {
        let out = job.join().map_err(|_| anyhow!("{name}: the command panicked"))??;
        code = code.max(out.status.code().unwrap_or(1));
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            match line.strip_prefix("export AGENT_DESK_CLAIM=") {
                Some(held) => {
                    for t in held.split(',') {
                        if !tokens.iter().any(|h| h == t) {
                            tokens.push(t.to_owned());
                        }
                    }
                }
                None => println!("{name}| {line}"),
            }
        }
        for line in String::from_utf8_lossy(&out.stderr).lines() {
            eprintln!("{name}| {line}");
        }
    }
    if !tokens.is_empty() {
        // One line to eval, as for a single claim: each session takes its own token from it.
        println!("export AGENT_DESK_CLAIM={}", tokens.join(","));
    }
    Ok(code)
}

pub fn print_sessions(json_out: bool) -> Result<()> {
    let base = base_of(&runtime());
    let rows: Vec<Value> = session_names(&base)
        .into_iter()
        .map(|name| {
            let root = session_root(&base, &name);
            let running = supervisor_alive(&root);
            let status = if running { read_json(&root.join("status.json")).unwrap_or_default() } else { Value::Null };
            json!({
                "name": name, "runtime": root.display().to_string(), "running": running && status["running"].as_bool() == Some(true),
                "paused": status["paused"].as_bool() == Some(true), "manual": status["manual"].as_bool() == Some(true),
                "claim": status["claim"]["name"], "width": status["width"], "height": status["height"],
                "windows": status["windows"].as_array().cloned().unwrap_or_default(),
            })
        })
        .collect();
    if json_out {
        println!("{}", Value::Array(rows));
        return Ok(());
    }
    for r in &rows {
        if r["running"].as_bool() != Some(true) {
            let why = without_supervisor(&session_root(&base, get_str(r, "name"))).map(|why| format!(": {why}")).unwrap_or_default();
            println!("{:<24} stopped{why}", get_str(r, "name"));
            continue;
        }
        let state = if r["manual"] == true { "manual control" } else if r["paused"] == true { "paused" } else { "agent input enabled" };
        let claim = r["claim"].as_str().map(|c| format!(" \u{b7} claimed by {}", safe_name(c))).unwrap_or_default();
        let apps: Vec<String> = r["windows"].as_array().into_iter().flatten().map(|w| safe_name(get_str(w, "appId"))).collect();
        println!("{:<24} {}x{} \u{b7} {state}{claim} \u{b7} {}", get_str(r, "name"), r["width"], r["height"], if apps.is_empty() { "no windows".into() } else { apps.join(", ") });
    }
    // A removed session's sign-ins outlast it until someone asks for them to go.
    let known: Vec<&str> = rows.iter().map(|r| get_str(r, "name")).collect();
    let mut left: Vec<String> = fs::read_dir(state_dir().join("sessions"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| check_name(n).is_ok() && !known.contains(&n.as_str()))
        .collect();
    left.sort();
    if !left.is_empty() {
        println!("profiles kept from removed sessions: {} (-s NAME remove --profiles deletes one)", left.join(", "));
    }
    Ok(())
}

/// Forget a stopped named session: its runtime dir (logs, history). Its browser and
/// Obsidian profiles stay in the state dir, so a session of that name keeps its sign-ins,
/// unless `profiles` says to delete them as well.
pub fn remove(profiles: bool) -> Result<()> {
    let root = runtime();
    let name = session_of(&root);
    if name == MAIN {
        bail!("main can't be removed; name a session: agent-desk -s NAME remove");
    }
    let state = session_state(&root);
    if !root.exists() && !(profiles && state.exists()) {
        let kept = if state.exists() { "; its profiles are still there, `remove --profiles` deletes them" } else { "" };
        bail!("no session {name}{kept}");
    }
    if root.exists() {
        let _lock = lock(&root, true)?; // not under a `start`
        if supervisor_alive(&root) {
            bail!("session {name} is running; stop it first");
        }
        clean_up(&root);
        remove_tree(&root)?;
    }
    if profiles && state.exists() {
        fs::remove_dir_all(&state)?;
    }
    Ok(())
}

pub fn warn_outdated(status: &Value) {
    if status["running"].as_bool() == Some(true) && outdated(&runtime(), status) {
        eprintln!("agent-desk: this session still runs the build it was started with, not this one; `stop` and `start` it to update (closes its windows)");
    }
}

pub fn print_status(result: &Value) {
    if result["running"].as_bool() == Some(true) {
        let state = state_word(result);
        let stale = if result["stale"].is_string() { " \u{b7} reach not answering (window list is old)" } else { "" };
        println!("running {}x{} \u{b7} {state}{stale}", result["width"], result["height"]);
    } else if let Some(why) = result["problem"].as_str() {
        println!("unhealthy: {why}; `stop` and `start` it");
    } else {
        println!("stopped{}", why_stopped(&runtime()).map(|why| format!(": {why}")).unwrap_or_default());
    }
}

pub struct Start<'a> {
    pub reach: Option<&'a str>,
    pub wayvnc: Option<&'a str>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub real_config: bool,
}

/// What a `start` asked for that the desktop already running doesn't have.
fn mismatch(info: &Value, want: &Start) -> Option<String> {
    let size = |v: Option<i64>, key: &str| v.is_some_and(|v| info[key].as_i64() != Some(v));
    let mut differs = Vec::new();
    if size(want.width, "width") || size(want.height, "height") {
        differs.push(format!("size {}x{}", info["width"], info["height"]));
    }
    if want.real_config && info["real_config"].as_bool() != Some(true) {
        differs.push("the built-in Reach config".into());
    }
    (!differs.is_empty()).then(|| format!("already running with {}; `stop` it first to change that", differs.join(" and ")))
}

/// Hold the session against another `start`, `stop` or `remove`. None: someone does, and WAIT is off.
fn lock(root: &Path, wait: bool) -> Result<Option<File>> {
    loop {
        private_dir(root)?;
        let path = root.join("lifecycle.lock");
        let lock = OpenOptions::new().create(true).append(true).open(&path)?;
        if unsafe { libc::flock(lock.as_raw_fd(), if wait { libc::LOCK_EX } else { libc::LOCK_EX | libc::LOCK_NB }) } != 0 {
            let e = std::io::Error::last_os_error();
            match e.kind() {
                std::io::ErrorKind::WouldBlock => return Ok(None),
                std::io::ErrorKind::Interrupted => continue,
                _ => return Err(e.into()),
            }
        }
        // A `remove` that held it deleted this file with the dir: lock the new one.
        if fs::metadata(&path).is_ok_and(|now| lock.metadata().is_ok_and(|ours| ours.ino() == now.ino())) {
            return Ok(Some(lock));
        }
    }
}

/// End and forget what a supervisor that was killed left: river, the apps, its sockets, and a
/// status.json that says it runs. Under the lock, with no supervisor alive.
fn clean_up(root: &Path) {
    desktop::end_strays(root);
    throwaway::clear(root);
    if root.join("supervisor.json").exists() {
        desktop::stopped_state(root, Some("its supervisor was killed"));
    }
}

/// Is this process gone within so many seconds?
fn ends_within(pid: i64, seconds: f64) -> bool {
    let (start, until) = (process_identity(pid).ok(), monotonic() + seconds);
    while start.is_some() && process_identity(pid).ok() == start {
        if monotonic() > until {
            return false;
        }
        sleep(0.005);
    }
    true
}

/// End the desktop whatever state it is in, and return once nothing of it runs.
pub fn stop(root: &Path) -> Result<Value> {
    let until = monotonic() + 30.0;
    let mut ended = false;
    while root.exists() {
        if let Some(pid) = supervisor(root).filter(|_| !ended) {
            let heard = request_within(root, "stop", &[], 10.0).is_ok();
            if !heard {
                // It is starting, and looks at this between its steps, or it is stuck.
                unsafe { libc::kill(pid as i32, libc::SIGTERM) };
            }
            if !ends_within(pid, if heard { 15.0 } else { 5.0 }) {
                eprintln!("agent-desk: the supervisor did not stop when asked and was killed");
                unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                ends_within(pid, 2.0);
            }
            ended = true;
        }
        if let Some(_lock) = lock(root, false)? {
            if !supervisor_alive(root) {
                clean_up(root);
            }
            break;
        }
        if ended {
            break; // whoever holds it is a `start` that waited for this
        }
        if monotonic() > until {
            bail!("a `start` or `remove` of this session is still at work; see {}", root.join("supervisor.log").display());
        }
        sleep(0.02);
    }
    Ok(json!({"ok": true}))
}

/// The longest path a session makes a socket of is this much longer than its directory
/// (`/session/.obsidian-cli.sock`), and a socket's may have 107 bytes.
const LONGEST_ROOT: usize = 107 - 27;

pub fn start(want: &Start) -> Result<Value> {
    let (width, height) = (want.width.unwrap_or(1920), want.height.unwrap_or(1200));
    if !((320..=7680).contains(&width) && (240..=4320).contains(&height)) {
        return usage("output size must be 320..7680 by 240..4320");
    }
    let root = runtime();
    if root.as_os_str().len() > LONGEST_ROOT {
        bail!("{} is too long for the sockets in it: {LONGEST_ROOT} bytes at most, not {}", root.display(), root.as_os_str().len());
    }
    private_dir(&base_of(&root))?;
    let _lock = lock(&root, true)?;
    let until = monotonic() + 20.0;
    loop {
        match request_at(&root, "status", &[]) {
            Ok(info) if info["running"].as_bool() == Some(true) => {
                if let Some(m) = mismatch(&info, want) {
                    eprintln!("agent-desk: {m}");
                }
                return Ok(info);
            }
            Ok(info) => bail!("the desktop is unhealthy: {}; `stop` it before restarting", info["problem"].as_str().unwrap_or("see its logs")),
            Err(e) if !not_running(&e) => return Err(e),
            Err(_) if !supervisor_alive(&root) => break,
            // On its way down, or up for a `start` that was interrupted.
            Err(_) if monotonic() < until => sleep(0.01),
            Err(_) => bail!("the last desktop here is still starting or stopping; see {}", root.join("supervisor.log").display()),
        }
    }
    clean_up(&root);
    for name in [look::MEMORY, "control.sock", "environment.json", "error.json", "session/agent.sock"] {
        let _ = fs::remove_file(root.join(name));
    }
    let reach = absolute(want.reach.unwrap_or("/usr/bin/reach"))?;
    let wayvnc = match want.wayvnc {
        Some(w) => absolute(w)?,
        None => private_wayvnc().display().to_string(),
    };
    if !is_executable(std::path::Path::new(&wayvnc)) {
        bail!("build the private WayVNC compatibility binary first; see agent-desk README");
    }
    let log = OpenOptions::new().create(true).write(true).truncate(true).open(root.join("supervisor.log"))?;
    let mut cmd = Command::new(exe());
    cmd.args(["_serve", &root.display().to_string(), &reach, &width.to_string(), &height.to_string(), &wayvnc])
        .arg(json!({"real_config": want.real_config}).to_string())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        // Children inherit it: one deleted later (`start` in a scratch dir) would break
        // every sandboxed app, since bwrap enters its parent's directory.
        .current_dir(home());
    new_session(&mut cmd);
    let mut child = cmd.spawn()?;
    let deadline = monotonic() + 25.0;
    while monotonic() < deadline {
        if child.try_wait()?.is_some() {
            let detail = read_json(&root.join("error.json"))
                .ok()
                .and_then(|e| e["error"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "supervisor exited".into());
            bail!("{detail}; logs: {}", root.display());
        }
        match request_at(&root, "status", &[]) {
            Ok(info) => {
                // Reaped by nobody else: leave it running detached.
                std::mem::forget(child);
                return Ok(info);
            }
            Err(e) if not_running(&e) => sleep(0.005),
            Err(e) => return Err(e),
        }
    }
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    bail!("startup timed out; inspect {}/supervisor.log", root.display())
}

/// The river to run: the one `scripts/build-river.sh` patched, as long as it is the version that is
/// installed (Reach goes with that), else the installed one. And what to say of it.
pub fn river() -> (PathBuf, String) {
    let version = |river: &Path| {
        let out = Command::new(river).arg("-version").output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).split_whitespace().next()?.to_owned())
    };
    let installed = which("river", None).unwrap_or_else(|| "river".into());
    let patched = private("river/river");
    match (version(&patched), version(&installed)) {
        (Some(ours), Some(theirs)) if ours == theirs => (patched, format!("patched {ours}")),
        (Some(ours), Some(theirs)) => (installed, format!("{theirs}; the patched one is {ours}: run scripts/build-river.sh again")),
        (None, _) => (installed, "a window that closes before it was shown ends the session; scripts/build-river.sh builds one without that".into()),
        (Some(ours), None) => (installed, format!("not installed, only the patched {ours}")),
    }
}

/// Where `scripts/build-wayvnc.py` puts its binary.
pub fn private_wayvnc() -> PathBuf {
    private("wayvnc-compat/wayvnc")
}

fn private(name: &str) -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    cache.unwrap_or_else(|| home().join(".cache")).join("agent-desk").join(name)
}

/// `--as NAME`: hold the desktop's claim under this name without exporting its token. It is
/// kept in the session's private dir, as are the sockets a claim guards. `acts`: claim it
/// when it isn't ours yet; a command that only looks just shows whose it is.
pub fn hold_claim(name: &str, acts: bool) -> Result<()> {
    let path = runtime().join(format!("claim-{name}"));
    let mut file = match OpenOptions::new().read(true).write(true).create(acts).truncate(false).mode(0o600).open(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        file => file.map_err(|e| anyhow!("{}: {e}", path.display()))?,
    };
    // Of two first uses at once, the second waits here and finds the token of the first.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    let mut saved = Vec::new();
    file.read_to_end(&mut saved)?;
    let saved = String::from_utf8(saved).ok().filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_hexdigit()));
    if let Some(token) = &saved {
        add_token(token);
    }
    let ours = read_json(&runtime().join("status.json")).is_ok_and(|s| s["claim"]["name"].as_str() == Some(name));
    if !acts || (ours && saved.is_some()) {
        return Ok(());
    }
    let reply = connected(request("claim", &[name.to_owned()]))?;
    let token = get_str(&reply, "token");
    file.set_len(0)?;
    file.rewind()?;
    file.write_all(token.as_bytes())?;
    add_token(token);
    Ok(())
}

/// Put a token first in `$AGENT_DESK_CLAIM`, keeping those of other sessions; the new value.
pub fn add_token(token: &str) -> String {
    let held = std::env::var("AGENT_DESK_CLAIM").unwrap_or_default();
    let all: Vec<&str> = held.split(',').filter(|t| !t.is_empty() && *t != token).chain([token]).collect();
    let all = all.join(",");
    unsafe { std::env::set_var("AGENT_DESK_CLAIM", &all) }; // for the next step of a `do`, and the browser helper
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn sessions_come_first_and_once() {
        let mut a = v(&["-s", "a,b", "key", "-s", "x"]);
        assert_eq!(take_sessions(&mut a).unwrap(), Some((v(&["a", "b"]), true)));
        assert_eq!(a, v(&["key", "-s", "x"]), "only a leading -s is ours");
        assert!(take_sessions(&mut v(&["-s", "a,a", "status"])).is_err());
        assert!(take_sessions(&mut v(&["-s", "../x", "status"])).is_err());
        assert!(take_sessions(&mut v(&["-s"])).is_err());
        assert!(fan_out(&v(&["a", "b"]), &v(&["shot", "/tmp/x.png"])).is_err(), "both would write one file");
    }

    #[test]
    fn a_start_says_what_it_cannot_change() {
        let info = json!({"width": 1920, "height": 1200, "real_config": false});
        let want = |width, real_config| Start { reach: None, wayvnc: None, width, height: None, real_config };
        assert_eq!(mismatch(&info, &want(None, false)), None);
        assert_eq!(mismatch(&info, &want(Some(1920), false)), None);
        assert!(mismatch(&info, &want(Some(800), true)).unwrap().contains("1920x1200 and the built-in"));
    }
}
