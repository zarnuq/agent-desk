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

/// Where these keep the user's profiles below HOME, each with a link to the process that has it open.
fn profile_locks(name: &str, home: &Path) -> Vec<PathBuf> {
    let inside = |dirs: &[&str]| {
        let all = dirs.iter().filter_map(|d| fs::read_dir(home.join(d)).ok()).flatten().flatten();
        all.map(|e| e.path().join("lock")).collect()
    };
    match name.split('-').next().unwrap_or_default() {
        "firefox" => inside(&[".mozilla/firefox", ".config/mozilla/firefox"]),
        "zen" => inside(&[".zen", ".config/zen"]),
        "librewolf" => inside(&[".librewolf", ".config/librewolf/librewolf"]),
        "waterfox" => inside(&[".waterfox"]),
        "floorp" => inside(&[".floorp"]),
        "thunderbird" => inside(&[".thunderbird"]),
        "chromium" => vec![home.join(".config/chromium/SingletonLock")],
        "chrome" | "google" => vec![home.join(".config/google-chrome/SingletonLock")],
        "brave" => vec![home.join(".config/BraveSoftware/Brave-Browser/SingletonLock")],
        "vivaldi" => vec![home.join(".config/vivaldi/SingletonLock")],
        "obsidian" => vec![home.join(".config/obsidian/SingletonLock")],
        _ => vec![],
    }
}

/// Why `run` can't start this: the user has the app open, and it opens a profile only once. The new
/// window would come up on their desktop, or only say that it is already running.
fn open_elsewhere(argv: &[String], home: &Path, ours: impl Fn(i64) -> bool) -> Option<String> {
    let (set, argv) = unwrapped(argv);
    let words: Vec<&str> = argv.iter().map(|a| a.trim_matches(['\'', '"', ';', '&'])).collect();
    let (name, args) = (name_of(words.first()?), &words[1..]);
    // As each reads it: Firefox in any case, after one dash or two and a space; Chromium only with `=`.
    let named = if FIREFOXES.contains(&name) {
        let profile = |a: &str| ["-profile", "-p"].contains(&a.replacen("--", "-", 1).to_ascii_lowercase().as_str());
        args.windows(2).any(|w| profile(w[0]) && !w[1].is_empty() && !w[1].starts_with('-'))
    } else if CHROMIUMS.contains(&name) || name == "obsidian" {
        args.iter().any(|a| a.strip_prefix("--user-data-dir=").is_some_and(|dir| !dir.is_empty()))
    } else {
        return None;
    };
    let elsewhere = set.iter().any(|v| v.strip_prefix("HOME=").is_some_and(|h| Path::new(h) != home));
    if named || elsewhere || args.iter().any(|a| ["--version", "-v", "--help", "-h"].contains(a)) {
        return None;
    }
    // Firefox writes `127.0.0.1:+PID`, Chromium `HOST-PID`.
    let holder = |lock: PathBuf| fs::read_link(lock).ok()?.to_str()?.rsplit(['+', '-']).next()?.parse::<i64>().ok();
    let pid = profile_locks(name, home).into_iter().filter_map(holder).find(|&pid| process_identity(pid).is_ok() && !ours(pid))?;
    let instead = match name {
        "obsidian" => "use `agent-desk obsidian`",
        "thunderbird" | "thunderbird-bin" => "close it there first",
        _ if FIREFOXES.contains(&name) => "use `agent-desk browser start --signed-in URL`, which has a copy of its sign-ins",
        _ => "close it there first",
    };
    Some(format!("{name} is open on the user's own desktop (pid {pid}), and it opens a profile only once: the window would come up there; {instead}"))
}

/// Is PID an app of the session at ROOT? By its environment, or, as Chromium overwrites that, by its parents.
fn in_session(root: &Path, pid: i64) -> bool {
    let mark = format!("XDG_RUNTIME_DIR={}/session", root.display());
    if fs::read(format!("/proc/{pid}/environ")).unwrap_or_default().split(|b| *b == 0).any(|v| v == mark.as_bytes()) {
        return true;
    }
    let parent = |pid: i64| -> Option<i64> { fs::read_to_string(format!("/proc/{pid}/stat")).ok()?.rsplit(')').next()?.split_whitespace().nth(1)?.parse().ok() };
    std::iter::successors(Some(pid), |&p| parent(p).filter(|&p| p > 1)).any(|p| p == std::process::id() as i64)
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
        // What the user picks in the pane may come up on their desktop; a throwaway has a home of its own.
        if command == "run" && !user && !opts.contains_key("--throwaway") {
            if let Some(why) = open_elsewhere(&argv, &home(), |pid| in_session(&self.root, pid)) {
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
    fn what_the_user_has_open_is_not_started_twice() {
        let home = PathBuf::from(format!("/tmp/agent-desk-open-{}", std::process::id()));
        let (me, gone) = (std::process::id(), 1 << 30);
        for (dir, lock, to) in [
            (".config/mozilla/firefox/a.default", "lock", format!("127.0.0.1:+{me}")), (".zen/b", "lock", format!("127.0.0.1:+{me}")), (".thunderbird/c", "lock", format!("127.0.0.1:+{me}")),
            (".config/chromium", "SingletonLock", format!("my-host-{me}")), (".config/obsidian", "SingletonLock", format!("my-host-{me}")),
            (".librewolf/d", "lock", format!("127.0.0.1:+{gone}")),
        ] {
            fs::create_dir_all(home.join(dir)).unwrap();
            std::os::unix::fs::symlink(to, home.join(dir).join(lock)).unwrap();
        }
        let refused = |line: &str| open_elsewhere(&strings(&line.split('|').collect::<Vec<_>>()), &home, |_| false);
        for line in [
            "firefox", "/usr/bin/firefox|https://x.test", "env|A=1|-u|B|/opt/zen/zen", "zen-browser", "sh|-c|firefox", "sh|-c|exec A=1 firefox 'https://x.test' &",
            "env|A=1|bash|-lc|thunderbird", "firefox|-P", "firefox|--profile", "firefox|--profile=/tmp/p", "chromium|--user-data-dir|/tmp/p", "chromium|--user-data-dir=",
            "thunderbird|-mail", "obsidian", "obsidian|obsidian://open?vault=x",
        ] {
            assert!(refused(line).is_some_and(|why| why.contains("open on the user's own desktop")), "{line}");
        }
        for line in [
            "firefox|--profile|/tmp/p", "firefox|-P|work", "env|A=1|firefox|--no-remote|--marionette|-profile|/tmp/p|about:blank", "firefox|--version",
            "sh|-c|firefox --profile \"/tmp/p\" x", "env|HOME=/tmp/h|firefox", "sh|-c|HOME=/tmp/h exec firefox", "chromium|--user-data-dir=/tmp/p", "obsidian|--user-data-dir=/tmp/p",
            "kitty", "kitty|firefox", "gimp|/tmp/firefox", "/tmp/firefox/run.sh", "firefox-notes", "sh|-c|echo firefox", "sh|-c|cat ~/chromium", "env", "env|A=1", "sh|-c|", "sh",
            "librewolf", "waterfox", "brave", // left over from a crash, and not open at all
        ] {
            assert_eq!(refused(line), None, "{line}");
        }
        assert_eq!(open_elsewhere(&strings(&["firefox"]), &home, |pid| pid == me as i64), None, "open here is no reason");
        assert!(refused("zen").unwrap().contains("--signed-in") && refused("obsidian").unwrap().contains("agent-desk obsidian") && !refused("thunderbird").unwrap().contains("browser start"));
        assert!(in_session(Path::new("/nowhere"), me as i64) && !in_session(Path::new("/nowhere"), 1));
        remove_tree(&home).unwrap();
    }
}
