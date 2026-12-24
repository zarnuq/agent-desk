//! Launching apps in the session and the environment they get.

use super::*;

fn name_of(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// The command `env VAR=x …` or `sh -c '…'` comes down to, and the variables set on the way.
/// A script is taken for its first command; its words keep their quotes.
pub(super) fn unwrapped(argv: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut set, mut rest) = (Vec::new(), argv.to_vec());
    loop {
        match rest.first().map(|p| name_of(p)) {
            Some("env") => {
                rest.remove(0);
                while let Some(a) = rest.first().filter(|a| a.contains('=') || a.starts_with('-')).cloned() {
                    let valued = ["-u", "-C", "--unset", "--chdir"].contains(&a.as_str());
                    rest.drain(..rest.len().min(1 + valued as usize));
                    set.push(a);
                }
            }
            Some("sh" | "bash" | "dash" | "zsh") if rest.len() > 2 && rest[1].starts_with('-') && rest[1].ends_with('c') && !rest[2].trim().is_empty() => {
                rest = rest[2].split_whitespace().map(str::to_owned).collect();
                while let Some(a) = rest.first().filter(|a| *a == "exec" || a.contains('=')).cloned() {
                    rest.remove(0);
                    set.push(a);
                }
            }
            _ => return (set, rest),
        }
    }
}

const FIREFOXES: [&str; 11] = [
    "firefox", "firefox-bin", "firefox-esr", "zen", "zen-bin", "zen-browser", "librewolf", "waterfox", "floorp", "thunderbird", "thunderbird-bin",
];
const CHROMIUMS: [&str; 9] =
    ["chromium", "chromium-browser", "chrome", "google-chrome", "google-chrome-stable", "brave", "brave-browser", "brave-bin", "vivaldi"];

/// Why `run` won't start this: a browser, a mail program or Obsidian that isn't told which profile
/// to use opens the user's own, with its sign-ins or notes.
fn opens_own_profile(argv: &[String]) -> Option<String> {
    let (set, argv) = unwrapped(argv);
    let words: Vec<&str> = argv.iter().map(|a| a.trim_matches(['\'', '"', ';', '&'])).collect();
    let (name, args) = (name_of(words.first()?), &words[1..]);
    // As each reads it: Firefox in any case, after one dash or two and a space; Chromium only with `=`.
    let (named, option) = if FIREFOXES.contains(&name) {
        let profile = |a: &str| ["-profile", "-p"].contains(&a.replacen("--", "-", 1).to_ascii_lowercase().as_str());
        (args.windows(2).any(|w| profile(w[0]) && !w[1].is_empty() && !w[1].starts_with('-')), "--profile DIR")
    } else if CHROMIUMS.contains(&name) || name == "obsidian" {
        (args.iter().any(|a| a.strip_prefix("--user-data-dir=").is_some_and(|dir| !dir.is_empty())), "--user-data-dir=DIR")
    } else {
        return None;
    };
    let elsewhere = set.iter().any(|v| v.strip_prefix("HOME=").is_some_and(|h| Path::new(h) != home()));
    if named || elsewhere || args.iter().any(|a| ["--version", "-v", "--help", "-h"].contains(a)) {
        return None;
    }
    let instead = match name {
        "obsidian" => "use `agent-desk obsidian`, or ".to_owned(),
        "firefox" => "use `agent-desk browser start URL`, or ".to_owned(),
        "thunderbird" | "thunderbird-bin" => String::new(),
        _ => format!("use `agent-desk browser start --binary {name} URL`, or "),
    };
    Some(format!("{name} would open the user's own profile, sign-ins included; {instead}give it one of its own with {option}"))
}

impl Desktop {
    /// Environment for apps: the session's, see `base_env`.
    pub(super) fn app_env(&self) -> Env {
        let mut env = self.env.clone();
        // Electron, Chromium, Qt and GTK 4 keep their controls to themselves unless told.
        for (key, on) in [("ACCESSIBILITY_ENABLED", "1"), ("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1"), ("GTK_A11Y", "atspi")] {
            env.insert(key.into(), on.into());
        }
        env
    }

    pub(super) fn run_app(&mut self, command: &str, args: &[String], user: bool, cwd: Option<&Path>) -> Result<Value> {
        let (opts, mut argv) = match command {
            "obsidian" => (BTreeMap::new(), self.obsidian_command(args)?),
            _ => leading_options(args, &["--throwaway", "--offline"], &[])?,
        };
        if argv.first().map(String::as_str) == Some("--") {
            argv.remove(0);
        }
        if argv.is_empty() {
            bail!("run requires a command");
        }
        // What the user picks in the pane is theirs to open, and a throwaway leaves theirs alone.
        if command == "run" && !user && !opts.contains_key("--throwaway") {
            if let Some(why) = opens_own_profile(&argv) {
                bail!("{why}");
            }
        }
        // Not the bwrap a throwaway runs in, or what prepares Obsidian.
        let program = if command == "obsidian" { command.to_owned() } else { argv[0].clone() };
        let env = self.app_env();
        // The caller's directory, as a shell would; one that is gone would stop
        // sandboxed apps from starting at all.
        let cwd = cwd.filter(|d| d.is_dir()).map(Path::to_path_buf).unwrap_or_else(home);
        // A kitty that answers on a socket in this private dir: `text` reads it exactly.
        let mut terminal = None;
        if name_of(&argv[0]) == "kitty" && !argv.get(1).is_some_and(|a| a.starts_with(['+', '@'])) {
            let socket = self.root.join(format!("session/kitty-{}.sock", self.procs.next_id())).display().to_string();
            let _ = fs::remove_file(&socket);
            argv.splice(1..1, strings(&["-o", "allow_remote_control=socket-only", "--listen-on", &format!("unix:{socket}")]));
            terminal = Some(socket);
        }
        if CHROMIUMS.contains(&name_of(&argv[0])) {
            argv.insert(1, "--force-renderer-accessibility".into()); // `controls` sees the page too
        }
        // Named by the time, so one that could not be deleted is never used again.
        let (throwaway, overlay) = (opts.contains_key("--throwaway"), format!("{}", (epoch() * 1e6) as u64));
        if !opts.is_empty() {
            argv = throwaway::wrap(&self.root, &overlay, throwaway, opts.contains_key("--offline"), argv)?;
        }
        let log = self.root.join("app-new.log");
        let id = self.spawn_in(&argv, &env, "app-new", &cwd).inspect_err(|_| drop(fs::remove_file(&log)))?;
        let app = self.procs.get(id)?;
        (app.app, app.program, app.kitty) = (true, program, terminal);
        app.obsidian = command == "obsidian";
        let pid = app.pid();
        if throwaway {
            throwaway::named(&self.root, &overlay, pid)?;
        }
        // One log per launch, named by the PID `run` prints. Commands are serialized,
        // so no other launch can be writing app-new.log.
        fs::rename(log, self.root.join(format!("app-{pid}.log")))?;
        Ok(json!({"ok": true, "pid": pid}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_browser_without_a_profile_is_refused() {
        let refused = |line: &str| opens_own_profile(&strings(&line.split('|').collect::<Vec<_>>()));
        for line in [
            "firefox", "/usr/bin/firefox|https://x.test", "env|A=1|-u|B|/opt/zen/zen", "sh|-c|firefox", "sh|-c|exec A=1 firefox 'https://x.test' &",
            "env|A=1|bash|-lc|librewolf", "firefox|-P", "firefox|--profile", "firefox|--profile=/tmp/p", "chromium|--user-data-dir|/tmp/p", "chromium|--user-data-dir=",
            "brave|--profile-directory=Default", "thunderbird|-mail", "obsidian", "obsidian|obsidian://open?vault=x",
        ] {
            assert!(refused(line).is_some_and(|why| why.contains("the user's own profile")), "{line}");
        }
        for line in [
            "firefox|--profile|/tmp/p", "firefox|-P|work", "env|A=1|firefox|--no-remote|--marionette|-profile|/tmp/p|about:blank", "firefox|--version",
            "sh|-c|firefox --profile \"/tmp/p\" x", "env|HOME=/tmp/h|firefox", "sh|-c|HOME=/tmp/h exec firefox", "chromium|--user-data-dir=/tmp/p", "obsidian|--user-data-dir=/tmp/p",
            "kitty", "kitty|firefox", "gimp|/tmp/firefox", "/tmp/firefox/run.sh", "firefox-notes", "sh|-c|echo firefox", "sh|-c|cat ~/chromium", "env", "env|A=1", "sh|-c|", "sh",
        ] {
            assert_eq!(refused(line), None, "{line}");
        }
        assert!(refused("firefox").unwrap().contains("browser start URL") && refused("brave").unwrap().contains("--binary brave URL"));
        assert!(refused("obsidian").unwrap().contains("agent-desk obsidian") && !refused("thunderbird").unwrap().contains("browser start"));
    }
}
