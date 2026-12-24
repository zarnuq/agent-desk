//! Window and desktop commands, passed on to Reach's agent socket.

use super::*;

const SMALLEST: i64 = 32; // kitty dies of a protocol error when made much smaller

/// The desktop on screen: a Reach that says so, else the one a visible window is on.
pub(super) fn current_desktop(list: &Value) -> Option<i64> {
    list["desktop"].as_i64().or_else(|| {
        list["windows"].as_array()?.iter().find(|w| w["visible"] == true)?["desktop"].as_i64()
    })
}

impl Desktop {
    /// Reach answers any mistake with "invalid command or arguments", so the likely ones
    /// are named here.
    pub(super) fn window_command(&mut self, command: &str, args: &[String]) -> Result<Value> {
        let wants = match command {
            "desktop" => "desktop requires a number from 1 to 9",
            "send" => "send requires WINDOW_ID DESKTOP",
            "geometry" => "geometry requires WINDOW_ID X Y W H",
            "focus" => "focus requires a WINDOW_ID, see `agent-desk windows`",
            _ => "close requires a WINDOW_ID, see `agent-desk windows`",
        };
        let n: Vec<i64> = args.iter().map(|a| a.parse().ok()).collect::<Option<_>>().ok_or_else(|| anyhow!("{wants}"))?;
        let desktop = match (command, n.as_slice()) {
            ("desktop", [d]) | ("send", [_, d]) => Some(*d),
            ("focus" | "close", [_]) => None,
            ("geometry", [_, _, _, w, h]) => {
                if *w < SMALLEST || *h < SMALLEST {
                    bail!("a window can't be smaller than {SMALLEST}x{SMALLEST}");
                }
                None
            }
            _ => bail!("{wants}"),
        };
        if desktop.is_some_and(|d| !(1..=9).contains(&d)) {
            bail!("desktops are 1 to 9");
        }
        let line = std::iter::once(command.to_owned()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
        reach_request(&self.env, &line).map_err(|e| {
            let ids: Vec<i64> = reach_request(&self.env, "list")
                .ok()
                .and_then(|l| Some(l["windows"].as_array()?.iter().filter_map(|w| w["id"].as_i64()).collect()))
                .unwrap_or_default();
            if command != "desktop" && !ids.contains(&n[0]) {
                let open = if ids.is_empty() { "none is open".into() } else { format!("open: {}", ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")) };
                return anyhow!("no window {}; {open}", n[0]);
            }
            if command == "send" && e.to_string() == "invalid command or arguments" {
                return anyhow!("{e} (a Reach from before 2026-12-23 has no `send`)");
            }
            e
        })
    }
}
