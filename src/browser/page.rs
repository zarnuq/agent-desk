//! The page as numbered controls, moving around in it, and what an action changed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde_json::{json, Value};

use super::engine::{el, ELEM};
use super::text::*;
use super::{refused, scripts, stale, Browser};
use crate::cli::usage;
use crate::util::*;

/// A control as the page listed it.
#[derive(Clone, PartialEq)]
pub struct Item {
    pub n: u64,
    pub role: String,
    pub name: String,
    pub value: String,
    pub states: Vec<String>,
    view: String,
    row: String,
}

impl Item {
    fn read(v: &Value) -> Item {
        let text = |key: &str| get_str(v, key).to_owned();
        let states = v["states"].as_array().into_iter().flatten().filter_map(|s| Some(s.as_str()?.to_owned())).collect();
        Item { n: v["n"].as_u64().unwrap_or(0), role: text("role"), name: text("name"), value: text("value"), states, view: text("view"), row: text("row") }
    }

    pub fn is(&self, state: &str) -> bool {
        self.states.iter().any(|s| s == state)
    }

    pub fn label(&self) -> String {
        format!("{} {} {}", self.role, self.n, quote(&self.name))
    }

    /// MARKS: is it above or below what is on screen? ROW: which of several of this name?
    fn line(&self, marks: bool, row: bool) -> String {
        let mark = match self.view.as_str() {
            "above" if marks => "^",
            "below" if marks => "v",
            _ if marks => " ",
            _ => "",
        };
        let mut out = format!("{}{mark} {} {}", self.n, self.role, quote(&self.name));
        if !self.value.is_empty() {
            out += &format!(" = {}", quote(&self.value));
        }
        if !self.states.is_empty() {
            out += &format!(" [{}]", self.states.join(","));
        }
        let row = if row { squeeze(&self.row.replace(&self.name, "")) } else { String::new() };
        if !row.is_empty() {
            out += &format!(" in {}", quote(&row));
        }
        out
    }
}

fn listing(items: &[&Item], limit: usize, marks: bool, more: &str) -> String {
    let mut names: HashMap<&str, usize> = HashMap::new();
    for i in items {
        *names.entry(&i.name).or_default() += 1;
    }
    let mut lines: Vec<String> = items.iter().take(limit).map(|i| i.line(marks, names[i.name.as_str()] > 1)).collect();
    if items.len() > limit {
        lines.push(format!("… {} more {more}", items.len() - limit));
    }
    lines.join("\n")
}

/// The page as it was before an action, for `changes` to compare with.
pub struct Mark {
    items: Vec<Item>,
    url: String,
    lines: HashSet<String>,
    outer: HashSet<String>,
}

/// Where a file the person named goes: the folder must be there, the name must say what it is.
pub fn out_path(raw: &str, kind: &str) -> Result<PathBuf> {
    let path = expand(raw);
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case(kind)) {
        return usage(format!("{raw}: this writes a .{kind} file, so name it that"));
    }
    match path.parent().filter(|p| p.is_dir()) {
        Some(_) => Ok(path),
        None => usage(format!("no folder {}", path.parent().unwrap_or(Path::new("/")).display())),
    }
}

impl Browser {
    pub fn cmd(&mut self, name: &str, params: Value) -> Result<Value> {
        match &mut self.engine {
            Some(engine) => engine.cmd(name, params),
            None => bail!("not connected to the browser"),
        }
    }

    pub fn js(&mut self, script: &str, args: Value) -> Result<Value> {
        self.cmd("WebDriver:ExecuteScript", json!({"script": script, "args": args}))
    }

    pub fn window_handles(&mut self) -> Result<Vec<String>> {
        let all = self.cmd("WebDriver:GetWindowHandles", json!({}))?;
        Ok(all.as_array().into_iter().flatten().filter_map(|h| Some(h.as_str()?.to_owned())).collect())
    }

    pub fn to_tab(&mut self, handle: &str) -> Result<()> {
        self.cmd("WebDriver:SwitchToWindow", json!({"handle": handle})).map(|_| ())
    }

    fn title(&mut self) -> Result<String> {
        Ok(self.cmd("WebDriver:GetTitle", json!({}))?.as_str().unwrap_or_default().to_owned())
    }

    /// None on privileged pages (about:newtab etc. refuse content commands).
    pub fn url(&mut self) -> Option<String> {
        let url = self.cmd("WebDriver:GetCurrentURL", json!({})).ok()?.as_str()?.to_owned();
        let privileged = (url.starts_with("about:") && url != "about:blank") || url.starts_with("chrome://");
        (!privileged).then_some(url)
    }

    pub fn page_url(&mut self) -> String {
        self.url().unwrap_or_default()
    }

    pub fn dialog(&mut self) -> Option<String> {
        self.cmd("WebDriver:GetAlertText", json!({})).ok().map(|t| t.as_str().unwrap_or_default().to_owned())
    }

    pub fn text(&mut self) -> Result<String> {
        Ok(self.js(scripts::TEXT, json!([]))?.as_str().unwrap_or_default().to_owned())
    }

    fn lines(&mut self) -> Vec<String> {
        self.text().unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect()
    }

    // ---- frames ----

    /// Commands go to the page itself for now; `enter_frame` goes back to the chosen frame.
    pub fn to_page(&mut self) -> Result<()> {
        self.cmd("WebDriver:SwitchToFrame", json!({"id": null})).map(|_| ())
    }

    /// Leave the chosen frame for good.
    fn top(&mut self) -> Result<()> {
        self.state.frame.clear();
        self.to_page()
    }

    fn frame_elements(&mut self) -> Result<Vec<String>> {
        let found = self.js(&format!("{}return deepAll('iframe,frame');", scripts::DEEP), json!([]))?;
        Ok(found.as_array().into_iter().flatten().filter_map(|f| Some(f[ELEM].as_str()?.to_owned())).collect())
    }

    fn step_in(&mut self, path: &[usize]) -> Result<bool> {
        self.to_page()?;
        for i in path {
            let Some(frame) = self.frame_elements()?.into_iter().nth(*i) else { return Ok(false) };
            self.cmd("WebDriver:SwitchToFrame", json!({"element": frame}))?;
        }
        Ok(true)
    }

    /// Back into the frame `frame N/M` chose; into the page when that is gone.
    pub fn enter_frame(&mut self) -> Result<()> {
        if self.state.frame.is_empty() {
            return Ok(());
        }
        if !self.step_in(&self.state.frame.clone()).unwrap_or(false) {
            self.top()?;
        }
        Ok(())
    }

    /// Every frame, with the path `frame` takes.
    pub fn frames(&mut self) -> Result<Vec<String>> {
        let (mut out, mut todo) = (Vec::new(), vec![Vec::new()]);
        while let Some(path) = todo.pop() {
            if out.len() >= 60 || !self.step_in(&path).unwrap_or(false) {
                continue; // it went away, or refuses scripts
            }
            let mut inner = Vec::new();
            for (i, frame) in self.frame_elements().unwrap_or_default().iter().enumerate() {
                let what = self.js(
                    "const f = arguments[0], t = f.title || f.name; return (f.src || '(srcdoc)').slice(0, 100) + (t ? ' ' + JSON.stringify(t) : '') + (f.getClientRects().length ? '' : ' (hidden)');",
                    json!([el(frame)]),
                )?;
                let mut at = path.clone();
                at.push(i);
                out.push((at.clone(), what.as_str().unwrap_or_default().to_owned()));
                inner.push(at);
            }
            if path.len() < 3 {
                todo.extend(inner);
            }
        }
        self.to_page()?;
        self.enter_frame()?;
        out.sort();
        let name = |p: &[usize]| p.iter().map(usize::to_string).collect::<Vec<_>>().join("/");
        Ok(out.into_iter().map(|(path, what)| format!("{} {what}", name(&path))).collect())
    }

    pub fn choose_frame(&mut self, path: Vec<usize>) -> Result<()> {
        if !self.step_in(&path)? {
            self.enter_frame()?; // where it was
            return stale(format!("no frame {} (`browser frames` lists them)", path.iter().map(usize::to_string).collect::<Vec<_>>().join("/")));
        }
        self.state.frame = path;
        Ok(())
    }

    // ---- controls ----

    /// Every visible control. Without REBASE the numbers keep the names they were listed with.
    pub fn snapshot(&mut self, rebase: bool) -> Result<Vec<Item>> {
        let got = self.js(scripts::SNAPSHOT, json!([self.state.next]))?;
        self.state.next = got["next"].as_u64().unwrap_or(self.state.next);
        let items: Vec<Item> = got["items"].as_array().into_iter().flatten().map(Item::read).collect();
        self.state.remember(items.iter().map(|i| (i.n, (i.role.clone(), i.name.clone()))).collect(), rebase);
        self.save_state()?; // the counter must survive a killed command
        Ok(items)
    }

    pub fn controls(&mut self, all: bool, find: Option<&str>, role: Option<&str>, limit: usize) -> Result<String> {
        let items = self.snapshot(true)?;
        let everywhere = all || find.is_some() || role.is_some();
        let find = find.unwrap_or_default().to_lowercase();
        let shown: Vec<&Item> = items
            .iter()
            .filter(|i| everywhere || i.view == "in")
            .filter(|i| find.is_empty() || format!("{} {} {}", i.name, i.value, i.row).to_lowercase().contains(&find))
            .filter(|i| role.is_none_or(|r| i.role == r))
            .collect();
        if shown.is_empty() {
            return Ok("(no controls; try --all, `read`, or `frames` for an iframe)".into());
        }
        Ok(listing(&shown, limit, everywhere, "(--limit N)"))
    }

    pub fn in_view(&mut self) -> Result<String> {
        let items = self.snapshot(true)?;
        let shown: Vec<&Item> = items.iter().filter(|i| i.view == "in").collect();
        if shown.is_empty() {
            return Ok("(no controls in view; try `controls --all` or `read`)".into());
        }
        Ok(listing(&shown, 40, false, "in view (controls --limit N)"))
    }

    /// The control a number or a name means.
    pub fn resolve(&mut self, what: &str, role: Option<&str>) -> Result<Item> {
        let items = self.snapshot(false)?;
        if let Ok(n) = what.parse::<u64>() {
            return match items.into_iter().find(|i| i.n == n) {
                Some(i) => Ok(i),
                None => stale(format!("control {n} is gone or hidden; run `agent-desk browser controls` again")),
            };
        }
        let want = what.to_lowercase();
        let pool: Vec<&Item> = items.iter().filter(|i| role.is_none_or(|r| i.role == r)).collect();
        let mut hits: Vec<&Item> = pool.iter().copied().filter(|i| i.name.to_lowercase() == want).collect();
        if hits.is_empty() {
            hits = pool.into_iter().filter(|i| i.name.to_lowercase().contains(&want)).collect();
        }
        match hits.as_slice() {
            [one] => Ok((*one).clone()),
            [] => stale(format!("no control named {}{}", quote(what), role.map(|r| format!(" with role {r}")).unwrap_or_default())),
            many => {
                let rows: Vec<String> = many.iter().take(12).map(|i| i.line(false, true)).collect();
                stale(format!("{} controls match {}; use one's number:\n{}", many.len(), quote(what), rows.join("\n")))
            }
        }
    }

    pub fn element(&mut self, n: u64) -> Result<String> {
        let found = self.js(&format!("{}return byRef(arguments[0]);", scripts::DEEP), json!([n.to_string()]))?;
        match found[ELEM].as_str() {
            Some(id) => Ok(id.to_owned()),
            None => stale(format!("control {n} is gone; run controls again")),
        }
    }

    // ---- waiting, and what changed ----

    /// Until the page stops changing: loaded, and the text and element count steady over two
    /// polls (SPAs render after readyState says complete).
    pub fn settle(&mut self, timeout: f64) {
        const SIZE: &str = "return [document.readyState, document.body ? document.body.innerText.length : 0, document.querySelectorAll('*').length]";
        let (until, mut last, mut steady) = (monotonic() + timeout, Value::Null, 0);
        while monotonic() < until {
            let now = match self.js(SIZE, json!([])) {
                Ok(v) => v,
                Err(e) => {
                    let e = e.to_string().to_lowercase();
                    if ["alert", "no such window", "no such frame", "detached", "discarded"].iter().any(|w| e.contains(w)) {
                        return; // a dialog is open, or the frame or tab is gone
                    }
                    Value::Null
                }
            };
            steady = if now[0] == "complete" && now == last { steady + 1 } else { 0 };
            if steady >= 2 {
                return;
            }
            last = now;
            sleep(0.3);
        }
    }

    fn unmet(&mut self, [text, gone, control, url, sel]: [Option<&str>; 5]) -> Result<Vec<String>> {
        let mut missing = Vec::new();
        if let Some(part) = url
            && !self.page_url().contains(part)
        {
            missing.push(format!("url containing {}", quote(part)));
        }
        if let Some(css) = sel
            && self.js(&format!("{}return deepAll(arguments[0]).length;", scripts::DEEP), json!([css]))?.as_u64() == Some(0)
        {
            missing.push(format!("selector {}", quote(css)));
        }
        if text.is_some() || gone.is_some() {
            let page = squeeze(&self.text()?).to_lowercase(); // an error in the middle of a load is busy, not gone
            let shown = |t: &str| page.contains(&squeeze(t).to_lowercase());
            missing.extend(text.filter(|t| !shown(t)).map(|t| format!("text {}", quote(t))));
            missing.extend(gone.filter(|t| shown(t)).map(|t| format!("text {} still shown", quote(t))));
        }
        if let Some(name) = control
            && !self.snapshot(false)?.iter().any(|i| i.name.to_lowercase().contains(&name.to_lowercase()))
        {
            missing.push(format!("control {}", quote(name)));
        }
        Ok(missing)
    }

    /// Until every given condition holds: for async UI, where `settle` can't know what comes.
    pub fn wait(&mut self, conditions: [Option<&str>; 5], timeout: f64) -> Result<String> {
        let start = monotonic();
        loop {
            if let Some(shown) = self.dialog() {
                return stale(format!("a dialog is open: {} (answer: browser dialog accept|dismiss [--text T])", quote(&shown)));
            }
            let missing = match self.unmet(conditions) {
                Ok(m) => m,
                Err(e) if conditions[4].is_some() && (e.to_string().contains("not a valid selector") || e.to_string().contains("SyntaxError")) => {
                    return usage(format!("bad --sel {}: {e}", quote(conditions[4].unwrap_or_default())));
                }
                Err(e) => vec![format!("page busy ({})", cut(&e.to_string(), 60))], // on its way to another page: try again
            };
            let took = monotonic() - start;
            if missing.is_empty() {
                return Ok(format!("ready after {took:.1}s\n{}", self.in_view()?));
            }
            if took >= timeout {
                let lines = self.lines();
                let tail: Vec<&str> = lines[lines.len().saturating_sub(6)..].iter().map(|l| cut(l, 80)).collect();
                let tail = if tail.is_empty() { "(no text)".into() } else { tail.join(" | ") };
                return stale(format!("timed out after {timeout}s waiting for {}\npage ends with: {tail}", missing.join(", ")));
            }
            sleep(0.3);
        }
    }

    /// The page's text around the chosen frame: what is done in one often shows outside it.
    fn outer_lines(&mut self) -> Vec<String> {
        if self.state.frame.is_empty() || self.to_page().is_err() {
            return Vec::new();
        }
        let lines = self.lines();
        let _ = self.enter_frame();
        lines
    }

    pub fn mark(&mut self) -> Result<Mark> {
        Ok(Mark {
            items: self.snapshot(true)?,
            url: self.page_url(),
            lines: self.lines().into_iter().collect(),
            outer: self.outer_lines().into_iter().collect(),
        })
    }

    /// What the action did: the page it led to, or the controls that are new, changed and
    /// gone. This is the check that the action worked.
    pub fn changes(&mut self, before: &Mark) -> Result<String> {
        self.settle(8.0);
        if let Some(text) = self.dialog() {
            return Ok(format!("dialog: {}  (answer: browser dialog accept|dismiss [--text T])", quote(&text)));
        }
        let left = self.window_handles()?;
        if let Some(last) = left.last().filter(|_| !left.contains(&self.state.handle)).cloned() {
            self.to_tab(&last)?;
            (self.state.handle, self.handles) = (last, left);
            self.state.frame.clear();
            return Ok(format!("that tab closed; now in tab {}: {}\n{}", self.handles.len() - 1, self.page_url(), self.in_view()?));
        }
        let frame = self.state.frame.clone();
        let outer = self.outer_lines(); // leaves the frame and enters it again, if it is still there
        let url = self.page_url();
        if strip_fragment(&url) != strip_fragment(&before.url) {
            self.top()?;
            let mut out = vec![format!("navigated → {url} | {}", self.title()?)];
            out.extend(self.new_tabs()?);
            out.push(self.in_view()?);
            return Ok(out.join("\n"));
        }
        if self.state.frame != frame {
            return Ok(format!("that frame is gone; back in the page itself\n{}", self.in_view()?));
        }
        let after = self.snapshot(true)?;
        let was: HashMap<u64, &Item> = before.items.iter().map(|i| (i.n, i)).collect();
        let new: Vec<&Item> = after.iter().filter(|i| !was.contains_key(&i.n)).collect();
        let changed: Vec<&Item> = after
            .iter()
            .filter(|i| was.get(&i.n).is_some_and(|w| (&w.value, &w.states, &w.name) != (&i.value, &i.states, &i.name)))
            .collect();
        let gone: Vec<&Item> = before.items.iter().filter(|b| !after.iter().any(|i| i.n == b.n)).collect();
        let mut out = self.new_tabs()?;
        for (what, items) in [("new", &new), ("changed", &changed)] {
            if !items.is_empty() {
                out.push(format!("{what} ({}):", items.len()));
                out.extend(items.iter().take(25).map(|i| format!("  {}", i.line(false, false))));
                if items.len() > 25 {
                    out.push(format!("  … {} more", items.len() - 25));
                }
            }
        }
        if !gone.is_empty() {
            let names: Vec<String> = gone.iter().take(10).map(|i| format!("{} {}", i.n, quote(cut(&i.name, 30)))).collect();
            out.push(format!("gone ({}): {}{}", gone.len(), names.join(", "), if gone.len() > 10 { " …" } else { "" }));
        }
        let mut added = |what: &str, lines: Vec<String>, old: &HashSet<String>| {
            let fresh: Vec<&str> = lines.iter().filter(|l| !old.contains(*l)).map(|l| cut(l, 300)).collect();
            if !fresh.is_empty() {
                let more = if fresh.len() > 5 { " …" } else { "" };
                out.push(format!("{what} ({} line{}): {}{more}", fresh.len(), s(fresh.len()), fresh[..fresh.len().min(5)].join(" | ")));
            }
        };
        added("text added", self.lines(), &before.lines);
        added("text added around the frame", outer, &before.outer);
        let same = after.len() - new.len() - changed.len();
        out.push(if out.is_empty() {
            format!("no change in the page's {same} controls or text (check with `shot`)")
        } else {
            format!("unchanged: {same} control{}", s(same))
        });
        Ok(out.join("\n"))
    }

    /// A line for each tab or window opened since this command began, numbered as `tab N` will
    /// take it. The current tab stays current.
    fn new_tabs(&mut self) -> Result<Vec<String>> {
        let now = self.window_handles()?;
        let old = std::mem::replace(&mut self.handles, now.clone());
        let mut out = Vec::new();
        for (i, handle) in now.iter().enumerate().filter(|(_, h)| !old.contains(h)) {
            let (mut at, until) = (String::from("about:blank"), monotonic() + 2.0);
            // Its load may not have begun. Closed again, or a dialog in it: say what is known.
            if self.to_tab(handle).is_ok() {
                while at == "about:blank" && monotonic() < until {
                    sleep(0.1);
                    let Ok(url) = self.cmd("WebDriver:GetCurrentURL", json!({})) else { break };
                    at = url.as_str().unwrap_or_default().into();
                }
                if let Ok(title) = self.title() {
                    at += &format!(" | {title}");
                }
            }
            out.push(format!("new tab {i}: {at} (browser tab {i} switches to it)"));
        }
        if !out.is_empty() {
            self.to_tab(&self.state.handle.clone())?;
            self.enter_frame()?;
        }
        Ok(out)
    }

    // ---- getting around ----

    pub fn open(&mut self, url: &str, new_tab: bool) -> Result<String> {
        if url.starts_with("chrome-extension://") && self.chromium() {
            return usage(
                "chromedriver cannot drive chrome-extension:// pages (it hides those tabs). Test the extension's effect on web pages here; `browser extensions` lists its pages.",
            );
        }
        if new_tab {
            let tab = self.cmd("WebDriver:NewWindow", json!({"type": "tab"}))?;
            self.state.handle = tab["handle"].as_str().or(tab.as_str()).unwrap_or_default().into();
            self.to_tab(&self.state.handle.clone())?;
        }
        self.top()?;
        self.cmd("WebDriver:Navigate", json!({"url": url}))?;
        self.arrived()
    }

    /// Back, forward or again.
    pub fn travel(&mut self, command: &str) -> Result<String> {
        self.top()?;
        self.cmd(command, json!({}))?;
        self.arrived()
    }

    fn arrived(&mut self) -> Result<String> {
        self.settle(12.0);
        if let Some(text) = self.dialog() {
            return Ok(format!("dialog: {}  (answer: browser dialog accept|dismiss [--text T])", quote(&text)));
        }
        let at = self.cmd("WebDriver:GetCurrentURL", json!({}))?.as_str().unwrap_or_default().to_owned();
        // Chromium goes to its own error page without an error; a server's 404 looks like any page.
        let got = self.js(
            "const e = document.querySelector('.error-code'), n = performance.getEntriesByType('navigation')[0];
             return [location.protocol === 'chrome-error:' ? (e ? e.textContent : 'it did not answer') : '', n && n.responseStatus || 0];",
            json!([]),
        );
        let got = got.unwrap_or_default(); // refused on the browser's own pages
        if let Some(why) = got[0].as_str().filter(|w| !w.is_empty()) {
            bail!("could not load {at}: {}", squeeze(why));
        }
        let status = got[1].as_u64().filter(|s| *s >= 400).map(|s| format!(" [HTTP {s}]")).unwrap_or_default();
        Ok(format!("{at} | {}{status}\n{}", self.title()?, self.in_view()?))
    }

    pub fn tabs(&mut self) -> Result<String> {
        let mut out = Vec::new();
        for (i, handle) in self.handles.clone().iter().enumerate() {
            let star = if *handle == self.state.handle { "*" } else { " " };
            let what = self.to_tab(handle).and_then(|()| {
                let url = self.cmd("WebDriver:GetCurrentURL", json!({}))?;
                Ok(format!("{} | {}", cut(&self.title()?, 60), cut(url.as_str().unwrap_or_default(), 90)))
            });
            out.push(format!("{i}{star} {}", what.unwrap_or_else(|_| "(can't be read: the browser's own page, or a dialog is open)".into())));
        }
        self.to_tab(&self.state.handle.clone())?;
        Ok(out.join("\n"))
    }

    fn tab_index(&self, word: &str) -> Result<usize> {
        match word.parse::<usize>().ok().filter(|i| *i < self.handles.len()) {
            Some(i) => Ok(i),
            None => usage(format!("no tab {word}; {}", numbered("tab", self.handles.len()))),
        }
    }

    pub fn switch_tab(&mut self, word: &str) -> Result<String> {
        let i = self.tab_index(word)?;
        self.state.handle = self.handles[i].clone();
        self.state.frame.clear();
        self.to_tab(&self.state.handle.clone())?;
        match self.url() {
            Some(url) => Ok(format!("tab {i}: {url}\n{}", self.in_view()?)),
            None => Ok(format!("tab {i}: (the browser's own page)")),
        }
    }

    pub fn close_tab(&mut self, word: Option<&str>) -> Result<String> {
        let i = match word {
            Some(word) => self.tab_index(word)?,
            None => self.handles.iter().position(|h| *h == self.state.handle).unwrap_or(0),
        };
        if self.handles.len() < 2 {
            return usage("refusing to close the last tab");
        }
        self.to_tab(&self.handles[i].clone())?;
        self.cmd("WebDriver:CloseWindow", json!({}))?;
        self.handles.remove(i);
        if !self.handles.contains(&self.state.handle) {
            self.state.handle = self.handles.last().cloned().unwrap_or_default();
            self.state.frame.clear();
        }
        self.to_tab(&self.state.handle.clone())?;
        self.enter_frame()?;
        Ok(format!("closed tab {i}; {} left", self.handles.len()))
    }

    pub fn scroll(&mut self, direction: &str, pages: u32, control: Option<&str>) -> Result<String> {
        let n = control.map(|c| self.resolve(c, None)).transpose()?.map(|i| i.n.to_string());
        let got = self.js(scripts::SCROLL, json!([n, direction, pages]))?;
        let (what, moved) = (get_str(&got, "what"), got["moved"].as_f64().unwrap_or(0.0));
        let said = if moved != 0.0 {
            format!("scrolled {what} {} {} px", if moved > 0.0 { "down" } else { "up" }, moved.abs())
        } else if got["room"] == true {
            format!("nothing moved: {what} is already at the {}", if matches!(direction, "up" | "top") { "top" } else { "end" })
        } else {
            let hint = if n.is_none() { " (a list inside it: --control N, a control in that list)" } else { "" };
            format!("nothing moved: {what} has nothing to scroll{hint}")
        };
        Ok(format!("{said}\n{}", self.in_view()?))
    }

    pub fn scroll_to(&mut self, text: &str) -> Result<String> {
        let got = self.js(scripts::SCROLL_TO, json!([text]))?;
        if got.is_null() {
            return stale(format!("no visible text {} in this frame (`read` shows its text)", quote(text)));
        }
        let moved = got["moved"].as_f64().unwrap_or(0.0);
        let said = match moved {
            0.0 => "nothing moved: already in view:".into(),
            m => format!("scrolled {} {} px to", if m > 0.0 { "down" } else { "up" }, m.abs()),
        };
        Ok(format!("{said} {}\n{}", quote(get_str(&got, "text")), self.in_view()?))
    }

    // ---- the window ----

    /// This browser's window on the desktop: by app id, then by the page's title when several
    /// share it. From the page itself, not a frame.
    fn window(&mut self) -> Result<Value> {
        let app = self.binary().rsplit('/').next().unwrap_or_default().split('-').next().unwrap_or_default().to_owned();
        let all = connected(request("windows", &[]))?["windows"].take();
        let ours = |w: &&Value| get_str(w, "appId").to_lowercase().split('-').next() == Some(&app) && w["mapped"] != false;
        let mut mine: Vec<Value> = all.as_array().into_iter().flatten().filter(ours).cloned().collect();
        if mine.len() > 1 {
            let title = self.title()?;
            let titled: Vec<Value> = mine.iter().filter(|w| !title.is_empty() && get_str(w, "title").starts_with(&title)).cloned().collect();
            if !titled.is_empty() {
                mine = titled;
            }
        }
        match mine.len() {
            1 => Ok(mine.remove(0)),
            n => stale(format!("{n} {app} windows match; close the others or use one browser")),
        }
    }

    fn inner_size(&mut self) -> Result<[i64; 2]> {
        let got = self.js("return [Math.round(innerWidth), Math.round(innerHeight)]", json!([]))?;
        Ok([got[0].as_i64().unwrap_or(0), got[1].as_i64().unwrap_or(0)])
    }

    pub fn viewport_now(&mut self) -> Result<String> {
        let [w, h] = self.inner_size()?;
        let ratio = self.js("return devicePixelRatio", json!([]))?;
        Ok(format!("page {w}x{h} @{ratio}x{}", self.state.viewport.map(|[w, h]| format!(" (set to {w}x{h})")).unwrap_or_default()))
    }

    /// Size the page's viewport by floating the window at the size that gives it: the window
    /// is the viewport plus the browser's own bars, measured as (window size sent) minus
    /// (viewport it gave), because outerWidth/Height include the client-side shadow. Emulating
    /// density or touch would need MOZ_REMOTE_ALLOW_SYSTEM_ACCESS, which lets any local
    /// process on the port run code as the user, so it isn't used.
    pub fn viewport(&mut self, size: Option<[i64; 2]>) -> Result<String> {
        self.to_page()?; // measure the page, not a chosen frame
        let got = self.fit_window(size);
        self.enter_frame()?;
        let got = got?;
        let Some(want) = size else {
            self.state.viewport = None;
            return Ok(format!("viewport reset: window fills the screen (still floating), page {}x{}", got[0], got[1]));
        };
        if got != want {
            self.state.viewport = None;
            let hint = match want[0] < 500 && 500 <= got[0] {
                false => "",
                true if self.chromium() => " Chromium windows stop at 500 px; use Firefox for narrower viewports.",
                true => " If this Firefox started before agent-desk wrote its userChrome.css, `browser stop` and `browser start`.",
            };
            bail!(
                "asked for {}x{}, the page got {}x{}: the window would not take that size (page zoom, or a minimum size).{hint}",
                want[0], want[1], got[0], got[1]
            );
        }
        self.state.viewport = size;
        Ok(format!("viewport {}x{} (window floated; `viewport reset` to fill the screen)\n{}", got[0], got[1], self.in_view()?))
    }

    fn fit_window(&mut self, size: Option<[i64; 2]>) -> Result<[i64; 2]> {
        let status = connected(request("status", &[]))?;
        let screen = [status["width"].as_i64().unwrap_or(1920), status["height"].as_i64().unwrap_or(1200)];
        let window = self.window()?;
        let place = |x: i64, y: i64, w: i64, h: i64| request("geometry", &[window["id"].to_string(), x.to_string(), y.to_string(), w.to_string(), h.to_string()]);
        let Some(want) = size else {
            place(0, 0, screen[0], screen[1])?;
            sleep(0.5);
            return self.inner_size();
        };
        let mut sent = [window["width"].as_i64().unwrap_or(0), window["height"].as_i64().unwrap_or(0)];
        let mut got = self.inner_size()?;
        for _ in 0..4 {
            let next = [0, 1].map(|i| (sent[i] + want[i] - got[i]).max(1));
            if got == want || next == sent {
                break; // there, or the window can't get there (a minimum size)
            }
            place(((screen[0] - next[0]) / 2).max(0), ((screen[1] - next[1]) / 2).max(0), next[0], next[1])?;
            let (before, until) = (got, monotonic() + 3.0);
            sent = next;
            while got == before && monotonic() < until {
                sleep(0.1);
                got = self.inner_size()?;
            }
            sleep(0.2); // a second size can follow the first
            got = self.inner_size()?;
        }
        Ok(got)
    }

    // ---- pictures, paper, tables ----

    pub fn shot(&mut self, full: bool, out: Option<PathBuf>, control: Option<&str>, sel: Option<&str>) -> Result<String> {
        let mut params = json!({"full": full, "hash": false});
        let mut size = None;
        if control.is_some() || sel.is_some() {
            let id = match (sel, control) {
                (Some(css), _) => {
                    let found = self.js(&format!("{}return deepAll(arguments[0])[0] || null;", scripts::DEEP), json!([css]))?;
                    match found[ELEM].as_str() {
                        Some(id) => id.to_owned(),
                        None => return stale(format!("no element matches {} in this frame", quote(css))),
                    }
                }
                (None, name) => {
                    let n = self.resolve(name.unwrap_or_default(), None)?.n;
                    self.element(n)?
                }
            };
            let got = self.js(
                "arguments[0].scrollIntoView({block: 'center'}); const r = arguments[0].getBoundingClientRect(); return [r.width, r.height];",
                json!([el(&id)]),
            )?;
            let wh = [got[0].as_f64().unwrap_or(0.0), got[1].as_f64().unwrap_or(0.0)];
            if wh[0] < 1.0 || wh[1] < 1.0 {
                return stale(format!("{} has no size on screen (hidden?)", quote(sel.or(control).unwrap_or_default())));
            }
            size = Some(wh);
            params = json!({"id": id, "full": false, "hash": false, "scroll": true});
        }
        let data = base64_decode(self.cmd("WebDriver:TakeScreenshot", params)?.as_str().unwrap_or_default());
        if data.len() < 24 {
            bail!("the browser gave no picture");
        }
        let path = out.unwrap_or_else(|| self.root.join(format!("browser-shot-{}.png", (epoch() * 1000.0) as u64)));
        std::fs::write(&path, &data)?;
        let side = |at: usize| data[at..at + 4].iter().fold(0u32, |n, b| n << 8 | *b as u32);
        let (w, h) = (side(16), side(20));
        let note = match size {
            Some([ew, eh]) if (w as f64) + 1.0 < ew || (h as f64) + 1.0 < eh => {
                format!(" (clipped to the viewport: the element is {ew:.0}x{eh:.0}; try `viewport` taller or `shot --full`)")
            }
            _ => String::new(),
        };
        Ok(format!("{} {w}x{h}{note}", path.display()))
    }

    pub fn pdf(&mut self, path: &Path, landscape: bool) -> Result<String> {
        self.to_page()?;
        let got = self.cmd("WebDriver:Print", json!({"orientation": if landscape { "landscape" } else { "portrait" }, "background": true}));
        self.enter_frame()?;
        let data = base64_decode(got?.as_str().unwrap_or_default());
        if !data.starts_with(b"%PDF") {
            bail!("the browser gave no PDF");
        }
        std::fs::write(path, &data)?;
        Ok(format!("{} {} bytes", path.display(), data.len()))
    }

    pub fn table(&mut self, which: Option<usize>, as_json: bool, limit: usize) -> Result<String> {
        let mut tables = self.js(scripts::TABLES, json!([]))?;
        let all = tables.as_array_mut().map(std::mem::take).unwrap_or_default();
        if all.is_empty() {
            return stale(if self.state.frame.is_empty() { "no table is shown on the page" } else { "no table is shown in this frame" });
        }
        let rows = |t: &Value| -> Vec<Vec<String>> {
            let cells = |r: &Value| r.as_array().into_iter().flatten().map(|c| c.as_str().unwrap_or_default().to_owned()).collect();
            t["rows"].as_array().into_iter().flatten().map(cells).collect()
        };
        if which.is_none() && all.len() > 1 {
            if as_json {
                return Ok(json!(all.iter().map(|t| json!({"name": t["name"], "rows": rows(t).iter().take(limit).collect::<Vec<_>>()})).collect::<Vec<_>>()).to_string());
            }
            let line = |(i, t): (usize, &Value)| {
                let rows = rows(t);
                let head: Vec<&str> = rows[0].iter().take(8).map(|c| cut(c, 30)).collect();
                format!("{i} {} rows x {} columns {}: {}", rows.len(), rows[0].len(), quote(get_str(t, "name")), head.join(" | "))
            };
            return Ok(all.iter().enumerate().map(line).collect::<Vec<_>>().join("\n"));
        }
        let Some(table) = all.get(which.unwrap_or(0)) else {
            return stale(format!("no table {}; {}", which.unwrap_or(0), numbered("table", all.len())));
        };
        let rows = rows(table);
        let shown = &rows[..rows.len().min(limit)];
        if as_json {
            return Ok(json!(shown).to_string());
        }
        let mut out: Vec<String> = shown.iter().map(|r| r.join("\t")).collect();
        if rows.len() > limit {
            out.push(format!("… {} more rows (--limit N)", rows.len() - limit));
        }
        Ok(out.join("\n"))
    }

    /// No key codes hidden in text that is typed.
    pub fn check_text(&self, text: &str) -> Result<()> {
        if has_key_codes(text) {
            return refused("text holds WebDriver key codes (U+E000-U+F8FF); send keys with `key`");
        }
        Ok(())
    }
}

/// What numbers there are of something counted from 0.
fn numbered(what: &str, count: usize) -> String {
    match count {
        0 => format!("there is no {what}"),
        1 => format!("the only {what} is 0"),
        n => format!("{what}s are numbered 0 to {}", n - 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(n: u64, name: &str, row: &str) -> Item {
        Item { n, role: "button".into(), name: name.into(), value: String::new(), states: vec![], view: "below".into(), row: row.into() }
    }

    #[test]
    fn controls_of_one_name_are_told_apart_by_their_row() {
        let (a, b, c) = (item(1, "Edit", "Ada Edit"), item(2, "Edit", "Bo Edit"), Item { value: "x".into(), states: vec!["checked".into()], ..item(3, "It's", "") });
        assert_eq!(listing(&[&a, &b, &c], 9, false, ""), "1 button 'Edit' in 'Ada'\n2 button 'Edit' in 'Bo'\n3 button \"It's\" = 'x' [checked]");
        assert_eq!(listing(&[&a, &c], 1, true, "(--limit N)"), "1v button 'Edit'\n… 1 more (--limit N)");
    }

    #[test]
    fn a_file_needs_a_folder_and_the_right_name() {
        assert!(out_path("/tmp/a.PNG", "png").is_ok());
        assert!(out_path("/tmp/a.jpg", "png").is_err() && out_path("/no/such/a.png", "png").is_err() && out_path("/tmp", "pdf").is_err());
    }
}
