//! `activity.jsonl`, the pane's History: what each request is called there.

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
                // One character after another is typing by another name.
                if rest.iter().filter(|c| c.chars().count() == 1).count() > 2 {
                    return Some(("agent".into(), format!("{verb} {} keys", rest.len()), self.claim_info()["name"].as_str().map(str::to_owned)));
                }
                Some(format!("{verb} {}{times}", rest.join(" ")))
            }
            "click" => {
                let at = match &self.last_move {
                    Some(m) if m.len() == 2 => format!(" at {}, {}", m[0], m[1]),
                    _ => String::new(),
                };
                let times = match args.get(1).map(String::as_str) { Some("2") => "Double-clicked", Some("3") => "Triple-clicked", _ => "Clicked" };
                let held = args.get(2).map(|k| format!("{k}+")).unwrap_or_default();
                Some(format!("{times} {held}{}{at}", args.first().map(String::as_str).unwrap_or("left")))
            }
            "scroll" => Some(format!("Scrolled {}", args.join(" "))),
            "drag" if args.len() == 4 => Some(format!("Dragged from {}, {} to {}, {}", args[0], args[1], args[2], args[3])),
            "run" => {
                let options = args.iter().take_while(|a| ["--throwaway", "--offline"].contains(&a.as_str())).count();
                let mut rest = &args[options..];
                rest = rest.strip_prefix(&["--".to_owned()]).unwrap_or(rest);
                // `env VAR=x … prog`: name the program, not the environment.
                if rest.first().map(String::as_str) == Some("env") {
                    let skip = 1 + rest[1..].iter().take_while(|a| a.contains('=') || a.starts_with('-')).count();
                    rest = &rest[skip.min(rest.len())..];
                }
                // The pane's launcher runs what was typed there through a shell.
                let script: Vec<String> = match rest {
                    [sh, c, script] if sh == "sh" && c == "-c" => script.split_whitespace().skip_while(|w| *w == "exec" || w.contains('=')).map(str::to_owned).collect(),
                    _ => Vec::new(),
                };
                launched(if script.is_empty() { rest } else { &script }).map(|line| format!("Opened {line}"))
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
}
