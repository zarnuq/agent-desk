//! `doctor`: is everything here that agent-desk calls, and what is it for?

use anyhow::Result;

use crate::sessions::{private_wayvnc, river};
use crate::util::*;

/// (program, needed by, required to start at all)
const PROGRAMS: &[(&str, &str, bool)] = &[
    ("river", "the compositor", true),
    ("/usr/bin/reach", "the window manager", true),
    ("dbus-run-session", "the private bus", true),
    ("dbus-update-activation-environment", "the private bus", true),
    ("gdbus", "accessibility", true),
    ("/usr/libexec/at-spi-bus-launcher", "controls, press, fill (at-spi2-core)", true),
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
    let (compositor, about) = river();
    line(about.starts_with("patched"), false, "patched river", format!("{about} ({})", compositor.display()));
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
