//! What is on the accessibility bus: the apps, their windows and what can be used in them.

use super::*;

pub(super) const MAX_NODES: usize = 6000;
pub(super) const MAX_CHILDREN: i64 = 500;
pub(super) const MAX_DEPTH: usize = 60;
/// How long an app may say nothing before it counts as hung.
pub(super) const PATIENCE: f64 = 1.0;
/// What GTK 4 offers on every label, window and list row.
pub(super) const ALWAYS: &[&str] = &["clipboard.", "selection.", "link.", "menu.", "text.", "window.", "default.", "listitem.scroll-to"];

/// The names of AT-SPI's roles by number, as libatspi gives them.
pub(super) const ROLES: &[&str] = &[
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

pub(super) const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub(super) const APPLICATION: &str = "org.a11y.atspi.Application";
pub(super) const ACTION: &str = "org.a11y.atspi.Action";
pub(super) const VALUE: &str = "org.a11y.atspi.Value";
pub(super) const TEXT: &str = "org.a11y.atspi.Text";
pub(super) const EDITABLE: &str = "org.a11y.atspi.EditableText";
pub(super) const SELECTION: &str = "org.a11y.atspi.Selection";
pub(super) const COMPONENT: &str = "org.a11y.atspi.Component";
pub(super) const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// Bits of AT-SPI's state set.
#[derive(Clone, Copy)]
pub(super) enum State {
    Active = 1,
    Checked = 4,
    Editable = 7,
    Focused = 12,
    Pressed = 20,
    Selected = 23,
    Sensitive = 24,
    Showing = 25,
}

/// Where an app keeps an object: its name on the bus and the object's path.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Node {
    pub(super) bus: String,
    pub(super) path: String,
}

impl Node {
    pub(super) fn read(v: &Value) -> Option<Node> {
        let (bus, path) = (v[0].as_str()?, v[1].as_str()?);
        (!bus.is_empty() && !path.ends_with("/null")).then(|| Node { bus: bus.into(), path: path.into() })
    }

    pub(super) fn call(&self, interface: &'static str, member: &'static str, args: Vec<Arg>) -> Call {
        Call { to: self.bus.clone(), path: self.path.clone(), interface, member, args }
    }

    pub(super) fn get(&self, interface: &'static str, property: &str) -> Call {
        self.call(PROPERTIES, "Get", vec![Arg::S(interface.into()), Arg::S(property.into())])
    }
}

/// The app's own name for the object. Unlike its place in the tree it stays when siblings come
/// and go. An app that makes the object anew gets a new number; the old one is gone.
/// zq: a list that reuses one row object for another row keeps the number, which only a
/// changed name gives away; telling rows apart needs their text in refs.
pub(super) type Id = (i64, Node);

/// What a node is, as far as every command needs it.
pub(super) struct Seen {
    pub(super) node: Node,
    pub(super) parent: usize,
    pub(super) states: u64,
    pub(super) role: String,
    pub(super) name: String,
    pub(super) interfaces: Vec<String>,
    pub(super) children: i64,
    pub(super) control: Option<Control>,
}

impl Seen {
    pub(super) fn is(&self, state: State) -> bool {
        self.states >> state as u64 & 1 == 1
    }

    /// On screen. Nemo's icons claim no state at all; they count while their view is there.
    pub(super) fn is_shown(&self) -> bool {
        self.states == 0 || self.is(State::Showing)
    }

    pub(super) fn has(&self, interface: &str) -> bool {
        self.interfaces.iter().any(|i| i == interface)
    }
}

pub(super) struct App {
    pub(super) name: String,
    pub(super) pid: i64,
    pub(super) root: Node,
}

/// LibreOffice's combo box is a box around a field and a button, and only the button has the name.
pub(super) fn name_inner_fields(seen: &mut [Seen]) {
    let named: HashMap<usize, String> = seen
        .iter()
        .filter(|s| s.role == "combo box" && !s.has(SELECTION) && seen.get(s.parent).is_some_and(|p| p.role == "combo box"))
        .filter_map(|s| Some((s.parent, s.control.as_ref()?.name.clone())))
        .collect();
    for s in seen.iter_mut().filter(|s| s.is(State::Editable)) {
        if let (Some(c), Some(name)) = (&mut s.control, named.get(&s.parent))
            && c.name.is_empty()
        {
            c.name = name.clone();
        }
    }
}

/// One look at the apps on the bus.
pub(super) struct Desk {
    pub(super) bus: Bus,
    /// Every app that answers, --app or not.
    pub(super) apps: Vec<App>,
    pub(super) alive: HashSet<i64>,
    /// Apps that did not answer.
    pub(super) silent: Vec<(i64, String)>,
    /// Something was left out: too many controls, or too slow an app.
    pub(super) cut: bool,
    /// The windows the last `controls` saw.
    pub(super) windows: Vec<Rc<Window>>,
    pub(super) until: f64,
}

pub(super) fn number_text(n: f64) -> String {
    format!("{}", (n * 1e6).round() / 1e6)
}

impl Desk {
    pub(super) fn open(address: &str) -> Result<Desk> {
        let mut d = Desk { bus: Bus::connect(address)?, apps: vec![], alive: HashSet::new(), silent: vec![], cut: false, windows: vec![], until: 0.0 };
        d.find_apps()?;
        Ok(d)
    }

    pub(super) fn ask(&mut self, calls: &[Call]) -> Result<Vec<Reply>> {
        self.bus.call_all(calls, PATIENCE)
    }

    /// ask(), with an error in place of each None. Asked for an interface an object lacks, GTK
    /// logs a critical warning, which ends an app run with G_DEBUG=fatal-criticals.
    pub(super) fn ask_some(&mut self, calls: Vec<Option<Call>>) -> Result<Vec<Reply>> {
        let there: Vec<bool> = calls.iter().map(Option::is_some).collect();
        let mut replies = self.ask(&calls.into_iter().flatten().collect::<Vec<_>>())?.into_iter();
        Ok(there.into_iter().map(|there| if there { replies.next() } else { None }.unwrap_or(Reply::Error("not asked".into()))).collect())
    }

    pub(super) fn find_apps(&mut self) -> Result<()> {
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
    pub(super) fn walk(&mut self, app: &App, controls: bool, depth: usize, hidden: bool, limit: usize) -> Result<Vec<Seen>> {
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
    pub(super) fn drop_flat(&mut self, all: &mut Vec<Seen>, first: usize) -> Result<()> {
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
    pub(super) fn children_of(&mut self, seen: &[Seen], first: usize) -> Result<Option<Vec<(Node, usize)>>> {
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
    pub(super) fn controls_of(&mut self, app: &App, seen: &mut [Seen]) -> Result<bool> {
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
            if s.name.is_empty() || s.role == "combo box" {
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
            let name = squeeze([own, &label, &description].into_iter().find(|n| !n.is_empty()).unwrap_or(&label));
            let chooses = combos.contains(&i);
            let id = (app.pid, s.node.clone());
            seen[i].control = Some(Control { id, app: app.name.clone(), window: Default::default(), role: seen[i].role.clone(), name, value, states, actions, chooses });
        }
        Ok(true)
    }

    /// What is chosen in these drop-downs.
    pub(super) fn chosen(&mut self, seen: &[Seen], combos: &[usize]) -> Result<HashMap<usize, String>> {
        let calls: Vec<Call> = combos.iter().map(|&i| seen[i].node.call(SELECTION, "GetSelectedChild", vec![Arg::I(0)])).collect();
        let items: Vec<(usize, Node)> = self.ask(&calls)?.into_iter().zip(combos).filter_map(|(r, &i)| Some((i, Node::read(&r.value()?)?))).collect();
        let names = self.ask(&items.iter().map(|(_, n)| n.get(ACCESSIBLE, "Name")).collect::<Vec<_>>())?;
        Ok(items.iter().zip(names).map(|((i, _), r)| (*i, r.value().and_then(|n| n.as_str().map(squeeze)).unwrap_or_default())).collect())
    }

    /// The choices of a drop-down, in order.
    pub(super) fn choices(&mut self, c: &Control) -> Result<Vec<String>> {
        let app = App { name: c.app.clone(), pid: c.id.0, root: c.id.1.clone() };
        let below = self.walk(&app, false, 3, true, MAX_NODES)?;
        Ok(below.iter().filter(|s| matches!(s.role.as_str(), "menu item" | "check menu item" | "list item" | "table cell")).map(|s| squeeze(&s.name)).collect())
    }

    /// The text of the labels that belong to these, for the ones without a name of their own: most
    /// entries in a GTK dialog.
    pub(super) fn labels(&mut self, seen: &[Seen], unnamed: &[usize]) -> Result<HashMap<usize, String>> {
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
    pub(super) fn controls(&mut self, app: Option<&str>) -> Result<Vec<Control>> {
        let mut found = Vec::new();
        (self.cut, self.until) = (false, monotonic() + 10.0);
        self.windows.clear();
        let mut left = MAX_NODES;
        for a in std::mem::take(&mut self.apps) {
            if app.is_none_or(|want| a.name.to_lowercase().contains(&want.to_lowercase())) && left > 0 {
                let mut seen = self.walk(&a, true, MAX_DEPTH, false, left)?;
                left -= seen.len();
                name_inner_fields(&mut seen);
                let mut window: Vec<usize> = Vec::with_capacity(seen.len()); // of each: the child of the app it is under
                for (i, s) in seen.iter().enumerate() {
                    window.push(match s.parent {
                        usize::MAX | 0 => i,
                        parent => window[parent],
                    });
                }
                let windows: HashMap<usize, Rc<Window>> =
                    (0..seen.len()).filter(|&i| window[i] == i).map(|i| (i, Rc::new(Window::read(a.pid, &seen, &window, i)))).collect();
                self.windows.extend((0..seen.len()).filter(|&i| seen[i].parent == 0).map(|i| windows[&i].clone()));
                let mut here = Vec::new();
                for (mut s, w) in seen.into_iter().zip(window) {
                    here.extend(s.control.take().map(|c| Control { window: windows[&w].clone(), ..c }));
                }
                here.sort_by_key(|c: &Control| !c.window.front);
                let front = here.first().is_some_and(|c| c.window.front);
                found.splice(if front { 0..0 } else { found.len()..found.len() }, here);
            }
            self.apps.push(a);
        }
        Ok(found)
    }

    /// Send a call that changes something, over the app's own socket if it has one. A GTK app
    /// whose handler opens a dialog is deaf to the connection the call came on until the dialog is
    /// closed: on the bus that is everybody's.
    pub(super) fn act(&mut self, c: &Control, call: Call) -> Result<Reply> {
        let root = Node { path: "/org/a11y/atspi/accessible/root".into(), ..c.id.1.clone() };
        let address = self.bus.call(root.call(APPLICATION, "GetApplicationBusAddress", vec![]), PATIENCE)?;
        let mut peer = address.value().and_then(|a| Bus::peer(a.as_str()?).ok());
        peer.as_mut().unwrap_or(&mut self.bus).call(call, PATIENCE)
    }

    /// One control as it is now.
    pub(super) fn again(&mut self, c: &Control) -> Result<Option<Control>> {
        let app = App { name: c.app.clone(), pid: c.id.0, root: c.id.1.clone() };
        let mut seen = self.walk(&app, false, 0, true, 1)?;
        self.controls_of(&app, &mut seen)?;
        Ok(seen.pop().and_then(|s| s.control))
    }
}
