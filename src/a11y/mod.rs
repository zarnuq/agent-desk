//! Read and use native apps by their controls, through AT-SPI on the session's private bus.
//!
//! controls, press and fill act on the control itself, so they work whatever covers it and
//! need no coordinates (GTK reports wrong ones on Wayland). A control keeps its number while it
//! exists; no number is used twice in a session.

mod control;
mod desk;
mod session;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::rc::Rc;

use anyhow::Result;
use serde_json::{json, Value};

use crate::cli::Parsed;
use crate::dbus::{Arg, Bus, Call, Reply};
use crate::util::*;
use crate::words::*;

use control::*;
use desk::*;
use session::*;

/// Ends a command with its own exit code: 2 typed wrong, 3 not there or not the same any
/// more, 4 refused by a guard.
#[derive(Debug)]
struct Stop(i32, String);

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.1)
    }
}

impl std::error::Error for Stop {}

fn stop<T>(code: i32, text: impl Into<String>) -> Result<T> {
    Err(Stop(code, text.into()).into())
}

/// `controls`, `press` and `fill` on the bus at ADDRESS: what to print and the exit code. ROOT is
/// the session's runtime dir.
/// FRONT is the app id and title of the window in front.
pub fn command(address: &str, root: &Path, front: Option<(String, String)>, name: &str, p: &Parsed) -> Result<(String, i32)> {
    let file = root.join("controls.json");
    let (app, confirmed) = (p.value("--app"), p.flag("--confirmed"));
    let mut s = Session { desk: Desk::open(address)?, numbers: Numbers::load(&file), app, confirmed, out: String::new() };
    s.desk.focus = front.clone();
    let found = s.desk.controls(app)?;
    let (windows, texts) = (s.desk.windows.clone(), s.desk.texts.clone());
    let usable = |c: &Control| !c.actions.is_empty() || c.selects.is_some();
    let done = match name {
        "press" => s.pick(&p.rest[0], &found, &usable).and_then(|c| s.press(&c, p.value("--action"))).and_then(|()| s.report(&found, &windows, &texts)),
        "fill" => s.fill_all(&p.rest, &found),
        _ => {
            // An app that shows no controls would go unnoticed behind the ones that do.
            let mute = front.filter(|_| app.is_none() && !s.desk.windows.iter().any(|w| w.front));
            if let Some((id, title)) = mute.filter(|_| !found.is_empty()) {
                s.say(format!("{id} {}, the window in front, shows none: use look. Behind it:", quote(&title)));
            }
            s.show(&found, p.value("--find"), p.flag("--all"))
        }
    };
    match done.map_err(|e| e.downcast::<Stop>()) {
        Ok(()) => Ok((s.out, 0)),
        Err(Ok(Stop(code, why))) => Ok((format!("{}{why}\n", s.out), code)),
        Err(Err(e)) => Err(e),
    }
}

/// `a11y`: the raw tree as JSON, down to DEPTH (0: only the apps).
pub fn tree(address: &str, depth: usize, limit: usize) -> Result<Value> {
    let mut desk = Desk::open(address)?;
    let (mut nodes, mut left_out): (Vec<Value>, usize) = (Vec::new(), 0);
    let deaf = std::mem::take(&mut desk.silent);
    for (a, app) in std::mem::take(&mut desk.apps).iter().enumerate() {
        let mut seen = desk.walk(app, false, depth.min(MAX_DEPTH), true, MAX_NODES)?;
        let all = seen.len();
        seen.truncate(limit.saturating_sub(nodes.len()));
        left_out += all - seen.len();
        let mut below: HashMap<usize, usize> = HashMap::new(); // how many of its children were told
        let mut paths: Vec<String> = Vec::new();
        for s in &seen {
            let n = below.entry(s.parent).or_default();
            paths.push(paths.get(s.parent).map_or_else(|| a.to_string(), |p| format!("{p}/{n}")));
            *n += 1;
        }
        let calls: Vec<Option<Call>> = seen
            .iter()
            .flat_map(|s| {
                let extents = |of: u32| s.has(COMPONENT).then(|| s.node.call(COMPONENT, "GetExtents", vec![Arg::U(of)]));
                let text = s.has(TEXT) && s.role != "password text";
                [extents(0), extents(1), text.then(|| s.node.call(TEXT, "GetText", vec![Arg::I(0), Arg::I(-1)]))]
            })
            .collect();
        let mut replies = desk.ask_some(calls)?.into_iter().map(Reply::value);
        for (s, path) in seen.iter().zip(paths) {
            let mut next = || replies.next().flatten();
            let mut node = json!({"path": path, "name": s.name, "role": s.role, "focused": s.is(State::Focused), "active": s.is(State::Active)});
            let (screen, window, text) = (next(), next(), next());
            // Not on screen: AT-SPI puts it at the smallest number there is.
            if let Some(at) = screen.filter(|r| (0..2).all(|i| r[i].as_i64().is_some_and(|n| n > -100_000))) {
                node["screen_bounds"] = at;
            }
            if let Some(at) = window {
                node["window_bounds"] = at;
            }
            if let Some(text) = text.as_ref().and_then(Value::as_str) {
                node["text"] = json!(cut(text, 300));
            }
            nodes.push(node);
        }
        for (_, app) in std::mem::take(&mut desk.silent) {
            nodes.push(json!({"path": a.to_string(), "name": app, "unavailable": "it does not answer"}));
        }
    }
    nodes.extend(deaf.iter().map(|(_, app)| json!({"path": null, "name": app, "unavailable": "it does not answer"})));
    let mut tree = json!({"bus": address, "nodes": nodes});
    if left_out > 0 {
        tree["left_out"] = json!(left_out); // raise --limit
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(name: &str, n: u8) -> Control {
        let id = (7, Node { bus: ":1.5".into(), path: format!("/{n}") });
        Control { id, app: "app".into(), window: Rc::new(Window { title: "w".into(), front: true, ..Default::default() }), role: "button".into(), name: name.into(), value: None, states: vec![], actions: vec!["click".into()], selects: None, focuses: false, minor: false, chooses: false }
    }

    #[test]
    fn numbers_stay_with_their_control() {
        let file = std::env::temp_dir().join(format!("agent-desk-controls-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let (a, b, c) = (control("A", 1), control("B", 2), control("C", 3));
        let alive = HashSet::from([7]);
        assert_eq!(Numbers::load(&file).give(&[&a, &b], &alive).unwrap(), ["1", "2"]);
        assert_eq!(Numbers::load(&file).give(&[&c, &b], &alive).unwrap(), ["3", "2"]);
        // Its app is gone: so are the numbers, and none is used again.
        assert_eq!(Numbers::load(&file).give(&[], &HashSet::new()).unwrap(), Vec::<String>::new());
        assert_eq!(Numbers::load(&file).give(&[&a], &alive).unwrap(), ["4"]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_press_nobody_answered_may_have_happened() {
        let desk = Desk { bus: Bus::deaf(), focus: None, apps: vec![], alive: HashSet::new(), silent: vec![], cut: false, windows: vec![], texts: vec![], until: 0.0 };
        let numbers = Numbers { file: Path::new("/dev/null"), last: 0, refs: vec![] };
        let mut s = Session { desk, numbers, app: None, confirmed: false, out: String::new() };
        s.press(&Control { actions: vec!["Set Focus".into(), "Press".into()], ..control("Send", 1) }, None).unwrap();
        assert!(s.out.starts_with("press button 'Send': no answer"), "{}", s.out);
        assert!(s.out.contains("It may have happened: look before repeating it"), "{}", s.out);
        for (name, code) in [("Send", 3), ("Delete", 4)] {
            let c = Control { states: vec!["disabled"], ..control(name, 1) };
            assert_eq!(s.press(&c, None).unwrap_err().downcast::<Stop>().unwrap().0, code, "{name}");
        }
    }

    #[test]
    fn lines_and_roles() {
        let c = Control { value: Some("7".into()), states: vec!["focused", "on"], ..control("Count", 1) };
        assert_eq!(c.line("3"), "3 button 'Count' = '7' (focused, on)");
        assert!(c.looks() == Control { states: vec!["on"], ..c.clone() }.looks(), "the focus is no change");
        assert_eq!((ROLES[7], ROLES[43], ROLES[79], ROLES.len()), ("check box", "button", "entry", 131));
        assert_eq!((number_text(7.0), number_text(0.1 + 0.2)), ("7".into(), "0.3".into()));
        for yes in ["Don't Save", "Close without saving", "Overwrite", "Format…", "Format Disk…", "Delete"] {
            assert!(control(yes, 1).may_lose(), "{yes}");
        }
        for no in ["Information", "Use Text CSV Format", "Format Cells…", "Find and Replace…", "Replace"] {
            assert!(!control(no, 1).may_lose(), "{no}");
        }
        assert!(!Control { role: "menu".into(), ..control("Format", 1) }.may_lose());
        let asked = |name, safe| Control { window: Rc::new(Window { warns: Some(safe), ..Default::default() }), ..control(name, 1) }.may_lose();
        assert!(asked("Yes", SAFE) && asked("Replace", SAFE) && !asked("No", SAFE) && !asked("Save As…", SAFE));
        assert!(asked("No", SAVES) && asked("Don't Save", SAVES) && !asked("Yes", SAVES) && !asked("Cancel", SAVES), "asked whether to save");
    }
}
