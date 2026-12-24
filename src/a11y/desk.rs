//! What is on the accessibility bus: the apps, their windows and what can be used in them.

use super::*;

pub(super) const MAX_NODES: usize = 6000;
pub(super) const MAX_CHILDREN: i64 = 500;
pub(super) const MAX_DEPTH: usize = 60;
/// How long an app may say nothing before it counts as hung.
pub(super) const PATIENCE: f64 = 1.0;
/// What GTK 4 offers on every label, window and list row.
pub(super) const ALWAYS: &[&str] = &["clipboard.", "selection.", "link.", "menu.", "text.", "window.", "default.", "listitem.scroll-to"];

/// What a click selects, whether or not it has an action.
pub(super) const ROWS: &[&str] = &["list item", "table row", "table cell", "tree item", "page tab", "icon"];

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
pub(super) const TABLE: &str = "org.a11y.atspi.Table";
pub(super) const COMPONENT: &str = "org.a11y.atspi.Component";
pub(super) const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// Bits of AT-SPI's state set.
#[derive(Clone, Copy)]
pub(super) enum State {
    Active = 1,
    Checked = 4,
    Editable = 7,
    Enabled = 8,
    Focused = 12,
    Modal = 16,
    Pressed = 20,
    Selected = 23,
    Sensitive = 24,
    Showing = 25,
    Visible = 30,
    ReadOnly = 43,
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
    /// Scrolled out of view.
    pub(super) away: bool,
}

impl Seen {
    pub(super) fn is(&self, state: State) -> bool {
        self.states >> state as u64 & 1 == 1
    }

    /// On screen. Nemo's icons claim no state at all; they count while their view is there.
    pub(super) fn is_shown(&self) -> bool {
        self.states == 0 || self.is(State::Showing)
    }

    /// Hidden, but perhaps only by scrolling: in a scrolled view, and not on a closed menu or another
    /// tab. Rows are left out: a long list would bury the rest.
    fn may_be_scrolled_away(&self, all: &[Seen]) -> bool {
        let closed = |role: &str| role.starts_with("menu") || matches!(role, "page tab" | "combo box" | "popup menu");
        if !self.is(State::Visible) || !self.has(COMPONENT) || ROWS.contains(&self.role.as_str()) || all.get(self.parent).is_none_or(|p| closed(&p.role)) {
            return false;
        }
        std::iter::successors(all.get(self.parent), |p| all.get(p.parent)).any(|p| matches!(p.role.as_str(), "scroll pane" | "viewport"))
    }

    /// Text that only says something.
    pub(super) fn is_text(&self) -> bool {
        matches!(self.role.as_str(), "label" | "static")
    }

    pub(super) fn has(&self, interface: &str) -> bool {
        self.interfaces.iter().any(|i| i == interface)
    }
}

pub(super) struct App {
    pub(super) name: String,
    pub(super) pid: i64,
    pub(super) root: Node,
    pub(super) chromium: bool,
}

impl App {
    pub(super) fn is(&self, name: &str) -> bool {
        self.name.to_lowercase().contains(&name.to_lowercase())
    }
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

/// Name what has no name by the text in it, say what selects a row, and set aside what only
/// repeats the control it is in or around.
fn name_by_content(seen: &mut [Seen]) {
    let mut inside: HashMap<usize, Vec<String>> = HashMap::new();
    let mut around: HashMap<(usize, String), String> = HashMap::new(); // a control's role, by what it is in and its name
    for i in 0..seen.len() {
        let text = plain_name(&seen[i].name);
        if text.is_empty() || !(seen[i].is_text() || seen[i].control.is_some()) {
            continue;
        }
        let mut up = seen[i].parent;
        while let Some(p) = seen.get(up) {
            if seen[i].control.as_ref().is_some_and(|c| !c.minor) {
                around.insert((up, text.clone()), seen[i].role.clone());
            }
            if p.control.is_some() {
                if seen[i].is_text() && p.control.as_ref().is_some_and(|c| c.name.is_empty()) {
                    let all = inside.entry(up).or_default();
                    if all.len() < 12 && !all.contains(&text) {
                        all.push(text.clone());
                    }
                }
                break;
            }
            up = p.parent;
        }
    }
    for i in 0..seen.len() {
        let parent = seen.get(seen[i].parent);
        let selects = parent.filter(|p| p.has(SELECTION) || p.has(TABLE)).map(|p| p.node.clone());
        let within = parent.and_then(|p| p.control.as_ref()).map(|c| c.name.clone());
        let s = &mut seen[i];
        let (row, role) = (ROWS.contains(&s.role.as_str()), s.role.clone());
        let Some(c) = &mut s.control else { continue };
        if row {
            c.selects = selects;
            c.minor |= c.selects.is_none() && c.actions.is_empty(); // only a click reaches it
        }
        if c.name.is_empty() && !c.is("editable") {
            c.name = cut(&inside.remove(&i).unwrap_or_default().join(" "), 200).to_owned();
        }
        if c.name.is_empty() || c.is("editable") {
            continue;
        }
        let inner = around.get(&(i, c.name.clone()));
        let wraps = inner.is_some_and(|inner| row || *inner == role);
        let block = matches!(role.as_str(), "heading" | "section" | "panel");
        c.minor |= wraps || (block && (within.as_ref() == Some(&c.name) || inner.is_some() || c.name.starts_with("Please press enter to go into child control")));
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
    /// And their labels.
    pub(super) texts: Vec<Text>,
    /// App id and title of the window that has the focus, as Reach tells them.
    pub(super) focus: Option<(String, String)>,
    pub(super) until: f64,
}

pub(super) fn number_text(n: f64) -> String {
    format!("{}", (n * 1e6).round() / 1e6)
}

impl Desk {
    pub(super) fn open(address: &str) -> Result<Desk> {
        let mut d = Desk { bus: Bus::connect(address)?, apps: vec![], alive: HashSet::new(), silent: vec![], cut: false, windows: vec![], texts: vec![], focus: None, until: 0.0 };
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
        let kits: Vec<Call> = roots.iter().map(|r| r.get(APPLICATION, "ToolkitName")).collect();
        let kits = self.ask(&kits)?;
        for (((root, pid), name), kit) in roots.into_iter().zip(pids).zip(names).zip(kits) {
            let Some(pid) = pid.value().and_then(|p| p.as_i64()) else { continue }; // it just quit
            self.alive.insert(pid);
            match name {
                Reply::Silence => self.silent.push((pid, format!("app {pid}"))),
                name => {
                    let name = name.value().and_then(|n| n.as_str().map(|n| tame(n, 60))).filter(|n| !n.is_empty()).unwrap_or_else(|| "app".into());
                    let chromium = kit.value().is_some_and(|k| k == "Chromium");
                    self.apps.push(App { name, pid, root, chromium });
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
            let mut away = Vec::new();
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
                let seen = Seen { node, parent, states, role, name, interfaces, children, control: None, away: false };
                // Of an open menu Chromium says only that the first item is on screen.
                if hidden || at == 0 || seen.is_shown() || (app.chromium && seen.is(State::Visible) && seen.role.contains("menu item")) {
                    all.push(seen);
                } else if controls && seen.may_be_scrolled_away(&all) {
                    away.push(all.len());
                    all.push(Seen { away: true, ..seen });
                }
            }
            if !away.is_empty() {
                self.drop_undrawn(&mut all, &away)?;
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

    /// Of these, leave out what never got a size: it isn't scrolled away but on a hidden page.
    pub(super) fn drop_undrawn(&mut self, all: &mut Vec<Seen>, away: &[usize]) -> Result<()> {
        let calls: Vec<Call> = away.iter().map(|&i| all[i].node.call(COMPONENT, "GetExtents", vec![Arg::U(1)])).collect();
        for (reply, &i) in self.ask(&calls)?.into_iter().zip(away).rev() {
            if !reply.value().is_some_and(|at| at[2].as_i64() > Some(1) && at[3].as_i64() > Some(1)) {
                all.remove(i);
            }
        }
        Ok(())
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
            if s.children <= 0 {
                continue;
            }
            // A spreadsheet has millions: never ask such a one for all of them.
            if s.children <= MAX_CHILDREN {
                calls.push(s.node.call(ACCESSIBLE, "GetChildren", vec![]));
                of.push((first + i, true));
                continue;
            }
            for n in self.in_view(s)? {
                calls.push(s.node.call(ACCESSIBLE, "GetChildAtIndex", vec![Arg::I(n as i32)]));
                of.push((first + i, false));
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

    /// Which of its many children are likely on screen: of a table, the cells from the one at its top left on.
    fn in_view(&mut self, s: &Seen) -> Result<Vec<i64>> {
        let start: Vec<i64> = (0..MAX_CHILDREN).collect();
        if !s.has(TABLE) || !s.has(COMPONENT) {
            return Ok(start);
        }
        let mut got = self.ask(&[s.node.get(TABLE, "NColumns"), s.node.call(COMPONENT, "GetExtents", vec![Arg::U(1)])])?.into_iter().map(|r| r.value().unwrap_or_default());
        let (Some(columns), Some(at)) = (got.next().and_then(|n| n.as_i64()).filter(|n| *n > 0), got.next()) else { return Ok(start) };
        let n = |i: usize| at[i].as_i64().unwrap_or(0) as i32;
        let mut cell = |y: i32| -> Result<i64> {
            let at = self.bus.call(s.node.call(COMPONENT, "GetAccessibleAtPoint", vec![Arg::I(n(0).saturating_add(4)), Arg::I(y), Arg::U(1)]), PATIENCE)?;
            let Some(cell) = at.value().and_then(|v| Node::read(&v)) else { return Ok(0) };
            Ok(self.bus.call(cell.call(ACCESSIBLE, "GetIndexInParent", vec![]), PATIENCE)?.value().and_then(|i| i.as_i64()).unwrap_or(0).max(0))
        };
        // At the top may be the headers, which don't say how far down it is.
        let (top, middle) = (cell(n(1).saturating_add(4))?, cell(n(1).saturating_add(n(3) / 2))?);
        let wide = columns.min(25);
        let rows = (2 * MAX_CHILDREN / wide).min(80);
        let row = if top >= columns || middle / columns < rows { top / columns } else { middle / columns - rows / 2 };
        let left = (top % columns).min(columns - wide);
        let headers = if row > 0 && wide == columns { 0..columns } else { 0..0 };
        Ok(headers.chain((row..row + rows).flat_map(|r| (left..left + wide).map(move |c| r * columns + c))).filter(|i| *i < s.children).collect())
    }

    /// Fill in what an agent can use each of these for. False when the app fell silent.
    pub(super) fn controls_of(&mut self, app: &App, seen: &mut [Seen]) -> Result<bool> {
        // Some GTK 4 labels have their words only as text.
        let quiet: Vec<usize> = (0..seen.len()).filter(|&i| seen[i].role == "label" && seen[i].name.is_empty() && seen[i].has(TEXT)).collect();
        let texts = self.ask(&quiet.iter().map(|&i| seen[i].node.call(TEXT, "GetText", vec![Arg::I(0), Arg::I(-1)])).collect::<Vec<_>>())?;
        for (reply, i) in texts.into_iter().zip(quiet) {
            seen[i].name = reply.value().and_then(|t| t.as_str().map(|t| cut(t, 300).to_owned())).unwrap_or_default();
        }
        let stays = |s: &Seen| CHECKS.contains(&s.role.as_str()) || ROWS.contains(&s.role.as_str());
        let edits = |s: &Seen| s.is(State::Editable) && !s.is(State::ReadOnly);
        let kind = |s: &Seen| {
            let number = s.has(VALUE) && matches!(s.role.as_str(), "spin button" | "slider");
            (edits(s), number, s.has(ACTION) || stays(s))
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
            if !editable && !number && actions == 0 && !stays(s) {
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
            let mut actions: Vec<String> = more.by_ref().take(actions).map(|a| tame(&a, 60)).collect();
            let text = if reads { more.next() } else { None };
            let s = &seen[i];
            actions.retain(|a| !ALWAYS.iter().any(|x| a.starts_with(x)));
            if actions.is_empty() && !reads && number.is_none() && !stays(s) && !edits(s) {
                continue;
            }
            let on = CHECKS.contains(&s.role.as_str()) && (s.is(State::Checked) || s.is(State::Pressed));
            let mut states = vec![];
            for (state, holds) in [("focused", s.is(State::Focused)), ("disabled", s.states != 0 && !s.is(State::Sensitive) && !s.is(State::Enabled)), ("on", on), ("selected", s.is(State::Selected) || (s.role == "page tab" && s.is(State::Checked))),
                                   ("editable", edits(s)), ("secret", s.role == "password text"), ("out of view", s.away)] {
                states.extend(holds.then_some(state));
            }
            let label = labels.remove(&i).unwrap_or_default();
            let value = number.map(number_text).or(text).or(chosen.remove(&i));
            // GTK 3 calls a drop-down by what is chosen in it.
            let own = if value.as_ref() == Some(&s.name) && !label.is_empty() { &label } else { &s.name };
            let name = [own, &label, &description].into_iter().map(|n| cut(&plain_name(n), 1000).to_owned()).find(|n| !n.is_empty()).unwrap_or_default();
            let only = |some: &[&str]| actions.iter().all(|a| some.iter().any(|s| a.eq_ignore_ascii_case(s)));
            let minor = !edits(s) && !stays(s) && number.is_none()
                && (only(&["clickAncestor", "showContextMenu"]) || (s.is_text() && only(&["set focus"])) || (matches!(s.role.as_str(), "frame" | "document web") && only(&["doDefault", "showContextMenu"])));
            let chooses = combos.contains(&i);
            let id = (app.pid, s.node.clone());
            seen[i].control = Some(Control { id, app: app.name.clone(), window: Default::default(), role: seen[i].role.clone(), name, value, states, actions, chooses, selects: None, focuses: seen[i].has(COMPONENT), minor });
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
        let app = App { name: c.app.clone(), pid: c.id.0, root: c.id.1.clone(), chromium: false };
        let below = self.walk(&app, false, 3, true, MAX_NODES)?;
        Ok(below.iter().filter(|s| matches!(s.role.as_str(), "menu item" | "check menu item" | "list item" | "table cell")).map(|s| squeeze(&s.name)).collect())
    }

    /// The text of the labels that belong to these, for the ones without a name of their own: most
    /// entries in a GTK dialog.
    pub(super) fn labels(&mut self, seen: &[Seen], unnamed: &[usize]) -> Result<HashMap<usize, String>> {
        const LABELLED_BY: u64 = 2;
        let calls: Vec<Call> = unnamed.iter().map(|&i| seen[i].node.call(ACCESSIBLE, "GetRelationSet", vec![])).collect();
        let mut by: Vec<(usize, Node)> = Vec::new();
        for (reply, &i) in self.ask(&calls)?.into_iter().zip(unnamed) {
            let relations = reply.value().unwrap_or_default();
            let label = relations.as_array().into_iter().flatten().find(|r| r[0] == LABELLED_BY);
            by.extend(label.and_then(|r| Node::read(&r[1][0])).map(|label| (i, label)));
        }
        let text = |r: Reply| r.value().and_then(|n| n.as_str().map(str::to_owned)).unwrap_or_default();
        let names = self.ask(&by.iter().map(|(_, l)| l.get(ACCESSIBLE, "Name")).collect::<Vec<_>>())?;
        let (named, quiet): (Vec<_>, Vec<_>) = by.into_iter().zip(names.into_iter().map(text)).partition(|(_, name)| !name.is_empty());
        // The label of a GTK 4 menu item has its words only as text.
        let has = self.ask(&quiet.iter().map(|((_, l), _)| l.call(ACCESSIBLE, "GetInterfaces", vec![])).collect::<Vec<_>>())?;
        let has = has.into_iter().map(|r| r.value().is_some_and(|all| all.as_array().is_some_and(|all| all.iter().any(|i| i == TEXT))));
        let calls = quiet.iter().zip(has).map(|(((_, l), _), has)| has.then(|| l.call(TEXT, "GetText", vec![Arg::I(0), Arg::I(-1)]))).collect();
        let texts = self.ask_some(calls)?.into_iter().map(|r| cut(&text(r), 300).to_owned());
        Ok(named.into_iter().map(|((i, _), name)| (i, name)).chain(quiet.into_iter().zip(texts).map(|(((i, _), _), text)| (i, text))).collect())
    }

    /// What can be used in every app, or in those whose name contains APP. The window in front
    /// comes first.
    pub(super) fn controls(&mut self, app: Option<&str>) -> Result<Vec<Control>> {
        let mut found = Vec::new();
        (self.cut, self.until) = (false, monotonic() + 10.0);
        self.windows.clear();
        self.texts.clear();
        let mut left = MAX_NODES;
        for a in std::mem::take(&mut self.apps) {
            if app.is_none_or(|want| a.is(want)) && left > 0 {
                let mut seen = self.walk(&a, true, MAX_DEPTH, false, left)?;
                left -= seen.len();
                name_inner_fields(&mut seen);
                name_by_content(&mut seen);
                let mut window: Vec<usize> = Vec::with_capacity(seen.len()); // of each: the child of the app it is under
                let mut front: Vec<bool> = seen.iter().map(|s| s.is(State::Active)).collect();
                // Chromium and Electron never call a window active. A title can be the one from
                // before the page loaded, so an app's only window goes by the app's name too.
                if let Some((id, title)) = self.focus.as_ref().filter(|_| !front.contains(&true)) {
                    let tops: Vec<usize> = (0..seen.len()).filter(|&i| seen[i].parent == 0).collect();
                    let titled = tops.iter().find(|&&i| squeeze(&seen[i].name) == squeeze(title));
                    if let Some(&i) = titled.or(tops.first().filter(|_| tops.len() == 1 && a.is(id))) {
                        front[i] = true;
                    }
                }
                for (i, s) in seen.iter().enumerate() {
                    window.push(match s.parent {
                        usize::MAX | 0 => i,
                        // Libadwaita and Qt Quick draw a dialog inside the window it belongs to.
                        parent if s.is(State::Modal) && matches!(s.role.as_str(), "dialog" | "alert") => {
                            front[i] = std::mem::take(&mut front[window[parent]]);
                            i
                        }
                        parent => window[parent],
                    });
                }
                let windows: BTreeMap<usize, Rc<Window>> =
                    (0..seen.len()).filter(|&i| window[i] == i).map(|i| (i, Rc::new(Window::read(a.pid, &seen, &window, i, front[i])))).collect();
                self.windows.extend(windows.iter().filter(|(i, _)| **i > 0).map(|(_, w)| w.clone()));
                let named: HashSet<&str> = seen.iter().filter_map(|s| s.control.as_ref()).filter(|c| !c.minor).map(|c| c.name.as_str()).collect();
                let labels = (0..seen.len()).filter(|&i| seen[i].is_text()).map(|i| (i, plain_name(&seen[i].name)));
                let labels = labels.filter(|(_, text)| !text.is_empty() && !named.contains(text.as_str()));
                self.texts.extend(labels.map(|(i, says)| Text { id: (a.pid, seen[i].node.clone()), window: windows[&window[i]].id.clone(), says }));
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
        let app = App { name: c.app.clone(), pid: c.id.0, root: c.id.1.clone(), chromium: false };
        let mut seen = self.walk(&app, false, 0, true, 1)?;
        self.controls_of(&app, &mut seen)?;
        Ok(seen.pop().and_then(|s| s.control))
    }
}
