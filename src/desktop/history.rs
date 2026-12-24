//! `activity.jsonl`, the pane's History: what each request is called there.

use std::os::unix::fs::FileExt;

use super::*;

/// An app's name and what it was opened on. Arguments can hold tokens and scripts, so only
/// files and addresses are shown, those without their query or user name.
fn launched(argv: &[String]) -> Option<String> {
    let name = Path::new(argv.first()?).file_name()?.to_string_lossy().into_owned();
    let what = argv[1..].iter().find_map(|a| {
        if let Some((scheme, rest)) = a.split_once("://").filter(|(s, _)| s.chars().all(|c| c.is_ascii_alphanumeric())) {
            let rest = rest.split(['?', '#']).next().unwrap_or_default();
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = host.rsplit('@').next().unwrap_or_default();
            return Some(format!("{scheme}://{host}/{path}"));
        }
        let path = a.starts_with(['/', '~']) || a.starts_with("./") || a.starts_with("../");
        path.then(|| a.clone())
    });
    let line = [Some(name), what].into_iter().flatten().collect::<Vec<_>>().join(" ");
    Some(line.chars().filter(|c| !c.is_control()).take(80).collect())
}

/// Does this key write a character? The keypad's do too.
fn writes(symbol: &u32) -> bool {
    matches!(symbol, 0x20..=0x7e | 0xff80 | 0xffaa..=0xffb9 | 0xffbd)
}

/// Keys as the history names them. A password can be typed key by key, so only those that write
/// nothing are named, and chords with Ctrl, Alt or Super; of the rest just how many.
fn keys(chords: &[String]) -> String {
    let held = |k: &u32| matches!(k, 0xffe3 | 0xffe4 | 0xffe7..=0xffee);
    let named: Vec<&str> =
        chords.iter().filter(|c| chord_symbols(c).is_ok_and(|s| s.iter().any(held) || !s.iter().any(writes))).map(String::as_str).collect();
    match (chords.len() - named.len(), named.is_empty()) {
        (0, _) => named.join(" "),
        (1, true) => "a key".into(),
        (n, true) => format!("{n} keys"),
        (n, false) => format!("{} and {n} more", named.join(" ")),
    }
}

/// What the history says of a request that failed. An error can quote what was typed or the note a
/// script read, and what `press` and `fill` print can hold a field's value.
pub(super) fn error_of<'a>(command: &str, reply: &'a Value) -> Option<&'a str> {
    match (reply["ok"].as_bool(), reply["code"].as_i64()) {
        (Some(true), None | Some(0)) => return None,
        (Some(true), Some(2)) => return Some("typed wrong"),
        (Some(true), Some(3)) => return Some("not found, ambiguous or changed"),
        (Some(true), Some(4)) => return Some("refused by a guard"),
        (Some(true), _) => return Some("it did not take"),
        _ => {}
    }
    let error = reply["error"].as_str().unwrap_or_default();
    let takes_input = matches!(command, "key" | "type" | "clip" | "press" | "fill" | "obsidian-cli" | "obsidian-reload");
    let ours = ["agent desktop is ", "agent input is ", "no private Obsidian ", "the private Obsidian "].iter().any(|s| error.starts_with(s));
    Some(if takes_input && !ours { "it failed" } else { error })
}

/// The session's directory is in memory, so nothing in it may grow for ever: not what an app prints,
/// nor the history.
pub(super) fn trim_logs(root: &Path) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let (most, note) = match name.as_ref() {
            "activity.jsonl" => (2 * KEPT, ""),
            n if n.ends_with(".log") => (16 * KEPT, "[agent-desk cut the start of this log: it had grown past 16 MB]\n"),
            _ => continue,
        };
        if entry.metadata().is_ok_and(|m| m.is_file() && m.len() > most) {
            if let Err(e) = keep_end(&entry.path(), note) {
                say(format!("{name}: {e}"));
            }
        }
    }
}

const KEPT: u64 = 1024 * 1024;

/// Cut a log to its last MB of whole lines, in place: the app goes on appending to this file. It is
/// never empty on the way, so whoever reads it now finds something.
fn keep_end(path: &Path, note: &str) -> Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    file.seek(SeekFrom::End(-(KEPT as i64)))?;
    let mut end = Vec::new();
    (&mut file).take(KEPT).read_to_end(&mut end)?; // it may be growing faster than we read
    let line = end.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
    let kept = [note.as_bytes(), &end[line..]].concat();
    file.write_all_at(&kept, 0)?;
    Ok(file.set_len(kept.len() as u64)?)
}

/// The names given to `press` or `fill`, without options and their values.
pub(super) fn operands(args: &[String]) -> Vec<&String> {
    let valued = |a: &String| a == "--action" || a == "--app";
    args.iter().enumerate().filter(|(i, a)| !a.starts_with("--") && !(*i > 0 && valued(&args[i - 1]))).map(|(_, a)| a).collect()
}

impl Desktop {
    /// One line of activity.jsonl, the pane's History. Fresh per session.
    pub fn log_activity(&mut self, who: &str, text: &str, by: Option<&str>, error: Option<&str>) -> Result<()> {
        let mut entry = json!({"t": (epoch() * 1000.0).round() / 1000.0, "who": who, "text": text});
        if let Some(by) = by {
            entry["by"] = by.into();
        }
        if let Some(e) = error {
            entry["error"] = e.chars().take(200).collect::<String>().into();
        }
        let mut log = OpenOptions::new().create(true).append(true).mode(0o600).open(self.root.join("activity.jsonl"))?;
        log.write_all(format!("{entry}\n").as_bytes())?;
        self.activity += 1;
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
            // Never the text: it can be a password.
            "type" => {
                let (_, rest) = leading_options(args, &["--keycodes"], &["--hold", "--delay"]).ok()?;
                let n = rest.first().map_or(0, |t| t.chars().count());
                Some(format!("Typed {n} character{}", if n == 1 { "" } else { "s" }))
            }
            "key" => {
                let (opts, rest) = leading_options(args, &["--down", "--up"], &["--hold", "--delay", "--repeat"]).ok()?;
                let verb = if opts.contains_key("--down") { "Held" } else if opts.contains_key("--up") { "Released" } else { "Pressed" };
                let times = opts.get("--repeat").map(|r| format!(" \u{d7}{r}")).unwrap_or_default();
                Some(format!("{verb} {}{times}", keys(&rest)))
            }
            "click" => {
                let at = match &self.last_move {
                    Some(m) if m.len() == 2 => format!(" at {}, {}", m[0], m[1]),
                    _ => String::new(),
                };
                let times = match args.get(1).map(String::as_str) { Some("2") => "Double-clicked", Some("3") => "Triple-clicked", _ => "Clicked" };
                let held = args.get(2).map(|k| format!("{}+", keys(std::slice::from_ref(k)))).unwrap_or_default();
                Some(format!("{times} {held}{}{at}", args.first().map(String::as_str).unwrap_or("left")))
            }
            "scroll" => Some(format!("Scrolled {}", args.join(" "))),
            "drag" if args.len() == 4 => Some(format!("Dragged from {}, {} to {}, {}", args[0], args[1], args[2], args[3])),
            "run" => {
                let options = args.iter().take_while(|a| ["--throwaway", "--offline"].contains(&a.as_str())).count();
                let mut rest = &args[options..];
                rest = rest.strip_prefix(&["--".to_owned()]).unwrap_or(rest);
                // Name the program, not the environment or shell it starts from.
                launched(&apps::unwrapped(rest).1).map(|line| format!("Opened {line}"))
            }
            "obsidian" => Some("Opened Obsidian".into()),
            "obsidian-reload" => Some("Reloaded the Obsidian plugin".into()),
            "obsidian-cli" => Some(match args.first().filter(|a| a.chars().all(|c| c.is_ascii_alphanumeric() || "-:_".contains(c))) {
                Some(name) => format!("Ran Obsidian command {name}"),
                None => "Ran an Obsidian command".into(),
            }),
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
            "shot" | "look" => {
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
            "a11y" | "controls" => Some("Read the app's controls".into()),
            "text" => Some("Read a terminal".into()),
            "press" => Some(format!("Pressed {}", operands(args).first().map_or("", |a| a))),
            // Names only: values can be private.
            "fill" => {
                let names: Vec<&str> = operands(args).into_iter().filter_map(|a| a.split_once('=')).map(|(n, _)| n).collect();
                Some(format!("Filled {}", names.join(", ")))
            }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_is_named_without_its_secrets() {
        let line = |argv: &[&str]| launched(&strings(argv)).unwrap();
        assert_eq!(line(&["/usr/bin/kitty"]), "kitty");
        assert_eq!(line(&["mysql", "-uroot", "-phunter2", "--token=abc", "secret"]), "mysql");
        assert_eq!(line(&["firefox", "--new-window", "https://me:pw@x.test/a/b?token=abc#frag"]), "firefox https://x.test/a/b");
        assert_eq!(line(&["gimp", "/tmp/a.png"]), "gimp /tmp/a.png");
        assert_eq!(launched(&[]), None);
    }

    #[test]
    fn what_was_typed_key_by_key_is_only_counted() {
        for (chords, said) in [
            ("hunter2", "a key"), ("h", "a key"), ("Shift+h Shift+u", "2 keys"), ("h u n t e r 2 Return", "Return and 7 more"), ("KP_1 KP_2 space exclam", "4 keys"),
            ("Ctrl+hunter2", "a key"), ("Ctrl+s", "Ctrl+s"), ("Alt+F4 Super+1", "Alt+F4 Super+1"), ("Shift+Tab Escape F5 KP_Enter", "Shift+Tab Escape F5 KP_Enter"), ("AltGr+q", "a key"),
        ] {
            assert_eq!(keys(&strings(&chords.split(' ').collect::<Vec<_>>())), said, "{chords}");
        }
    }

    #[test]
    fn an_error_is_kept_without_what_was_typed() {
        let failed = |error: &str| json!({"ok": false, "error": error});
        assert_eq!(error_of("key", &failed("unknown key \"hunter2\"")), Some("it failed"));
        assert_eq!(error_of("obsidian-cli", &failed("Error: my note's text")), Some("it failed"));
        assert_eq!(error_of("key", &failed("agent desktop is claimed by x")), Some("agent desktop is claimed by x"));
        assert_eq!(error_of("focus", &failed("no window 9")), Some("no window 9"));
        assert_eq!(error_of("key", &json!({"ok": true})), None);
    }

    #[test]
    fn a_log_is_cut_to_its_end() {
        let dir = std::env::temp_dir().join(format!("ad-logs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let line = |i: usize| format!("{i:0>99}\n");
        let long: String = (0..180_000).map(line).collect();
        for name in ["app-1.log", "activity.jsonl", "keep.png"] {
            fs::write(dir.join(name), &long).unwrap();
        }
        fs::write(dir.join("river.log"), "short\n").unwrap();
        let mut app = OpenOptions::new().append(true).open(dir.join("app-1.log")).unwrap();
        trim_logs(&dir);
        app.write_all(b"more\n").unwrap();
        let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
        let (log, history) = (read("app-1.log"), read("activity.jsonl"));
        assert!(log.starts_with("[agent-desk cut") && log.ends_with(&format!("{}more\n", line(179_999))) && log.len() < 1_100_000);
        assert!(history.len() <= KEPT as usize && history.lines().all(|l| l.len() == 99));
        assert_eq!((read("river.log").as_str(), read("keep.png").len()), ("short\n", long.len()));
        let _ = fs::remove_dir_all(&dir);
    }
}
