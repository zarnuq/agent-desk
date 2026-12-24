//! Reading and driving what is on screen by name instead of by pixel: AT-SPI controls
//! through the Python helper, and a kitty's text.

use super::*;

impl Desktop {
    pub(super) fn controls(&mut self, command: &str, args: &[String]) -> Result<Value> {
        crate::helpers::path("browser.py")?; // its list of destructive words
        let out = run_timeout(
            Command::new("/usr/bin/python3").arg(crate::helpers::path("a11y.py")?).arg(command).args(args).env_clear().envs(&self.env),
            Duration::from_secs(15),
        )?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        let code = out.status.code().unwrap_or(1);
        if text.is_empty() || !(0..=4).contains(&code) {
            text.push_str(&String::from_utf8_lossy(&out.stderr));
        }
        Ok(json!({"ok": true, "output": text, "code": code}))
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
        // The same helper also presses and fills, which must pass the gates above.
        let reads = match args {
            [] => true,
            [what] => what == "apps" || what == "tree",
            [what, depth, n] => (what == "apps" || what == "tree") && depth == "--depth" && n.parse::<u8>().is_ok(),
            _ => false,
        };
        if !reads {
            bail!("a11y takes apps or tree, then --depth N");
        }
        let helper = crate::helpers::path("a11y.py")?;
        let out = run_checked(
            Command::new("/usr/bin/python3").arg(helper).args(args).env_clear().envs(&self.env),
            Duration::from_secs(12),
        )?;
        Ok(json!({"ok": true, "accessibility": serde_json::from_slice::<Value>(&out.stdout)?}))
    }
}
