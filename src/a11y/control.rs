//! One control and the window it is in: what it is called, takes and may lose.

use super::*;

pub(super) const CHECKS: &[&str] = &["check box", "toggle button", "check menu item", "switch", "radio button", "radio menu item"];
/// On top of the browser's list: a file manager or an editor loses data in these words.
pub(super) const LOSES: &[&str] = &[
    "trash", "don't save", "don’t save", "dont save", "without saving", "overwrite", "replace", "reset", "revert", "uninstall", "format disk",
    "format partition", "format volume", "format drive", "format device", "format card", "format usb",
];
/// And in a dialog's question.
pub(super) const WARNS: &[&str] = &["lost", "lose", "undone"];
/// The answers to such a question that lose nothing, by their first word.
pub(super) const SAFE: &[&str] = &["no", "cancel", "keep", "save", "help", "skip", "rename", "back", "details"];
/// These open a dialog or a menu.
pub(super) const HARMLESS: &[&str] = &["find & replace", "find and replace", "search and replace"];

#[derive(Default)]
pub(super) struct Window {
    pub(super) id: Option<Id>,
    pub(super) title: String,
    /// The one in front.
    pub(super) front: bool,
    /// The text of a dialog.
    pub(super) says: String,
    /// That is a question about losing something.
    pub(super) warns: bool,
}

impl Window {
    /// Window I of an app, with WINDOW the window of each of SEEN.
    pub(super) fn read(pid: i64, seen: &[Seen], window: &[usize], i: usize) -> Window {
        let w = &seen[i];
        let title = squeeze(&w.name);
        let here = || (0..seen.len()).filter(|&n| window[n] == i).map(|n| &seen[n]);
        let mut says: Vec<String> = Vec::new();
        if matches!(w.role.as_str(), "alert" | "dialog") {
            let bare = |s: &str| s.trim_end_matches(':').to_owned();
            let named: HashSet<String> = here().filter_map(|s| s.control.as_ref()).map(|c| bare(&c.name)).collect();
            for text in here().filter(|s| s.role == "label").map(|s| squeeze(&s.name)) {
                if !text.is_empty() && text != title && !named.contains(&bare(&text)) && !says.contains(&text) {
                    says.push(text);
                }
            }
        }
        let says = cut(&says.join(" "), 300).to_owned();
        let answers = here().filter_map(|s| s.control.as_ref()).filter(|c| c.role == "button" && !matches!(c.name.as_str(), "" | "Close")).count();
        let warns = answers > 1 && (risky(&says) || has_word(&says, LOSES) || has_word(&says, WARNS));
        Window { id: Some((pid, w.node.clone())), title, front: w.is(State::Active), says, warns }
    }

    pub(super) fn said(&self) -> String {
        if self.says.is_empty() { String::new() } else { format!(" {}", quote(&self.says)) }
    }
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
        let yes = self.window.warns && self.role == "button" && !name.split([' ', ',']).next().is_some_and(|w| SAFE.contains(&w));
        self.role != "menu"
            && !HARMLESS.iter().any(|h| name.contains(h))
            && (yes || risky(&name) || has_word(&name, LOSES) || name.trim_end_matches(['.', '…']) == "format")
    }

    pub(super) fn label(&self) -> String {
        format!("{} {}", self.role, quote(&self.name))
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
