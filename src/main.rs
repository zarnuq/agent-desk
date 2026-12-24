//! agent-desk: a private headless river/Reach desktop for GUI work by agents,
//! with no host-input fallback. `agent-desk pane` is the viewer and control window.

mod desktop;
mod helpers;
mod keys;
mod look;
mod pane;
mod throwaway;
mod util;
mod vision;
mod watch;
mod x11;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use util::*;

const USAGE: &str = "usage: agent-desk [-s SESSION[,SESSION...]|all] COMMAND [ARGS]

Sessions:   each is its own desktop: display, input, clipboard, claim, browser. Default: main.
            -s NAME start | -s NAME CMD | sessions [--json] | -s NAME remove
            -s a,b CMD (or -s all CMD): CMD in each at once; {} in ARGS becomes the session's name
            diff A B [--tolerance F] [--level N] [--diff OUT] [--mask X Y W H]... [--text] [--timeout S]

Lifecycle:  start [--real-config] [--reach PATH] [--wayvnc PATH] [--width N --height N]
            do STEP , STEP , ...   commands in one call; stops at the first that fails, then looks
            look [PATH] [--full] [--text] [--scale F] [--timeout S]   what changed since the last look, once it settles
            status [--json] | watch [--json] | stop | pause | resume | view [--control] [--no-open] | pane
Apps:       run [--wait-window TEXT [--timeout S]] [--throwaway] [--offline] -- CMD... | logs PID [--tail N]
            changes PID   what a --throwaway app wrote in its copy of the home
            obsidian [--plugin-dir P] [--wait-window TEXT] | obsidian-reload [--plugin-dir P] | obsidian-cli CMD...
            | obsidian-reveal PATH
            windows [--json] | focus ID | desktop N | send ID N | geometry ID X Y W H | close ID | kill PID
            wait-window TEXT [--timeout S] [--exact] | opened
            wait window TEXT [--exact] | gone TEXT|ID [--exact] | exit PID | unclaimed | resumed [--timeout S]
Native:     controls [--find TEXT] [--app NAME] [--all] | press NAME|N [--action A] [--confirmed] | fill NAME=VALUE...
            text [--all] [PID]   a kitty's text, exactly
Input:      move X Y | click [left|middle|right] [X Y [--force] | --text TEXT [--window ID] [--timeout S]] | scroll DIR [N] | drag X1 Y1 X2 Y2
            type [--keycodes] [--hold MS] [--delay MS] -- TEXT
            key [--repeat N] [--hold MS] [--delay MS] [--down|--up] CHORD... | release
Screen:     shot [--cursor] [--scale F] [--desktop N] [--window ID | --region X Y W H] PATH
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
        self.value(name).map(|v| number(name, v)).unwrap_or(Ok(default))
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

/// A finite number: `inf` would panic as a duration.
fn number(name: &str, v: &str) -> Result<f64> {
    v.parse().ok().filter(|n: &f64| n.abs() < 1e9).ok_or_else(|| anyhow!("{name}: invalid number {v:?}"))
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

/// `-s NAMES`, else `$AGENT_DESK_SESSION`; what is left is the command. `None`:
/// no session was named, so `$AGENT_DESK_RUNTIME` or main decides. The flag: fan
/// out, also for an `all` that is one session today.
fn take_sessions(argv: &mut Vec<String>) -> Result<Option<(Vec<String>, bool)>> {
    let spec = match argv.first().map(String::as_str) {
        Some("-s" | "--session") => {
            if argv.len() < 2 {
                bail!("{} needs a session name", argv[0]);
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
            bail!("session {name} is named twice");
        }
        names.push(name.to_owned());
    }
    let many = names.len() > 1;
    Ok(Some((names, many)))
}

/// One command in several sessions at once, each line of output prefixed with its
/// session. The exit code is the highest any of them returned.
fn fan_out(names: &[String], argv: &[String]) -> Result<i32> {
    let command = argv.first().map(String::as_str).unwrap_or("");
    if matches!(command, "pane" | "sessions" | "diff" | "watch" | "_serve" | "_init") {
        bail!("{command} doesn't take a list of sessions");
    }
    let writes_file = |step: &[String]| match step.first().map(String::as_str) {
        Some("shot") => true,
        Some("look") => parse(&step[1..], LOOK_OPTIONS, false).is_ok_and(|p| !p.rest.is_empty()),
        Some("record") => step.get(1).map(String::as_str) == Some("start"),
        _ => false,
    };
    let steps: Vec<&[String]> = if command == "do" { argv[1..].split(|a| a == ",").collect() } else { vec![argv] };
    if let Some(step) = steps.iter().find(|s| writes_file(s) && !s.iter().any(|a| a.contains("{}"))) {
        let command = &step[0];
        bail!("{command} would write one file {} times; put {{}} in the path (it becomes the session's name)", names.len());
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

fn print_sessions(json_out: bool) -> Result<()> {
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
            println!("{:<24} stopped", get_str(r, "name"));
            continue;
        }
        let state = if r["manual"] == true { "manual control" } else if r["paused"] == true { "paused" } else { "agent input enabled" };
        let claim = r["claim"].as_str().map(|c| format!(" \u{b7} claimed by {c}")).unwrap_or_default();
        let apps: Vec<&str> = r["windows"].as_array().into_iter().flatten().map(|w| get_str(w, "appId")).collect();
        println!("{:<24} {}x{} \u{b7} {state}{claim} \u{b7} {}", get_str(r, "name"), r["width"], r["height"], if apps.is_empty() { "no windows".into() } else { apps.join(", ") });
    }
    Ok(())
}

/// Forget a stopped named session: its runtime dir (logs, history). The browser and
/// Obsidian profiles stay in the state dir, so a session of that name keeps its sign-ins.
fn remove_session() -> Result<()> {
    let root = runtime();
    let name = session_of(&root);
    if name == MAIN {
        bail!("main can't be removed; name a session: agent-desk -s NAME remove");
    }
    if !root.exists() {
        bail!("no session {name}");
    }
    let lock = OpenOptions::new().create(true).append(true).open(root.join("lifecycle.lock"))?;
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }; // not under a `start`
    if supervisor_alive(&root) {
        bail!("session {name} is running; stop it first");
    }
    throwaway::clear(&root);
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// The supervisor has its own working directory, so paths leave here absolute.
fn absolute(path: &str) -> Result<String> {
    Ok(std::path::absolute(path)?.display().to_string())
}

fn run(mut argv: Vec<String>) -> Result<i32> {
    if !matches!(argv.first().map(String::as_str), Some("_serve" | "_init")) {
        if let Some((names, many)) = take_sessions(&mut argv)? {
            if many {
                return fan_out(&names, &argv);
            }
            let root = session_root(&base_of(&runtime()), &names[0]);
            // Everything below, and every child, finds the session through this alone.
            unsafe {
                std::env::set_var("AGENT_DESK_RUNTIME", root);
                std::env::remove_var("AGENT_DESK_SESSION");
            }
        }
    }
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
        "sessions" => {
            let p = parse(args, &[("--json", 0)], false)?;
            print_sessions(p.flag("--json"))?;
            return Ok(0);
        }
        "remove" => {
            if !args.is_empty() {
                bail!("usage: agent-desk -s NAME remove");
            }
            remove_session()?;
            return Ok(0);
        }
        "diff" => return diff(args),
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
            warn_outdated(&result);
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
        "do" => return batch(args),
        "look" => {
            let p = parse(args, LOOK_OPTIONS, false)?;
            return look(&p);
        }
        "click" if args.len() > 1 => {
            let p = parse(args, &[("--text", 1), ("--window", 1), ("--timeout", 1), ("--force", 0)], false)?;
            return click(&p);
        }
        "send" if args.len() != 2 => bail!("send requires WINDOW_ID DESKTOP"),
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
        "wait" => {
            let p = parse(args, &[("--timeout", 1), ("--exact", 0)], false)?;
            return wait(&p.rest, p.flag("--exact"), p.f64("--timeout", 20.0)?);
        }
        "watch" => {
            let p = parse(args, &[("--json", 0)], false)?;
            if !p.rest.is_empty() {
                bail!("unrecognized arguments: {}", p.rest.join(" "));
            }
            return watch(p.flag("--json"));
        }
        "changes" => {
            let [pid] = args else { bail!("changes requires PID (the number `run --throwaway` printed)") };
            print!("{}", throwaway::changes(&runtime(), pid)?);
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
                let secs: f64 = number("--timeout", timeout.as_deref().unwrap_or("20"))?;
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
    let mut result = match request(&command, &values) {
        Ok(r) => r,
        Err(e) if not_running(&e) => {
            if command == "status" || command == "stop" {
                json!({"ok": true, "running": false, "paused": false, "manual": false, "windows": []})
            } else {
                return Err(stopped());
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
        if command == "status" && result["running"].as_bool() == Some(true) {
            result["outdated"] = outdated(&runtime(), &result).into();
        }
        println!("{result}");
        return Ok(0);
    }
    match command.as_str() {
        "status" => {
            print_status(&result);
            warn_outdated(&result);
        }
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
        "controls" | "press" | "fill" => {
            print!("{}", get_str(&result, "output"));
            return Ok(result["code"].as_i64().unwrap_or(1) as i32);
        }
        "text" => print!("{}", get_str(&result, "output")),
        "obsidian-cli" | "obsidian-reload" | "clip" if result.get("output").is_some() => print!("{}", get_str(&result, "output")),
        "claim" => {
            // Keep what is held elsewhere: `eval` replaces the variable.
            let (new, held) = (get_str(&result, "token"), std::env::var("AGENT_DESK_CLAIM").unwrap_or_default());
            let all: Vec<&str> = held.split(',').filter(|t| !t.is_empty() && *t != new).chain([new]).collect();
            println!("export AGENT_DESK_CLAIM={}", all.join(","));
            unsafe { std::env::set_var("AGENT_DESK_CLAIM", all.join(",")) }; // for the next step of a `do`
        }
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
        // Every other leading option of run/obsidian takes one value.
        i += if ["--throwaway", "--offline"].contains(&args[i].as_str()) { 1 } else { 2 };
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

/// Does the window's app id or title contain `text` (is the app id `text`, with `exact`)?
fn window_matches(w: &Value, text: &str, exact: bool) -> bool {
    let (app, title) = (get_str(w, "appId"), get_str(w, "title"));
    if exact { app == text } else { app.contains(text) || title.contains(text) }
}

fn windows_of(state: &Value) -> impl Iterator<Item = &Value> {
    state["windows"].as_array().into_iter().flatten()
}

/// `3 chromium "Neovim - Wikipedia", 4 kitty "nvim"`
fn window_list(state: &Value) -> String {
    let all: Vec<String> = windows_of(state).map(|w| format!("{} {} {:?}", w["id"], get_str(w, "appId"), get_str(w, "title"))).collect();
    if all.is_empty() { "no windows".into() } else { all.join(", ") }
}

/// Follow the desktop's state until `check` finds what it wants. `Err(state)`: it
/// hadn't after `timeout` seconds, and this is how things stand.
fn wait_state<T>(timeout: f64, mut check: impl FnMut(&Value) -> Result<Option<T>>) -> Result<std::result::Result<T, Value>> {
    let until = monotonic() + timeout;
    let mut states = connected(watch::States::open(&runtime()))?;
    let mut last = None;
    while let Some(state) = connected(states.next(until - monotonic()))? {
        if let Some(found) = check(&state)? {
            return Ok(Ok(found));
        }
        last = Some(state);
    }
    // Nothing is pushed while the supervisor runs a long command: ask once more, briefly.
    let state = match (request_within(&runtime(), "status", &[], 2.0), last) {
        (Err(_), Some(last)) => last,
        (now, _) => connected(now).map_err(|e| anyhow!("{e} (busy with a long command?)"))?,
    };
    Ok(check(&state)?.ok_or(state))
}

/// Wait for a mapped window that matches, other than the ids in `skip`. With `pid`, an
/// app that exits non-zero first fails at once with its log tail; exit 0 keeps waiting
/// (a launcher that handed off).
fn wait_window(text: &str, exact: bool, timeout: f64, pid: Option<i64>, skip: &[i64]) -> Result<Value> {
    let start = monotonic();
    let found = wait_state(timeout, |state| {
        let new = |w: &&Value| !w["id"].as_i64().is_some_and(|id| skip.contains(&id)) && w["mapped"].as_bool() != Some(false);
        if let Some(w) = windows_of(state).filter(new).find(|w| window_matches(w, text, exact)) {
            return Ok(Some(w.clone()));
        }
        let Some(pid) = pid else { return Ok(None) };
        if let Some(code) = exit_code(state, pid)?.filter(|c| *c != 0) {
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
        Ok(None)
    })?;
    found.map_err(|state| anyhow!("no window matching {text:?} within {timeout} s; open: {}", window_list(&state)))
}

/// `do STEP , STEP …`: a model's turn costs seconds and a step milliseconds, so the steps
/// it is sure of go in one call. Each is a command as typed alone, with its own checks.
fn batch(args: &[String]) -> Result<i32> {
    let steps: Vec<&[String]> = args.split(|a| a == ",").collect();
    if steps.iter().any(|s| s.is_empty()) {
        bail!("do takes commands separated by a lone comma: do click 300 400 , type -- 'text' , key Return");
    }
    if let Some(s) = steps.iter().find(|s| matches!(s[0].as_str(), "do" | "watch" | "pane" | "-s" | "--session" | "_serve" | "_init")) {
        bail!("{} can't be a step", s[0]);
    }
    let mut code = 0;
    for (i, step) in steps.iter().enumerate() {
        let error = match run(step.to_vec()) {
            Ok(0) => continue,
            Ok(c) => {
                code = c;
                format!("exit {c}")
            }
            Err(e) => {
                code = 1;
                e.to_string()
            }
        };
        let name = |s: &&[String]| s.iter().map(|w| shell_quote(w)).collect::<Vec<_>>().join(" ");
        println!("stopped at step {} of {}: {}: {error}", i + 1, steps.len(), name(step));
        let left: Vec<String> = steps[i + 1..].iter().map(|s| name(&s)).collect();
        if !left.is_empty() {
            println!("not run: {}", left.join(" , "));
        }
        break;
    }
    // Show where that led, unless the last step already did or there is nothing to see.
    let last = steps[steps.len() - 1][0].as_str();
    if (code != 0 || last != "look") && !matches!(last, "stop" | "browser") {
        if let Err(e) = look(&parse(&[], LOOK_OPTIONS, false)?) {
            eprintln!("agent-desk: no look afterwards: {e}");
        }
    }
    Ok(code)
}

const LOOK_OPTIONS: &[(&str, usize)] = &[("--full", 0), ("--text", 0), ("--scale", 1), ("--timeout", 1)];

/// `look [PATH]`: wait for the screen to settle, then show what changed since the last look.
fn look(p: &Parsed) -> Result<i32> {
    let scale = p.f64("--scale", 1.0)?;
    if !(0.05..=1.0).contains(&scale) {
        bail!("--scale must be 0.05..1");
    }
    let path = match p.rest.as_slice() {
        [] => runtime().join("look.png"),
        [path] => PathBuf::from(absolute(path)?),
        _ => bail!("look takes one PATH"),
    };
    let timeout = p.f64("--timeout", 3.0)?;
    let command = if watch::pushes(&runtime()) { "look" } else { "status" }; // an older supervisor
    let now = connected(request(command, &[]))?;
    let seen = look::look(&runtime(), p.flag("--full"), timeout, now["since_input"].as_f64().unwrap_or(0.0))?;
    let state = connected(request("status", &[]))?;
    let how = if seen.settled { format!("settled after {:.2} s", seen.took) } else { format!("still changing after {timeout} s") };
    match &seen.image {
        None => println!("no change since the last look \u{b7} {how}"),
        Some(image) => {
            let (w, h) = look::save(image, scale, &path)?;
            let (x, y) = seen.origin;
            let what = if seen.whole { "the screen".to_owned() } else { format!("what changed, at {x} {y}") };
            let map = match (seen.whole, scale == 1.0) {
                (true, true) => String::new(),
                (false, true) => format!(" \u{b7} screen X Y = image + {x} {y}"),
                (_, false) => format!(" \u{b7} screen X Y = image / {scale} + {x} {y}"),
            };
            println!("{} {w}x{h}: {what}{map} \u{b7} {how}", path.display());
        }
    }
    println!("{} \u{b7} {}", state_word(&state), window_list(&state));
    if now["ours"].as_bool() != Some(false) {
        look::remember(&runtime(), &seen.frame)?; // a bystander's look must not use up the agent's
    }
    if let (true, Some(image)) = (p.flag("--text"), &seen.image) {
        println!("{}", vision::read_image(image, 6)?);
    }
    Ok(0)
}

/// `click [BUTTON] X Y` and `click [BUTTON] --text TEXT`: find, move and click in one call.
fn click(p: &Parsed) -> Result<i32> {
    let usage = "click takes [left|middle|right] and X Y or --text TEXT";
    let mut rest = p.rest.as_slice();
    let mut button = "left";
    if let Some(b) = rest.first().filter(|b| matches!(b.as_str(), "left" | "middle" | "right")) {
        button = b;
        rest = &rest[1..];
    }
    let (x, y) = match (p.value("--text"), rest) {
        (None, [x, y]) if !p.flag("--window") && !p.flag("--timeout") => {
            let pixel = |v: &String| v.parse::<i64>().map_err(|_| anyhow!("{v:?} is not a pixel; {usage}"));
            let (x, y) = (pixel(x)?, pixel(y)?);
            if !p.flag("--force") && watch::pushes(&runtime()) {
                // Only when nothing was done since the look: what our own steps changed is expected.
                let looked = fs::metadata(runtime().join(look::MEMORY)).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
                let idle = connected(request("look", &[]))?["since_own"].as_f64().unwrap_or(0.0);
                if looked.is_some_and(|age| age.as_secs_f64() < idle) && look::moved_since(&runtime(), x, y)? {
                    eprintln!("agent-desk: the screen at {x} {y} changed since the last look; look again, or click with --force");
                    return Ok(3);
                }
            }
            (x, y)
        }
        (Some(text), []) => {
            let found = vision::find_text(text, p.i64("--window")?, true, p.f64("--timeout", 0.0)?)?;
            if found.len() > 1 {
                let all: Vec<String> = found.iter().map(|(x, y)| format!("{x} {y}")).collect();
                bail!("{text:?} is on screen {} times, at {}; click one by X Y", found.len(), all.join(", "));
            }
            found[0]
        }
        _ => bail!("{usage}"),
    };
    connected(request("move", &[x.to_string(), y.to_string()]))?;
    connected(request("click", &strings(&[button])))?;
    println!("clicked {button} at {x} {y}");
    Ok(0)
}

/// The exit code of an app this session started (negative: a signal), None while it runs.
fn exit_code(state: &Value, pid: i64) -> Result<Option<i64>> {
    let mut all = state["processes"].as_array().into_iter().flatten();
    let p = all.find(|p| p["pid"].as_i64() == Some(pid)).ok_or_else(|| anyhow!("{pid} is not a process this session started"))?;
    Ok(p["exit"].as_i64())
}

/// `wait CONDITION`: exit 0 once it holds, 1 with how things stand when time is up.
fn wait(args: &[String], exact: bool, timeout: f64) -> Result<i32> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if exact && !matches!(words.first(), Some(&("window" | "gone"))) {
        bail!("--exact goes with wait window and wait gone");
    }
    let late = |what: String| anyhow!("{what} after {timeout} s");
    match words[..] {
        ["window", text] => println!("{}", wait_window(text, exact, timeout, None, &[])?["id"]),
        ["gone", what] => {
            let id: Option<i64> = what.parse().ok().filter(|_| !exact);
            let is = |w: &Value| match id {
                Some(id) => w["id"].as_i64() == Some(id),
                None => window_matches(w, what, exact),
            };
            wait_state(timeout, |s| Ok((!windows_of(s).any(is)).then_some(())))?
                .map_err(|s| late(format!("still open: {}", window_list(&json!({"windows": windows_of(&s).filter(|w| is(w)).collect::<Vec<_>>()})))))?;
        }
        ["exit", pid] => {
            let pid: i64 = pid.parse().map_err(|_| anyhow!("wait exit requires PID (the number `run` printed), not {pid:?}"))?;
            println!("{}", wait_state(timeout, |s| exit_code(s, pid))?.map_err(|_| late(format!("{pid} is still running")))?);
        }
        ["unclaimed"] => wait_state(timeout, |s| Ok(s["claim"].is_null().then_some(())))?
            .map_err(|s| late(format!("still claimed by {} (lapses in {} s idle)", get_str(&s["claim"], "name"), s["claim"]["expires_in"])))?,
        ["resumed"] => wait_state(timeout, |s| Ok((s["paused"].as_bool() == Some(false)).then_some(())))?
            .map_err(|s| late(format!("still {}", state_word(&s))))?,
        _ => bail!("usage: wait window TEXT | gone TEXT|ID | exit PID | unclaimed | resumed [--timeout S] [--exact]"),
    }
    Ok(0)
}

/// Print the state now and on every change until the desktop stops: whole states as
/// JSON lines, or for reading a line when something in it differs.
fn watch(json_out: bool) -> Result<i32> {
    let mut states = connected(watch::States::open(&runtime()))?;
    let mut last = String::new();
    let mut seen = Value::Null;
    let mut exited: Option<Vec<i64>> = None;
    loop {
        let state = match states.next(3600.0) {
            Ok(Some(s)) => s,
            Ok(None) => continue,
            Err(e) if supervisor_alive(&runtime()) && !not_running(&e) && !stopping() => return Err(e),
            Err(_) => {
                println!("{}", if json_out { json!({"ok": true, "running": false}).to_string() } else { "stopped".into() });
                return Ok(0);
            }
        };
        if json_out {
            // Polled from an older supervisor, most states are the last one again.
            let news = watch::news(&state);
            if news != seen {
                println!("{state}");
                seen = news;
            }
            continue;
        }
        let done = state["processes"].as_array().into_iter().flatten().filter(|p| !p["exit"].is_null());
        let now: Vec<i64> = done.clone().filter_map(|p| p["pid"].as_i64()).collect();
        if let Some(before) = &exited {
            for p in done.filter(|p| !p["pid"].as_i64().is_some_and(|pid| before.contains(&pid))) {
                println!("{} ({}) exited {}", p["pid"], get_str(p, "command"), p["exit"]);
            }
        }
        exited = Some(now);
        let claim = state["claim"]["name"].as_str().map(|c| format!(" \u{b7} claimed by {c}")).unwrap_or_default();
        let line = format!("{}{claim} \u{b7} {}", state_word(&state), window_list(&state));
        if line != last {
            println!("{line}");
            last = line;
        }
    }
}

/// The supervisor hangs up before it has finished stopping.
fn stopping() -> bool {
    let until = monotonic() + 15.0;
    while monotonic() < until {
        if !supervisor_alive(&runtime()) {
            return true;
        }
        sleep(0.05);
    }
    false
}

fn connected<T>(r: Result<T>) -> Result<T> {
    r.map_err(|e| if not_running(&e) { stopped() } else { e })
}

fn stopped() -> anyhow::Error {
    match session_of(&runtime()).as_str() {
        MAIN => anyhow!("agent desktop is stopped; run agent-desk start"),
        name => anyhow!("session {name} is stopped; run agent-desk -s {name} start"),
    }
}

/// Do two sessions show the same thing? Their screens' pixels and their window
/// lists, both read at the same moment; with --text, the words on screen as well.
/// `--timeout` keeps looking until they agree, for a side that is only slower.
fn diff(args: &[String]) -> Result<i32> {
    let mut args = args.to_vec();
    let mut masks: Vec<[i64; 4]> = Vec::new();
    while let Some(i) = args.iter().position(|a| a == "--mask") {
        let v: Vec<i64> = args.iter().skip(i + 1).take(4).filter_map(|a| a.parse().ok()).collect();
        let [x, y, w, h] = v[..] else { bail!("--mask needs X Y W H integers") };
        masks.push([x, y, w, h]);
        args.drain(i..i + 5);
    }
    let p = parse(&args, &[("--tolerance", 1), ("--level", 1), ("--diff", 1), ("--text", 0), ("--timeout", 1)], false)?;
    let [a, b] = p.rest.as_slice() else { bail!("diff requires two session names") };
    check_name(a)?;
    check_name(b)?;
    if a == b {
        bail!("diff needs two different sessions");
    }
    let base = base_of(&runtime());
    // Strict, unlike `compare`: one machine renders both, and a changed line of text is
    // under 0.1% of the screen.
    let (tolerance, level) = (p.f64("--tolerance", 0.0)?, p.i64("--level")?.unwrap_or(24).clamp(0, 255) as u8);
    let deadline = monotonic() + p.f64("--timeout", 0.0)?;
    let roots = [session_root(&base, a), session_root(&base, b)];
    loop {
        let [left, right] = std::thread::scope(|s| roots.each_ref().map(|r| s.spawn(move || vision::snapshot(r))).map(|t| t.join()));
        let side = |name: &str, r: std::thread::Result<Result<vision::Snapshot>>| {
            r.map_err(|_| anyhow!("{name}: capture failed"))?.map_err(|e| {
                if not_running(&e) { anyhow!("session {name} is stopped; run agent-desk -s {name} start") } else { anyhow!("{name}: {e}") }
            })
        };
        let (mut left, mut right) = (side(a, left)?, side(b, right)?);
        for m in &masks {
            vision::blank(&mut left.image, m);
            vision::blank(&mut right.image, m);
        }
        let report = vision::diff(a, &left, b, &right, tolerance, level, p.flag("--text"))?;
        if !report.same && monotonic() < deadline {
            sleep(0.3);
            continue;
        }
        if let Some(out) = p.value("--diff") {
            match vision::diff_image(&left.image, &right.image, level) {
                Ok(image) => image.save(out)?,
                Err(e) => eprintln!("agent-desk: {e}"), // the report below still says how they differ
            }
        }
        println!("{}", report.text);
        return Ok(if report.same { 0 } else { 1 });
    }
}

fn state_word(state: &Value) -> &'static str {
    if state["manual"].as_bool() == Some(true) {
        "manual control"
    } else if state["paused"].as_bool() == Some(true) {
        "paused"
    } else {
        "agent input enabled"
    }
}

fn warn_outdated(status: &Value) {
    if status["running"].as_bool() == Some(true) && outdated(&runtime(), status) {
        eprintln!("agent-desk: this session still runs the build it was started with, not this one; `stop` and `start` it to update (closes its windows)");
    }
}

fn print_status(result: &Value) {
    if result["running"].as_bool() == Some(true) {
        let state = state_word(result);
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
            let p = parse(args, &[("--cursor", 0), ("--window", 1), ("--region", 4), ("--scale", 1), ("--desktop", 1)], true)?;
            exclusive(&p, "--window", "--region")?;
            let mut v: Vec<String> = p.rest.iter().map(|a| absolute(a)).collect::<Result<_>>()?;
            if let Some(d) = p.i64("--desktop")? {
                v.splice(0..0, [s("--desktop"), d.to_string()]);
            }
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
                // `~` is the supervisor's to expand
                v.extend([s("--plugin-dir"), if d.starts_with('~') { s(d) } else { absolute(d)? }]);
            }
            v.extend(p.rest);
            (v, false)
        }
        "record" => {
            let mut v = parse(args, &[], true)?.rest;
            if v.len() == 2 && v[0] == "start" {
                v[1] = absolute(&v[1])?;
            }
            (v, false)
        }
        "run" | "move" | "click" | "scroll" | "drag" | "focus" | "desktop" | "send" | "geometry" | "close" | "obsidian-cli"
        | "a11y" | "clip" | "claim" | "kill" | "controls" | "press" | "fill" | "text" => (parse(args, &[], true)?.rest, false),
        other => bail!("unknown command {other:?}; see agent-desk --help"),
    })
}

fn start(reach: Option<&str>, wayvnc: Option<&str>, width: i64, height: i64, real_config: bool) -> Result<Value> {
    let root = runtime();
    private_dir(&base_of(&root))?;
    let _lock = loop {
        private_dir(&root)?;
        let path = root.join("lifecycle.lock");
        let lock = OpenOptions::new().create(true).append(true).open(&path)?;
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
        // A `remove` that held it deleted this file with the dir: lock the new one.
        if fs::metadata(&path).is_ok_and(|now| lock.metadata().is_ok_and(|ours| ours.ino() == now.ino())) {
            break lock;
        }
    };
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
    for name in [look::MEMORY, "control.sock", "environment.json", "error.json", "session/agent.sock"] {
        let _ = fs::remove_file(root.join(name));
    }
    let reach = absolute(reach.unwrap_or("/usr/bin/reach"))?;
    let wayvnc = match wayvnc {
        Some(w) => absolute(w)?,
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
    let title = match session_of(&runtime()).as_str() {
        MAIN => "Agent needs you".to_owned(),
        name => format!("Agent needs you ({name})"),
    };
    let mut note = strings(&["notify-send", "-a", "Agent desktop", "-u", "critical", "-A", "control=Take control"]);
    if !control_only {
        note.extend(strings(&["-A", "view=View"]));
    }
    note.extend(strings(&["--", &title, message]));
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
    if answer == "view" {
        connected(request("view", &[]))?;
        return Ok("viewer open: Miles is watching".into());
    }
    if answer != "control" {
        bail!("Miles dismissed the request");
    }
    connected(request("view", &strings(&["--control"])))?; // this wait gets its own full timeout
    wait_state(timeout, |s| Ok((s["paused"].as_bool() != Some(true)).then_some(())))?
        .map_err(|_| anyhow!("still under manual control after {timeout} s"))?;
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
        let mut d = v(&["--throwaway", "--wait-window", "x", "--", "app"]);
        assert_eq!(take_leading(&mut d, "--wait-window").unwrap().as_deref(), Some("x"));
        assert_eq!(d, v(&["--throwaway", "--", "app"]));
    }

    #[test]
    fn tail_lines_keeps_the_end() {
        assert_eq!(tail_lines("a\nb\r\nc", 2), "b\nc\n");
        assert_eq!(tail_lines("a\n", 5), "a\n");
        assert_eq!(tail_lines("", 3), "");
    }
}
