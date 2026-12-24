//! agent-desk: a private headless river/Reach desktop for GUI work by agents,
//! with no host-input fallback. `agent-desk pane` is the viewer and control window.
//! This file maps each command to what carries it out; `cli.rs` says what each takes.

mod a11y;
mod browser;
mod cli;
mod dbus;
mod desktop;
mod doctor;
mod keys;
mod look;
mod pane;
mod sessions;
mod steps;
mod throwaway;
mod util;
mod vision;
mod waits;
mod watch;
mod words;
mod x11;

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use cli::{usage, Parsed, Usage};
use sessions::{print_status, warn_outdated};
use util::*;
use waits::wait_window;
use words::hide_keys;

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) != Some("_serve") {
        // A closed pipe (`agent-desk windows | head`) ends the CLI quietly.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    let code = match argv.first().map(String::as_str) {
        Some("_serve" | "_init") => internal(&argv).map(|()| 0),
        Some(desktop::PREPARE) => desktop::prepare(&argv).map(|()| 0),
        _ => run(argv),
    };
    match code {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("agent-desk: {e}");
            std::process::exit(cli::exit_code(&e));
        }
    }
}

/// What agent-desk runs itself as: the supervisor, and river's first command.
fn internal(argv: &[String]) -> Result<()> {
    match argv {
        [_, root, reach] => desktop::init(&PathBuf::from(root), reach),
        [_, root, reach, width, height, wayvnc, options] => {
            let options: Value = serde_json::from_str(options)?;
            desktop::serve(PathBuf::from(root), reach, width.parse()?, height.parse()?, wayvnc, &options)
        }
        _ => usage("this command is agent-desk's own"),
    }
}

/// `--as NAME`, before or after `-s`; what is left starts at the command.
fn take_agent(argv: &mut Vec<String>) -> Result<()> {
    let at = if matches!(argv.first().map(String::as_str), Some("-s" | "--session")) { 2 } else { 0 };
    if argv.get(at).map(String::as_str) != Some("--as") {
        return Ok(());
    }
    let Some(name) = argv.get(at + 1).cloned() else { return usage("--as needs a name") };
    argv.drain(at..at + 2);
    unsafe { std::env::set_var("AGENT_DESK_AS", name) };
    Ok(())
}

pub fn run(mut argv: Vec<String>) -> Result<i32> {
    take_agent(&mut argv)?;
    if let Some((names, many)) = sessions::take_sessions(&mut argv)? {
        if many {
            return sessions::fan_out(&names, &argv);
        }
        let root = session_root(&base_of(&runtime()), &names[0]);
        // Everything below, and every child, finds the session through this alone.
        unsafe {
            std::env::set_var("AGENT_DESK_RUNTIME", root);
            std::env::remove_var("AGENT_DESK_SESSION");
        }
    }
    let Some(name) = argv.first().cloned() else {
        eprintln!("{}", cli::help());
        return Ok(2);
    };
    let args = &argv[1..];
    match (name.as_str(), args) {
        ("-h" | "--help", _) | ("help", []) => {
            println!("{}", cli::help());
            return Ok(0);
        }
        ("-V" | "-v" | "--version" | "version", _) => {
            println!("agent-desk {} (build {})", env!("CARGO_PKG_VERSION"), build_of(std::process::id() as i64)?);
            return Ok(0);
        }
        _ => {}
    }
    let Some(command) = cli::find(&name) else { return cli::unknown_command(&name, args) };
    if name != "browser" && command.wants_help(args) {
        print!("{}", command.help(""));
        return Ok(0);
    }
    // The browser helper parses its own verbs.
    let p = if name == "browser" { Parsed::default() } else { command.parse(args)? };
    check(&name, &p)?;
    if let Some(agent) = std::env::var("AGENT_DESK_AS").ok().filter(|v| !v.is_empty()) {
        check_name(&agent).map_err(|_| Usage(format!("--as takes 1..24 of a-z 0-9 - _, not {agent:?}")))?;
        let acts = desktop::is_mutation(&name) || name == "record" || (name == "shot" && p.flag("--desktop"));
        if supervisor_alive(&runtime()) && !matches!(name.as_str(), "claim" | "do") {
            sessions::hold_claim(&agent, acts)?;
        }
    }
    carry_out(&name, &p, args)
}

/// What a command can refuse before anything is done, besides what the table says. `do` asks this of
/// all its steps first.
fn check(name: &str, p: &Parsed) -> Result<()> {
    match name {
        "click" => steps::check_click(p),
        "clip" => steps::check_clip(p),
        "wait" => waits::check(p),
        "look" => p.rest.first().map_or(Ok(()), |path| vision::image_path(path).map(drop)),
        "wait-idle" | "ocr" => where_of(p).map(drop),
        "run" | "obsidian" if p.flag("--timeout") && !p.flag("--wait-window") => usage("--timeout goes with --wait-window"),
        "text" if p.flag("--timeout") && !p.flag("--wait") => usage("--timeout goes with --wait"),
        "completions" if p.rest[0] != "zsh" => usage("completions are for zsh only"),
        "shot" | "key" | "type" | "record" => request_args(name, p).map(drop),
        _ => Ok(()),
    }
}

fn carry_out(name: &str, p: &Parsed, args: &[String]) -> Result<i32> {
    let operand = |i: usize| p.rest.get(i).map(String::as_str).unwrap_or_default();
    match name {
        "help" if operand(0) == "browser" => return Ok(browser::run(&strings(&["--help"]))),
        "help" => match cli::find(operand(0)) {
            Some(c) => print!("{}", c.help("")),
            None => return cli::unknown_command(operand(0), &[]),
        },
        "completions" => print!("{}", cli::completions_zsh()),
        "sessions" => sessions::print_sessions(p.flag("--json"))?,
        "remove" => sessions::remove(p.flag("--profiles"))?,
        "doctor" => return doctor::run(),
        "pane" => pane::run()?,
        "start" => {
            let want = sessions::Start {
                reach: p.value("--reach"),
                wayvnc: p.value("--wayvnc"),
                width: p.i64("--width")?,
                height: p.i64("--height")?,
                real_config: p.flag("--real-config"),
            };
            let status = sessions::start(&want)?;
            print_status(&status);
            warn_outdated(&status);
        }
        "browser" => return Ok(browser::run(args)),
        "do" => return steps::batch(p),
        "look" => return steps::look(p),
        "click" => return steps::click(p),
        "clip" => return steps::clip(p),
        "diff" => return steps::diff(p),
        "ask" => println!("{}", steps::ask(operand(0), p.flag("--wait"), p.seconds("--timeout", 1800.0)?, p.flag("--control-only"))?),
        "obsidian-reveal" => {
            let (x, y) = steps::obsidian_reveal(operand(0))?;
            println!("{x} {y}");
        }
        "wait" => return waits::wait(p),
        "wait-window" => println!("{}", wait_window(operand(0), p.flag("--exact"), p.seconds("--timeout", 20.0)?, None, &[])?["id"]),
        "watch" => return waits::watch(p.flag("--json")),
        "history" => return waits::history(p),
        "logs" => return waits::logs(p),
        "ps" => return waits::ps(p.flag("--json")),
        "changes" => print!("{}", throwaway::changes(&runtime(), operand(0))?),
        "opened" => {
            waits::has_been()?;
            print!("{}", std::fs::read_to_string(runtime().join("opened.log")).unwrap_or_default());
        }
        "wait-idle" => {
            let (timeout, quiet) = (p.seconds("--timeout", 15.0)?, p.seconds("--quiet", 0.5)?);
            println!("{}", vision::wait_idle(&where_of(p)?, timeout, quiet, p.f64("--threshold", 0.0005)?)?);
        }
        "ocr" => println!("{}", hide_keys(&vision::ocr(&where_of(p)?, p.i64("--psm")?.unwrap_or(6))?)),
        "find-text" => {
            for at in vision::find_text(operand(0), p.i64("--window")?, p.flag("--all"), p.seconds("--timeout", 0.0)?)? {
                println!("{} {}", at.x, at.y);
            }
        }
        "compare" => {
            let level = p.i64("--level")?.unwrap_or(24) as u8;
            let (report, over) = vision::compare(operand(0), operand(1), p.f64("--tolerance", 0.002)?, level, &p.all::<4>("--mask")?, p.value("--diff"))?;
            println!("{report}");
            return Ok(over as i32);
        }
        "run" | "obsidian" => launch(name, p)?,
        "text" => {
            let args = forward(p, &["--all"], &[]);
            match p.value("--wait") {
                Some(text) => print!("{}", hide_keys(&waits::wait_output(&args, text, p.seconds("--timeout", 20.0)?)?)),
                None => print!("{}", hide_keys(get_str(&connected(request("text", &args))?, "output"))),
            }
        }
        "scroll" => {
            if let Some([x, y]) = p.all::<2>("--at")?.first() {
                connected(request("move", &[x.to_string(), y.to_string()]))?;
            }
            connected(request("scroll", &p.rest))?;
        }
        "status" => return status(p.flag("--json")),
        "stop" => sessions::stop(&runtime()).map(|_| ())?, // works without a supervisor that answers
        _ => return supervisor_command(name, p),
    }
    Ok(0)
}

fn where_of(p: &Parsed) -> Result<vision::Where> {
    p.exclusive("--window", "--region")?;
    Ok(match (p.i64("--window")?, p.all::<4>("--region")?.pop()) {
        (Some(id), _) => vision::Where::Window(id),
        (None, Some(r)) => vision::Where::Region(r),
        _ => vision::Where::Screen,
    })
}

/// FLAGS and one-value OPTIONS that were given, then the operands.
fn forward(p: &Parsed, flags: &[&str], options: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = flags.iter().filter(|f| p.flag(f)).map(|f| f.to_string()).collect();
    for name in options {
        if let Some(v) = p.value(name) {
            out.extend(strings(&[*name, v]));
        }
    }
    if p.rest.first().is_some_and(|r| r.starts_with('-')) {
        out.push("--".into());
    }
    out.extend(p.rest.iter().cloned());
    out
}

fn status(json_out: bool) -> Result<i32> {
    let mut status = match request("status", &[]) {
        Err(e) if not_running(&e) => json!({"ok": true, "running": false, "paused": false, "manual": false, "windows": []}),
        other => other?,
    };
    if json_out {
        if status["running"].as_bool() == Some(true) {
            status["outdated"] = outdated(&runtime(), &status).into();
        }
        println!("{status}");
    } else {
        print_status(&status);
        warn_outdated(&status);
    }
    Ok(0)
}

/// `run` and `obsidian`. With --wait-window: wait for its window, and fail at once (exit
/// code and log tail) if the app dies first.
fn launch(name: &str, p: &Parsed) -> Result<()> {
    let wait = p.value("--wait-window");
    let timeout = p.seconds("--timeout", 20.0)?;
    // `run` waits for a NEW window: one already open (another kitty) isn't the
    // one it launched. obsidian matches any, since a running one takes the launch.
    let windows = || -> Result<Vec<i64>> {
        Ok(connected(request("windows", &[]))?["windows"].as_array().into_iter().flatten().filter_map(|w| w["id"].as_i64()).collect())
    };
    let mut before = if wait.is_some() && name == "run" { windows()? } else { Vec::new() };
    let args = if name == "run" {
        let options = ["--throwaway", "--offline"].into_iter().filter(|f| p.flag(f)).chain(["--"]);
        options.map(str::to_owned).chain(p.rest.iter().cloned()).collect()
    } else {
        plugin_dir(p)?
    };
    let result = connected(request(name, &args))?;
    let pid = result["pid"].as_i64().ok_or_else(|| anyhow!("no pid in the reply"))?;
    if name == "obsidian" {
        // Those listed while it still prepares are the scratch vault's.
        loop {
            let scratch = windows()?;
            if !desktop::preparing(pid) {
                break;
            }
            before = scratch;
            sleep(0.05);
        }
        waits::check_started(pid)?;
    }
    match wait {
        Some(text) => println!("{pid} {}", wait_window(text, false, timeout, Some(pid), &before)?["id"]),
        None => println!("{pid}"),
    }
    Ok(())
}

/// The supervisor has its own working directory, so paths leave here absolute.
fn plugin_dir(p: &Parsed) -> Result<Vec<String>> {
    Ok(match p.value("--plugin-dir") {
        // `~` is the supervisor's to expand
        Some(d) => vec!["--plugin-dir".into(), if d.starts_with('~') { d.to_owned() } else { absolute(d)? }],
        None => Vec::new(),
    })
}

/// Everything that is one request to the supervisor.
fn supervisor_command(name: &str, p: &Parsed) -> Result<i32> {
    let args = request_args(name, p)?;
    if name.starts_with("obsidian-") {
        print!("{}", hide_keys(&steps::when_loaded(name, &args)?));
        return Ok(0);
    }
    let result = connected(request(name, &args))?;
    match name {
        "windows" if p.flag("--json") => println!("{result}"),
        "windows" => {
            for w in result["windows"].as_array().into_iter().flatten() {
                println!(
                    "{:>3} {} {} \u{b7} {} (desktop {})",
                    w["id"],
                    if w["focused"].as_bool() == Some(true) { "*" } else { " " },
                    safe_name(get_str(w, "appId")),
                    safe_name(get_str(w, "title")),
                    w["desktop"]
                );
            }
        }
        "controls" | "press" | "fill" => {
            let (said, code) = (hide_keys(get_str(&result, "output")), result["code"].as_i64().unwrap_or(1) as i32);
            if code == 0 || name == "controls" {
                print!("{said}");
            } else {
                eprint!("{said}");
            }
            let key = p.rest.first().filter(|n| name == "press" && code == 3 && n.chars().count() > 1 && keys::chord_symbols(n).is_ok());
            if let Some(key) = key {
                eprintln!("for the key: agent-desk key {key}");
            }
            return Ok(code);
        }
        // Keep what is held elsewhere: `eval` replaces the variable.
        "claim" => println!("export AGENT_DESK_CLAIM={}", sessions::add_token(get_str(&result, "token"))),
        "record" | "shot" => println!("{}", get_str(&result, "path")),
        "type" | "key" if result["note"].is_string() => eprintln!("agent-desk: note: {}", get_str(&result, "note")),
        "a11y" => println!("{}", result["accessibility"]),
        "view" if p.flag("--no-open") => println!("{}", get_str(&result, "socket")),
        _ => {}
    }
    Ok(0)
}

/// Every key must have a name, and a modifier alone before another key was meant to be held.
fn check_chords(chords: &[String], held: bool) -> Result<()> {
    for (i, chord) in chords.iter().enumerate() {
        if let Err(e) = keys::chord_symbols(chord) {
            let joined = chord.replace('-', "+");
            let hint = if joined != *chord && keys::chord_symbols(&joined).is_ok() { format!("; did you mean {joined}?") } else { String::new() };
            return usage(format!("{e}{hint}"));
        }
        let modifier = matches!(chord.to_lowercase().as_str(), "ctrl" | "control" | "alt" | "shift" | "super");
        if let Some(next) = chords.get(i + 1).filter(|_| modifier && !held) {
            return usage(format!("{chord} is let go before {next}; keys held together are one word: {chord}+{next}"));
        }
    }
    Ok(())
}

/// The request's arguments, in the order supervisors from before an update expect.
fn request_args(name: &str, p: &Parsed) -> Result<Vec<String>> {
    let s = |v: &str| v.to_owned();
    Ok(match name {
        "shot" => {
            p.exclusive("--window", "--region")?;
            let mut v = Vec::new();
            if p.flag("--cursor") {
                v.push(s("--cursor"));
            }
            if p.flag("--scale") {
                v.extend([s("--scale"), py_float(p.f64("--scale", 1.0)?)]);
            }
            if let Some(r) = p.all::<4>("--region")?.last() {
                v.push(s("--region"));
                v.extend(r.map(|n| n.to_string()));
            }
            for option in ["--window", "--desktop"] {
                if let Some(n) = p.i64(option)? {
                    v.extend([s(option), n.to_string()]);
                }
            }
            v.push(match p.rest.first() {
                Some(path) => vision::image_path(path)?,
                None => runtime().join("shot.png").display().to_string(),
            });
            v
        }
        "key" | "type" => {
            p.exclusive("--down", "--up")?;
            let mut v = Vec::new();
            for option in ["--hold", "--delay", "--repeat"] {
                if let Some(n) = p.i64(option)? {
                    v.extend([s(option), n.to_string()]);
                }
            }
            if name == "key" {
                check_chords(&p.rest, p.flag("--down") || p.flag("--up"))?;
            }
            v.extend(["--down", "--up", "--keycodes"].iter().filter(|f| p.flag(f)).map(|f| s(f)));
            if name == "type" {
                v.push(s("--")); // keeps text that looks like an option literal
            }
            v.extend(p.rest.iter().cloned());
            v
        }
        "record" => match p.rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["start", path] => vec![s("start"), absolute(path)?],
            ["stop"] => vec![s("stop")],
            _ => return usage("record takes start PATH or stop"),
        },
        "view" => forward(p, &["--control", "--no-open"], &[]),
        "obsidian-reload" => plugin_dir(p)?,
        "controls" => forward(p, &["--all"], &["--find", "--app"]),
        "press" | "fill" => forward(p, &["--confirmed"], &["--action", "--app"]),
        "a11y" => {
            let mut v = vec![p.rest.first().cloned().unwrap_or_else(|| s("apps"))];
            for name in ["--depth", "--limit"] {
                v.extend(p.i64(name)?.into_iter().flat_map(|n| [s(name), n.to_string()]));
            }
            v
        }
        _ => p.rest.clone(),
    })
}
