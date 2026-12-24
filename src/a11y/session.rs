//! `controls`, `press` and `fill`: find what is meant, use it, say what changed.

use super::*;

pub(super) const LIMIT: usize = 120;
pub(super) const USUAL: &[&str] = &["click", "press", "activate", "toggle", "open", "jump", "select", "doDefault", "showMenu"];

/// controls.json: the last number given and what each stands for.
pub(super) struct Numbers<'a> {
    pub(super) file: &'a Path,
    pub(super) last: u64,
    pub(super) refs: Vec<(u64, Id, String, String)>, // number, control, role and name when last shown
}

impl Numbers<'_> {
    pub(super) fn load(file: &Path) -> Numbers<'_> {
        let v = read_json(file).unwrap_or_default();
        let read = |(n, r): (&String, &Value)| {
            let id = (r[0][0].as_i64()?, Node { bus: r[0][1].as_str()?.into(), path: r[0][2].as_str()?.into() });
            Some((n.parse().ok()?, id, r[1].as_str()?.to_owned(), r[2].as_str()?.to_owned()))
        };
        Numbers { file, last: v["last"].as_u64().unwrap_or(0), refs: v["refs"].as_object().into_iter().flatten().filter_map(read).collect() }
    }

    /// The number of each, which stays its own; remembers what it is called now. Only for
    /// controls that are printed: a number is refused once its control is not what was shown.
    pub(super) fn give(&mut self, shown: &[&Control], alive: &HashSet<i64>) -> Result<Vec<String>> {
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
pub(super) struct Session<'a> {
    pub(super) desk: Desk,
    pub(super) numbers: Numbers<'a>,
    pub(super) app: Option<&'a str>,
    pub(super) confirmed: bool,
    pub(super) out: String,
}

impl Session<'_> {
    pub(super) fn say(&mut self, line: impl AsRef<str>) {
        self.out.push_str(line.as_ref());
        self.out.push('\n');
    }

    pub(super) fn show(&mut self, found: &[Control], find: Option<&str>, all: bool) -> Result<()> {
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
            if last != Some(&c.window.id) {
                last = Some(&c.window.id);
                let several = wanted.iter().any(|w| w.id.0 == c.id.0 && w.window.id != c.window.id);
                let title = if several { format!(" {}", quote(&c.window.title)) } else { String::new() };
                self.say(format!("{}{title}:{}", c.app, c.window.said()));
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
    pub(super) fn pick(&mut self, what: &str, found: &[Control], fits: fn(&Control) -> bool) -> Result<Control> {
        if let Ok(n) = what.parse::<u64>() {
            let Some((_, id, role, name)) = self.numbers.refs.iter().find(|r| r.0 == n) else { return stop(3, format!("no control {n}; run controls")) };
            let was = format!("{role} {}", quote(name));
            return match found.iter().find(|c| c.id == *id) {
                None => stop(3, format!("{n} was {was}, which is gone or moved; run controls again")),
                Some(c) if (&c.role, &c.name) != (role, name) => stop(3, format!("{n} was {was} and is now {}; run controls again", c.label())),
                Some(c) => Ok(c.clone()),
            };
        }
        // As typed on a keyboard.
        let plain = |s: &str| s.to_lowercase().replace('’', "'").replace('…', "...");
        let fold = |s: &str| plain(s).trim_end_matches([':', '.']).to_owned();
        let mut some: Vec<&Control> = found.iter().filter(|c| fold(&c.name) == fold(what)).collect();
        let partly = some.is_empty();
        if partly {
            some = found.iter().filter(|c| plain(&c.name).contains(&plain(what))).collect();
        }
        let enabled: Vec<&Control> = some.iter().copied().filter(|c| !c.is("disabled")).collect();
        let mut usable = if enabled.is_empty() { some } else { enabled };
        if usable.iter().any(|c| fits(c)) {
            usable.retain(|c| fits(c));
        }
        // Save in the dialog, not the Save in the tool bar behind it.
        if usable.iter().filter(|c| c.window.front).count() == 1 {
            usable.retain(|c| c.window.front);
        }
        // "Replace" for a dialog without one is not the "Find and Replace" behind it.
        let behind = partly && found.iter().any(|c| c.window.front) && !usable.iter().any(|c| c.window.front);
        match usable.as_slice() {
            [] => stop(3, format!("no control named {}; run controls", quote(what))),
            [one] if !behind => Ok((*one).clone()),
            many => {
                let shown = &many[..many.len().min(12)];
                let numbers = self.numbers.give(shown, &self.desk.alive)?;
                let rows: Vec<String> = numbers.iter().zip(shown).map(|(n, c)| format!("  {} in {}", c.line(n), c.app)).collect();
                let more = if many.len() > 12 { format!("\n… {} more: controls --find TEXT", many.len() - 12) } else { String::new() };
                let where_ = if behind { "the window in front has none. Behind it " } else { "" };
                let (controls, match_) = if many.len() == 1 { ("control", "matches") } else { ("controls", "match") };
                stop(3, format!("{where_}{} {controls} {match_} {}; use a number:\n{}{more}", many.len(), quote(what), rows.join("\n")))
            }
        }
    }

    pub(super) fn guard(&self, c: &Control) -> Result<()> {
        if !self.confirmed && c.may_lose() {
            return stop(
                4,
                format!(
                    "{} may lose data, and files here are the real ones.{} Tell the person what would be lost; repeat with --confirmed only after they agree.",
                    c.label(),
                    if c.window.warns { format!(" It answers{}.", c.window.said()) } else { String::new() }
                ),
            );
        }
        self.enabled(c)
    }

    pub(super) fn enabled(&self, c: &Control) -> Result<()> {
        if c.is("disabled") { stop(3, format!("{} is disabled", c.label())) } else { Ok(()) }
    }

    pub(super) fn press(&mut self, c: &Control, action: Option<&str>) -> Result<()> {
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

    /// What a press changed: the windows and controls that are new, different or gone.
    pub(super) fn report(&mut self, before: &[Control], windows: &[Rc<Window>]) -> Result<()> {
        let was: HashMap<&Id, &Control> = before.iter().map(|c| (&c.id, c)).collect();
        let until = monotonic() + 0.6;
        let mut last = Vec::new();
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
            let not_in = |w: &Window, list: &[Rc<Window>]| !list.iter().any(|x| x.id == w.id);
            let opened: Vec<_> = self.desk.windows.iter().filter(|w| not_in(w, windows) && !(w.title.is_empty() && w.says.is_empty())).cloned().collect();
            let closed: Vec<_> = windows.iter().filter(|w| not_in(w, &self.desk.windows)).collect();
            // Until something changed, and then until it stays: a dialog goes in several steps.
            let looks: Vec<_> = now.iter().map(|c| (c.id.clone(), format!("{:?}", c.looks()))).collect();
            let same = fresh.is_empty() && gone.is_empty() && opened.is_empty() && closed.is_empty();
            if monotonic() < until && (same || std::mem::replace(&mut last, looks.clone()) != looks) {
                continue;
            }
            let named: Vec<&Control> = fresh.into_iter().filter(|c| !c.name.is_empty() || c.value.as_ref().is_some_and(|v| !v.is_empty())).collect();
            // A window that closed is one change, not all that was in it.
            let gone: Vec<&Control> = gone.into_iter().filter(|c| !c.name.is_empty() && !closed.iter().any(|w| w.id == c.window.id)).collect();
            let total = named.len() + gone.len();
            for w in &closed {
                self.say(format!("window {} closed", quote(&w.title)));
            }
            for w in &opened {
                self.say(format!("window {} opened{}", quote(&w.title), w.said()));
            }
            let shown = &named[..named.len().min(25)];
            for (n, c) in self.numbers.give(shown, &self.desk.alive)?.iter().zip(shown) {
                self.say(format!("{} {}", if was.contains_key(&c.id) { "~" } else { "+" }, c.line(n)));
            }
            for c in gone.iter().take(25 - shown.len()) {
                self.say(format!("- {}", c.label()));
            }
            if total == 0 && closed.is_empty() && opened.is_empty() {
                self.say("no control changed (look shows the rest of the window)");
            } else if total > 25 {
                self.say(format!("… {} more changes", total - 25));
            }
            return Ok(());
        }
    }

    pub(super) fn fill_all(&mut self, words: &[String], found: &[Control]) -> Result<()> {
        let mut todo = Vec::new();
        for word in words {
            let Some((name, value)) = word.split_once('=').filter(|(name, _)| !name.is_empty()) else { return stop(2, "fill takes NAME=VALUE …") };
            todo.push((self.pick(name, found, Control::takes_a_value)?, value)); // all found before any is changed
        }
        todo.iter().try_for_each(|(c, value)| self.fill(c, value))
    }

    pub(super) fn fill(&mut self, c: &Control, value: &str) -> Result<()> {
        if c.is("secret") {
            return stop(4, format!("{} takes a secret; never fill one", c.label()));
        }
        self.enabled(c)?;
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

    pub(super) fn whole_text(&mut self, node: &Node) -> Result<Option<String>> {
        let Some(count) = self.desk.bus.call(node.get(TEXT, "CharacterCount"), PATIENCE)?.value().and_then(|n| n.as_i64()) else { return Ok(None) };
        let text = self.desk.bus.call(node.call(TEXT, "GetText", vec![Arg::I(0), Arg::I(count as i32)]), PATIENCE)?;
        Ok(text.value().and_then(|t| t.as_str().map(str::to_owned)))
    }
}
