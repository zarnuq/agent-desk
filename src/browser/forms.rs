//! Acting on controls: every check first, then the input, then what came of it.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde_json::{json, Value};

use super::engine::{el, ELEM};
use super::lifecycle::downloads;
use super::page::{timed_out, Item};
use super::text::*;
use super::{plain, refused, scripts, show, stale, stdin_text, Browser};
use crate::cli::{usage, Usage};
use crate::util::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Click {
    Once,
    Double,
    Right,
}

const CTRL: char = '\u{e009}';
const SHIFT: char = '\u{e008}';
const ALT: char = '\u{e00a}';
const META: char = '\u{e03d}';
const BACKSPACE: char = '\u{e003}';
const ENTER: char = '\u{e007}';
const RETURN: char = '\u{e006}';
const INSERT: char = '\u{e016}';
const TAB: char = '\u{e004}';

fn key_code(name: &str) -> Option<char> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(c);
    }
    let name = name.to_lowercase();
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=12).contains(n)) {
        return char::from_u32(0xe030 + n);
    }
    Some(match name.as_str() {
        "enter" => ENTER,
        "return" => RETURN,
        "tab" => TAB,
        "escape" | "esc" => '\u{e00c}',
        "backspace" => BACKSPACE,
        "delete" | "del" => '\u{e017}',
        "insert" => INSERT,
        "space" => ' ',
        "up" | "arrowup" => '\u{e013}',
        "down" | "arrowdown" => '\u{e015}',
        "left" | "arrowleft" => '\u{e012}',
        "right" | "arrowright" => '\u{e014}',
        "pageup" => '\u{e00e}',
        "pagedown" => '\u{e00f}',
        "home" => '\u{e011}',
        "end" => '\u{e010}',
        "ctrl" | "control" => CTRL,
        "shift" => SHIFT,
        "alt" => ALT,
        "meta" | "super" | "cmd" => META,
        "plus" => '+',
        "minus" => '-',
        _ => return None,
    })
}

/// `ctrl+shift+p` as key codes; a trailing + is the key itself (`ctrl++`).
fn chord(combo: &str) -> Result<Vec<char>> {
    let (mut parts, mut part) = (Vec::new(), String::new());
    let chars: Vec<char> = combo.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '+' && i + 1 < chars.len() { parts.extend(Some(std::mem::take(&mut part)).filter(|p| !p.is_empty())) } else { part.push(c) }
    }
    parts.extend(Some(part).filter(|p| !p.is_empty()));
    if parts.is_empty() {
        return usage(format!("empty key combo {}", quote(combo)));
    }
    let many = parts.len() > 1;
    let mut keys = Vec::new();
    for p in &parts {
        match key_code(p) {
            Some(k) if many => keys.extend(k.to_lowercase()),
            Some(k) => keys.push(k),
            None => return usage(format!("unknown key {} in {}", quote(p), quote(combo))),
        }
    }
    Ok(keys)
}

/// Does this chord put a character in a field?
fn types(keys: &[char]) -> bool {
    keys.split_last().is_some_and(|(last, held)| !has_key_codes(&last.to_string()) && !held.iter().any(|k| [CTRL, META, ALT].contains(k)))
}

/// A key or chord the history may name: known, and no typed character.
pub fn is_named(combo: &str) -> bool {
    chord(combo).is_ok_and(|keys| !types(&keys))
}

/// TEXT as it is typed. A line break is Shift+Enter: plain Enter sends the message in a chat's box.
fn keystrokes(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', &String::from_iter([SHIFT, ENTER, SHIFT]))
}

/// NAME=VALUE ... (split at the first =) or a JSON object in FILE (- is stdin), in order.
pub fn parse_fill(words: &[String], file: Option<&str>) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    if let Some(file) = file {
        if !words.is_empty() {
            return usage("fill takes either NAME=VALUE pairs or --json, not both");
        }
        let text = if file == "-" { stdin_text() } else { Ok(fs::read_to_string(file)?) };
        let data: Value = text.and_then(|t| Ok(serde_json::from_str(&t)?)).map_err(|e| Usage(format!("--json {file}: {e}")))?;
        let Some(fields) = data.as_object() else { return usage("--json needs an object of {\"field\": \"value\"}") };
        for (name, value) in fields {
            let value = match value {
                Value::String(s) => s.clone(),
                Value::Bool(on) => if *on { "on" } else { "off" }.into(),
                Value::Number(n) => n.to_string(),
                _ => return usage("--json values must be strings, numbers or true/false (true/false only for check boxes)"),
            };
            pairs.push((name.trim().to_owned(), value));
        }
    } else {
        for word in words {
            let Some((name, value)) = word.split_once('=') else { return usage(format!("fill takes NAME=VALUE ..., not {}", quote(word))) };
            pairs.push((name.trim().to_owned(), value.to_owned()));
        }
    }
    if pairs.is_empty() {
        return usage("fill takes N|NAME=VALUE ... or --json FILE|-");
    }
    let names: HashSet<String> = pairs.iter().map(|(n, _)| n.to_lowercase()).collect();
    if names.contains("") || names.len() != pairs.len() {
        return usage("fill: every field needs a name, and each only once");
    }
    Ok(pairs)
}

/// Why PATH (links resolved) needs --confirmed, if it does: outside /tmp, ~/Downloads/agent-desk and a working
/// directory inside the home or /tmp (not the home itself, nor a dot folder such as ~/.ssh), or with a dot
/// component below those (.env). Only fixed places count, never ones the caller's environment names (TMPDIR=/
/// would open everything).
fn private_path(path: &Path, cwd: &Path, home: &Path) -> Option<String> {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let dot = |p: &std::ffi::OsStr| p.as_encoded_bytes().starts_with(b".");
    let (cwd, home) = (real(cwd), real(home));
    let mut free = vec![PathBuf::from("/tmp"), real(&home.join("Downloads/agent-desk"))];
    if cwd != home && (cwd.starts_with(&home) || cwd.starts_with("/tmp")) && !cwd.file_name().is_some_and(dot) {
        free.push(cwd);
    }
    // The deepest one it is in: below ~/.cache/x/web only what comes after that counts.
    match free.iter().filter_map(|d| path.strip_prefix(d).ok()).min_by_key(|rest| rest.components().count()) {
        None => Some("is outside /tmp, the working directory and ~/Downloads/agent-desk".into()),
        Some(rest) => rest.components().find(|c| dot(c.as_os_str())).map(|c| format!("is private by its name ({} starts with a dot)", c.as_os_str().display())),
    }
}

/// The files to send (links resolved: what was checked is what is sent), and the first that needs --confirmed
/// with the reason.
fn upload_files(paths: &[String], cwd: &Path, home: &Path) -> Result<(Vec<PathBuf>, Option<String>)> {
    let mut files = Vec::new();
    for p in paths {
        if p.contains(['\n', '\r']) || has_key_codes(p) {
            return usage(format!("refusing a path with a newline or key code: {}", quote(p))); // Marionette splits on newlines
        }
        match expand(p).canonicalize() {
            Ok(f) if f.is_file() => files.push(f),
            _ => return usage(format!("not a file: {p}")),
        }
    }
    let why = files.iter().find_map(|f| private_path(f, cwd, home).map(|why| format!("{} {why}", f.display())));
    Ok((files, why))
}

/// FILE into the folder TO, under a new name if its own is taken there.
fn move_into(file: &Path, to: &Path) -> Result<PathBuf> {
    let part = |p: Option<&std::ffi::OsStr>| p.unwrap_or_default().to_string_lossy().into_owned();
    let (stem, end) = (part(file.file_stem()), Some(part(file.extension())).filter(|e| !e.is_empty()).map(|e| format!(".{e}")).unwrap_or_default());
    for n in 0..1000 {
        let target = to.join(if n == 0 { format!("{stem}{end}") } else { format!("{stem} ({n}){end}") });
        match fs::File::create_new(&target) {
            Ok(mut into) => {
                std::io::copy(&mut fs::File::open(file)?, &mut into)?;
                fs::remove_file(file)?;
                return Ok(target);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    bail!("{} has a thousand files of that name", to.display())
}

fn pointer_to(origin: Value, x: i64, y: i64, ms: u32) -> Value {
    json!({"type": "pointerMove", "origin": origin, "x": x, "y": y, "duration": ms})
}

fn button(kind: &str, button: u8) -> Value {
    json!({"type": kind, "button": button})
}

/// Press on the source, leave it in small moves (pages start a drag after a few pixels),
/// travel to the target, let go there.
fn drag_steps(from: &Value, to: &Value) -> Vec<Value> {
    let mut steps = vec![pointer_to(from.clone(), 0, 0, 0), button("pointerDown", 0)];
    steps.extend([(from, 5, 50), (from, 12, 50), (to, 0, 250), (to, 1, 50)].map(|(on, at, ms)| pointer_to(on.clone(), at, at, ms)));
    steps.push(button("pointerUp", 0));
    steps
}

fn submits(button: &str) -> String {
    format!("Enter submits a form whose button is {}; tell the person what it does and repeat with --confirmed only after they confirm.", quote(button))
}

fn may_fill_secrets() -> bool {
    std::env::var("AGENT_DESK_SECRET_FIELDS").is_ok_and(|v| v == "allow")
}

fn is_box(item: &Item) -> bool {
    matches!(item.role.as_str(), "check box" | "radio button" | "switch")
}

impl Browser {
    /// The control a press or fill acts on, after every check that needs no input: a number
    /// still naming what was listed, enabled, and for text no key codes and no secret field.
    fn target(&mut self, what: &str, role: Option<&str>, text: Option<&str>) -> Result<Item> {
        if let Some(text) = text {
            self.check_text(text)?;
        }
        let item = self.resolve(what, role)?;
        let by_number = what.parse::<u64>().is_ok();
        if by_number && self.state.known(item.n).is_some_and(|was| !item.still(was)) {
            let now = self.print(&[&item], 1, false, "");
            return stale(format!("control {} changed since it was listed. It is this now, and its number stands for that from here on:\n{now}", item.n));
        }
        if item.is("disabled") {
            return stale(format!("{} is disabled", item.label()));
        }
        if text.is_some() && item.is("secret") && !may_fill_secrets() {
            return refused(format!(
                "{} takes a secret; never fill one. Ask the person (`agent-desk ask`) to type it under Take control.",
                item.label()
            ));
        }
        Ok(item)
    }

    fn checked(&mut self, n: u64) -> Result<bool> {
        Ok(self.js(scripts::CHECKED, json!([n.to_string()]))? == true)
    }

    fn is_select(&mut self, item: &Item) -> Result<bool> {
        if !matches!(item.role.as_str(), "combo box" | "list box") {
            return Ok(false);
        }
        let tag = self.js(&format!("{}return byRef(arguments[0]).tagName;", scripts::DEEP), json!([item.n.to_string()]))?;
        Ok(tag == "SELECT")
    }

    /// Give a <select>, date, colour or slider its value, or with DRY only say whether it could.
    /// None for a field that is typed into.
    fn set_special(&mut self, item: &Item, value: &str, dry: bool) -> Result<Option<String>> {
        let args = json!([item.n.to_string(), value, dry]);
        if self.is_select(item)? {
            let got = self.js(scripts::CHOOSE, args)?;
            if let Some(error) = got["error"].as_str() {
                let options: Vec<String> = got["options"].as_array().into_iter().flatten().filter_map(|o| Some(shown(o.as_str()?, 80))).collect();
                return stale(format!("{}: {error}; options: {}", item.label(), options.join(", ")));
            }
            return Ok(Some(get_str(&got, "chose").to_owned()));
        }
        let got = self.js(scripts::SET_VALUE, args)?;
        if let Some(error) = got["error"].as_str() {
            return usage(format!("{} {error}", item.label()));
        }
        Ok(got["value"].as_str().map(str::to_owned))
    }

    /// Empty a field. An editor that keeps its own copy of what it shows (ProseMirror, Lexical) only believes keys.
    fn clear(&mut self, id: &str) -> Result<()> {
        const SELECT: &str = "const e = arguments[0]; if (!e.isContentEditable) return false; e.focus();
             const r = document.createRange(), s = getSelection(); r.selectNodeContents(e); s.removeAllRanges(); s.addRange(r); return true;";
        if self.js(SELECT, json!([el(id)]))? != true {
            return self.act("WebDriver:ElementClear", json!({"id": id})).map(|_| ());
        }
        self.send_chord(&[BACKSPACE])
    }

    /// Put text in a field and return (what it holds now, what was meant).
    fn set_value(&mut self, item: &Item, text: &str) -> Result<(String, String)> {
        let (item, id) = self.reach(item)?;
        let n = item.n;
        if is_box(&item) {
            let word = |on: bool| if on { "on" } else { "off" }.to_owned();
            let on = on_off(text).unwrap_or_default(); // check_value refused anything else
            if self.checked(n)? != on {
                self.click(&id)?;
                let until = monotonic() + 1.0; // an app may set aria-checked after the click
                while self.checked(n)? != on && monotonic() < until {
                    sleep(0.1);
                }
            }
            return Ok((word(self.checked(n)?), word(on)));
        }
        self.may_act()?;
        let want = match self.set_special(&item, text, false)? {
            Some(set) => set,
            None => {
                self.clear(&id)?;
                if !text.is_empty() {
                    self.act("WebDriver:ElementSendKeys", json!({"id": id, "text": keystrokes(text)}))?;
                }
                text.to_owned()
            }
        };
        let got = self.js(scripts::READ_VALUE, json!([n.to_string()]))?;
        Ok((got.as_str().unwrap_or_default().to_owned(), want))
    }

    /// What set_value would refuse, found without changing the page.
    fn check_value(&mut self, item: &Item, value: &str, confirmed: bool) -> Result<()> {
        let label = item.label();
        if item.role == "file chooser" {
            return usage(format!("{label}: use `browser upload {} PATH`", item.n));
        }
        if item.is("read-only") {
            return stale(format!("{label} is read-only"));
        }
        if !is_box(item) {
            return self.set_special(item, value, true).map(|_| ());
        }
        let Some(on) = on_off(value) else { return usage(format!("{label} takes on or off, not {}", quote(value))) };
        if !confirmed && risky(&item.name) && self.checked(item.n)? != on {
            return refused(format!(
                "{label} can delete data or spend money when changed. Tell the person; repeat with --confirmed only after they confirm."
            ));
        }
        Ok(())
    }

    /// Several fields in one call. Every one is found and checked before anything is typed, so
    /// a refusal leaves the form untouched; one that doesn't take its value is reported and
    /// the rest still filled.
    pub fn fill(&mut self, pairs: &[(String, String)], confirmed: bool) -> Result<String> {
        let mut items = Vec::new();
        for (name, value) in pairs {
            items.push((self.target(name, None, Some(value))?, value));
        }
        if items.iter().map(|(i, _)| i.n).collect::<HashSet<_>>().len() != items.len() {
            return usage("two of those names are the same control; name each field once");
        }
        for (item, value) in &items {
            self.check_value(item, value, confirmed)?;
        }
        let mark = self.mark()?;
        let (mut rows, mut bad, mut halted) = (Vec::new(), 0, None);
        for (item, value) in &items {
            let what = format!("{} {} {}", item.n, item.role, quote(cut(&item.name, 40)));
            match self.set_value(item, value) {
                Ok((got, want)) if squeeze(&got) == squeeze(&want) => rows.push(format!("ok       {what} = {}", quote(&got))),
                Ok((got, want)) => {
                    bad += 1;
                    rows.push(format!("MISMATCH {what} = {} (sent {}: autocomplete or a mask rewrote it)", quote(&got), quote(&want)));
                }
                Err(e) => {
                    // Covered, say: name it, with what the other fields took. Paused, or a dialog on top: nothing more goes in.
                    bad += 1;
                    rows.push(format!("FAILED   {what}: {}", plain(&e)));
                    halted = self.may_act().err();
                    if halted.is_some() || self.dialog().is_some() {
                        rows.extend(items.iter().skip(rows.len()).map(|(i, _)| format!("not tried {} {} {}", i.n, i.role, quote(cut(&i.name, 40)))));
                        break;
                    }
                }
            }
        }
        let used: Vec<u64> = items.iter().map(|(i, _)| i.n).collect();
        let out = format!("{}\n{}", rows.join("\n"), self.changes(&mark, &used)?);
        if let Some(why) = halted {
            show(&out);
            return Err(why);
        }
        if bad > 0 {
            show(&out);
            bail!("{bad} of {} fields did not take their value", items.len());
        }
        Ok(out)
    }

    pub fn press(&mut self, what: &str, text: Option<&str>, enter: bool, role: Option<&str>, confirmed: bool, how: Click) -> Result<String> {
        let item = self.target(what, role, text)?;
        match text {
            Some(text) => self.check_value(&item, text, confirmed)?,
            None if !confirmed && risky(&item.name) => {
                return refused(format!(
                    "{} can delete data or spend money. Tell the person what it does and what would be lost; press again with --confirmed only after they confirm.",
                    item.label()
                ));
            }
            None => {}
        }
        if enter && !confirmed {
            let submit = self.js(scripts::SUBMITS, json!([item.n.to_string()]))?;
            if let Some(bad) = submit.as_str().filter(|name| risky(name)) {
                return refused(submits(bad));
            }
        }
        let mark = self.mark()?;
        let what = format!("{} {} {}", item.n, item.role, quote(&item.name));
        let mut id = String::new();
        let said = if let Some(text) = text {
            let (got, want) = self.set_value(&item, text)?;
            if squeeze(&got) != squeeze(&want) {
                bail!("{} now holds {}, not {} (autocomplete or a mask rewrote it)", item.label(), quote(&got), quote(&want));
            }
            format!("{what} = {} (read back)", quote(&got))
        } else {
            id = self.reach(&item)?.1;
            match how {
                Click::Once => {
                    self.click(&id)?;
                    format!("pressed {what}")
                }
                Click::Double => {
                    self.special_click(&id, how)?;
                    format!("double-clicked {what}")
                }
                Click::Right if self.special_click(&id, how)? => {
                    format!("right-clicked {what}\nthe page has no menu of its own here (the browser's was kept closed)")
                }
                Click::Right => format!("right-clicked {what}"),
            }
        };
        if enter {
            if id.is_empty() {
                id = self.element(item.n)?;
            }
            self.go(|b| b.act("WebDriver:ElementSendKeys", json!({"id": id, "text": ENTER})))?;
        }
        Ok(format!("{said}\n{}", self.changes(&mark, &[item.n])?))
    }

    /// Input that may lead to another page: one that takes longer than LOAD_MS to answer is no failed click.
    /// `changes` says that it is still loading.
    fn go(&mut self, input: impl FnOnce(&mut Self) -> Result<Value>) -> Result<Value> {
        match input(self) {
            Err(e) if timed_out(&e) => Ok(Value::Null),
            other => other,
        }
    }

    /// Where a click on this lands for real, or a refusal naming what covers it.
    fn spot(&mut self, id: &str) -> Result<Value> {
        let got = self.js(scripts::COVER, json!([el(id)]))?;
        if let Some(why) = got["why"].as_str() {
            return stale(why);
        }
        Ok(pointer_to(got["on"].clone(), got["x"].as_i64().unwrap_or(0), got["y"].as_i64().unwrap_or(0), 0))
    }

    /// A click a person could make. Where WebDriver sees something else on top, click that spot
    /// for real if it belongs to the control, else refuse.
    fn click(&mut self, id: &str) -> Result<()> {
        for pause in [0.4, 0.0] {
            // Once more: an animation may be passing.
            match self.go(|b| b.act("WebDriver:ElementClick", json!({"id": id}))) {
                Ok(_) => return Ok(()),
                Err(e) if !e.to_string().contains("intercepted") && !e.to_string().contains("not interactable") => return Err(e),
                Err(_) => sleep(pause),
            }
        }
        let spot = self.spot(id)?;
        self.pointer(vec![spot, button("pointerDown", 0), button("pointerUp", 0)])
    }

    /// A double or right click. True when the browser would have opened its own context menu:
    /// that is no part of the page, and would swallow what comes next.
    fn special_click(&mut self, id: &str, how: Click) -> Result<bool> {
        let spot = self.spot(id)?;
        if how == Click::Double {
            let (down, up) = (button("pointerDown", 0), button("pointerUp", 0));
            return self.pointer(vec![spot, down.clone(), up.clone(), down, up]).map(|()| false);
        }
        self.js(
            "window.__agentDeskMenu = null; addEventListener('contextmenu', e => { window.__agentDeskMenu = e.defaultPrevented; e.preventDefault(); }, {once: true});",
            json!([]),
        )?;
        self.pointer(vec![spot, button("pointerDown", 2), button("pointerUp", 2)])?;
        // An error: it led to a dialog or another page.
        Ok(self.js("return window.__agentDeskMenu", json!([])).is_ok_and(|kept| kept == false))
    }

    /// One pointer action sequence, then release whatever it left pressed.
    fn pointer(&mut self, steps: Vec<Value>) -> Result<()> {
        let actions = json!({"actions": [{"type": "pointer", "id": "agent-desk", "parameters": {"pointerType": "mouse"}, "actions": steps}]});
        let done = self.act("WebDriver:PerformActions", actions);
        let _ = self.cmd("WebDriver:ReleaseActions", json!({})); // the action's own error is the one to report
        done.map(|_| ())
    }

    /// Set files on an <input type=file> without its native dialog, which nothing on the agent
    /// desktop can operate.
    pub fn upload(&mut self, what: Option<&str>, sel: Option<&str>, paths: &[String], confirmed: bool) -> Result<String> {
        let (files, why) = upload_files(paths, &std::env::current_dir().unwrap_or_default(), &home())?;
        if let Some(why) = why.filter(|_| !confirmed) {
            return refused(format!(
                "{why}, and uploading sends it to the page. Tell the person which file goes where, and repeat with --confirmed only after they agree."
            ));
        }
        let (id, label) = match (sel, what) {
            (Some(css), _) => {
                let found = self.js(&format!("{}return deepAll(arguments[0]).find(e => e.type === 'file') || null;", scripts::DEEP), json!([css]))?;
                let Some(id) = found[ELEM].as_str() else { return stale(format!("no file input matches {} in this frame", quote(css))) };
                (id.to_owned(), css.to_owned())
            }
            (None, what) => {
                let item = self.target(what.unwrap_or_default(), None, None)?;
                // A styled button or label: the input it stands for, only what it is or labels.
                let found = self.js(
                    &format!(
                        "{}const e = byRef(arguments[0]), l = e && e.closest('label');
                         const f = e && (e.type === 'file' ? e : e.control || e.querySelector('input[type=file]') || (l && l.control));
                         return f && f.type === 'file' ? f : null;",
                        scripts::DEEP
                    ),
                    json!([item.n.to_string()]),
                )?;
                let Some(id) = found[ELEM].as_str() else {
                    return stale(format!("{} is not a file chooser and labels none; try `upload --sel \"input[type=file]\"`", item.label()));
                };
                (id.to_owned(), format!("{} {}", item.n, quote(&item.name)))
            }
        };
        if files.len() > 1 && self.js("return arguments[0].multiple", json!([el(&id)]))? != true {
            return usage(format!("{label} takes one file"));
        }
        let mark = self.mark()?;
        let text = files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join("\n");
        self.act("WebDriver:ElementSendKeys", json!({"id": id, "text": text}))?;
        let got = self.js("return [...arguments[0].files].map(f => [f.name, f.size])", json!([el(&id)]))?;
        let got: Vec<(&str, u64)> = got.as_array().into_iter().flatten().map(|f| (f[0].as_str().unwrap_or_default(), f[1].as_u64().unwrap_or(0))).collect();
        let (mut have, mut sent): (Vec<_>, Vec<_>) =
            (got.iter().map(|(n, _)| n.to_string()).collect(), files.iter().map(|f| f.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect());
        have.sort();
        sent.sort();
        if have != sent {
            bail!("{label} holds {}, not {}", have.join(", "), sent.join(", "));
        }
        let sizes: Vec<String> = got.iter().map(|(name, size)| format!("{name} ({size} bytes)")).collect();
        Ok(format!("{label} has {}\n{}", sizes.join(", "), self.changes(&mark, &[])?))
    }

    pub fn hover(&mut self, what: &str, role: Option<&str>) -> Result<String> {
        let item = self.target(what, role, None)?;
        let mark = self.mark()?;
        let (item, id) = self.reach(&item)?;
        let mut spot = self.spot(&id)?;
        spot["duration"] = json!(100);
        self.pointer(vec![spot, json!({"type": "pause", "duration": 300})])?;
        Ok(format!("hovering {} (until the next pointer action)\n{}", item.label(), self.changes(&mark, &[item.n])?))
    }

    pub fn drag(&mut self, from: &str, to: &str, confirmed: bool) -> Result<String> {
        let (a, b) = (self.target(from, None, None)?, self.target(to, None, None)?);
        if !confirmed && risky(&b.name) {
            return refused(format!(
                "dropping on {} can delete data. Tell the person what would be lost; drag again with --confirmed only after they confirm.",
                b.label()
            ));
        }
        let mark = self.mark()?;
        let (ea, eb) = (el(&self.element(a.n)?), el(&self.element(b.n)?));
        // Both ends must be in the viewport for element-relative pointer moves.
        self.js(
            "arguments[0].scrollIntoView({block: 'center', behavior: 'instant'}); arguments[1].scrollIntoView({block: 'nearest', behavior: 'instant'})",
            json!([ea, eb]),
        )?;
        self.may_act()?;
        // Marionette's pointer never starts an HTML5 drag (draggable=true): those get the drag
        // events a browser would send, sharing one DataTransfer.
        let how = match self.js(scripts::HTML5_DRAG, json!([ea, eb]))? {
            Value::Null => {
                self.pointer(drag_steps(&ea, &eb))?;
                "pointer"
            }
            Value::Bool(false) => "HTML5 drag events; the target did not accept the drop",
            _ => "HTML5 drag events",
        };
        Ok(format!("dragged {} {} onto {} {} ({how})\n{}", a.n, quote(&a.name), b.n, quote(&b.name), self.changes(&mark, &[a.n, b.n])?))
    }

    // ---- the keyboard ----

    pub fn type_text(&mut self, text: &str, editor: bool, clear: bool) -> Result<String> {
        self.check_text(text)?;
        self.guard_key(&['x'], false)?; // as for any character
        let mark = self.mark()?;
        if editor {
            self.type_editor(text, clear)?;
        } else {
            let found = self.js(
                &format!(
                    "{}let a = document.activeElement; while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement;
                     return a && (a.matches('input,textarea') || a.isContentEditable) ? a : null;",
                    scripts::DEEP
                ),
                json!([]),
            )?;
            let Some(id) = found[ELEM].as_str() else { return stale("nothing focused takes text; `press` a field first (or `press N --text T`)") };
            if text.contains(['\n', '\r']) && self.js("return arguments[0].tagName", json!([el(id)]))? == "INPUT" {
                return usage("the focused field takes one line: a line break in the text would press Enter");
            }
            if clear {
                self.clear(id)?;
            }
            self.act("WebDriver:ElementSendKeys", json!({"id": id, "text": keystrokes(text)}))?;
        }
        let n = text.chars().count();
        Ok(format!("typed {n} char{}\n{}", s(n), self.changes(&mark, &[])?))
    }

    /// Code editors ignore field filling and mangle typed brackets (they close them), so paste
    /// through the agent desktop's own clipboard, which is never the person's.
    fn type_editor(&mut self, text: &str, clear: bool) -> Result<()> {
        let editor = self.js(
            &format!(
                "{}const a = document.activeElement;
                 const t = deepAll('.monaco-editor textarea, .ace_text-input, .cm-content, [contenteditable=\"true\"]')[0]
                   || (a && a.matches('textarea,input,[contenteditable=\"true\"]') ? a : deepAll('textarea')[0]);
                 if (t) t.focus();
                 return t || null;",
                scripts::DEEP
            ),
            json!([]),
        )?;
        if editor.is_null() {
            return stale("no code editor or text field in this frame (check `browser frames`)");
        }
        if self.js("return document.hasFocus()", json!([]))? != true {
            let holder = self.js("const e = arguments[0]; return e.closest('.monaco-editor,.ace_editor,.cm-editor') || e;", json!([editor]))?;
            let _ = self.act("WebDriver:ElementClick", json!({"id": holder[ELEM]}));
            self.js("arguments[0].focus()", json!([editor]))?;
        }
        self.send_chord(&[CTRL, if clear { 'a' } else { '\u{e010}' }])?;
        connected(request("clip", &strings(&["set", "--", &if clear { text.to_owned() } else { format!("\n{text}") }])))?;
        self.send_chord(&[CTRL, 'v'])?;
        sleep(0.4);
        Ok(())
    }

    /// What this chord may not do where the focus is now: type into a secret field, or press what needs a yes.
    fn guard_key(&mut self, keys: &[char], confirmed: bool) -> Result<()> {
        let last = keys.last().copied().unwrap_or_default();
        let (typed, enter) = (types(keys), [ENTER, RETURN].contains(&last));
        if !typed && !enter {
            return Ok(());
        }
        let at = self.js(scripts::FOCUSED, json!([]))?;
        let name = get_str(&at, "name");
        if at["frame"] == true && !confirmed {
            return refused(format!("the focus is in the frame {}, where nothing can be checked from here; choose it with `browser frame N` first", quote(name)));
        }
        if typed && at["secret"] == true && !may_fill_secrets() {
            return refused(format!(
                "the focused field {} takes a secret; never type one. Ask the person (`agent-desk ask`) to type it under Take control.",
                quote(name)
            ));
        }
        if confirmed || (typed && last != ' ') {
            return Ok(());
        }
        if risky(name) && !matches!(get_str(&at, "role"), "entry" | "password text" | "spin button") {
            return refused(format!(
                "Enter/Space would activate {}, which can delete data or spend money; repeat with --confirmed only after the person confirms.",
                quote(name)
            ));
        }
        match at["submit"].as_str().filter(|b| enter && risky(b)) {
            Some(button) if !matches!(get_str(&at, "role"), "button" | "link") => refused(submits(button)),
            _ => Ok(()),
        }
    }

    pub fn send_chord(&mut self, keys: &[char]) -> Result<()> {
        let mut steps: Vec<Value> = keys.iter().map(|k| json!({"type": "keyDown", "value": k})).collect();
        steps.extend(keys.iter().rev().map(|k| json!({"type": "keyUp", "value": k})));
        self.go(|b| b.act("WebDriver:PerformActions", json!({"actions": [{"type": "key", "id": "kb", "actions": steps}]})))?;
        self.cmd("WebDriver:ReleaseActions", json!({})).map(|_| ())
    }

    pub fn press_tab(&mut self) -> Result<()> {
        self.send_chord(&[TAB])
    }

    pub fn keys(&mut self, combos: &[String], confirmed: bool) -> Result<String> {
        let chords: Vec<Vec<char>> = combos.iter().map(|c| chord(c)).collect::<Result<_>>()?;
        for keys in &chords {
            let (last, held) = (keys[keys.len() - 1], &keys[..keys.len() - 1]);
            if (last == 'v' && held.iter().any(|k| [CTRL, META].contains(k))) || (last == INSERT && held.contains(&SHIFT)) {
                return refused("paste is refused: type the text (`browser type`) instead");
            }
        }
        self.guard_key(&chords[0], confirmed)?;
        let mark = self.mark()?;
        for (i, keys) in chords.iter().enumerate() {
            // Each on its own: the one before may have moved the focus, or opened a dialog.
            let next = self.guard_key(keys, confirmed).and_then(|()| self.send_chord(keys));
            if let Err(e) = next {
                if i > 0 {
                    show(&format!("sent {} of {}: {}\n{}", i, chords.len(), combos[..i].join(" "), self.changes(&mark, &[])?));
                }
                return Err(e);
            }
            sleep(0.05);
        }
        Ok(format!("sent {}\n{}", combos.join(" "), self.changes(&mark, &[])?))
    }

    // ---- downloads ----

    pub fn download(&mut self, what: &str, to: Option<&str>, timeout: f64, confirmed: bool) -> Result<String> {
        let to = match to.map(|t| (t, expand(t).canonicalize())) {
            None => None,
            Some((_, Ok(to))) if to.is_dir() => Some(to),
            Some((raw, _)) => return usage(format!("no folder {raw}")),
        };
        if let Some(to) = to.as_ref().filter(|_| !confirmed)
            && let Some(why) = private_path(to, &std::env::current_dir().unwrap_or_default(), &home())
        {
            return refused(format!("{} {why}. Tell the person what would be saved there, and repeat with --confirmed only after they agree.", to.display()));
        }
        let dir = downloads();
        fs::create_dir_all(&dir)?;
        // All sessions save here: one at a time, or each takes the other's file for its own.
        let (turn, until) = (fs::File::open(&dir)?, monotonic() + timeout);
        while turn.try_lock().is_err() {
            if monotonic() > until {
                bail!("the download of another session is still running after {timeout} s; nothing was pressed");
            }
            sleep(0.1);
        }
        let sizes = || -> Result<Vec<(String, u64)>> {
            let mut all = Vec::new();
            for e in fs::read_dir(&dir)?.flatten() {
                all.push((e.file_name().to_string_lossy().into_owned(), e.metadata().map(|m| m.len()).unwrap_or(0)));
            }
            all.sort();
            Ok(all)
        };
        let before: HashSet<String> = sizes()?.into_iter().map(|(name, _)| name).collect();
        let said = self.press(what, None, false, None, confirmed, Click::Once)?;
        let (until, mut last, mut steady) = (monotonic() + timeout, Vec::new(), 0);
        while monotonic() < until {
            let now: Vec<(String, u64)> = sizes()?.into_iter().filter(|(name, _)| !before.contains(name)).collect(); // only this download's
            let writing = now.iter().any(|(name, _)| [".part", ".crdownload", ".tmp"].iter().any(|e| name.ends_with(e)));
            steady = if !now.is_empty() && !writing && now == last { steady + 1 } else { 0 };
            if steady >= 3 {
                // A second's rest: a page that saves several starts them one after another.
                let mut out = Vec::new();
                for (name, size) in &now {
                    let file = dir.join(name);
                    let file = if let Some(to) = &to { move_into(&file, to)? } else { file };
                    out.push(format!("saved {} ({size} bytes)", file.display()));
                }
                return Ok(out.join("\n"));
            }
            last = now;
            sleep(0.3);
        }
        bail!("no finished download in {} within {timeout} s; the press gave:\n{said}", dir.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(line: &[&str]) -> Result<Vec<(String, String)>> {
        parse_fill(&strings(line), None)
    }

    #[test]
    fn fields_split_at_the_first_equals_sign() {
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(fill(&["a=1", "b=x=y"]).unwrap(), [pair("a", "1"), pair("b", "x=y")]);
        assert_eq!(fill(&["Email=", " Name =Ada"]).unwrap(), [pair("Email", ""), pair("Name", "Ada")]);
        for bad in [&["a"][..], &[], &["=v"], &["Name=a", "name=b"]] {
            assert!(fill(bad).unwrap_err().is::<Usage>(), "{bad:?}");
        }
        let file = std::env::temp_dir().join(format!("agent-desk-fill-{}.json", std::process::id()));
        fs::write(&file, r#"{"Age": 36, "Name": "Ada", "Terms": true}"#).unwrap();
        let name = file.to_str().unwrap();
        assert_eq!(parse_fill(&[], Some(name)).unwrap(), [pair("Age", "36"), pair("Name", "Ada"), pair("Terms", "on")]);
        assert!(parse_fill(&strings(&["a=1"]), Some(name)).is_err());
        fs::write(&file, "[1]").unwrap();
        assert!(parse_fill(&[], Some(name)).is_err());
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn chords() {
        assert_eq!(chord("ctrl+a").unwrap(), [CTRL, 'a']);
        assert_eq!(chord("Shift+A").unwrap(), [SHIFT, 'a']);
        assert_eq!(chord("A").unwrap(), ['A']);
        assert_eq!((chord("ctrl++").unwrap(), chord("ctrl+plus").unwrap(), chord("+").unwrap()), (vec![CTRL, '+'], vec![CTRL, '+'], vec!['+']));
        assert_eq!(chord("F12").unwrap(), ['\u{e03c}']);
        assert!(chord("").is_err() && chord("hyper+x").is_err() && chord("F13").is_err());
    }

    #[test]
    fn a_drag_starts_and_ends_on_its_controls() {
        let steps = drag_steps(&json!("A"), &json!("B"));
        let kinds: Vec<&str> = steps.iter().map(|s| get_str(s, "type")).collect();
        assert_eq!((kinds[0], kinds[1], kinds[kinds.len() - 1]), ("pointerMove", "pointerDown", "pointerUp"));
        assert_eq!((&steps[0]["origin"], &steps[steps.len() - 2]["origin"]), (&json!("A"), &json!("B")));
    }

    /// Which files may go to a page without the person's word.
    #[test]
    fn uploads_from_elsewhere_need_a_yes() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let tmp = PathBuf::from(format!("/tmp/agent-desk-upload-{}", std::process::id()));
        fs::create_dir_all(tmp.join(".hidden/web")).unwrap();
        fs::write(tmp.join("ok.txt"), "x").unwrap();
        fs::write(tmp.join(".hidden/k"), "x").unwrap();
        fs::write(tmp.join(".hidden/web/k"), "x").unwrap();
        std::os::unix::fs::symlink(repo.join("README.md"), tmp.join("link")).unwrap();
        let check = |path: &Path, cwd: &Path| upload_files(&[path.display().to_string()], cwd, &home());
        let outside = |path: &Path, cwd: &Path| check(path, cwd).unwrap().1.is_some();
        assert!(!outside(&tmp.join("ok.txt"), &tmp) && !outside(&repo.join("README.md"), repo));
        assert!(outside(&tmp.join(".hidden/k"), &tmp), "a dot path");
        assert!(!outside(&tmp.join(".hidden/web/k"), &tmp.join(".hidden/web")), "only dot names below the working directory count");
        assert!(outside(&tmp.join(".hidden/k"), &tmp.join(".hidden")), "a dot folder as working directory opens nothing");
        assert!(outside(&repo.join("README.md"), &home()), "the home as working directory opens nothing");
        assert!(outside(Path::new("/etc/passwd"), Path::new("/etc")));
        assert!(outside(&tmp.join("link"), &tmp), "a link counts as what it points to");
        assert_eq!(check(&tmp.join("link"), &tmp).unwrap().0, [repo.join("README.md").canonicalize().unwrap()]);
        for bad in [format!("{}\n/etc/passwd", tmp.join("ok.txt").display()), tmp.join("nope").display().to_string(), tmp.display().to_string()] {
            assert!(upload_files(&[bad], &tmp, &home()).is_err());
        }
        fs::remove_dir_all(tmp).unwrap();
    }
}
