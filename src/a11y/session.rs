//! `controls`, `press` and `fill`: find what is meant, use it, say what changed.

use super::*;

pub(super) const LIMIT: usize = 120;
pub(super) const USUAL: &[&str] = &["click", "press", "activate", "toggle", "open", "jump", "select", "doDefault", "showMenu", "check", "uncheck"];

/// What a field is to become.
enum Set {
    Check(bool),
    Number(f64),
    Choice(usize, String),
    Text(String),
}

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
        let find_ = typed(find.unwrap_or_default());
        let wanted: Vec<&Control> = found
            .iter()
            .filter(|c| all || ((!c.name.is_empty() || c.is("editable")) && !c.is("disabled") && !c.minor))
            .filter(|c| typed(&c.name).contains(&find_) || c.value.as_ref().is_some_and(|v| typed(v).contains(&find_)))
            .collect();
        let shown = &wanted[..if all { wanted.len() } else { wanted.len().min(LIMIT) }];
        let numbers = self.numbers.give(shown, &self.desk.alive)?;
        let mut last = None;
        for (n, c) in numbers.iter().zip(shown) {
            if last != Some(&c.window.id) {
                last = Some(&c.window.id);
                let several = wanted.iter().any(|w| w.id.0 == c.id.0 && w.window.id != c.window.id);
                let title = if several { c.window.called() } else { String::new() };
                self.say(format!("{}{title}:{}", c.app, c.window.said()));
            }
            self.say(c.line(n));
        }
        if shown.is_empty() {
            self.why_nothing()?;
        }
        for (_, app) in self.desk.silent.clone() {
            self.say(format!("{app} does not answer"));
        }
        if shown.is_empty() {
            self.say(match find {
                Some(text) if !found.is_empty() => format!("no controls matching {}", quote(text)),
                _ if !found.is_empty() => format!("only {} without a name or use of their own, or disabled: --all. An app that has just started may list more in a moment", found.len()),
                _ => "no controls; the app may not support accessibility: use look".into(),
            });
        }
        if shown.len() < wanted.len() || self.desk.cut {
            self.say(format!("… {} more: --find TEXT, --app NAME or --all", wanted.len() - shown.len()));
        }
        Ok(())
    }

    /// Nothing was found, and this may be why.
    fn why_nothing(&self) -> Result<()> {
        if let Some((_, app)) = self.desk.silent.first() {
            return stop(1, format!("{app} does not answer; look shows its window"));
        }
        if let Some(app) = self.app.filter(|app| !self.desk.apps.iter().any(|a| a.is(app))) {
            let there: Vec<&str> = self.desk.apps.iter().map(|a| a.name.as_str()).collect();
            return stop(3, format!("no app here is named {}; there {}", quote(app), if there.is_empty() { "are none with controls".into() } else { format!("is {}", there.join(", ")) }));
        }
        Ok(())
    }

    /// These as numbered lines.
    fn rows(&mut self, some: &[&Control]) -> Result<String> {
        let numbers = self.numbers.give(some, &self.desk.alive)?;
        Ok(numbers.iter().zip(some).map(|(n, c)| format!("\n  {} in {}", c.line(n), c.app)).collect())
    }

    /// The dialog that must be answered before C can be used.
    fn in_the_way(&self, c: &Control) -> Option<&Rc<Window>> {
        self.desk.windows.iter().find(|w| {
            let same_app = w.id.as_ref().is_some_and(|id| id.0 == c.id.0);
            w.modal && same_app && w.id != c.window.id && (w.front || !c.window.modal)
        })
    }

    /// The control a number or a name means. Of several with the name, those that fit the command.
    pub(super) fn pick(&mut self, what: &str, found: &[Control], fits: &dyn Fn(&Control) -> bool) -> Result<Control> {
        let number = what.strip_prefix('#').unwrap_or(what).parse::<u64>().ok();
        let c = match number.filter(|_| what.starts_with('#') || !found.iter().any(|c| same_name(&c.name, what))) {
            Some(n) => self.numbered(n, found)?,
            None => {
                let c = self.named(what, found, fits)?;
                // A calculator's button 7 or control number 7?
                if let Some(other) = self.numbers.refs.iter().find(|r| Some(r.0) == number && r.1 != c.id) {
                    let other = format!("{} {}", other.2, quote(&other.3));
                    return stop(3, format!("{what} is the number of {other} and the name of another control; use #{what} for the first, or a number:{}", self.rows(&[&c])?));
                }
                c
            }
        };
        if let Some(w) = self.in_the_way(&c).cloned() {
            let answers: Vec<&Control> = found.iter().filter(|c| c.window.id == w.id && !c.name.is_empty() && !c.minor).take(12).collect();
            return stop(3, format!("{} can't be used until the dialog{} is answered:{}{}", c.label(), w.called(), w.said(), self.rows(&answers)?));
        }
        Ok(c)
    }

    fn numbered(&self, n: u64, found: &[Control]) -> Result<Control> {
        let Some((_, id, role, name)) = self.numbers.refs.iter().find(|r| r.0 == n) else { return stop(3, format!("no control {n}; run controls")) };
        let was = format!("{role} {}", quote(cut(name, 120)));
        match found.iter().find(|c| c.id == *id) {
            None => {
                self.why_nothing()?;
                stop(3, format!("{n} was {was}, which is gone or moved; run controls again"))
            }
            Some(c) if (&c.role, &c.name) != (role, name) => stop(3, format!("{n} was {was} and is now {}; run controls again", c.label())),
            Some(c) => Ok(c.clone()),
        }
    }

    fn named(&mut self, what: &str, found: &[Control], fits: &dyn Fn(&Control) -> bool) -> Result<Control> {
        if squeeze(what).is_empty() {
            return stop(2, "a control's name can't be empty; run controls for numbers");
        }
        let exact: Vec<&Control> = found.iter().filter(|c| c.name == squeeze(what)).collect();
        let mut some = if exact.iter().any(|c| fits(c)) { exact } else { found.iter().filter(|c| same_name(&c.name, what)).collect() };
        let partly = some.is_empty();
        if partly {
            some = found.iter().filter(|c| !c.minor && has_word(&typed(&c.name), &[&typed(what)])).collect();
        }
        for prefer in [&fits as &dyn Fn(&Control) -> bool, &|c| self.in_the_way(c).is_none(), &|c| !c.minor, &|c| !c.is("disabled")] {
            if some.iter().any(|c| prefer(c)) {
                some.retain(|c| prefer(c));
            }
        }
        // Save in the dialog, not the Save in the tool bar behind it.
        if some.iter().filter(|c| c.window.front).count() == 1 {
            some.retain(|c| c.window.front);
        }
        // "Replace" for a dialog without one is not the "Find and Replace" behind it.
        let behind = partly && found.iter().any(|c| c.window.front) && !some.iter().any(|c| c.window.front);
        match some.as_slice() {
            [] => {
                self.why_nothing()?;
                let part = |c: &&Control| !c.minor && self.in_the_way(c).is_none() && typed(&c.name).contains(&typed(what));
                let close: Vec<&Control> = found.iter().filter(part).take(8).collect();
                let hint = if close.is_empty() { "; run controls".into() } else { format!(", only parts of longer ones:{}", self.rows(&close)?) };
                stop(3, format!("no control named {}{hint}", quote(what)))
            }
            [one] if !behind => Ok((*one).clone()),
            many => {
                let more = if many.len() > 12 { format!("\n… {} more: controls --find TEXT", many.len() - 12) } else { String::new() };
                let where_ = if behind { "the window in front has none. Behind it " } else { "" };
                let (controls, match_) = if many.len() == 1 { ("control", "matches") } else { ("controls", "match") };
                stop(3, format!("{where_}{} {controls} {match_} {}; use a number:{}{more}", many.len(), quote(what), self.rows(&many[..many.len().min(12)])?))
            }
        }
    }

    pub(super) fn guard(&self, c: &Control) -> Result<()> {
        if !self.confirmed && c.may_lose() {
            let answers = if c.window.warns.is_some() { format!(" It answers{}{}.", c.window.called(), c.window.said()) } else { String::new() };
            return stop(
                4,
                format!(
                    "{} may lose data, and files here are the real ones.{answers} Unless you made what would be lost yourself, tell the person what it is and repeat with --confirmed only after they agree.",
                    c.label(),
                ),
            );
        }
        self.enabled(c)
    }

    pub(super) fn enabled(&self, c: &Control) -> Result<()> {
        if c.is("disabled") { stop(3, format!("{} is disabled", c.label())) } else { Ok(()) }
    }

    /// Which of its actions a press uses. Qt says Press where GTK says press.
    fn usual(c: &Control) -> Option<usize> {
        USUAL.iter().find_map(|u| c.actions.iter().position(|a| a.eq_ignore_ascii_case(u)))
    }

    pub(super) fn press(&mut self, c: &Control, action: Option<&str>) -> Result<()> {
        self.guard(c)?;
        let found = match action {
            Some(action) => c.actions.iter().position(|a| a.eq_ignore_ascii_case(action)),
            None => Self::usual(c),
        };
        let selects = c.selects.is_some() && found.is_none() && action.is_none_or(|a| a == "select");
        // An app may act on the row that is selected, whichever one it was told to use.
        if selects || (found.is_some() && c.role == "table cell" && c.selects.is_some() && !c.is("selected")) {
            let done = self.select(c)?;
            if selects {
                return if done { Ok(self.say(format!("select {}", c.label()))) } else { stop(1, format!("{} refused to be selected: click it on the screen", c.label())) };
            }
        }
        let Some(i) = found else {
            let others: Vec<&str> = c.actions.iter().map(String::as_str).filter(|a| !a.eq_ignore_ascii_case("set focus")).collect();
            if action.is_some() || !others.is_empty() {
                return stop(3, format!("{} can {}; choose with --action", c.label(), if others.is_empty() { "do nothing".into() } else { others.join(", ") }));
            }
            // A GTK 4 check box or a Qt drop-down: a person could use it, but it offers nothing here.
            let focused = c.focuses && self.desk.act(c, c.id.1.call(COMPONENT, "GrabFocus", vec![]))?.value() == Some(Value::Bool(true));
            return stop(3, if focused {
                format!("{} only takes the focus, and has it now: `key space` or `key Down` uses it", c.label())
            } else {
                format!("{} offers nothing to press: click it on the screen (click --text {})", c.label(), shell_quote(cut(&c.name, 120)))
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

    /// Select a row, a tab or an icon and nothing else beside it, and give it the focus, as a
    /// click does: what is typed next would otherwise go to LibreOffice's cursor in another cell.
    fn select(&mut self, c: &Control) -> Result<bool> {
        let Some(list) = &c.selects else { return Ok(false) };
        if c.focuses && self.desk.act(c, c.id.1.call(COMPONENT, "GrabFocus", vec![]))?.value() == Some(Value::Bool(true)) {
            sleep(0.03);
            if self.desk.again(c)?.is_some_and(|c| c.is("selected") || (c.role == "table cell" && c.is("focused"))) {
                return Ok(true);
            }
        }
        let has = self.desk.bus.call(list.call(ACCESSIBLE, "GetInterfaces", vec![]), PATIENCE)?.value().unwrap_or_default();
        let has = |interface: &str| has.as_array().is_some_and(|all| all.iter().any(|i| i == interface));
        let number = |reply: Reply| reply.value().and_then(|n| n.as_i64()).filter(|n| *n >= 0).map(|n| n as i32);
        let Some(at) = number(self.desk.bus.call(c.id.1.call(ACCESSIBLE, "GetIndexInParent", vec![]), PATIENCE)?) else { return Ok(false) };
        let yes = |reply: Reply| reply.value() == Some(Value::Bool(true));
        if has(SELECTION) {
            self.desk.act(c, list.call(SELECTION, "ClearSelection", vec![]))?;
            if yes(self.desk.act(c, list.call(SELECTION, "SelectChild", vec![Arg::I(at)]))?) {
                return Ok(true);
            }
        }
        if !has(TABLE) {
            return Ok(false);
        }
        let Some(row) = number(self.desk.bus.call(list.call(TABLE, "GetRowAtIndex", vec![Arg::I(at)]), PATIENCE)?) else { return Ok(false) };
        Ok(yes(self.desk.act(c, list.call(TABLE, "AddRowSelection", vec![Arg::I(row)]))?))
    }

    /// What a press changed: the windows, controls and texts that are new, different or gone.
    pub(super) fn report(&mut self, before: &[Control], windows: &[Rc<Window>], texts: &[Text]) -> Result<()> {
        let was: HashMap<&Id, &Control> = before.iter().map(|c| (&c.id, c)).collect();
        let said: HashMap<&Id, &str> = texts.iter().map(|t| (&t.id, t.says.as_str())).collect();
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
            let mut fresh: Vec<&Control> = now.iter().filter(|c| !c.minor && was.get(&c.id).is_none_or(|w| w.looks() != c.looks())).collect();
            let ended = |id: &Id| !self.desk.alive.contains(&id.0);
            let mut gone: Vec<&Control> = before.iter().filter(|c| !c.minor && !there.contains(&c.id) && !ended(&c.id)).collect();
            // LibreOffice makes its cells anew all the time, and some lists do on every change.
            fresh.retain(|c| {
                let same = |old: &&Control| !was.contains_key(&c.id) && old.window.id == c.window.id && old.looks() == c.looks();
                gone.iter().position(same).map(|i| gone.swap_remove(i)).is_none()
            });
            let not_in = |w: &Window, list: &[Rc<Window>]| !list.iter().any(|x| x.id == w.id);
            let opened: Vec<_> = self.desk.windows.iter().filter(|w| not_in(w, windows) && !(w.title.is_empty() && w.says.is_empty())).cloned().collect();
            let closed: Vec<_> = windows.iter().filter(|w| not_in(w, &self.desk.windows) && !w.id.as_ref().is_some_and(ended)).collect();
            let quit: BTreeMap<i64, &str> = before.iter().filter(|c| ended(&c.id)).map(|c| (c.id.0, c.app.as_str())).collect();
            // What an opened dialog says is on its own line.
            let changed = |t: &&Text| said.get(&t.id) != Some(&t.says.as_str()) && !opened.iter().any(|w| w.id == t.window);
            let mut wrote: Vec<Text> = self.desk.texts.iter().filter(changed).cloned().collect();
            // Until something changed, and then until it stays: a dialog goes in several steps.
            let looks: Vec<_> = now.iter().map(|c| (c.id.clone(), format!("{:?}", c.looks()))).collect();
            let same = fresh.is_empty() && gone.is_empty() && opened.is_empty() && closed.is_empty() && quit.is_empty() && wrote.is_empty();
            if monotonic() < until && (same || std::mem::replace(&mut last, looks.clone()) != looks) {
                continue;
            }
            let named: Vec<&Control> = fresh.into_iter().filter(|c| !c.name.is_empty() || c.value.as_ref().is_some_and(|v| !v.is_empty())).collect();
            // A window that closed is one change, not all that was in it.
            let gone: Vec<&Control> = gone.into_iter().filter(|c| !c.name.is_empty() && !closed.iter().any(|w| w.id == c.window.id)).collect();
            let total = named.len() + gone.len();
            for app in quit.values() {
                self.say(format!("{app} ended"));
            }
            for w in &closed {
                self.say(format!("window{} closed", w.called()));
            }
            for w in &opened {
                self.say(format!("window{} opened{}", w.called(), w.said()));
            }
            // Another page brings many: what is worth a line then is the text that changed.
            if wrote.len() > 6 {
                wrote.sort_by_key(|t| !said.contains_key(&t.id));
                let same = wrote.iter().filter(|t| said.contains_key(&t.id)).count();
                self.say(format!("+ {} new texts", wrote.len() - same));
                wrote.truncate(same);
            }
            for t in wrote.iter().take(6) {
                let says = quote(cut(&t.says, 200));
                self.say(match said.get(&t.id) {
                    Some(old) => format!("~ text {} is now {says}", quote(cut(old, 200))),
                    None => format!("+ text {says}"),
                });
            }
            if wrote.len() > 6 {
                self.say(format!("… {} more texts", wrote.len() - 6));
            }
            let shown = &named[..named.len().min(25)];
            for (n, c) in self.numbers.give(shown, &self.desk.alive)?.iter().zip(shown) {
                self.say(format!("{} {}", if was.contains_key(&c.id) { "~" } else { "+" }, c.line(n)));
            }
            for c in gone.iter().take(25 - shown.len()) {
                self.say(format!("- {}", c.label()));
            }
            if total == 0 && closed.is_empty() && opened.is_empty() && quit.is_empty() && wrote.is_empty() {
                self.say("no control changed (look shows the rest of the window)");
            } else if total > 25 {
                self.say(format!("… {} more changes", total - 25));
            }
            return Ok(());
        }
    }

    /// Everything is found and checked before anything is changed.
    pub(super) fn fill_all(&mut self, words: &[String], found: &[Control]) -> Result<()> {
        let mut todo = Vec::new();
        for word in words {
            // A name may have a = in it too.
            let mut splits = word.match_indices('=').map(|(i, _)| (&word[..i], &word[i + 1..])).filter(|(name, _)| !name.is_empty());
            let first = splits.clone().next();
            let Some((name, value)) = splits.find(|(name, _)| found.iter().any(|c| same_name(&c.name, name))).or(first) else { return stop(2, "fill takes NAME=VALUE …") };
            let fits = |c: &Control| match on_off(value) {
                _ if !c.takes_a_value() => false,
                None => !CHECKS.contains(&c.role.as_str()),
                Some(_) => true,
            };
            let c = self.pick(name, found, &fits)?;
            let set = self.plan(&c, value)?;
            todo.push((c, set));
        }
        todo.iter().try_for_each(|(c, set)| self.fill(c, set))
    }

    /// What filling C with VALUE will do, or why it can't be done.
    fn plan(&mut self, c: &Control, value: &str) -> Result<Set> {
        if c.is("secret") {
            return stop(4, format!("{} takes a secret; never fill one", c.label()));
        }
        if c.is("disabled") {
            return stop(3, format!("{} is disabled; nothing was filled. If another field turns it on, fill that one first, in a command of its own", c.label()));
        }
        if CHECKS.contains(&c.role.as_str()) {
            let Some(on) = on_off(value) else {
                // GTK 4's drop-down is one, and it does not say what is in its list.
                let list = if c.role == "toggle button" { "; if it opens a list, press it, press the choice, then `key Return`" } else { "" };
                return stop(2, format!("{} takes on or off{list}", c.label()));
            };
            if c.is("on") != on {
                self.guard(c)?;
                if Self::usual(c).is_none() {
                    self.press(c, None)?; // says why not, and how else
                }
            }
            return Ok(Set::Check(on));
        }
        if matches!(c.role.as_str(), "spin button" | "slider") {
            return match value.trim().parse::<f64>().ok().filter(|n| n.is_finite()) {
                Some(n) => Ok(Set::Number(n)),
                None => stop(2, format!("{} takes a number", c.label())),
            };
        }
        if c.chooses {
            let choices = self.desk.choices(c)?;
            let has = |test: &dyn Fn(&str) -> bool| (0..choices.len()).filter(|&i| test(&typed(&choices[i]))).collect::<Vec<_>>();
            let value = typed(value);
            let exact = has(&|x| x == value);
            let [i] = (if exact.is_empty() { has(&|x| x.contains(&value)) } else { exact })[..] else {
                return stop(3, format!("{} takes one of: {}", c.label(), quote(cut(&choices.join(", "), 400))));
            };
            return Ok(Set::Choice(i, choices[i].clone()));
        }
        if c.is("editable") {
            return Ok(Set::Text(value.to_owned()));
        }
        let how = if c.role == "combo box" { " that can be set from here: open it (press, or `key space` once it has the focus) and choose" } else { "" };
        stop(3, format!("{} is not a field{how}", c.label()))
    }

    fn fill(&mut self, c: &Control, set: &Set) -> Result<()> {
        let want = match set {
            Set::Check(on) => {
                if c.is("on") != *on {
                    self.press(c, None)?;
                }
                if *on { "on".into() } else { "off".into() }
            }
            Set::Number(n) => {
                let set = vec![Arg::S(VALUE.into()), Arg::S("CurrentValue".into()), Arg::Double(*n)];
                self.desk.act(c, c.id.1.call(PROPERTIES, "Set", set))?;
                number_text(*n)
            }
            Set::Choice(i, name) => {
                self.desk.act(c, c.id.1.call(SELECTION, "SelectChild", vec![Arg::I(*i as i32)]))?;
                name.clone()
            }
            Set::Text(text) => {
                self.desk.act(c, c.id.1.call(EDITABLE, "SetTextContents", vec![Arg::S(text.clone())]))?;
                text.clone()
            }
        };
        let until = monotonic() + 1.0;
        loop {
            let now = self.desk.again(c)?;
            let got = match now {
                Some(now) if matches!(set, Set::Check(_)) => Some(if now.is("on") { "on" } else { "off" }.to_owned()),
                Some(_) if matches!(set, Set::Text(_)) => self.whole_text(&c.id.1)?,
                Some(now) => now.value,
                None => None,
            };
            if got.as_deref() == Some(&want) {
                self.say(format!("{} = {}", if c.name.is_empty() { &c.role } else { &c.name }, quote(&want)));
                return Ok(());
            }
            // A spreadsheet shows what a formula gives, and writes a number its own way.
            if let Some(got) = got.as_ref().filter(|got| c.role == "table cell" && Some(*got) != c.value.as_ref()) {
                self.say(format!("{} = {} from {}", c.name, quote(cut(got, 400)), quote(cut(&want, 400))));
                return Ok(());
            }
            if monotonic() > until {
                let got = got.map(|g| format!("holds {}", quote(cut(&g, 400)))).unwrap_or_else(|| "can't be read back".into());
                let how = if c.role == "table cell" { ": press it, then type" } else { "" };
                return stop(1, format!("{} {got}, not {}{how}", c.label(), quote(cut(&want, 400))));
            }
            sleep(0.03);
        }
    }

    pub(super) fn whole_text(&mut self, node: &Node) -> Result<Option<String>> {
        let Some(count) = self.desk.bus.call(node.get(TEXT, "CharacterCount"), PATIENCE)?.value().and_then(|n| n.as_i64()) else { return Ok(None) };
        let text = self.desk.bus.call(node.call(TEXT, "GetText", vec![Arg::I(0), Arg::I(count as i32)]), PATIENCE)?;
        Ok(text.value().and_then(|t| t.as_str().map(|t| t.replace('\u{2029}', "\n")))) // Qt's end of a paragraph
    }
}
