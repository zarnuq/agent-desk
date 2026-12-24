//! Following a session's state: `wait`, `watch`, and what other commands wait for.

use std::fs;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::cli::{usage, Parsed};
use crate::util::*;
use crate::words::hide_keys;
use crate::{vision, watch};

/// The last `n` lines of a log, ending in a newline.
pub fn tail_lines(text: &str, n: usize) -> String {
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
pub fn window_list(state: &Value) -> String {
    let all: Vec<String> = windows_of(state).map(|w| format!("{} {} {:?}", w["id"], safe_name(get_str(w, "appId")), get_str(w, "title"))).collect();
    if all.is_empty() { "no windows".into() } else { all.join(", ") }
}

/// Follow the desktop's state until `check` finds what it wants. `Err(state)`: it
/// hadn't after `timeout` seconds, and this is how things stand.
pub fn wait_state<T>(timeout: f64, mut check: impl FnMut(&Value) -> Result<Option<T>>) -> Result<std::result::Result<T, Value>> {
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
pub fn wait_window(text: &str, exact: bool, timeout: f64, pid: Option<i64>, skip: &[i64]) -> Result<Value> {
    let start = monotonic();
    let found = wait_state(timeout, |state| {
        let new = |w: &&Value| !w["id"].as_i64().is_some_and(|id| skip.contains(&id)) && w["mapped"].as_bool() != Some(false);
        if let Some(w) = windows_of(state).filter(new).find(|w| window_matches(w, text, exact)) {
            return Ok(Some(w.clone()));
        }
        let Some(pid) = pid else { return Ok(None) };
        match exit_code(state, pid)? {
            None | Some(0) => Ok(None),
            Some(code) => bail!("{}", how_it_ended(pid, code, &format!("after {:.1} s, before a window matching {text:?}", monotonic() - start))),
        }
    })?;
    found.map_err(|state| {
        // Firefox, VS Code and other apps that run once hand over to the one already running.
        if let Some(w) = windows_of(&state).find(|w| window_matches(w, text, exact)) {
            return anyhow!("no new window matching {text:?} within {timeout} s: window {} was open before, and the app may have handed over to it", w["id"]);
        }
        anyhow!("no window matching {text:?} within {timeout} s; open: {}", window_list(&state))
    })
}

/// "exited 1 WHEN; app-7.log ends: …"
fn how_it_ended(pid: i64, code: i64, when: &str) -> String {
    let log = fs::read(runtime().join(format!("app-{pid}.log"))).unwrap_or_default();
    let how = if code < 0 { format!("was killed by signal {}", -code) } else { format!("exited {code}") };
    let log = tail_lines(&String::from_utf8_lossy(&log), 20);
    format!("{how} {when}; app-{pid}.log ends:\n{}", if log.trim_end().is_empty() { "(nothing written)" } else { log.trim_end() })
}

/// Refuse an app that ended while it was being prepared.
pub fn check_started(pid: i64) -> Result<()> {
    if fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| !c.is_empty()) {
        return Ok(());
    }
    match wait_state(2.0, |state| exit_code(state, pid))? {
        Ok(0) | Err(_) => Ok(()),
        Ok(code) => bail!("{}", how_it_ended(pid, code, "while it was being prepared")),
    }
}

/// The exit code of an app this session started (negative: a signal), None while it runs.
fn exit_code(state: &Value, pid: i64) -> Result<Option<i64>> {
    let mut all = state["processes"].as_array().into_iter().flatten();
    let p = all.find(|p| p["pid"].as_i64() == Some(pid)).ok_or_else(|| anyhow!("{pid} is not a process this session started"))?;
    Ok(p["exit"].as_i64())
}

pub fn check(p: &Parsed) -> Result<()> {
    let words: Vec<&str> = p.rest.iter().map(String::as_str).collect();
    if p.flag("--exact") && !matches!(words.first(), Some(&("window" | "gone"))) {
        return usage("--exact goes with wait window and wait gone");
    }
    match words[..] {
        ["window" | "gone" | "text", text] if !text.trim().is_empty() => Ok(()),
        ["unclaimed" | "resumed"] => Ok(()),
        ["exit", pid] if pid.parse::<u32>().is_ok() => Ok(()),
        ["exit", pid] => usage(format!("wait exit requires PID (the number `run` printed), not {pid:?}")),
        [n] if seconds(n).is_some() => Ok(()),
        ["idle"] => usage("for a screen that stops changing: wait-idle"),
        _ => usage("wait takes window TEXT, gone TEXT|ID, exit PID, text TEXT, unclaimed, resumed or a number of seconds"),
    }
}

fn seconds(word: &str) -> Option<f64> {
    word.parse().ok().filter(|n| (0.0..=3600.0).contains(n))
}

/// `wait CONDITION`: exit 0 once it holds, 1 with how things stand when time is up.
pub fn wait(p: &Parsed) -> Result<i32> {
    check(p)?;
    let (exact, timeout) = (p.flag("--exact"), p.seconds("--timeout", 20.0)?);
    let words: Vec<&str> = p.rest.iter().map(String::as_str).collect();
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
            let pid: i64 = pid.parse()?;
            println!("{}", wait_state(timeout, |s| exit_code(s, pid))?.map_err(|_| late(format!("{pid} is still running")))?);
        }
        ["text", text] => {
            // Not there is this command's "no", so exit 1.
            for at in vision::find_text(text, None, false, timeout).map_err(|e| anyhow!("{e}"))? {
                println!("{} {}", at.x, at.y);
            }
        }
        [n] if seconds(n).is_some() => sleep(seconds(n).unwrap_or_default()),
        ["unclaimed"] => wait_state(timeout, |s| Ok(s["claim"].is_null().then_some(())))?
            .map_err(|s| late(format!("still claimed by {} (lapses in {} s idle)", get_str(&s["claim"], "name"), s["claim"]["expires_in"])))?,
        ["resumed"] => wait_state(timeout, |s| Ok((s["paused"].as_bool() == Some(false)).then_some(())))?
            .map_err(|s| late(format!("still {}", state_word(&s))))?,
        _ => unreachable!("checked above"),
    }
    Ok(0)
}

/// Print the state now and on every change until the desktop stops: whole states as
/// JSON lines, or for reading a line when something in it differs.
pub fn watch(json_out: bool) -> Result<i32> {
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
        let done = state["processes"].as_array().into_iter().flatten().filter(|p| !p["exit"].is_null() && p["app"].as_bool() != Some(false));
        let now: Vec<i64> = done.clone().filter_map(|p| p["pid"].as_i64()).collect();
        if let Some(before) = &exited {
            for p in done.filter(|p| !p["pid"].as_i64().is_some_and(|pid| before.contains(&pid))) {
                println!("{} ({}) exited {}", p["pid"], safe_name(get_str(p, "command")), p["exit"]);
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

pub fn state_word(state: &Value) -> &'static str {
    if state["manual"].as_bool() == Some(true) {
        "manual control"
    } else if state["paused"].as_bool() == Some(true) {
        "paused"
    } else {
        "agent input enabled"
    }
}

/// `text --wait TEXT`: a kitty's text once it contains TEXT.
pub fn wait_output(args: &[String], text: &str, timeout: f64) -> Result<String> {
    let until = monotonic() + timeout;
    loop {
        let out = connected(request("text", args))?;
        let shown = get_str(&out, "output").to_owned();
        if shown.contains(text) {
            return Ok(shown);
        }
        if monotonic() > until {
            bail!("the terminal doesn't show {text:?} after {timeout} s; it ends:\n{}", tail_lines(shown.trim_end(), 5));
        }
        sleep(0.15);
    }
}

/// The apps started with `run` and `obsidian`, oldest first.
fn apps(state: &Value) -> Vec<Value> {
    state["processes"].as_array().into_iter().flatten().filter(|p| p["app"].as_bool() == Some(true)).cloned().collect()
}

pub fn ps(json_out: bool) -> Result<i32> {
    let apps = apps(&connected(request("status", &[]))?);
    if json_out {
        println!("{}", Value::Array(apps));
        return Ok(0);
    }
    for p in &apps {
        let state = match p["exit"].as_i64() {
            None => "running".to_owned(),
            Some(code) if code < 0 => format!("killed by signal {}", -code),
            Some(code) => format!("exited {code}"),
        };
        println!("{:>8} {:<18} {state}", p["pid"], safe_name(get_str(p, "command")));
    }
    if apps.is_empty() {
        println!("no apps were started here");
    }
    Ok(0)
}

/// An app's log. Without a PID the newest one's; the files stay when the desktop stops.
pub fn logs(p: &Parsed) -> Result<i32> {
    let logs = || -> Vec<(std::time::SystemTime, PathBuf)> {
        let mut all: Vec<_> = fs::read_dir(runtime())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().strip_prefix("app-").and_then(|n| n.strip_suffix(".log")).is_some_and(|n| n.parse::<i64>().is_ok()))
            .filter_map(|e| Some((e.metadata().ok()?.created().ok()?, e.path())))
            .collect();
        all.sort();
        all
    };
    let path = match p.rest.first() {
        Some(pid) if pid.parse::<u32>().is_err() => return usage(format!("logs takes the PID that `run` printed, not {pid:?}")),
        Some(pid) => {
            let path = runtime().join(format!("app-{pid}.log"));
            if !path.exists() {
                bail!("no app {pid} was started here; `agent-desk ps` lists them");
            }
            path
        }
        None => logs().pop().ok_or_else(|| anyhow!("no app was started here"))?.1,
    };
    let n = p.i64("--tail")?.unwrap_or(40).max(1) as usize;
    let text = fs::read(&path)?;
    print!("{}", hide_keys(&tail_lines(&String::from_utf8_lossy(&text), n)));
    if p.flag("--follow") {
        let pid = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.strip_prefix("app-")).and_then(|s| s.parse().ok()).unwrap_or(0);
        follow(&path, text.len(), pid)?;
    }
    Ok(0)
}

fn follow(path: &PathBuf, at: usize, pid: i64) -> Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let (mut file, mut at) = (fs::File::open(path)?, at as u64);
    loop {
        let ended = !matches!(process_identity(pid), Ok(_)); // asked before the read, so the last lines aren't missed
        at = at.min(file.metadata()?.len()); // shorter once the supervisor has cut it
        file.seek(SeekFrom::Start(at))?;
        at += std::io::copy(&mut file, &mut std::io::stdout())?;
        std::io::stdout().flush()?;
        if ended {
            return Ok(());
        }
        sleep(0.2);
    }
}

/// Has this desktop ever run since the machine started? What it left behind can be read after a `stop`.
pub fn has_been() -> Result<()> {
    if runtime().join("supervisor.log").exists() {
        return Ok(());
    }
    bail!("no desktop {} has run here; `agent-desk sessions` lists those there are", session_of(&runtime()))
}

/// `history [N]`: what was done here, by whom, from the file the pane shows.
pub fn history(p: &Parsed) -> Result<i32> {
    let n = match p.rest.first() {
        Some(n) => n.parse().ok().filter(|n| *n > 0).ok_or_else(|| crate::cli::Usage(format!("history takes a number, not {n:?}")))?,
        None => 20,
    };
    has_been()?;
    let text = fs::read_to_string(runtime().join("activity.jsonl")).unwrap_or_default();
    for line in tail_lines(&text, n).lines() {
        if p.flag("--json") {
            println!("{line}");
            continue;
        }
        let Ok(e) = serde_json::from_str::<Value>(line) else { continue };
        let who = match e["by"].as_str() {
            Some(name) => format!("{} ({name})", get_str(&e, "who")),
            None => get_str(&e, "who").to_owned(),
        };
        let error = e["error"].as_str().map(|e| format!("  failed: {e}")).unwrap_or_default();
        println!("{} {who:<8} {}{error}", clock(e["t"].as_f64().unwrap_or(0.0)), get_str(&e, "text"));
    }
    Ok(0)
}

fn clock(t: f64) -> String {
    let (t, mut tm) = (t as libc::time_t, unsafe { std::mem::zeroed::<libc::tm>() });
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_lines_keeps_the_end() {
        assert_eq!(tail_lines("a\nb\r\nc", 2), "b\nc\n");
        assert_eq!(tail_lines("a\n", 5), "a\n");
        assert_eq!(tail_lines("", 3), "");
    }
}
