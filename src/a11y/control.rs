//! One control and the window it is in: what it is called, takes and may lose.

use super::*;

pub(super) const CHECKS: &[&str] = &["check box", "toggle button", "check menu item", "switch", "radio button", "radio menu item"];
/// On top of the browser's list: a file manager or an editor loses data in these words.
pub(super) const LOSES: &[&str] = &[
    "trash", "don't save", "don’t save", "dont save", "without saving", "overwrite", "reset", "revert", "uninstall", "format disk",
    "format partition", "format volume", "format drive", "format device", "format card", "format usb",
];
/// And in a dialog's question. An editor's own Replace button can be undone.
pub(super) const WARNS: &[&str] =
    &["replace", "lost", "lose", "undone", "unsaved", "deleted", "removed", "erased", "overwritten", "discarded", "irreversible", "cannot be recovered"];
/// The answers to such a question that lose nothing, by their first word.
pub(super) const SAFE: &[&str] = &["no", "cancel", "keep", "save", "help", "skip", "rename", "back", "details"];
/// The same when it asks whether to save.
pub(super) const SAVES: &[&str] = &["yes", "ok", "cancel", "keep", "save", "help", "back", "details"];

#[derive(Default)]
pub(super) struct Window {
    pub(super) id: Option<Id>,
    pub(super) title: String,
    /// The one in front.
    pub(super) front: bool,
    /// The text of a dialog.
    pub(super) says: String,
    /// That is a question about losing something: the first words of answers that don't.
    pub(super) warns: Option<&'static [&'static str]>,
    /// Nothing else of the app can be used while it is open.
    pub(super) modal: bool,
}

impl Window {
    /// Window I of an app, with WINDOW the window of each of SEEN.
    pub(super) fn read(pid: i64, seen: &[Seen], window: &[usize], i: usize, front: bool) -> Window {
        let w = &seen[i];
        let title = cut(&squeeze(&w.name), 200).to_owned();
        let here = || (0..seen.len()).filter(|&n| window[n] == i).map(|n| &seen[n]);
        let mut says: Vec<String> = Vec::new();
        let asks = |s: &Seen| matches!(s.role.as_str(), "alert" | "dialog");
        if asks(w) || (w.role == "frame" && here().any(asks)) {
            let bare = |s: &str| s.trim_end_matches(':').to_owned();
            let named: HashSet<String> = here().filter_map(|s| s.control.as_ref()).filter(|c| !c.minor).map(|c| bare(&c.name)).collect();
            for text in here().filter(|s| s.is_text() || s.role == "heading").map(|s| plain_name(&s.name)) {
                if !text.is_empty() && text != title && !named.contains(&bare(&text)) && !says.contains(&text) {
                    says.push(text);
                }
            }
        }
        let says = cut(&says.join(" "), 300).to_owned();
        let answers = here().filter_map(|s| s.control.as_ref()).filter(|c| c.role == "button" && !matches!(c.name.as_str(), "" | "Close")).count();
        let asked = format!("{title}. {says}");
        let to_save = asked.split_inclusive(['.', '?', '!']).any(|s| s.ends_with('?') && has_word(s, &["save"]));
        let warns = answers > 1 && (to_save || risky(&asked) || has_word(&asked, LOSES) || has_word(&asked, WARNS));
        Window { id: Some((pid, w.node.clone())), title, front, says, warns: warns.then_some(if to_save { SAVES } else { SAFE }), modal: w.is(State::Modal) }
    }

    pub(super) fn said(&self) -> String {
        if self.says.is_empty() { String::new() } else { format!(" {}", quote(&self.says)) }
    }

    pub(super) fn called(&self) -> String {
        if self.title.is_empty() { String::new() } else { format!(" {}", quote(&self.title)) }
    }
}

/// A label: text that is not a control's name.
#[derive(Clone)]
pub(super) struct Text {
    pub(super) id: Id,
    pub(super) window: Option<Id>,
    pub(super) says: String,
}

#[derive(Clone)]
pub(super) struct Control {
    pub(super) id: Id,
    pub(super) app: String,
    pub(super) window: Rc<Window>,
    pub(super) role: String,
    pub(super) name: String,
    pub(super) value: Option<String>,
    pub(super) states: Vec<&'static str>,
    pub(super) actions: Vec<String>,
    /// The list or table it is a row or a tab of.
    pub(super) selects: Option<Node>,
    /// It can take the focus.
    pub(super) focuses: bool,
    /// Only repeats what another control does, or can do nothing: listed with --all.
    pub(super) minor: bool,
    /// A drop-down whose choice can be set without opening it.
    pub(super) chooses: bool,
}

impl Control {
    pub(super) fn is(&self, state: &str) -> bool {
        self.states.contains(&state)
    }

    pub(super) fn takes_a_value(&self) -> bool {
        self.is("editable") || self.chooses || CHECKS.contains(&self.role.as_str()) || matches!(self.role.as_str(), "spin button" | "slider")
    }

    /// Pressing it may lose data. "Format" alone is a disk tool's button or an editor's menu.
    pub(super) fn may_lose(&self) -> bool {
        let name = self.name.to_lowercase();
        let first = name.split([' ', ',']).next().unwrap_or_default();
        let yes = self.role == "button" && self.window.warns.is_some_and(|safe| !safe.contains(&first));
        self.role != "menu" && (yes || risky(&name) || has_word(&name, LOSES) || name.trim_end_matches(['.', '…']) == "format")
    }

    pub(super) fn label(&self) -> String {
        let short = cut(&self.name, 120);
        format!("{} {}{}", self.role, quote(short), if short.len() < self.name.len() { "…" } else { "" })
    }

    pub(super) fn line(&self, number: &str) -> String {
        let value = self.value.as_ref().filter(|v| !v.is_empty()).map(|v| format!(" = {}", quote(v))).unwrap_or_default();
        let states = if self.states.is_empty() { String::new() } else { format!(" ({})", self.states.join(", ")) };
        format!("{number} {}{value}{states}", self.label())
    }

    /// What a press can change; the focus moves by itself.
    pub(super) fn looks(&self) -> (&str, &str, Option<&str>, Vec<&str>) {
        (&self.role, &self.name, self.value.as_deref(), self.states.iter().copied().filter(|s| *s != "focused").collect())
    }
}

/// A name without what only a font can show: icon glyphs and zero-width characters.
pub(super) fn plain_name(s: &str) -> String {
    squeeze(&s.replace(|c| matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{200b}' | '\u{fffc}' | '\u{feff}'), " "))
}

/// A name as it would be typed on a keyboard.
pub(super) fn typed(s: &str) -> String {
    squeeze(s).to_lowercase().replace('’', "'").replace('…', "...")
}

pub(super) fn same_name(a: &str, b: &str) -> bool {
    let fold = |s: &str| typed(s).trim_end_matches([':', '.']).to_owned();
    fold(a) == fold(b)
}
