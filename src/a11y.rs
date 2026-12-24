//! Read and use native apps by their controls, through AT-SPI on the session's private bus.
//!
//! controls, press and fill act on the control itself, so they work whatever covers it and
//! need no coordinates (GTK reports wrong ones on Wayland). A control keeps its number while it
//! exists; no number is used twice in a session.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use anyhow::Result;
use serde_json::{json, Value};

use crate::cli::Parsed;
use crate::dbus::{Arg, Bus, Call, Reply};
use crate::util::*;
use crate::words::*;

const LIMIT: usize = 120;
const MAX_NODES: usize = 6000;
const MAX_CHILDREN: i64 = 500;
const MAX_DEPTH: usize = 60;
/// How long an app may say nothing before it counts as hung.
const PATIENCE: f64 = 1.0;
const USUAL: &[&str] = &["click", "press", "activate", "toggle", "open", "jump", "select", "doDefault", "showMenu"];
const CHECKS: &[&str] = &["check box", "toggle button", "check menu item", "switch", "radio button", "radio menu item"];
/// What GTK 4 offers on every label, window and list row.
const ALWAYS: &[&str] = &["clipboard.", "selection.", "link.", "menu.", "text.", "window.", "default.", "listitem.scroll-to"];
/// On top of the browser's list: a file manager or an editor loses data in these words.
const LOSES: &[&str] = &[
    "trash", "don't save", "don’t save", "dont save", "without saving", "overwrite", "replace", "format", "reset", "revert", "uninstall",
];

/// The names of AT-SPI's roles by number, as libatspi gives them.
const ROLES: &[&str] = &[
    "invalid", "accelerator label", "alert", "animation", "arrow", "calendar", "canvas", "check box", "check menu item", "color chooser",
    "column header", "combo box", "date editor", "desktop icon", "desktop frame", "dial", "dialog", "directory pane", "drawing area", "file chooser",
    "filler", "focus traversable", "font chooser", "frame", "glass pane", "html container", "icon", "image", "internal frame", "label",
    "layered pane", "list", "list item", "menu", "menu bar", "menu item", "option pane", "page tab", "page tab list", "panel", "password text",
    "popup menu", "progress bar", "button", "radio button", "radio menu item", "root pane", "row header", "scroll bar", "scroll pane", "separator",
    "slider", "spin button", "split pane", "status bar", "table", "table cell", "table column header", "table row header", "tearoff menu item",
    "terminal", "text", "toggle button", "tool bar", "tool tip", "tree", "tree table", "unknown", "viewport", "window", "extended", "header", "footer",
    "paragraph", "ruler", "application", "autocomplete", "editbar", "embedded", "entry", "chart", "caption", "document frame", "heading", "page",
    "section", "redundant object", "form", "link", "input method window", "table row", "tree item", "document spreadsheet", "document presentation",
    "document text", "document web", "document email", "comment", "list box", "grouping", "image map", "notification", "info bar", "level bar",
    "title bar", "block quote", "audio", "video", "definition", "article", "landmark", "log", "marquee", "math", "rating", "timer", "static",
    "math fraction", "math root", "subscript", "superscript", "description list", "description term", "description value", "footnote",
    "content deletion", "content insertion", "mark", "suggestion", "push button menu", "switch",
];

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const APPLICATION: &str = "org.a11y.atspi.Application";
const ACTION: &str = "org.a11y.atspi.Action";
const VALUE: &str = "org.a11y.atspi.Value";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const SELECTION: &str = "org.a11y.atspi.Selection";
const COMPONENT: &str = "org.a11y.atspi.Component";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// Bits of AT-SPI's state set.
#[derive(Clone, Copy)]
enum State {
    Active = 1,
    Checked = 4,
    Editable = 7,
    Focused = 12,
    Pressed = 20,
    Selected = 23,
    Sensitive = 24,
    Showing = 25,
}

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

/// Where an app keeps an object: its name on the bus and the object's path.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Node {
    bus: String,
    path: String,
}

impl Node {
    fn read(v: &Value) -> Option<Node> {
        let (bus, path) = (v[0].as_str()?, v[1].as_str()?);
        (!bus.is_empty() && !path.ends_with("/null")).then(|| Node { bus: bus.into(), path: path.into() })
    }

    fn call(&self, interface: &'static str, member: &'static str, args: Vec<Arg>) -> Call {
        Call { to: self.bus.clone(), path: self.path.clone(), interface, member, args }
    }

    fn get(&self, interface: &'static str, property: &str) -> Call {
        self.call(PROPERTIES, "Get", vec![Arg::S(interface.into()), Arg::S(property.into())])
    }
}

/// The app's own name for the object. Unlike its place in the tree it stays when siblings come
/// and go. An app that makes the object anew gets a new number; the old one is gone.
/// zq: a list that reuses one row object for another row keeps the number, which only a
/// changed name gives away; telling rows apart needs their text in refs.
type Id = (i64, Node);

#[derive(Clone)]
struct Control {
    id: Id,
    app: String,
    /// The title of the window it is in, and whether that is the one in front.
    window: (String, bool),
    role: String,
    name: String,
    value: Option<String>,
    states: Vec<&'static str>,
    actions: Vec<String>,
    /// A drop-down whose choice can be set without opening it.
    chooses: bool,
}

impl Control {
    fn is(&self, state: &str) -> bool {
        self.states.contains(&state)
    }

    fn takes_a_value(&self) -> bool {
        self.is("editable") || self.chooses || CHECKS.contains(&self.role.as_str()) || matches!(self.role.as_str(), "spin button" | "slider")
    }

    fn label(&self) -> String {
        format!("{} {}", self.role, quote(&self.name))
    }

    fn line(&self, number: &str) -> String {
        let value = self.value.as_ref().filter(|v| !v.is_empty()).map(|v| format!(" = {}", quote(v))).unwrap_or_default();
        let states = if self.states.is_empty() { String::new() } else { format!(" ({})", self.states.join(", ")) };
        format!("{number} {}{value}{states}", self.label())
    }

    /// What a press can change; the focus moves by itself.
    fn looks(&self) -> (&str, &str, Option<&str>, Vec<&str>) {
        (&self.role, &self.name, self.value.as_deref(), self.states.iter().copied().filter(|s| *s != "focused").collect())
    }
}

/// What a node is, as far as every command needs it.
struct Seen {
    node: Node,
    parent: usize,
    states: u64,
    role: String,
    name: String,
    interfaces: Vec<String>,
    children: i64,
    control: Option<Control>,
}

impl Seen {
    fn is(&self, state: State) -> bool {
        self.states >> state as u64 & 1 == 1
    }

    /// On screen. Nemo's icons claim no state at all; they count while their view is there.
    fn is_shown(&self) -> bool {
        self.states == 0 || self.is(State::Showing)
    }

    fn has(&self, interface: &str) -> bool {
        self.interfaces.iter().any(|i| i == interface)
    }
}

struct App {
    name: String,
    pid: i64,
    root: Node,
}

/// One look at the apps on the bus.
struct Desk {
    bus: Bus,
    /// Every app that answers, --app or not.
    apps: Vec<App>,
    alive: HashSet<i64>,
    /// Apps that did not answer.
    silent: Vec<(i64, String)>,
    /// Something was left out: too many controls, or too slow an app.
    cut: bool,
    /// The windows the last `controls` saw: title, in front.
    windows: Vec<(String, bool)>,
    until: f64,
}

fn number_text(n: f64) -> String {
    format!("{}", (n * 1e6).round() / 1e6)
}

impl Desk {
    fn open(address: &str) -> Result<Desk> {
        let mut d = Desk { bus: Bus::connect(address)?, apps: vec![], alive: HashSet::new(), silent: vec![], cut: false, windows: vec![], until: 0.0 };
        d.find_apps()?;
        Ok(d)
    }

    fn ask(&mut self, calls: &[Call]) -> Result<Vec<Reply>> {
        self.bus.call_all(calls, PATIENCE)
    }

    /// ask(), with an error in place of each None. Asked for an interface an object lacks, GTK
    /// logs a critical warning, which ends an app run with G_DEBUG=fatal-criticals.
    fn ask_some(&mut self, calls: Vec<Option<Call>>) -> Result<Vec<Reply>> {
        let there: Vec<bool> = calls.iter().map(Option::is_some).collect();
        let mut replies = self.ask(&calls.into_iter().flatten().collect::<Vec<_>>())?.into_iter();
        Ok(there.into_iter().map(|there| if there { replies.next() } else { None }.unwrap_or(Reply::Error("not asked".into()))).collect())
    }

    fn find_apps(&mut self) -> Result<()> {
        (self.apps, self.silent) = (vec![], vec![]);
        self.alive.clear();
        let registry = Node { bus: "org.a11y.atspi.Registry".into(), path: "/org/a11y/atspi/accessible/root".into() };
        let roots = self.bus.call(registry.call(ACCESSIBLE, "GetChildren", vec![]), 3.0)?.value().unwrap_or_default();
        let roots: Vec<Node> = roots.as_array().into_iter().flatten().filter_map(Node::read).collect();
        let daemon = Node { bus: "org.freedesktop.DBus".into(), path: "/org/freedesktop/DBus".into() };
        let pids: Vec<Call> = roots.iter().map(|r| daemon.call("org.freedesktop.DBus", "GetConnectionUnixProcessID", vec![Arg::S(r.bus.clone())])).collect();
        let pids = self.ask(&pids)?;
        let names: Vec<Call> = roots.iter().map(|r| r.get(ACCESSIBLE, "Name")).collect();
        let names = self.ask(&names)?;
        for ((root, pid), name) in roots.into_iter().zip(pids).zip(names) {
            let Some(pid) = pid.value().and_then(|p| p.as_i64()) else { continue }; // it just quit
            self.alive.insert(pid);
            match name {
                Reply::Silence => self.silent.push((pid, format!("app {pid}"))),
                name => {
                    let name = name.value().and_then(|n| n.as_str().map(str::to_owned)).filter(|n| !n.is_empty()).unwrap_or_else(|| "app".into());
                    self.apps.push(App { name, pid, root });
                }
            }
        }
        Ok(())
    }

    /// Everything on screen of one app, parents before children, in the app's own order. With
    /// CONTROLS also what can be used. An app that stops answering is noted as silent.
    fn walk(&mut self, app: &App, controls: bool, depth: usize, hidden: bool, limit: usize) -> Result<Vec<Seen>> {
        let mut all: Vec<Seen> = Vec::new();
        let mut level = vec![(app.root.clone(), usize::MAX)];
        for at in 0..=depth.min(MAX_DEPTH) {
            if level.is_empty() {
                break;
            }
            if controls && monotonic() > self.until {
                self.cut = true;
                break;
            }
            if all.len() + level.len() > limit {
                self.cut = true;
                level.truncate(limit - all.len());
            }
            const ASKED: usize = 5;
            let calls: Vec<Call> = level
                .iter()
                .flat_map(|(n, _)| {
                    [n.call(ACCESSIBLE, "GetState", vec![]), n.call(ACCESSIBLE, "GetRole", vec![]), n.get(ACCESSIBLE, "Name"),
                     n.call(ACCESSIBLE, "GetInterfaces", vec![]), n.get(ACCESSIBLE, "ChildCount")]
                })
                .collect();
            let mut replies = self.ask(&calls)?.into_iter();
            let first = all.len();
            for (node, parent) in std::mem::take(&mut level) {
                let got: Vec<Reply> = replies.by_ref().take(ASKED).collect();
                if got.iter().any(|r| *r == Reply::Silence) {
                    self.silent.push((app.pid, app.name.clone()));
                    return Ok(all);
                }
                let mut got = got.into_iter().map(Reply::value);
                let mut next = || got.next().flatten();
                let Some(states) = next() else { continue }; // it went away while being read
                let states = states[0].as_u64().unwrap_or(0) | states[1].as_u64().unwrap_or(0) << 32;
                let role = next().and_then(|r| r.as_u64()).unwrap_or(0) as usize;
                let name = next().and_then(|n| n.as_str().map(str::to_owned)).unwrap_or_default();
                let interfaces = next().map(|i| i.as_array().into_iter().flatten().filter_map(|i| Some(i.as_str()?.to_owned())).collect()).unwrap_or_default();
                let children = next().and_then(|c| c.as_i64()).unwrap_or(0);
                let role = ROLES.get(role).unwrap_or(&"unknown").to_string();
                let seen = Seen { node, parent, states, role, name, interfaces, children, control: None };
                if hidden || at < 2 || seen.is_shown() {
                    all.push(seen);
                }
            }
            if controls {
                self.drop_flat(&mut all, first)?;
            }
            if controls && at > 0 && !self.controls_of(app, &mut all[first..])? {
                return Ok(all);
            }
            if at < depth.min(MAX_DEPTH) {
                match self.children_of(&all[first..], first)? {
                    Some(next) => level = next,
                    None => {
                        self.silent.push((app.pid, app.name.clone()));
                        return Ok(all);
                    }
                }
            }
        }
        // Found level by level; told in the order of the tree.
        let mut below: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, s) in all.iter().enumerate() {
            below.entry(s.parent).or_default().push(i);
        }
        let (mut order, mut todo) = (vec![0; all.len()], vec![usize::MAX]);
        let mut next = 0;
        while let Some(i) = todo.pop() {
            if i != usize::MAX {
                order[i] = next;
                next += 1;
            }
            todo.extend(below.get(&i).into_iter().flatten().rev());
        }
        let mut told: Vec<(usize, Seen)> = all.into_iter().enumerate().map(|(i, s)| (order[i], s)).collect();
        told.sort_by_key(|(at, _)| *at);
        // Parents move too: say where they are now.
        Ok(told.into_iter().map(|(_, mut s)| {
            s.parent = order.get(s.parent).copied().unwrap_or(usize::MAX);
            s
        }).collect())
    }

    /// Leave out menu bars with no height. LibreOffice keeps a second, empty one with the same menus.
    fn drop_flat(&mut self, all: &mut Vec<Seen>, first: usize) -> Result<()> {
        let bars: Vec<usize> = (first..all.len()).filter(|&i| all[i].role == "menu bar" && all[i].has(COMPONENT)).collect();
        let calls: Vec<Call> = bars.iter().map(|&i| all[i].node.call(COMPONENT, "GetExtents", vec![Arg::U(1)])).collect();
        for (reply, i) in self.ask(&calls)?.into_iter().zip(bars).rev() {
            if reply.value().is_some_and(|at| at[3] == 0) {
                all.remove(i);
            }
        }
        Ok(())
    }

    /// The children of these, each with its parent's index (FIRST is that of the first). None
    /// when the app fell silent.
    fn children_of(&mut self, seen: &[Seen], first: usize) -> Result<Option<Vec<(Node, usize)>>> {
        let (mut calls, mut of) = (Vec::new(), Vec::new());
        for (i, s) in seen.iter().enumerate() {
            // A spreadsheet has millions: never ask such a one for all of them.
            let whole = s.children <= MAX_CHILDREN;
            let count = if s.children <= 0 { 0 } else if whole { 1 } else { MAX_CHILDREN };
            for n in 0..count {
                calls.push(if whole { s.node.call(ACCESSIBLE, "GetChildren", vec![]) } else { s.node.call(ACCESSIBLE, "GetChildAtIndex", vec![Arg::I(n as i32)]) });
                of.push((first + i, whole));
            }
        }
        let mut out = Vec::new();
        for (reply, (parent, whole)) in self.ask(&calls)?.into_iter().zip(of) {
            if reply == Reply::Silence {
                return Ok(None);
            }
            let Some(got) = reply.value() else { continue };
            let nodes = if whole { got.as_array().into_iter().flatten().filter_map(Node::read).collect() } else { Vec::from_iter(Node::read(&got)) };
            out.extend(nodes.into_iter().map(|n| (n, parent)));
        }
        Ok(Some(out))
    }

    /// Fill in what an agent can use each of these for. False when the app fell silent.
    fn controls_of(&mut self, app: &App, seen: &mut [Seen]) -> Result<bool> {
        let kind = |s: &Seen| {
            let number = s.has(VALUE) && matches!(s.role.as_str(), "spin button" | "slider");
            (s.is(State::Editable), number, s.has(ACTION) || CHECKS.contains(&s.role.as_str()))
        };
        let usable: Vec<usize> = (0..seen.len()).filter(|&i| matches!(kind(&seen[i]), (true, ..) | (_, true, _) | (.., true))).collect();
        let mut asked = Vec::new();
        for &i in &usable {
            let s = &seen[i];
            let ask = |interface, property| s.has(interface).then(|| s.node.get(interface, property));
            asked.extend([ask(ACTION, "NActions"), ask(VALUE, "CurrentValue"), ask(TEXT, "CharacterCount"), Some(s.node.get(ACCESSIBLE, "Description"))]);
        }
        let mut first = self.ask_some(asked)?.into_iter();
        let (mut calls, mut plan, mut unnamed) = (Vec::new(), Vec::new(), Vec::new());
        for &i in &usable {
            let got: Vec<Reply> = first.by_ref().take(4).collect();
            if got.iter().any(|r| *r == Reply::Silence) {
                self.silent.push((app.pid, app.name.clone()));
                return Ok(false);
            }
            let got: Vec<Value> = got.into_iter().map(|r| r.value().unwrap_or_default()).collect();
            let s = &seen[i];
            let (editable, number, acts) = kind(s);
            let actions = if acts { got[0].as_i64().unwrap_or(0).clamp(0, 50) } else { 0 };
            if !editable && !number && actions == 0 && !CHECKS.contains(&s.role.as_str()) {
                continue;
            }
            calls.extend((0..actions).map(|a| s.node.call(ACTION, "GetName", vec![Arg::I(a as i32)])));
            let reads = editable && !number && s.has(TEXT) && s.role != "password text";
            if reads {
                calls.push(s.node.call(TEXT, "GetText", vec![Arg::I(0), Arg::I(got[2].as_i64().unwrap_or(0).min(200) as i32)]));
            }
            let description = got[3].as_str().unwrap_or_default().to_owned();
            if (s.name.is_empty() && description.is_empty()) || s.role == "combo box" {
                unnamed.push(i);
            }
            plan.push((i, actions as usize, number.then(|| got[1].as_f64()).flatten(), reads, description));
        }
        let mut labels = self.labels(seen, &unnamed)?;
        let combos: Vec<usize> = plan.iter().map(|p| p.0).filter(|&i| seen[i].role == "combo box" && seen[i].has(SELECTION)).collect();
        let mut chosen = self.chosen(seen, &combos)?;
        let mut more = self.ask(&calls)?.into_iter().map(|r| r.value().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default());
        for (i, actions, number, reads, description) in plan {
            let actions: Vec<String> = more.by_ref().take(actions).collect();
            let text = if reads { more.next() } else { None };
            if !actions.is_empty() && !reads && number.is_none() && actions.iter().all(|a| ALWAYS.iter().any(|x| a.starts_with(x))) {
                continue;
            }
            let s = &seen[i];
            let on = CHECKS.contains(&s.role.as_str()) && (s.is(State::Checked) || s.is(State::Pressed));
            let mut states = vec![];
            for (state, holds) in [("focused", s.is(State::Focused)), ("disabled", s.states != 0 && !s.is(State::Sensitive)), ("on", on), ("selected", s.is(State::Selected)),
                                   ("editable", s.is(State::Editable)), ("secret", s.role == "password text")] {
                states.extend(holds.then_some(state));
            }
            let label = labels.remove(&i).unwrap_or_default();
            let value = number.map(number_text).or(text).or(chosen.remove(&i));
            // GTK 3 calls a drop-down by what is chosen in it.
            let own = if value.as_ref() == Some(&s.name) && !label.is_empty() { &label } else { &s.name };
            let name = squeeze([own, &description, &label].into_iter().find(|n| !n.is_empty()).unwrap_or(&label));
            let chooses = combos.contains(&i);
            let id = (app.pid, s.node.clone());
            seen[i].control = Some(Control { id, app: app.name.clone(), window: Default::default(), role: seen[i].role.clone(), name, value, states, actions, chooses });
        }
        Ok(true)
    }

    /// What is chosen in these drop-downs.
    fn chosen(&mut self, seen: &[Seen], combos: &[usize]) -> Result<HashMap<usize, String>> {
        let calls: Vec<Call> = combos.iter().map(|&i| seen[i].node.call(SELECTION, "GetSelectedChild", vec![Arg::I(0)])).collect();
        let items: Vec<(usize, Node)> = self.ask(&calls)?.into_iter().zip(combos).filter_map(|(r, &i)| Some((i, Node::read(&r.value()?)?))).collect();
        let names = self.ask(&items.iter().map(|(_, n)| n.get(ACCESSIBLE, "Name")).collect::<Vec<_>>())?;
        Ok(items.iter().zip(names).map(|((i, _), r)| (*i, r.value().and_then(|n| n.as_str().map(squeeze)).unwrap_or_default())).collect())
    }

    /// The choices of a drop-down, in order.
    fn choices(&mut self, c: &Control) -> Result<Vec<String>> {
        let app = App { name: c.app.clone(), pid: c.id.0, root: c.id.1.clone() };
        let below = self.walk(&app, false, 3, true, MAX_NODES)?;
        Ok(below.iter().filter(|s| matches!(s.role.as_str(), "menu item" | "check menu item" | "list item" | "table cell")).map(|s| squeeze(&s.name)).collect())
    }

    /// The text of the labels that belong to these, for the ones without a name of their own: most
    /// entries in a GTK dialog.
    fn labels(&mut self, seen: &[Seen], unnamed: &[usize]) -> Result<HashMap<usize, String>> {
        const LABELLED_BY: u64 = 2;
        let calls: Vec<Call> = unnamed.iter().map(|&i| seen[i].node.call(ACCESSIBLE, "GetRelationSet", vec![])).collect();
        let (mut names, mut of) = (Vec::new(), Vec::new());
        for (reply, &i) in self.ask(&calls)?.into_iter().zip(unnamed) {
            let relations = reply.value().unwrap_or_default();
            let by = relations.as_array().into_iter().flatten().find(|r| r[0] == LABELLED_BY);
            if let Some(label) = by.and_then(|r| Node::read(&r[1][0])) {
                names.push(label.get(ACCESSIBLE, "Name"));
                of.push(i);
            }
        }
        let names = self.ask(&names)?.into_iter().map(|r| r.value().and_then(|n| n.as_str().map(str::to_owned)).unwrap_or_default());
        Ok(of.into_iter().zip(names).collect())
    }

    /// What can be used in every app, or in those whose name contains APP. The window in front
    /// comes first.
    fn controls(&mut self, app: Option<&str>) -> Result<Vec<Control>> {
        let mut found = Vec::new();
        (self.cut, self.until) = (false, monotonic() + 10.0);
        self.windows.clear();
        let mut left = MAX_NODES;
        for a in std::mem::take(&mut self.apps) {
            if app.is_none_or(|want| a.name.to_lowercase().contains(&want.to_lowercase())) && left > 0 {
                let seen = self.walk(&a, true, MAX_DEPTH, false, left)?;
                left -= seen.len();
                let mut window: Vec<usize> = Vec::with_capacity(seen.len()); // of each: the child of the app it is under
                for (i, s) in seen.iter().enumerate() {
                    window.push(match s.parent {
                        usize::MAX | 0 => i,
                        parent => window[parent],
                    });
                }
                self.windows.extend(seen.iter().filter(|s| s.parent == 0).map(|s| (squeeze(&s.name), s.is(State::Active))));
                let windows: Vec<(String, bool)> = window.iter().map(|&w| (squeeze(&seen[w].name), seen[w].is(State::Active))).collect();
                let mut here = Vec::new();
                for (mut s, window) in seen.into_iter().zip(windows) {
                    here.extend(s.control.take().map(|c| Control { window, ..c }));
                }
                here.sort_by_key(|c: &Control| !c.window.1);
                let front = here.first().is_some_and(|c| c.window.1);
                found.splice(if front { 0..0 } else { found.len()..found.len() }, here);
            }
            self.apps.push(a);
        }
        Ok(found)
    }

    /// Send a call that changes something, over the app's own socket if it has one. A GTK app
    /// whose handler opens a dialog is deaf to the connection the call came on until the dialog is
    /// closed: on the bus that is everybody's.
    fn act(&mut self, c: &Control, call: Call) -> Result<Reply> {
        let root = Node { path: "/org/a11y/atspi/accessible/root".into(), ..c.id.1.clone() };
        let address = self.bus.call(root.call(APPLICATION, "GetApplicationBusAddress", vec![]), PATIENCE)?;
        let mut peer = address.value().and_then(|a| Bus::peer(a.as_str()?).ok());
        peer.as_mut().unwrap_or(&mut self.bus).call(call, PATIENCE)
    }

    /// One control as it is now.
    fn again(&mut self, c: &Control) -> Result<Option<Control>> {
        let app = App { name: c.app.clone(), pid: c.id.0, root: c.id.1.clone() };
        let mut seen = self.walk(&app, false, 0, true, 1)?;
        self.controls_of(&app, &mut seen)?;
        Ok(seen.pop().and_then(|s| s.control))
    }
}

/// controls.json: the last number given and what each stands for.
struct Numbers<'a> {
    file: &'a Path,
    last: u64,
    refs: Vec<(u64, Id, String, String)>, // number, control, role and name when last shown
}

impl Numbers<'_> {
    fn load(file: &Path) -> Numbers<'_> {
        let v = read_json(file).unwrap_or_default();
        let read = |(n, r): (&String, &Value)| {
            let id = (r[0][0].as_i64()?, Node { bus: r[0][1].as_str()?.into(), path: r[0][2].as_str()?.into() });
            Some((n.parse().ok()?, id, r[1].as_str()?.to_owned(), r[2].as_str()?.to_owned()))
        };
        Numbers { file, last: v["last"].as_u64().unwrap_or(0), refs: v["refs"].as_object().into_iter().flatten().filter_map(read).collect() }
    }

    /// The number of each, which stays its own; remembers what it is called now. Only for
    /// controls that are printed: a number is refused once its control is not what was shown.
    fn give(&mut self, shown: &[&Control], alive: &HashSet<i64>) -> Result<Vec<String>> {
        self.refs.retain(|(_, id, ..)| alive.contains(&id.0));
        let mut out = Vec::new();
        for c in shown {
            let n = match self.refs.iter_mut().find(|r| r.1 == c.id) {
                Some(known) => {
                    (known.2, known.3) = (c.role.clone(), c.name.clone());
                    known.0
                }
                None => {
                    self.last += 1;
                    self.refs.push((self.last, c.id.clone(), c.role.clone(), c.name.clone()));
                    self.last
                }
            };
            out.push(n.to_string());
        }
        let refs: serde_json::Map<String, Value> =
            self.refs.iter().map(|(n, (pid, node), role, name)| (n.to_string(), json!([[pid, node.bus, node.path], role, name]))).collect();
        write_json(self.file, &json!({"last": self.last, "refs": refs}))?;
        Ok(out)
    }
}

/// One `controls`, `press` or `fill`.
struct Session<'a> {
    desk: Desk,
    numbers: Numbers<'a>,
    app: Option<&'a str>,
    confirmed: bool,
    out: String,
}

/// `controls`, `press` and `fill` on the bus at ADDRESS: what to print and the exit code. ROOT is
/// the session's runtime dir.
/// FRONT is the app id and title of the window in front.
pub fn command(address: &str, root: &Path, front: Option<(String, String)>, name: &str, p: &Parsed) -> Result<(String, i32)> {
    let file = root.join("controls.json");
    let (app, confirmed) = (p.value("--app"), p.flag("--confirmed"));
    let mut s = Session { desk: Desk::open(address)?, numbers: Numbers::load(&file), app, confirmed, out: String::new() };
    let found = s.desk.controls(app)?;
    let done = match name {
        "press" => s.pick(&p.rest[0], &found, |c| !c.actions.is_empty()).and_then(|c| s.press(&c, p.value("--action"))).and_then(|()| s.report(&found)),
        "fill" => s.fill_all(&p.rest, &found),
        _ => {
            // An app that shows no controls would go unnoticed behind the ones that do.
            let mute = front.filter(|(_, title)| app.is_none() && !s.desk.windows.iter().any(|w| w.1 || w.0 == squeeze(title)));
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

impl Session<'_> {
    fn say(&mut self, line: impl AsRef<str>) {
        self.out.push_str(line.as_ref());
        self.out.push('\n');
    }

    fn show(&mut self, found: &[Control], find: Option<&str>, all: bool) -> Result<()> {
        let find_ = find.unwrap_or_default().to_lowercase();
        let wanted: Vec<&Control> = found
            .iter()
            .filter(|c| all || ((!c.name.is_empty() || c.is("editable")) && !c.is("disabled")))
            .filter(|c| c.name.to_lowercase().contains(&find_))
            .collect();
        let shown = &wanted[..if all { wanted.len() } else { wanted.len().min(LIMIT) }];
        let numbers = self.numbers.give(shown, &self.desk.alive)?;
        let mut last = None;
        for (n, c) in numbers.iter().zip(shown) {
            if last != Some((c.id.0, &c.window)) {
                last = Some((c.id.0, &c.window));
                let several = wanted.iter().any(|w| w.id.0 == c.id.0 && w.window != c.window);
                self.say(if several { format!("{} {}:", c.app, quote(&c.window.0)) } else { format!("{}:", c.app) });
            }
            self.say(c.line(n));
        }
        for (_, app) in self.desk.silent.clone() {
            self.say(format!("{app} does not answer"));
        }
        if shown.is_empty() && self.desk.silent.is_empty() {
            self.say(match find {
                Some(text) => format!("no controls matching {}", quote(text)),
                None if !found.is_empty() => format!("only {} without a name or disabled: --all", found.len()),
                None => "no controls; the app may not support accessibility: use look".into(),
            });
        }
        if shown.len() < wanted.len() || self.desk.cut {
            self.say(format!("… {} more: --find TEXT, --app NAME or --all", wanted.len() - shown.len()));
        }
        Ok(())
    }

    /// The control a number or a name means. Of several with the name, those that fit the command.
    fn pick(&mut self, what: &str, found: &[Control], fits: fn(&Control) -> bool) -> Result<Control> {
        if let Ok(n) = what.parse::<u64>() {
            let Some((_, id, role, name)) = self.numbers.refs.iter().find(|r| r.0 == n) else { return stop(3, format!("no control {n}; run controls")) };
            let was = format!("{role} {}", quote(name));
            return match found.iter().find(|c| c.id == *id) {
                None => stop(3, format!("{n} was {was}, which is gone or moved; run controls again")),
                Some(c) if (&c.role, &c.name) != (role, name) => stop(3, format!("{n} was {was} and is now {}; run controls again", c.label())),
                Some(c) => Ok(c.clone()),
            };
        }
        let fold = |s: &str| s.trim_end_matches(':').to_lowercase();
        let mut some: Vec<&Control> = found.iter().filter(|c| fold(&c.name) == fold(what)).collect();
        if some.is_empty() {
            some = found.iter().filter(|c| c.name.to_lowercase().contains(&what.to_lowercase())).collect();
        }
        let enabled: Vec<&Control> = some.iter().copied().filter(|c| !c.is("disabled")).collect();
        let mut usable = if enabled.is_empty() { some } else { enabled };
        if usable.iter().any(|c| fits(c)) {
            usable.retain(|c| fits(c));
        }
        // Save in the dialog, not the Save in the tool bar behind it.
        if usable.iter().filter(|c| c.window.1).count() == 1 {
            usable.retain(|c| c.window.1);
        }
        match usable.as_slice() {
            [] => stop(3, format!("no control named {}; run controls", quote(what))),
            [one] => Ok((*one).clone()),
            many => {
                let shown = &many[..many.len().min(12)];
                let numbers = self.numbers.give(shown, &self.desk.alive)?;
                let rows: Vec<String> = numbers.iter().zip(shown).map(|(n, c)| format!("  {} in {}", c.line(n), c.app)).collect();
                let more = if many.len() > 12 { format!("\n… {} more: controls --find TEXT", many.len() - 12) } else { String::new() };
                stop(3, format!("{} controls match {}; use a number:\n{}{more}", many.len(), quote(what), rows.join("\n")))
            }
        }
    }

    fn guard(&self, c: &Control) -> Result<()> {
        if !self.confirmed && (risky(&c.name) || has_word(&c.name, LOSES)) {
            return stop(
                4,
                format!(
                    "{} may lose data, and files here are the real ones. Tell the person what would be lost; repeat with --confirmed only after they agree.",
                    c.label()
                ),
            );
        }
        if c.is("disabled") {
            return stop(3, format!("{} is disabled", c.label()));
        }
        Ok(())
    }

    fn press(&mut self, c: &Control, action: Option<&str>) -> Result<()> {
        self.guard(c)?;
        // Qt says Press where GTK says press.
        let named = |want: &str| c.actions.iter().position(|a| a.eq_ignore_ascii_case(want));
        let found = match action {
            Some(action) => named(action),
            None => USUAL.iter().find_map(|u| named(u)),
        };
        let Some(i) = found else {
            let others: Vec<&str> = c.actions.iter().map(String::as_str).filter(|a| !a.eq_ignore_ascii_case("set focus")).collect();
            if action.is_some() || !others.is_empty() {
                return stop(3, format!("{} can {}; choose with --action", c.label(), if others.is_empty() { "do nothing".into() } else { others.join(", ") }));
            }
            // A GTK 4 check box or a Qt drop-down: a person could use it, but it offers nothing here.
            let focused = self.desk.act(c, c.id.1.call(COMPONENT, "GrabFocus", vec![]))?.value() == Some(Value::Bool(true));
            return stop(3, if focused {
                format!("{} only takes the focus, and has it now: `key space` or `key Down` uses it", c.label())
            } else {
                format!("{} offers nothing to press: click it on the screen (click --text '{}')", c.label(), c.name)
            });
        };
        let action = c.actions[i].to_lowercase();
        match self.desk.act(c, c.id.1.call(ACTION, "DoAction", vec![Arg::I(i as i32)]))? {
            Reply::Silence => {
                self.say(format!("{action} {}: no answer from the app. It may have happened: look before repeating it", c.label()));
            }
            Reply::Ok(Value::Bool(false)) | Reply::Error(_) => return stop(1, format!("{} refused {action}", c.label())),
            Reply::Ok(_) => self.say(format!("{action} {}", c.label())),
        }
        Ok(())
    }

    /// What a press changed: the controls that are new, different or gone.
    fn report(&mut self, before: &[Control]) -> Result<()> {
        let was: HashMap<&Id, &Control> = before.iter().map(|c| (&c.id, c)).collect();
        let until = monotonic() + 0.6;
        loop {
            sleep(0.05);
            self.desk.find_apps()?;
            let now = self.desk.controls(self.app)?;
            // A hung app can't say its name either.
            if let Some(c) = before.iter().find(|c| self.desk.silent.iter().any(|(pid, _)| *pid == c.id.0)) {
                self.say(format!("{} does not answer; look shows its window", c.app));
                return Ok(());
            }
            let there: HashSet<&Id> = now.iter().map(|c| &c.id).collect();
            let fresh: Vec<&Control> = now.iter().filter(|c| was.get(&c.id).is_none_or(|w| w.looks() != c.looks())).collect();
            let gone: Vec<&Control> = before.iter().filter(|c| !there.contains(&c.id)).collect();
            if fresh.is_empty() && gone.is_empty() && monotonic() < until {
                continue;
            }
            let named: Vec<&Control> = fresh.into_iter().filter(|c| !c.name.is_empty() || c.value.as_ref().is_some_and(|v| !v.is_empty())).collect();
            let gone: Vec<&Control> = gone.into_iter().filter(|c| !c.name.is_empty()).collect();
            let total = named.len() + gone.len();
            let shown = &named[..named.len().min(25)];
            for (n, c) in self.numbers.give(shown, &self.desk.alive)?.iter().zip(shown) {
                self.say(format!("{} {}", if was.contains_key(&c.id) { "~" } else { "+" }, c.line(n)));
            }
            for c in gone.iter().take(25 - shown.len()) {
                self.say(format!("- {}", c.label()));
            }
            if total == 0 {
                self.say("no control changed (look shows the rest of the window)");
            } else if total > 25 {
                self.say(format!("… {} more changes", total - 25));
            }
            return Ok(());
        }
    }

    fn fill_all(&mut self, words: &[String], found: &[Control]) -> Result<()> {
        let mut todo = Vec::new();
        for word in words {
            let Some((name, value)) = word.split_once('=').filter(|(name, _)| !name.is_empty()) else { return stop(2, "fill takes NAME=VALUE …") };
            todo.push((self.pick(name, found, Control::takes_a_value)?, value)); // all found before any is changed
        }
        todo.iter().try_for_each(|(c, value)| self.fill(c, value))
    }

    fn fill(&mut self, c: &Control, value: &str) -> Result<()> {
        if c.is("secret") {
            return stop(4, format!("{} takes a secret; never fill one", c.label()));
        }
        self.guard(c)?;
        let mut want = value.to_owned();
        let check = CHECKS.contains(&c.role.as_str());
        if check {
            let Some(on) = on_off(value) else {
                // GTK 4's drop-down is one, and it does not say what is in its list.
                let list = if c.role == "toggle button" { "; if it opens a list, press it and choose with click --text" } else { "" };
                return stop(2, format!("{} takes on or off{list}", c.label()));
            };
            want = if on { "on" } else { "off" }.into();
            if c.is("on") != on {
                self.press(c, None)?;
            }
        } else if matches!(c.role.as_str(), "spin button" | "slider") {
            let Some(n) = value.trim().parse::<f64>().ok().filter(|n| n.is_finite()) else { return stop(2, format!("{} takes a number", c.label())) };
            want = number_text(n);
            let set = vec![Arg::S(VALUE.into()), Arg::S("CurrentValue".into()), Arg::Double(n)];
            self.desk.act(c, c.id.1.call(PROPERTIES, "Set", set))?;
        } else if c.chooses {
            let choices = self.desk.choices(c)?;
            let has = |test: &dyn Fn(&str) -> bool| (0..choices.len()).filter(|&i| test(&choices[i].to_lowercase())).collect::<Vec<_>>();
            let value = value.to_lowercase();
            let exact = has(&|x| x == value);
            let [i] = (if exact.is_empty() { has(&|x| x.contains(&value)) } else { exact })[..] else {
                return stop(3, format!("{} takes one of: {}", c.label(), cut(&choices.join(", "), 400)));
            };
            want = choices[i].clone();
            self.desk.act(c, c.id.1.call(SELECTION, "SelectChild", vec![Arg::I(i as i32)]))?;
        } else if c.is("editable") {
            self.desk.act(c, c.id.1.call(EDITABLE, "SetTextContents", vec![Arg::S(want.clone())]))?;
        } else {
            return stop(3, format!("{} is not a field", c.label()));
        }
        let until = monotonic() + 1.0;
        loop {
            let now = self.desk.again(c)?;
            let got = match now {
                Some(now) if check => Some(if now.is("on") { "on" } else { "off" }.to_owned()),
                Some(now) if now.is("editable") && !matches!(c.role.as_str(), "spin button" | "slider") => self.whole_text(&c.id.1)?,
                Some(now) => now.value,
                None => None,
            };
            if got.as_deref() == Some(&want) {
                self.say(format!("{} = {}", if c.name.is_empty() { &c.role } else { &c.name }, quote(&want)));
                return Ok(());
            }
            if monotonic() > until {
                let got = got.map(|g| format!("holds {}", quote(&g))).unwrap_or_else(|| "can't be read back".into());
                return stop(1, format!("{} {got}, not {}", c.label(), quote(&want)));
            }
            sleep(0.03);
        }
    }

    fn whole_text(&mut self, node: &Node) -> Result<Option<String>> {
        let Some(count) = self.desk.bus.call(node.get(TEXT, "CharacterCount"), PATIENCE)?.value().and_then(|n| n.as_i64()) else { return Ok(None) };
        let text = self.desk.bus.call(node.call(TEXT, "GetText", vec![Arg::I(0), Arg::I(count as i32)]), PATIENCE)?;
        Ok(text.value().and_then(|t| t.as_str().map(str::to_owned)))
    }
}

/// `a11y`: the raw tree as JSON, down to DEPTH (0: only the apps).
pub fn tree(address: &str, depth: usize) -> Result<Value> {
    const MOST: usize = 300;
    let mut desk = Desk::open(address)?;
    let mut nodes: Vec<Value> = Vec::new();
    let deaf = std::mem::take(&mut desk.silent);
    for (a, app) in std::mem::take(&mut desk.apps).iter().enumerate() {
        let mut seen = desk.walk(app, false, depth, true, MAX_NODES)?;
        seen.truncate(MOST - nodes.len());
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
    Ok(json!({"bus": address, "nodes": nodes}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(name: &str, n: u8) -> Control {
        let id = (7, Node { bus: ":1.5".into(), path: format!("/{n}") });
        Control { id, app: "app".into(), window: ("w".into(), true), role: "button".into(), name: name.into(), value: None, states: vec![], actions: vec!["click".into()], chooses: false }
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
        let desk = Desk { bus: Bus::deaf(), apps: vec![], alive: HashSet::new(), silent: vec![], cut: false, windows: vec![], until: 0.0 };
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
        assert!(has_word("Don't Save", LOSES) && has_word("Close without saving", LOSES) && !has_word("Information", LOSES));
    }
}
