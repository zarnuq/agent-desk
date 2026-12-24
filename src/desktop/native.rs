//! Reading and driving what is on screen by name instead of by pixel: AT-SPI controls
//! and a kitty's text.

use super::*;

impl Desktop {
    pub(super) fn controls(&mut self, command: &str, args: &[String]) -> Result<Value> {
        let Some(spec) = crate::cli::find(command) else { bail!("unknown command {command}") };
        let list = reach_request(&self.env, "list").unwrap_or_default();
        let front = list["windows"].as_array().into_iter().flatten().find(|w| w["focused"] == true).map(|w| (get_str(w, "appId").to_owned(), get_str(w, "title").to_owned()));
        let running: Vec<i32> = self.procs.iter_mut().filter_map(|p| (p.app && p.alive()).then_some(p.pid())).collect();
        let (mut text, code) = crate::a11y::command(self.a11y_bus()?, &self.root, front, command, &spec.parse(args)?)?;
        // Its last words say whether it crashed or was told to quit.
        let until = monotonic() + 0.2;
        for p in self.procs.iter_mut().filter(|p| running.contains(&p.pid())) {
            // It leaves the bus a moment before it exits.
            if text.contains(" ended\n") {
                p.wait(until - monotonic());
            }
            if let Some(exit) = p.exit() {
                let log = fs::read(self.root.join(format!("app-{}.log", p.pid()))).unwrap_or_default();
                let log = String::from_utf8_lossy(&log).lines().rev().find(|l| !l.trim().is_empty()).map(|l| format!("; its log ends {}", crate::words::quote(crate::words::cut(l, 300)))).unwrap_or_default();
                let how = if exit < 0 { format!("was killed by signal {}", -exit) } else { format!("exited with {exit}") };
                text.push_str(&format!("{} {how}{}\n", p.pid(), if exit == 0 { String::new() } else { log }));
            }
        }
        Ok(json!({"ok": true, "output": text, "code": code}))
    }

    fn a11y_bus(&self) -> Result<&str> {
        self.env.get("AT_SPI_BUS_ADDRESS").map(String::as_str).ok_or_else(|| anyhow!("this session has no accessibility bus"))
    }

    pub(super) fn terminal_text(&mut self, args: &[String]) -> Result<Value> {
        let (opts, rest) = leading_options(args, &["--all"], &[])?;
        let live: Vec<(i32, String)> =
            self.procs.iter_mut().filter_map(|p| Some((p.pid(), p.kitty.clone()?)).filter(|_| p.alive())).collect();
        let (_, socket) = match (rest.as_slice(), live.as_slice()) {
            ([], [one]) => one,
            ([], []) => bail!("no kitty started with `run` is open"),
            ([], many) => bail!("text requires PID: {}", many.iter().map(|(p, _)| p.to_string()).collect::<Vec<_>>().join(", ")),
            ([pid], _) => live.iter().find(|(p, _)| p.to_string() == *pid).ok_or_else(|| anyhow!("{pid} is not a kitty started with `run`"))?,
            _ => bail!("text requires [--all] [PID]"),
        };
        // A new window is on screen a moment before its kitty listens.
        let until = monotonic() + 1.0;
        while !Path::new(socket).exists() && monotonic() < until {
            sleep(0.02);
        }
        let extent = if opts.contains_key("--all") { "all" } else { "screen" };
        let out = run_checked(
            Command::new("kitten").args(["@", "--to", &format!("unix:{socket}"), "get-text", "--extent", extent]).env_clear().envs(&self.env),
            Duration::from_secs(5),
        )?;
        Ok(json!({"ok": true, "output": String::from_utf8_lossy(&out.stdout)}))
    }

    pub(super) fn a11y(&mut self, args: &[String]) -> Result<Value> {
        let (what, options) = args.split_first().map_or(("apps", args), |(what, options)| (what.as_str(), options));
        let (mut depth, mut limit) = (4, 300);
        let mut known = matches!(what, "apps" | "tree") && options.len() % 2 == 0;
        for o in options.chunks_exact(2) {
            match (o[0].as_str(), o[1].parse::<usize>()) {
                ("--depth", Ok(n)) => depth = n,
                ("--limit", Ok(n)) => limit = n,
                _ => known = false,
            }
        }
        if !known {
            bail!("a11y takes apps or tree, then --depth N and --limit N");
        }
        Ok(json!({"ok": true, "accessibility": crate::a11y::tree(self.a11y_bus()?, if what == "tree" { depth } else { 0 }, limit)?}))
    }
}
