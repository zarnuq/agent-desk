//! agent-desk: a private headless river/Reach desktop for GUI work by agents,
//! with no host-input fallback. `agent-desk pane` is the viewer and control window.

mod desktop;
mod helpers;
mod keys;
mod pane;
mod util;
mod vision;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use util::*;

const USAGE: &str = "usage: agent-desk COMMAND [ARGS]

Lifecycle:  start [--real-config] [--reach PATH] [--wayvnc PATH] [--width N --height N]
            status [--json] | stop | pause | resume | view [--control] [--no-open] | pane
Apps:       run [--wait-window TEXT [--timeout S]] -- CMD... | logs PID [--tail N]
            obsidian [--plugin-dir P] [--wait-window TEXT] | obsidian-reload [--plugin-dir P] | obsidian-cli CMD...
            | obsidian-reveal PATH
            windows [--json] | focus ID | desktop N | geometry ID X Y W H | close ID | kill PID
            wait-window TEXT [--timeout S] [--exact] | opened
Input:      move X Y | click [left|middle|right] | scroll DIR [N] | drag X1 Y1 X2 Y2
            type [--keycodes] [--hold MS] [--delay MS] -- TEXT
            key [--repeat N] [--hold MS] [--delay MS] [--down|--up] CHORD... | release
Screen:     shot [--cursor] [--scale F] [--window ID | --region X Y W H] PATH
            wait-idle [--timeout S] [--quiet S] [--threshold F] [--window ID | --region X Y W H]
            compare A B [--tolerance F] [--level N] [--diff OUT]
            find-text TEXT [--window ID] [--all] [--timeout S]
            ocr [--window ID | --region X Y W H] [--psm N]
Other:      clip set TEXT | get | types | clear [--type MIME] | record start PATH | record stop
            claim NAME [IDLE_S] | unclaim | a11y apps|tree [--depth N]
            ask MESSAGE [--wait] [--timeout S] | browser VERB ... (browser --help)";

/// Parsed options: flags map to "", valued options to their values joined by spaces
/// (`--region` keeps all four).
struct Parsed {
    opts: BTreeMap<String, Vec<String>>,
    rest: Vec<String>,
}

impl Parsed {
    fn flag(&self, name: &str) -> bool {
        self.opts.contains_key(name)
    }
    fn value(&self, name: &str) -> Option<&str> {
        self.opts.get(name).and_then(|v| v.first()).map(String::as_str)
    }
    fn f64(&self, name: &str, default: f64) -> Result<f64> {
        self.value(name).map(|v| v.parse().map_err(|_| anyhow!("{name}: invalid number {v:?}"))).unwrap_or(Ok(default))
    }
    fn i64(&self, name: &str) -> Result<Option<i64>> {
        self.value(name).map(|v| v.parse().map_err(|_| anyhow!("{name}: invalid integer {v:?}"))).transpose()
    }
    fn region(&self) -> Result<Option<[i64; 4]>> {
        match self.opts.get("--region") {
            None => Ok(None),
            Some(v) => {
                let n: Vec<i64> = v.iter().map(|s| s.parse()).collect::<Result<_, _>>().map_err(|_| anyhow!("--region needs X Y W H integers"))?;
                Ok(Some([n[0], n[1], n[2], n[3]]))
            }
        }
    }
}

/// `spec`: (option, number of values). With `remainder`, options are read only
/// before the first operand (argparse REMAINDER); otherwise anywhere.
fn parse(args: &[String], spec: &[(&str, usize)], remainder: bool) -> Result<Parsed> {
    let mut opts = BTreeMap::new();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if remainder && (!rest.is_empty() || a == "--") {
            rest.extend_from_slice(&args[i..]);
            break;
        }
        if a == "--" {
            rest.extend_from_slice(&args[i + 1..]);
            break;
        }
        if let Some((name, n)) = spec.iter().find(|(name, _)| a == name) {
            if i + 1 + n > args.len() {
                bail!("argument {name}: expected {n} argument{}", if *n == 1 { "" } else { "s" });
            }
            opts.insert(name.to_string(), args[i + 1..i + 1 + n].to_vec());
            i += 1 + n;
            continue;
        }
        if a.starts_with("--") && !remainder {
            bail!("unrecognized arguments: {a}");
        }
        rest.push(a.clone());
        i += 1;
    }
    if remainder && rest.first().map(String::as_str) == Some("--") {
        rest.remove(0);
    }
    Ok(Parsed { opts, rest })
}

fn exclusive(p: &Parsed, a: &str, b: &str) -> Result<()> {
    if p.flag(a) && p.flag(b) {
        bail!("argument {b}: not allowed with argument {a}");
    }
    Ok(())
}

fn where_of(p: &Parsed) -> Result<vision::Where> {
    exclusive(p, "--window", "--region")?;
    Ok(match (p.i64("--window")?, p.region()?) {
        (Some(id), _) => vision::Where::Window(id),
        (None, Some(r)) => vision::Where::Region(r),
        _ => vision::Where::Screen,
    })
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) != Some("_serve") {
        // A closed pipe (`agent-desk windows | head`) ends the CLI quietly.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    match run(argv) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("agent-desk: {e}");
            std::process::exit(1);
        }
    }
}

fn run(argv: Vec<String>) -> Result<i32> {
    let Some(command) = argv.first().cloned() else {
        eprintln!("{USAGE}");
        return Ok(2);
    };
    let args = &argv[1..];
    match command.as_str() {
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            return Ok(0);
        }
        "_init" => {
            desktop::init(&PathBuf::from(&args[0]), &args[1])?;
            return Ok(0);
        }
        "_serve" => {
            let options: Value = serde_json::from_str(&args[5])?;
            desktop::serve(PathBuf::from(&args[0]), &args[1], args[2].parse()?, args[3].parse()?, &args[4], &options)?;
            return Ok(0);
        }
        "pane" => {
            pane::run()?;
            return Ok(0);
        }
        "browser" => {
            // Its own argument handling; the supervisor's `browser` request is only its gate.
            let helper = helpers::path("browser.py")?;
            let status = Command::new("/usr/bin/python3").arg(helper).args(args).env("AGENT_DESK_EXE", exe()).status()?;
            return Ok(status.code().unwrap_or(1));
        }
        "start" => {
            let p = parse(args, &[("--reach", 1), ("--wayvnc", 1), ("--width", 1), ("--height", 1), ("--real-config", 0)], false)?;
            if !p.rest.is_empty() {
                bail!("unrecognized arguments: {}", p.rest.join(" "));
            }
            let width = p.i64("--width")?.unwrap_or(1920);
            let height = p.i64("--height")?.unwrap_or(1200);
            if !((320..=7680).contains(&width) && (240..=4320).contains(&height)) {
                bail!("output size must be 320..7680 by 240..4320");
            }
            let result = start(p.value("--reach"), p.value("--wayvnc"), width, height, p.flag("--real-config"))?;
            print_status(&result);
            return Ok(0);
        }
        "ask" => {
            let p = parse(args, &[("--wait", 0), ("--timeout", 1), ("--control-only", 0)], false)?;
            let [message] = p.rest.as_slice() else { bail!("ask requires one MESSAGE") };
            println!("{}", ask(message, p.flag("--wait"), p.f64("--timeout", 1800.0)?, p.flag("--control-only"))?);
            return Ok(0);
        }
        "wait-idle" => {
            let p = parse(args, &[("--timeout", 1), ("--quiet", 1), ("--threshold", 1), ("--window", 1), ("--region", 4)], false)?;
            let at = where_of(&p)?;
            println!("{}", vision::wait_idle(&at, p.f64("--timeout", 15.0)?, p.f64("--quiet", 0.5)?, p.f64("--threshold", 0.0005)?)?);
            return Ok(0);
        }
        "ocr" => {
            let p = parse(args, &[("--window", 1), ("--region", 4), ("--psm", 1)], false)?;
            let at = where_of(&p)?;
            println!("{}", vision::ocr(&at, p.i64("--psm")?.unwrap_or(6))?);
            return Ok(0);
        }
        "compare" => {
            let p = parse(args, &[("--tolerance", 1), ("--level", 1), ("--diff", 1)], false)?;
            let [a, b] = p.rest.as_slice() else { bail!("compare requires A B") };
            let level = p.i64("--level")?.unwrap_or(24).clamp(0, 255) as u8;
            let (report, over) = vision::compare(a, b, p.f64("--tolerance", 0.002)?, level, p.value("--diff"))?;
            println!("{report}");
            return Ok(if over { 1 } else { 0 });
        }
        "find-text" => {
            let p = parse(args, &[("--window", 1), ("--all", 0), ("--timeout", 1)], false)?;
            let [text] = p.rest.as_slice() else { bail!("find-text requires TEXT") };
            for (x, y) in vision::find_text(text, p.i64("--window")?, p.flag("--all"), p.f64("--timeout", 0.0)?)? {
                println!("{x} {y}");
            }
            return Ok(0);
        }
        "obsidian-reveal" => {
            let p = parse(args, &[], false)?;
            let [path] = p.rest.as_slice() else { bail!("obsidian-reveal requires PATH") };
            let (x, y) = obsidian_reveal(path)?;
            println!("{x} {y}");
            return Ok(0);
        }
        "opened" => {
            print!("{}", fs::read_to_string(runtime().join("opened.log")).unwrap_or_default());
            return Ok(0);
        }
        "wait-window" => {
            let p = parse(args, &[("--timeout", 1), ("--exact", 0)], false)?;
            let [text] = p.rest.as_slice() else { bail!("wait-window requires TEXT") };
            let w = wait_window(text, p.flag("--exact"), p.f64("--timeout", 20.0)?, None, &[])?;
            println!("{}", w["id"]);
            return Ok(0);
        }
        "logs" => {
            let p = parse(args, &[("--tail", 1)], false)?;
            let [pid] = p.rest.as_slice() else { bail!("logs requires PID (the number `run` printed)") };
            if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
                bail!("logs requires PID (the number `run` printed), not {pid:?}");
            }
            let path = runtime().join(format!("app-{pid}.log"));
            let text = fs::read(&path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
            let n = p.i64("--tail")?.unwrap_or(40).max(1) as usize;
            print!("{}", tail_lines(&String::from_utf8_lossy(&text), n));
            return Ok(0);
        }
        _ => {}
    }

    // run/obsidian --wait-window TEXT [--timeout S]: wait for its window, and
    // fail at once (exit code + log tail) if the app dies first.
    let mut args = args.to_vec();
    let mut wait = None;
    if command == "run" || command == "obsidian" {
        let text = take_leading(&mut args, "--wait-window")?;
        let timeout = take_leading(&mut args, "--timeout")?;
        match (text, timeout) {
            (Some(t), timeout) => {
                let secs: f64 = timeout.as_deref().unwrap_or("20").parse().map_err(|_| anyhow!("--timeout: invalid number"))?;
                wait = Some((t, secs));
            }
            (None, Some(_)) => bail!("--timeout goes with --wait-window"),
            _ => {}
        }
    }
    let args = args.as_slice();
    // `run` waits for a NEW window: one already open (another kitty) isn't the
    // one it launched. obsidian matches any, since a running one takes the launch.
    let before: Vec<i64> = match (&wait, command.as_str()) {
        (Some(_), "run") => connected(request("windows", &[]))?["windows"]
            .as_array()
            .map(|ws| ws.iter().filter_map(|w| w["id"].as_i64()).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    // Everything else is one supervisor request.
    let (values, json_out) = request_values(&command, args)?;
    let result = match request(&command, &values) {
        Ok(r) => r,
        Err(e) if not_running(&e) => {
            if command == "status" || command == "stop" {
                json!({"ok": true, "running": false, "paused": false, "manual": false, "windows": []})
            } else {
                bail!("agent desktop is stopped; run agent-desk start");
            }
        }
        Err(e) => return Err(e),
    };
    if command == "stop" {
        let deadline = monotonic() + 15.0;
        while runtime().join("control.sock").exists() && monotonic() < deadline {
            sleep(0.05);
        }
        if runtime().join("control.sock").exists() {
            bail!("session is still stopping; inspect its log");
        }
    }
    if json_out {
        println!("{result}");
        return Ok(0);
    }
    match command.as_str() {
        "status" => print_status(&result),
        "windows" => {
            for w in result["windows"].as_array().into_iter().flatten() {
                println!(
                    "{:>3} {} {} \u{b7} {} (desktop {})",
                    w["id"],
                    if w["focused"].as_bool() == Some(true) { "*" } else { " " },
                    get_str(w, "appId"),
                    get_str(w, "title"),
                    w["desktop"]
                );
            }
        }
        "obsidian-cli" | "obsidian-reload" | "clip" if result.get("output").is_some() => print!("{}", get_str(&result, "output")),
        "claim" => println!("export AGENT_DESK_CLAIM={}", get_str(&result, "token")),
        "record" | "shot" => println!("{}", get_str(&result, "path")),
        "a11y" => println!("{}", result["accessibility"]),
        "view" if values.iter().any(|v| v == "--no-open") => println!("{}", get_str(&result, "socket")),
        "run" | "obsidian" => match &wait {
            Some((text, secs)) => {
                let pid = result["pid"].as_i64().ok_or_else(|| anyhow!("no pid in the reply"))?;
                let w = wait_window(text, false, *secs, Some(pid), &before)?;
                println!("{pid} {}", w["id"]);
            }
            None => println!("{}", result["pid"]),
        },
        _ => {}
    }
    Ok(0)
}

/// Remove `NAME VALUE` from the options before the command (`run`'s argv
/// starts at the first operand or after `--`, and is never searched).
fn take_leading(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    let mut i = 0;
    while i < args.len() && args[i] != "--" && args[i].starts_with("--") {
        if args[i] == name {
            if i + 1 >= args.len() {
                bail!("argument {name}: expected 1 argument");
            }
            let v = args.remove(i + 1);
            args.remove(i);
            return Ok(Some(v));
        }
        i += 2; // every leading option of run/obsidian takes one value
    }
    Ok(None)
}

/// The last `n` lines of a log, ending in a newline.
fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = lines[lines.len().saturating_sub(n)..].join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Poll until a window's app id or title contains `text` (equals the app id
/// with `exact`), other than the ids in `skip`. With `pid`, an app that exits
/// non-zero first fails at once with its log tail; exit 0 keeps waiting (a
/// launcher that handed off).
fn wait_window(text: &str, exact: bool, timeout: f64, pid: Option<i64>, skip: &[i64]) -> Result<Value> {
    let start = monotonic();
    loop {
        // status carries the window list and every process's exit code in one reply
        let list = connected(request(if pid.is_some() { "status" } else { "windows" }, &[]))?;
        let found = list["windows"].as_array().and_then(|ws| {
            ws.iter()
                .filter(|w| !w["id"].as_i64().is_some_and(|id| skip.contains(&id)))
                .find(|w| {
                    let (app, title) = (get_str(w, "appId"), get_str(w, "title"));
                    if exact { app == text } else { app.contains(text) || title.contains(text) }
                })
                .cloned()
        });
        if let Some(w) = found {
            return Ok(w);
        }
        if let Some(pid) = pid {
            let exit = list["processes"]
                .as_array()
                .and_then(|ps| ps.iter().find(|p| p["pid"].as_i64() == Some(pid)))
                .and_then(|p| p["exit"].as_i64());
            if let Some(code) = exit.filter(|c| *c != 0) {
                let log = fs::read(runtime().join(format!("app-{pid}.log"))).unwrap_or_default();
                let how = if code < 0 { format!("was killed by signal {}", -code) } else { format!("exited {code}") };
                bail!(
                    "{how} after {:.1} s, before a window matching {text:?}; app-{pid}.log ends:\n{}",
                    monotonic() - start,
                    match tail_lines(&String::from_utf8_lossy(&log), 20).trim_end() {
                        "" => "(nothing written)".to_owned(),
                        t => t.to_owned(),
                    }
                );
            }
        }
        if monotonic() - start > timeout {
            bail!("no window matching {text:?} within {timeout} s");
        }
        sleep(0.2);
    }
}

fn connected(r: Result<Value>) -> Result<Value> {
    r.map_err(|e| if not_running(&e) { anyhow!("agent desktop is stopped; run agent-desk start") } else { e })
}

fn print_status(result: &Value) {
    if result["running"].as_bool() == Some(true) {
        let state = if result["manual"].as_bool() == Some(true) {
            "manual control"
        } else if result["paused"].as_bool() == Some(true) {
            "paused"
        } else {
            "agent input enabled"
        };
        let stale = if result["stale"].is_string() { " \u{b7} reach not answering (window list is old)" } else { "" };
        println!("running {}x{} \u{b7} {state}{stale}", result["width"], result["height"]);
    } else {
        println!("stopped");
    }
}

/// The request arguments for a plain supervisor command, as the Python CLI built them.
fn request_values(command: &str, args: &[String]) -> Result<(Vec<String>, bool)> {
    let s = |v: &str| v.to_owned();
    Ok(match command {
        "status" | "windows" => {
            let p = parse(args, &[("--json", 0)], false)?;
            (Vec::new(), p.flag("--json"))
        }
        "stop" | "pause" | "resume" | "release" | "unclaim" => {
            parse(args, &[], false)?;
            (Vec::new(), false)
        }
        "view" => {
            let p = parse(args, &[("--control", 0), ("--no-open", 0)], false)?;
            let mut v = Vec::new();
            if p.flag("--control") {
                v.push(s("--control"));
            }
            if p.flag("--no-open") {
                v.push(s("--no-open"));
            }
            (v, false)
        }
        "shot" => {
            let p = parse(args, &[("--cursor", 0), ("--window", 1), ("--region", 4), ("--scale", 1)], true)?;
            exclusive(&p, "--window", "--region")?;
            let mut v = p.rest.clone();
            if let Some(w) = p.i64("--window")? {
                v.splice(0..0, [s("--window"), w.to_string()]);
            }
            if let Some(r) = p.region()? {
                v.splice(0..0, std::iter::once(s("--region")).chain(r.iter().map(|n| n.to_string())));
            }
            if p.value("--scale").is_some() {
                v.splice(0..0, [s("--scale"), py_float(p.f64("--scale", 1.0)?)]);
            }
            if p.flag("--cursor") {
                v.insert(0, s("--cursor"));
            }
            (v, false)
        }
        "key" | "type" => {
            let spec: &[(&str, usize)] = if command == "key" {
                &[("--down", 0), ("--up", 0), ("--repeat", 1), ("--hold", 1), ("--delay", 1)]
            } else {
                &[("--keycodes", 0), ("--hold", 1), ("--delay", 1)]
            };
            let p = parse(args, spec, true)?;
            exclusive(&p, "--down", "--up")?;
            let mut v = Vec::new();
            for name in ["--hold", "--delay", "--repeat"] {
                if let Some(n) = p.i64(name)? {
                    v.extend([s(name), n.to_string()]);
                }
            }
            for flag in ["--down", "--up", "--keycodes"] {
                if p.flag(flag) {
                    v.push(s(flag));
                }
            }
            if command == "type" {
                v.push(s("--")); // keeps text that looks like an option literal
            }
            v.extend(p.rest);
            (v, false)
        }
        "obsidian" | "obsidian-reload" => {
            let p = parse(args, &[("--plugin-dir", 1)], true)?;
            let mut v = Vec::new();
            if let Some(d) = p.value("--plugin-dir") {
                v.extend([s("--plugin-dir"), s(d)]);
            }
            v.extend(p.rest);
            (v, false)
        }
        "run" | "move" | "click" | "scroll" | "drag" | "focus" | "desktop" | "geometry" | "close" | "obsidian-cli"
        | "a11y" | "clip" | "claim" | "record" | "kill" => (parse(args, &[], true)?.rest, false),
        other => bail!("unknown command {other:?}; see agent-desk --help"),
    })
}

fn start(reach: Option<&str>, wayvnc: Option<&str>, width: i64, height: i64, real_config: bool) -> Result<Value> {
    let root = runtime();
    private_dir(&root)?;
    let lock = OpenOptions::new().create(true).append(true).open(root.join("lifecycle.lock"))?;
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
    match request_at(&root, "status", &[]) {
        Ok(info) if info["running"].as_bool() == Some(true) => return Ok(info),
        Ok(_) => bail!("existing desktop is unhealthy; stop it before restarting"),
        Err(e) if not_running(&e) => {}
        Err(e) => return Err(e),
    }
    let record = root.join("supervisor.json");
    if let Ok(old) = read_json(&record) {
        if let (Some(pid), Some(start)) = (old["pid"].as_i64(), old["starttime"].as_str()) {
            if process_identity(pid).ok().as_deref() == Some(start) {
                bail!("supervisor is still starting or stopping; inspect its log");
            }
        }
    }
    for name in ["control.sock", "environment.json", "error.json", "session/agent.sock"] {
        let _ = fs::remove_file(root.join(name));
    }
    let reach = reach.unwrap_or("/usr/bin/reach").to_owned();
    let wayvnc = match wayvnc {
        Some(w) => w.to_owned(),
        None => std::env::var("XDG_CACHE_HOME")
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".cache"))
            .join("agent-desk/wayvnc-compat/wayvnc")
            .display()
            .to_string(),
    };
    if !is_executable(std::path::Path::new(&wayvnc)) {
        bail!("build the private WayVNC compatibility binary first; see agent-desk README");
    }
    let log = OpenOptions::new().create(true).write(true).truncate(true).open(root.join("supervisor.log"))?;
    let mut cmd = Command::new(exe());
    cmd.args(["_serve", &root.display().to_string(), &reach, &width.to_string(), &height.to_string(), &wayvnc])
        .arg(json!({"real_config": real_config}).to_string())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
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
            Err(e) if not_running(&e) => sleep(0.1),
            Err(e) => return Err(e),
        }
    }
    bail!("startup timed out; inspect {}/supervisor.log", root.display())
}

/// Tell Miles the agent needs them, with buttons that open the desktop. With
/// wait: block for the answer. Take control pauses the agent, so this returns
/// once Resume is pressed; View returns at once; a dismissal fails.
fn ask(message: &str, wait: bool, timeout: f64, control_only: bool) -> Result<String> {
    let mut note = strings(&["notify-send", "-a", "Agent desktop", "-u", "critical", "-A", "control=Take control"]);
    if !control_only {
        note.extend(strings(&["-A", "view=View"]));
    }
    note.extend(strings(&["--", "Agent needs you", message]));
    let me = exe().display().to_string();
    if !wait {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("me=$0; k=$(\"$@\"); case $k in control) exec \"$me\" view --control;; view) exec \"$me\" view;; esac")
            .arg(&me)
            .args(&note)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        new_session(&mut cmd);
        cmd.spawn()?;
        return Ok("asked".into());
    }
    let reply = run_timeout(Command::new(&note[0]).args(&note[1..]), Duration::from_secs_f64(timeout))
        .map_err(|e| if e.to_string().contains("timed out") { anyhow!("no answer within {timeout} s") } else { e })?;
    if !reply.status.success() {
        bail!("notify-send failed: {}", String::from_utf8_lossy(&reply.stderr).trim());
    }
    let answer = String::from_utf8_lossy(&reply.stdout).trim().to_owned();
    let deadline = monotonic() + timeout; // the manual-control wait gets its own full timeout
    if answer == "view" {
        connected(request("view", &[]))?;
        return Ok("viewer open: Miles is watching".into());
    }
    if answer != "control" {
        bail!("Miles dismissed the request");
    }
    connected(request("view", &strings(&["--control"])))?;
    while connected(request("status", &[]))?["paused"].as_bool() == Some(true) {
        if monotonic() > deadline {
            bail!("still under manual control after {timeout} s");
        }
        sleep(1.0);
    }
    Ok("Miles finished and resumed".into())
}

/// Expand a vault file's folders in the private Obsidian's file explorer, scroll it
/// into view and return the screen X Y of its row, to click with real input.
fn obsidian_reveal(path: &str) -> Result<(i64, i64)> {
    let code = format!(
        r#"(async () => {{ const f = app.vault.getAbstractFileByPath({});
        if (!f) return null;
        const leaf = app.workspace.getLeavesOfType("file-explorer")[0];
        await app.workspace.revealLeaf(leaf); leaf.view.revealInFolder(f);
        await new Promise(r => setTimeout(r, 400));  // reveal scrolls smoothly
        const el = document.querySelector(`.nav-file-title[data-path="${{CSS.escape(f.path)}}"]`);
        if (!el) return null; const r = el.getBoundingClientRect();
        return JSON.stringify([Math.round(r.x + r.width / 2), Math.round(r.y + r.height / 2)]); }})()"#,
        Value::from(path)
    );
    let out = connected(request("obsidian-cli", &strings(&["eval", &format!("code={code}")])))?;
    let output = get_str(&out, "output");
    let line = output.lines().find_map(|l| l.strip_prefix("=> ")).unwrap_or("null");
    let mut point: Value = if ["null", "undefined", ""].contains(&line) { Value::Null } else { serde_json::from_str(line)? };
    if let Value::String(s) = &point {
        point = serde_json::from_str(s)?;
    }
    let (Some(x), Some(y)) = (point[0].as_i64(), point[1].as_i64()) else {
        bail!("{path} is not a file in the private vault (paths are vault-relative)");
    };
    // DOM coordinates are relative to the Obsidian window; tiling may move it.
    let list = connected(request("windows", &[]))?;
    let win = list["windows"]
        .as_array()
        .and_then(|ws| ws.iter().find(|w| get_str(w, "appId").to_lowercase().contains("obsidian")).cloned());
    match win {
        Some(w) if w["visible"].as_bool() == Some(true) => Ok((x + w["x"].as_i64().unwrap_or(0), y + w["y"].as_i64().unwrap_or(0))),
        _ => bail!("the private Obsidian window is not visible; focus it first"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn take_leading_stops_at_the_command() {
        let mut a = v(&["--wait-window", "kitty", "--timeout", "5", "--", "kitty", "--timeout", "9"]);
        assert_eq!(take_leading(&mut a, "--wait-window").unwrap().as_deref(), Some("kitty"));
        assert_eq!(take_leading(&mut a, "--timeout").unwrap().as_deref(), Some("5"));
        assert_eq!(a, v(&["--", "kitty", "--timeout", "9"]));
        let mut b = v(&["echo", "--wait-window", "x"]);
        assert_eq!(take_leading(&mut b, "--wait-window").unwrap(), None);
        let mut c = v(&["--plugin-dir", "--wait-window", "--wait-window", "obsidian"]);
        assert_eq!(take_leading(&mut c, "--wait-window").unwrap().as_deref(), Some("obsidian"));
        assert_eq!(c, v(&["--plugin-dir", "--wait-window"]));
        assert!(take_leading(&mut v(&["--wait-window"]), "--wait-window").is_err());
    }

    #[test]
    fn tail_lines_keeps_the_end() {
        assert_eq!(tail_lines("a\nb\r\nc", 2), "b\nc\n");
        assert_eq!(tail_lines("a\n", 5), "a\n");
        assert_eq!(tail_lines("", 3), "");
    }
}
