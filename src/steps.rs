//! Commands made of several requests: `do`, `look`, `click`, `clip`, `diff`, `ask` and
//! `obsidian-reveal`.

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use crate::cli::{self, missing, split_words, usage, Parsed};
use crate::util::*;
use crate::waits::{state_word, wait_state, window_list};
use crate::vision::image_path;
use crate::words::hide_keys;
use crate::{look, run, vision, watch};

/// A step of `do`: where it was written, for one with a mistake, and its words.
struct Step {
    at: String,
    words: Vec<String>,
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.words.iter().map(|w| shell_quote(w)).collect::<Vec<_>>().join(" "))
    }
}

/// `do STEP , STEP …`: a model's turn costs seconds and a step milliseconds, so the steps
/// it is sure of go in one call. Each is a command as typed alone, with its own checks; how
/// all of them are typed is checked before the first one runs.
pub fn batch(p: &Parsed) -> Result<i32> {
    let steps = match (p.value("--file"), p.rest.as_slice()) {
        (Some(file), []) => read_steps(file)?,
        (None, words) => typed_steps(words),
        _ => return usage("do takes steps or --file, not both"),
    };
    if steps.iter().all(|s| s.words.is_empty()) && p.flag("--file") {
        return usage("there are no steps in that file");
    }
    if steps.is_empty() || steps.iter().any(|s| s.words.is_empty()) {
        return usage("do takes commands separated by a lone comma: do click 300 400 , type -- 'text' , key Return");
    }
    for step in &steps {
        if let Err(e) = check_step(&step.words) {
            return usage(format!("{}: {e}; nothing was run", step.at));
        }
    }
    let mut code = 0;
    for (i, step) in steps.iter().enumerate() {
        // A key or click can open a dialog or move the focus, and text sent before that is done
        // lands in the wrong place. Watched from before the step, or a quick change is missed.
        let types_next = steps.get(i + 1).is_some_and(|s| s.words[0] == "type");
        let moves_focus = types_next && !matches!(step.words[0].as_str(), "type" | "wait" | "wait-idle" | "look");
        let settling = if moves_focus { look::Settling::begin(&runtime()).ok() } else { None };
        let error = match run(step.words.clone()) {
            Ok(0) => {
                let _ = settling.map(look::Settling::end);
                continue;
            }
            Ok(c) => {
                code = c;
                format!("exit {c}")
            }
            Err(e) => {
                code = cli::exit_code(&e);
                e.to_string()
            }
        };
        println!("stopped at step {} of {}: {step}: {error}", i + 1, steps.len());
        let left: Vec<String> = steps[i + 1..].iter().map(Step::to_string).collect();
        if !left.is_empty() {
            println!("not run: {}", left.join(" , "));
        }
        break;
    }
    // Show where that led, unless the last step already did or there is nothing to see.
    let last = steps[steps.len() - 1].words[0].as_str();
    if (code != 0 || last != "look") && !matches!(last, "stop" | "browser") && supervisor_alive(&runtime()) {
        if let Err(e) = look(&Parsed::default()) {
            eprintln!("agent-desk: no look afterwards: {e}");
        }
    }
    Ok(code)
}

/// Everything about a step that can be told without running it.
fn check_step(words: &[String]) -> Result<()> {
    let name = words[0].as_str();
    match cli::find(name) {
        Some(_) if matches!(name, "do" | "watch" | "pane" | "help" | "completions") => usage(format!("{name} can't be a step")),
        None if name.starts_with('-') => usage(format!("{name} can't be a step; it goes before `do`")),
        None => cli::unknown_command(name, &words[1..]),
        Some(_) if name == "browser" => crate::browser::check(&words[1..]),
        Some(c) => crate::check(name, &c.parse(&words[1..])?),
    }
}

/// The steps in a command line: between lone commas, `\,` being a comma in a step. One that was
/// quoted as a whole, `do 'click 3 4' 'key Return'`, is taken apart.
fn typed_steps(words: &[String]) -> Vec<Step> {
    let whole = |w: &String| {
        let words = split_words(w).ok().filter(|words| words.len() > 1)?;
        cli::find(words[0].as_str()).map(|_| words)
    };
    let mut steps: Vec<Vec<String>> = Vec::new();
    for step in words.split(|a| a == ",") {
        match step.iter().map(whole).collect::<Option<Vec<_>>>().filter(|all| !all.is_empty()) {
            Some(all) => steps.extend(all),
            None => steps.push(step.iter().map(|w| if w == "\\," { ",".into() } else { w.clone() }).collect()),
        }
    }
    let named = |(i, words): (usize, Vec<String>)| Step { at: format!("step {}", i + 1), words: bare(words) };
    steps.into_iter().enumerate().map(named).collect()
}

/// Without the `agent-desk` of a copied command line.
fn bare(mut words: Vec<String>) -> Vec<String> {
    if words.first().is_some_and(|w| w == "agent-desk") {
        words.remove(0);
    }
    words
}

/// One step per line, as typed in a shell; `#` starts a comment.
fn read_steps(file: &str) -> Result<Vec<Step>> {
    let text = if file == "-" {
        std::io::read_to_string(std::io::stdin())?
    } else {
        fs::read_to_string(file).map_err(|e| anyhow!("{file}: {e}"))?
    };
    let mut steps = Vec::new();
    let mut lines = text.trim_start_matches('\u{feff}').lines().enumerate();
    while let Some((i, line)) = lines.next() {
        // Quoted text may go on over several lines, as in a shell.
        let mut line = line.to_owned();
        let mut words = loop {
            match (split_words(&line), &mut lines) {
                (Ok(words), _) => break words,
                (Err(e), rest) => match rest.next().filter(|_| e.to_string().starts_with("no closing")) {
                    Some((_, more)) => line = format!("{line}\n{more}"),
                    None => return Err(cli::Usage(format!("{file} line {}: {e}", i + 1)).into()),
                },
            }
        };
        if line.trim_end().ends_with(" ,") {
            words.pop(); // a line copied from a `do` call
        }
        let words = bare(words);
        if !words.is_empty() {
            steps.push(Step { at: format!("{file} line {}", i + 1), words });
        }
    }
    Ok(steps)
}

/// `look [PATH]`: wait for the screen to settle, then show what changed since the last look.
pub fn look(p: &Parsed) -> Result<i32> {
    let scale = p.f64("--scale", 1.0)?;
    let path = match p.rest.as_slice() {
        [] => runtime().join("look.png"),
        [path, ..] => PathBuf::from(image_path(path)?),
    };
    let timeout = p.seconds("--timeout", 3.0)?;
    let command = if watch::pushes(&runtime()) { "look" } else { "status" }; // an older supervisor
    let now = connected(request(command, &[]))?;
    let open = read_json(&runtime().join("status.json")).unwrap_or_default()["windows"].as_array().is_some_and(|w| w.iter().any(|w| w["visible"] == true));
    let seen = look::look(&runtime(), p.flag("--full"), timeout, now["since_input"].as_f64().unwrap_or(0.0), open)?;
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
        println!("{}", hide_keys(&vision::read_image(image, 6)?));
    }
    Ok(0)
}

enum Target<'a> {
    At(i64, i64),
    Text(&'a str),
    /// Where the pointer is.
    Here,
}

/// `click`'s button, how many times, and where.
fn click_of(p: &Parsed) -> Result<(&str, u8, Target<'_>)> {
    let takes = "click takes [left|middle|right], then X Y or --text TEXT";
    p.exclusive("--double", "--triple")?;
    let times = if p.flag("--triple") { 3 } else if p.flag("--double") { 2 } else { 1 };
    let (button, rest) = match p.rest.split_first() {
        Some((b, rest)) if matches!(b.as_str(), "left" | "middle" | "right") => (b.as_str(), rest),
        _ => ("left", p.rest.as_slice()),
    };
    if !p.flag("--text") && (p.flag("--window") || p.flag("--timeout")) {
        return usage("--window and --timeout go with --text");
    }
    let target = match (p.value("--text"), rest) {
        (None, []) => Target::Here,
        (None, [x, y]) => match (x.parse(), y.parse()) {
            (Ok(x), Ok(y)) => Target::At(x, y),
            _ => return usage(format!("{takes}, not \"{x} {y}\"")),
        },
        (None, [what]) if what.parse::<i64>().is_err() => return usage(format!("{takes}, so for something by its name: press {0} or click --text {0}", shell_quote(what))),
        (Some(text), []) => Target::Text(text),
        _ => return usage(takes),
    };
    Ok((button, times, target))
}

pub fn check_click(p: &Parsed) -> Result<()> {
    click_of(p).map(drop)
}

/// `click [BUTTON] X Y` and `click [BUTTON] --text TEXT`: find, move and click in one call.
pub fn click(p: &Parsed) -> Result<i32> {
    let (button, times, target) = click_of(p)?;
    if times > 1 || p.flag("--with") {
        needs_api(2)?;
    }
    let at = match target {
        Target::Here => None,
        Target::At(x, y) => {
            if !p.flag("--force") && watch::pushes(&runtime()) {
                // Only when nothing was done since the look: what our own steps changed is expected.
                let looked = fs::metadata(runtime().join(look::MEMORY)).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
                let idle = connected(request("look", &[]))?["since_own"].as_f64().unwrap_or(0.0);
                if looked.is_some_and(|age| age.as_secs_f64() < idle) && look::moved_since(&runtime(), x, y)? {
                    return missing(format!("the screen at {x} {y} changed since the last look; look again, or click with --force"));
                }
            }
            Some((x, y))
        }
        Target::Text(text) => {
            let mut found = vision::find_text(text, p.i64("--window")?, true, p.seconds("--timeout", 0.0)?)?;
            if found.iter().any(|f| f.word) {
                found.retain(|f| f.word); // OK, not the end of BOOK
            }
            if let [_, _, ..] = found[..] {
                let all: Vec<String> = found.iter().map(|f| format!("{} {}", f.x, f.y)).collect();
                return missing(format!("{text:?} is on screen {} times, at {}; click one by X Y", found.len(), all.join(", ")));
            }
            Some((found[0].x, found[0].y))
        }
    };
    if let Some((x, y)) = at {
        connected(request("move", &[x.to_string(), y.to_string()]))?;
    }
    let mut args = strings(&[button]);
    if times > 1 || p.flag("--with") {
        args.push(times.to_string());
        args.extend(p.value("--with").map(str::to_owned));
    }
    connected(request("click", &args))?;
    let what = match times { 1 => "clicked", 2 => "double-clicked", _ => "triple-clicked" };
    let held = p.value("--with").map(|k| format!("{k}+")).unwrap_or_default();
    match at {
        Some((x, y)) => println!("{what} {held}{button} at {x} {y}"),
        None => println!("{what} {held}{button}"),
    }
    Ok(0)
}

/// Refuse what a supervisor from before an update would misread.
fn needs_api(level: i64) -> Result<()> {
    let status = read_json(&runtime().join("status.json")).unwrap_or_default();
    if supervisor_alive(&runtime()) && status["api"].as_i64().unwrap_or(1) < level {
        bail!("this session still runs an older build that can't do this; `stop` and `start` it (closes its windows)");
    }
    Ok(())
}

pub fn check_clip(p: &Parsed) -> Result<()> {
    let what = p.rest[0].as_str();
    let fits = match what {
        "set" => (p.rest.len() == 2) != p.flag("--file") && !p.flag("--out"),
        "get" => p.rest.len() == 1 && !p.flag("--file"),
        "types" | "clear" => p.rest.len() == 1 && !p.flag("--file") && !p.flag("--out") && !p.flag("--type"),
        _ => false,
    };
    if !fits {
        return usage("clip takes set TEXT, set --file PATH, get [--out PATH], types or clear; --type MIME goes with set and get");
    }
    Ok(())
}

/// `clip`: paths leave here absolute, and stdin goes through a file.
pub fn clip(p: &Parsed) -> Result<i32> {
    check_clip(p)?;
    let what = p.rest[0].as_str();
    let mut args = strings(&[what]);
    if let Some(mime) = p.value("--type") {
        args.extend(strings(&["--type", mime]));
    }
    if p.flag("--file") || p.flag("--out") {
        needs_api(2)?;
    }
    let mut stdin = None;
    if let Some(file) = p.value("--file") {
        let path = if file == "-" {
            let path = runtime().join(format!("clip-stdin-{}", std::process::id()));
            let mut data = Vec::new();
            std::io::stdin().read_to_end(&mut data)?;
            fs::write(&path, data)?;
            stdin = Some(path.clone());
            path.display().to_string()
        } else {
            absolute(file)?
        };
        args.extend(strings(&["--file", &path]));
    }
    if let Some(out) = p.value("--out") {
        args.extend(["--out".to_owned(), absolute(out)?]);
    }
    if let Some(text) = p.rest.get(1) {
        args.extend(strings(&["--", text])); // text that looks like an option is still text
    }
    let result = connected(request("clip", &args));
    if let Some(path) = stdin {
        let _ = fs::remove_file(path);
    }
    print!("{}", hide_keys(get_str(&result?, "output")));
    Ok(0)
}

/// Do two sessions show the same thing? Their screens' pixels and their window
/// lists, both read at the same moment; with --text, the words on screen as well.
/// `--timeout` keeps looking until they agree, for a side that is only slower.
pub fn diff(p: &Parsed) -> Result<i32> {
    let masks = p.all::<4>("--mask")?;
    let [a, b] = p.rest.as_slice() else { bail!("diff requires two session names") };
    check_name(a)?;
    check_name(b)?;
    if a == b {
        return usage("diff needs two different sessions");
    }
    let base = base_of(&runtime());
    // Strict, unlike `compare`: one machine renders both, and a changed line of text is
    // under 0.1% of the screen.
    let (tolerance, level) = (p.f64("--tolerance", 0.0)?, p.i64("--level")?.unwrap_or(24).clamp(0, 255) as u8);
    let deadline = monotonic() + p.seconds("--timeout", 0.0)?;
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
                Ok(image) => vision::write(&image, out)?,
                Err(e) => eprintln!("agent-desk: {e}"), // the report below still says how they differ
            }
        }
        println!("{}", report.text);
        return Ok(if report.same { 0 } else { 1 });
    }
}

/// Tell the user the agent needs them, with buttons that open the desktop. With
/// wait: block for the answer. Take control pauses the agent, so this returns
/// once Resume is pressed; View returns at once; a dismissal fails.
pub fn ask(message: &str, wait: bool, timeout: f64, control_only: bool) -> Result<String> {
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
            .arg("me=$0; k=$(\"$@\"); [ -x \"$me\" ] || me=agent-desk; case $k in control) exec \"$me\" view --control;; view) exec \"$me\" view;; esac")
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
        return Ok("viewer open: the user is watching".into());
    }
    if answer != "control" {
        bail!("the user dismissed the request");
    }
    connected(request("view", &strings(&["--control"])))?; // this wait gets its own full timeout
    wait_state(timeout, |s| Ok((s["paused"].as_bool() != Some(true)).then_some(())))?
        .map_err(|_| anyhow!("still under manual control after {timeout} s"))?;
    Ok("the user finished and resumed".into())
}

/// A request to an Obsidian that may have started just now: its window is up seconds before its
/// CLI answers, and that before it knows all of its commands.
pub fn when_loaded(command: &str, args: &[String]) -> Result<String> {
    let ask = |command: &str, args: &[String]| crate::desktop::ask_allowed(&connected(request(command, args))?, args);
    let until = monotonic() + 10.0;
    loop {
        let result = ask(command, args);
        let Err(e) = &result else { return result };
        let e = e.to_string();
        let unknown = e.contains("Command \"") && e.contains("\" not found");
        if !(unknown || e.contains("doesn't answer its CLI yet")) || monotonic() > until {
            return result;
        }
        if unknown {
            let ready = ask("obsidian-cli", &strings(&["eval", "code=app.workspace.layoutReady"]));
            if ready.is_ok_and(|r| r.contains("true")) {
                return ask(command, args); // all there now: really unknown, or was just late
            }
        }
        sleep(0.25);
    }
}

/// Expand a vault file's folders in the private Obsidian's file explorer, scroll it
/// into view and return the screen X Y of its row, to click with real input.
pub fn obsidian_reveal(path: &str) -> Result<(i64, i64)> {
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
    let out = when_loaded("obsidian-cli", &strings(&["eval", &format!("code={code}")]))?;
    let line = out.lines().find_map(|l| l.strip_prefix("=> ")).unwrap_or("null");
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

    #[test]
    fn a_step_typed_wrong_stops_all_of_them() {
        let parse = |line: &str| cli::find("do").unwrap().parse(&split_words(line).unwrap()).unwrap();
        for bad in ["move 1 1 , tpye x", "move 1 1 , click --txt x", "move 1 1 ,", "move 1 1 , do look", "-s x look", "move 1 1 , stop now", "move 1 1 , click Save",
            "move 1 1 , key ctrl c", "move 1 1 , key NoSuchKey", "move 1 1 , wait forever", "move 1 1 , clip set", "move 1 1 , shot x.webp", "move 1 1 , record stop now",
            "move 1 1 , focus kitty", "move 1 1 , run --timeout 3 kitty", "move 1 1 , click --text ''"] {
            let e = batch(&parse(bad)).expect_err(bad);
            assert!(e.downcast_ref::<cli::Usage>().is_some(), "{bad}: {e}");
        }
    }

    #[test]
    fn steps_are_split_at_lone_commas() {
        let steps = |line: &str| typed_steps(&split_words(line).unwrap()).into_iter().map(|s| s.words).collect::<Vec<_>>();
        assert_eq!(steps("type -- 'a, b' , key Return"), [vec!["type", "--", "a, b"], vec!["key", "Return"]]);
        assert_eq!(steps(r"type -- '\,' , agent-desk look"), [vec!["type", "--", ","], vec!["look"]]);
        assert_eq!(steps("'click 1 2' 'key Return' , 'type -- \"a b\"'"), [vec!["click", "1", "2"], vec!["key", "Return"], vec!["type", "--", "a b"]]);
        assert_eq!(steps("look ,"), [vec!["look"], vec![]]);
    }

    #[test]
    fn steps_come_from_a_file_too() {
        let path = std::env::temp_dir().join(format!("ad-steps-{}", std::process::id()));
        fs::write(&path, "# open it\nagent-desk click 1 2 ,\n\n  type -- 'a , b'  # text\n").unwrap();
        let steps = read_steps(path.to_str().unwrap());
        fs::remove_file(&path).unwrap();
        let words = |steps: Vec<Step>| steps.into_iter().map(|s| s.words).collect::<Vec<_>>();
        assert_eq!(words(steps.unwrap()), [vec!["click", "1", "2"], vec!["type", "--", "a , b"]]);
        fs::write(&path, "type -- 'one\n\n  two' # done\nkey Return\n").unwrap();
        assert_eq!(words(read_steps(path.to_str().unwrap()).unwrap()), [vec!["type", "--", "one\n\n  two"], vec!["key", "Return"]]);
        fs::write(&path, "\u{feff}type -- ','\nkey a ,\n\n").unwrap();
        assert_eq!(words(read_steps(path.to_str().unwrap()).unwrap()), [vec!["type", "--", ","], vec!["key", "a"]]);
        fs::write(&path, "move 1 1\ntype 'open\nkey Return\n").unwrap();
        let said = |r: Result<Vec<Step>>| r.err().unwrap().to_string();
        assert!(said(read_steps(path.to_str().unwrap())).ends_with("line 2: no closing '"));
        fs::remove_file(&path).unwrap();
        assert!(said(read_steps("/no/such/file")).contains("/no/such/file"));
    }
}
