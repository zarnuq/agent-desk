//! `doctor`: is everything here that agent-desk calls, and what is it for?

use std::process::Command;
use std::time::Duration;

use anyhow::Result;

use crate::sessions::private_wayvnc;
use crate::util::*;

/// (program, needed by, required to start at all)
const PROGRAMS: &[(&str, &str, bool)] = &[
    ("river", "the compositor", true),
    ("/usr/bin/reach", "the window manager", true),
    ("dbus-run-session", "the private bus", true),
    ("dbus-update-activation-environment", "the private bus", true),
    ("gdbus", "accessibility", true),
    ("wlr-randr", "the screen's size", true),
    ("grim", "screenshots", true),
    ("wtype", "typing", true),
    ("wl-copy", "clip", false),
    ("wl-paste", "clip", false),
    ("Xwayland", "X11 apps", false),
    ("tesseract", "ocr, find-text, click --text", false),
    ("wf-recorder", "record", false),
    ("bwrap", "run --throwaway and --offline", false),
    ("kitten", "text", false),
    ("notify-send", "ask", false),
    ("firefox", "browser", false),
    ("chromium", "browser start --binary chromium", false),
    ("chromedriver", "browser start --binary chromium", false),
    ("obsidian", "obsidian", false),
];

pub fn run() -> Result<i32> {
    let mut broken = false;
    let mut line = |ok: bool, required: bool, name: &str, text: String| {
        broken |= required && !ok;
        println!("{:<8} {name:<36} {text}", if ok { "ok" } else if required { "MISSING" } else { "missing" });
    };
    for (program, what, required) in PROGRAMS {
        let found = which(program, None);
        line(found.is_some(), *required, program, format!("{what}{}", found.map(|p| format!(" ({})", p.display())).unwrap_or_default()));
    }
    let wayvnc = private_wayvnc();
    line(is_executable(&wayvnc), true, "private WayVNC", format!("input and viewing ({}; scripts/build-wayvnc.py builds it)", wayvnc.display()));
    let python = run_timeout(
        Command::new("/usr/bin/python3").args(["-c", "import gi; gi.require_version('Atspi', '2.0'); from gi.repository import Atspi"]),
        Duration::from_secs(10),
    );
    line(python.is_ok_and(|o| o.status.success()), false, "python3 with gi and Atspi", "controls, press, fill, a11y".into());
    let base = base_of(&runtime());
    for name in session_names(&base) {
        let root = session_root(&base, &name);
        let status = read_json(&root.join("status.json")).unwrap_or_default();
        if supervisor_alive(&root) {
            let old = outdated(&root, &status);
            println!("{:<8} {:<36} {}", if old { "note" } else { "ok" }, format!("session {name}"), if old { "runs an older build; stop and start it to update" } else { "running" });
        } else if status["running"].as_bool() == Some(true) {
            println!("{:<8} {:<36} its supervisor was killed; `start` cleans up", "note", format!("session {name}"));
        }
    }
    Ok(broken as i32)
}
