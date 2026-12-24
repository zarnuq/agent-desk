//! Launching apps in the session and the environment they get.

use super::*;

impl Desktop {
    /// Environment for apps: private display/bus/runtime, the host's config and cache
    /// dirs, and an xdg-open that only logs (links must not open host browsers on
    /// their real profiles).
    pub(super) fn app_env(&self) -> Env {
        let mut env = self.env.clone();
        for (k, v) in app_dirs().into_iter().chain(opener_env()) {
            env.insert(k.into(), v);
        }
        let path = env.get("PATH").cloned().unwrap_or_default();
        env.insert("PATH".into(), format!("{}:{path}", shim_dir().display()));
        // Electron, Chromium, Qt and GTK 4 keep their controls to themselves unless told.
        for (key, on) in [("ACCESSIBILITY_ENABLED", "1"), ("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1"), ("GTK_A11Y", "atspi")] {
            env.insert(key.into(), on.into());
        }
        env
    }

    pub(super) fn run_app(&mut self, command: &str, args: &[String], cwd: Option<&Path>) -> Result<Value> {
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
        // Not the bwrap a throwaway runs in, or what prepares Obsidian.
        let program = if command == "obsidian" { command.to_owned() } else { argv[0].clone() };
        let env = self.app_env();
        // The caller's directory, as a shell would; one that is gone would stop
        // sandboxed apps from starting at all.
        let cwd = cwd.filter(|d| d.is_dir()).map(Path::to_path_buf).unwrap_or_else(home);
        // A kitty that answers on a socket in this private dir: `text` reads it exactly.
        let mut terminal = None;
        if Path::new(&argv[0]).file_name().is_some_and(|n| n == "kitty") && !argv.get(1).is_some_and(|a| a.starts_with(['+', '@'])) {
            let socket = self.root.join(format!("session/kitty-{}.sock", (epoch() * 1e6) as u64)).display().to_string();
            argv.splice(1..1, strings(&["-o", "allow_remote_control=socket-only", "--listen-on", &format!("unix:{socket}")]));
            terminal = Some(socket);
        }
        let browsers = ["chromium", "chromium-browser", "chrome", "google-chrome", "google-chrome-stable", "brave", "brave-browser"];
        if Path::new(&argv[0]).file_name().is_some_and(|n| browsers.iter().any(|b| n == *b)) {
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
