//! Checking a page: errors, requests, links, stored state, layout, accessibility.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use super::format::{self, Report, Requests};
use super::text::*;
use super::{refused, scripts, show, stale, Browser};
use crate::cli::usage;
use crate::util::*;

/// DIR for evidence, new or empty unless FORCE.
fn evidence_dir(dir: &Path, force: bool) -> Result<()> {
    if dir.is_file() {
        return usage(format!("{} is a file", dir.display()));
    }
    if !force && fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some()) {
        return usage(format!("{} is not empty (--force writes into it)", dir.display()));
    }
    Ok(fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?)
}

/// Only the owner: page content can be personal.
fn private(path: &Path) -> Result<()> {
    Ok(fs::set_permissions(path, fs::Permissions::from_mode(0o600))?)
}

/// The status of a URL on another host, by curl: "404", "timeout" or "error".
fn outside_status(url: &str, timeout: f64) -> String {
    let ask = |head: bool| {
        let mut curl = Command::new("curl");
        curl.args(["--silent", "--location", "--globoff", "--proto", "=http,https", "--proto-redir", "=http,https", "--output", "/dev/null"]);
        curl.args(["--user-agent", "Mozilla/5.0 (link check)", "--write-out", "%{http_code}", "--max-time", &timeout.to_string()]);
        if head {
            curl.arg("--head");
        }
        curl.args(["--url", url]).output()
    };
    let mut last = "error".to_owned();
    for head in [true, false] {
        let Ok(out) = ask(head) else { return last };
        let status = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        last = match out.status.code() {
            Some(28) => return "timeout".into(),
            Some(0) => status,
            _ => "error".into(),
        };
        if last == "429" || last.starts_with(['2', '3']) {
            break; // some servers answer HEAD with an error: only then GET
        }
    }
    last
}

struct Link {
    kind: String,
    url: String,
    text: String,
    bad: Option<String>,
}

impl Link {
    fn line(&self, limit: usize) -> String {
        let text = if self.text.is_empty() { String::new() } else { format!("  {}", quote(&self.text)) };
        format!("{:<6} {}{text}", self.kind, shown(&self.url, limit))
    }

    /// Asking for this one would end the sign-in or lose something: some sites do that on a plain request.
    fn acts(&self) -> bool {
        const LEAVES: &[&str] = &[
            "log out", "logout", "log off", "logoff", "sign out", "signout", "sign off", "signoff", "end session", "session end", "abmelden", "ausloggen", "log ud", "logga ut",
            "logg ut", "uitloggen", "afmelden", "déconnexion", "se déconnecter", "deconnexion", "cerrar sesión", "cerrar sesion", "sair", "esci", "wyloguj", "delete", "remove", "destroy",
            "unsubscribe", "deactivate",
        ];
        let address = self.url.splitn(4, '/').nth(3).unwrap_or_default();
        let address = decode(address.split('#').next().unwrap_or_default()).replace(|c: char| !c.is_alphanumeric(), " ");
        self.kind == "link" && (has_word(&self.text, LEAVES) || has_word(&address, LEAVES))
    }
}

/// The recorder keeps the last MOST entries.
fn most(entries: &[Value], most: usize) -> &'static str {
    if entries.len() >= most { "\n(only the newest are kept: there may have been more)" } else { "" }
}

impl Browser {
    // ---- the recorder ----

    /// Start recording page errors and requests in this document. Whether that began only now,
    /// for the console and for requests; None on pages that refuse scripts (the browser's own,
    /// a dialog open).
    pub fn hook(&mut self) -> Option<[bool; 2]> {
        let got = self.js(scripts::HOOK, json!([])).ok()?;
        self.early = got[2] == true;
        Some([got[0].as_bool()?, got[1].as_bool()?])
    }

    /// What the recorder keeps: all of it, each entry saying whether it was `read` and is from `before` this load.
    /// Without KEEP all of it counts as read from now on.
    fn recorded(&mut self, key: &str, keep: bool) -> Result<Vec<Value>> {
        let mut got = self.js(scripts::RECORDED, json!([key, keep]))?;
        Ok(got.as_array_mut().map(std::mem::take).unwrap_or_default())
    }

    /// A note when the recorder came after the page's own scripts: a tab from before `browser
    /// start`, or a browser that refused the recorder extension.
    fn since(&self, fresh: bool, what: &str) -> String {
        if self.early {
            return String::new();
        }
        let when = if fresh { "starts now" } else { "began with the first browser command" };
        format!("\n(recording {when} on this page: {what} from while it loaded were not seen; `browser reload` shows them)")
    }

    pub fn console(&mut self, keep: bool, limit: usize) -> Result<String> {
        let fresh = self.hook().is_none_or(|f| f[0]);
        let mut entries = self.recorded(scripts::CONSOLE_KEY, keep)?;
        entries.retain(|e| e["read"] != true);
        let here = page_key(&self.here());
        for e in &mut entries {
            // The buffer spans the site: name other pages.
            e["msg"] = json!(format::other_page(get_str(e, "page"), &here) + get_str(e, "msg"));
        }
        Ok(format::console(&entries, limit) + most(&entries, 100) + &self.since(fresh, "errors"))
    }

    pub fn net(&mut self, keep: bool, what: &Requests) -> Result<String> {
        let fresh = self.hook().is_none_or(|f| f[1]);
        let mut entries = self.recorded(scripts::NET_KEY, keep)?;
        entries.retain(|e| e["read"] != true);
        let kept = most(&entries, 200);
        let mut open = self.js("return window.__agentDeskWaiting ? [...window.__agentDeskWaiting()] : []", json!([]))?;
        for e in open.as_array_mut().into_iter().flatten() {
            e["t"] = json!(i64::MAX); // last: they are still open
            entries.push(e.take());
        }
        let here = page_key(&self.here());
        let note = "\n(fetch and XHR only: not the page itself, its images or beacons)";
        Ok(format::requests(&entries, &here, what) + kept + &self.since(fresh, "requests") + note)
    }

    pub fn perf(&mut self) -> Result<String> {
        self.settle(8.0);
        Ok(format::perf(&self.js(scripts::PERF, json!([]))?))
    }

    // ---- links ----

    pub fn links(&mut self, check: bool, external: bool, limit: usize, timeout: f64) -> Result<String> {
        let (text, dead) = self.link_report(check, external, limit, timeout)?;
        if !dead.is_empty() {
            show(&text);
            bail!("{} dead reference{}", dead.len(), s(dead.len()));
        }
        Ok(text)
    }

    /// The page's links, images, styles, scripts and frames, and with CHECK the dead ones.
    /// Other hosts only with EXTERNAL.
    fn link_report(&mut self, check: bool, external: bool, limit: usize, timeout: f64) -> Result<(String, Vec<String>)> {
        let found = self.js(scripts::LINKS, json!([]))?;
        let text = |i: &Value, key: &str| get_str(i, key).to_owned();
        let read = |i: &Value| Link { kind: text(i, "kind"), url: text(i, "url"), text: text(i, "text"), bad: i["bad"].as_str().map(str::to_owned) };
        let all: Vec<Link> = found.as_array().into_iter().flatten().map(read).collect();
        if all.is_empty() {
            return Ok(("no links".into(), vec![]));
        }
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for i in &all {
            *counts.entry(&i.kind).or_default() += 1;
        }
        let counts: Vec<String> = counts.iter().map(|(kind, n)| format!("{kind} {n}")).collect();
        let mut out = vec![format!("{} references ({})", all.len(), counts.join(", "))];
        if !check {
            out.extend(all.iter().take(limit).map(|i| i.line(110) + &i.bad.as_ref().map(|b| format!("  [{b}]")).unwrap_or_default()));
            if all.len() > limit {
                out.push(format!("… {} more (--limit N)", all.len() - limit));
            }
            return Ok((out.join("\n"), vec![]));
        }
        let mut status = self.link_status(&all, external, limit, timeout)?;
        let acting: Vec<&Link> = all.iter().filter(|i| i.bad.is_none() && i.acts()).collect();
        status.retain(|url, _| !acting.iter().any(|i| i.url == *url));
        let (mut dead, mut walled, mut skipped) = (Vec::new(), Vec::new(), 0);
        for i in &all {
            match i.bad.as_ref().or(status.get(&i.url)) {
                Some(st) if i.bad.is_some() || st == "error" || st == "timeout" => dead.push((st, i)),
                Some(st) if matches!(st.as_str(), "401" | "403" | "429") => walled.push((st, i)),
                Some(st) if st.parse::<u16>().is_ok_and(|n| n >= 400) => dead.push((st, i)),
                Some(_) => {}
                None if i.acts() => {}
                None if i.url.starts_with("http") => skipped += 1,
                None => {}
            }
        }
        let mut head = format!("checked {}: {} dead, {} refused", status.len(), dead.len(), walled.len());
        if !walled.is_empty() {
            head += " (401/403/429: signed out or a bot wall, not dead)";
        }
        if skipped > 0 {
            head += &format!(", {skipped} not checked ({})", if external { "--limit N" } else { "on other hosts: --external; or --limit N" });
        }
        out.push(head);
        if !acting.is_empty() {
            let names: Vec<String> = acting.iter().take(10).map(|i| format!("{} {}", shown(&i.url, 80), quote(&i.text))).collect();
            out.push(format!("not asked for, because that could sign out or delete ({}): {}", acting.len(), names.join(", ")));
        }
        out.extend(dead.iter().map(|(st, i)| format!("DEAD {:8} {}", shown(st, 60), i.line(100))));
        out.extend(walled.iter().take(10).map(|(st, i)| format!("refused {st} {}", i.line(100))));
        Ok((out.join("\n"), dead.iter().map(|(st, i)| format!("{} {}", shown(st, 60), i.line(300))).collect()))
    }

    /// URL -> its status, for what may be asked: this site from inside the page (so its cookies
    /// apply), files on disk, other hosts with EXTERNAL.
    fn link_status(&mut self, all: &[Link], external: bool, limit: usize, timeout: f64) -> Result<HashMap<String, String>> {
        let here = self.page_url();
        let origin = Some(page_key(&here)).filter(|k| k.starts_with("http")).map(|k| k.splitn(4, '/').take(3).collect::<Vec<_>>().join("/"));
        let ours = |url: &str| origin.as_deref().is_some_and(|o| url.strip_prefix(o).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')));
        let mut todo: Vec<&str> = Vec::new();
        // One address can be linked twice, once under a harmless name.
        let acting: Vec<&str> = all.iter().filter(|i| i.acts()).map(|i| i.url.as_str()).collect();
        for i in all.iter().filter(|i| i.bad.is_none() && !acting.contains(&i.url.as_str())) {
            if !todo.contains(&i.url.as_str()) && todo.len() < limit {
                todo.push(&i.url);
            }
        }
        let mut status = HashMap::new();
        let (same, rest): (Vec<&str>, Vec<&str>) = todo.into_iter().partition(|u| ours(u));
        if !same.is_empty() {
            let rounds = same.len().div_ceil(8) as f64;
            if let Some(engine) = &mut self.engine {
                engine.script_timeout(rounds * (timeout + 1.0) * 2.0)?;
            }
            let got = self.js(scripts::CHECK, json!([same, (timeout * 1000.0) as u64]))?;
            for (url, st) in got.as_object().into_iter().flatten() {
                status.insert(url.clone(), st.as_str().map_or_else(|| st.to_string(), str::to_owned));
            }
        }
        for url in rest.iter().filter(|u| u.starts_with("file:")) {
            let path = decode(url.trim_start_matches("file://").split(['?', '#']).next().unwrap_or_default());
            status.insert(url.to_string(), if Path::new(&path).exists() { "200" } else { "404" }.into());
        }
        let outside: Vec<&str> = rest.into_iter().filter(|u| external && u.starts_with("http")).collect();
        if !outside.is_empty() && which("curl", None).is_none() {
            bail!("--external needs curl");
        }
        let (next, got) = (Mutex::new(outside.iter()), Mutex::new(Vec::new()));
        std::thread::scope(|scope| {
            for _ in 0..outside.len().min(8) {
                scope.spawn(|| {
                    loop {
                        let Some(url) = next.lock().unwrap().next() else { break };
                        let st = outside_status(url, timeout);
                        got.lock().unwrap().push((url.to_string(), st));
                    }
                });
            }
        });
        status.extend(got.into_inner().unwrap_or_default());
        Ok(status)
    }

    // ---- stored state ----

    /// The current origin's cookies, localStorage, sessionStorage and IndexedDB: names and
    /// counts only (values are often tokens), or cleared. Cookies go by the page's domain.
    pub fn storage(&mut self, clear: Option<Vec<&str>>, confirmed: bool) -> Result<String> {
        self.to_page()?; // the page's origin, not a chosen frame's
        let out = self.storage_here(clear, confirmed);
        self.enter_frame()?;
        out
    }

    fn storage_here(&mut self, clear: Option<Vec<&str>>, confirmed: bool) -> Result<String> {
        let url = self.page_url();
        if !url.starts_with("http") {
            return stale(format!("storage needs an http(s) page, not {}; open the site first", if url.is_empty() { "the browser's own" } else { &url }));
        }
        let mut blocked = Vec::new();
        if let Some(kinds) = &clear {
            if !confirmed {
                return refused(format!(
                    "clearing {} for {url} ends sign-ins and loses saved state. Tell the person; repeat with --confirmed only after they agree.",
                    kinds.join(", ")
                ));
            }
            if kinds.contains(&"cookies") {
                self.cmd("WebDriver:DeleteAllCookies", json!({}))?;
            }
            // Resolved with strings: an IndexedDB event can't be sent back to us.
            let left = self.js(
                "const [local, session, idb] = arguments;
                 if (local) localStorage.clear();
                 if (session) sessionStorage.clear();
                 if (!idb || !indexedDB.databases) return [];
                 return indexedDB.databases().then(ds => Promise.all(ds.map(d => new Promise(ok => {
                   const r = indexedDB.deleteDatabase(d.name);
                   r.onsuccess = r.onerror = () => ok(null); r.onblocked = () => ok(d.name); })))).then(names => names.filter(Boolean));",
                json!([kinds.contains(&"local"), kinds.contains(&"session"), kinds.contains(&"idb")]),
            )?;
            blocked = left.as_array().into_iter().flatten().filter_map(|n| Some(n.as_str()?.to_owned())).collect();
        }
        let cookies = self.cmd("WebDriver:GetCookies", json!({}))?;
        let cookies: Vec<String> = cookies
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| get_str(c, "name").to_owned() + if c["httpOnly"] == true { " [httpOnly]" } else { "" })
            .collect();
        // The recorder's own keys aren't the site's state.
        let web = self.js(
            "return (indexedDB.databases ? indexedDB.databases() : Promise.resolve([])).then(ds =>
               [Object.keys(localStorage), Object.keys(sessionStorage).filter(k => !arguments[0].includes(k)), ds.map(d => d.name)]);",
            json!([[scripts::CONSOLE_KEY, scripts::NET_KEY]]),
        )?;
        let kept = |i: usize| -> Vec<String> { web[i].as_array().into_iter().flatten().map(|n| n.as_str().unwrap_or_default().to_owned()).collect() };
        let names = |all: &[String]| {
            let more = if all.len() > 20 { format!(" … {} more", all.len() - 20) } else { String::new() };
            all.iter().take(20).map(|n| shown(n, 40)).collect::<Vec<_>>().join(", ") + &more
        };
        let mut out = match &clear {
            Some(kinds) => format!("cleared {} for {}", kinds.join(", "), strip_fragment(&url)),
            None => strip_fragment(&url).to_owned(),
        };
        for (what, all) in [("cookies", cookies), ("localStorage", kept(0)), ("sessionStorage", kept(1)), ("IndexedDB", kept(2))] {
            out += &format!("\n{what} ({}): {}", all.len(), names(&all));
        }
        if !blocked.is_empty() {
            out += &format!(
                "\nIndexedDB {} NOT deleted: this page holds it open. Open a page of the same site that does not use it (e.g. a 404 path) and run `storage clear --idb` there",
                names(&blocked)
            );
        }
        Ok(out + "\n(values are not shown; other domains' cookies and service workers are untouched)")
    }

    // ---- evidence ----

    /// One folder of evidence for the current page. Fails on page errors or dead references.
    pub fn report(&mut self, dir: &Path, check_links: bool, force: bool) -> Result<String> {
        evidence_dir(dir, force)?;
        self.to_page()?; // the page, not a chosen frame (kept for later verbs)
        let url = self.page_url();
        let title = self.cmd("WebDriver:GetTitle", json!({}))?;
        let shot = self.shot(true, Some(dir.join("page.png")), None, None)?;
        self.hook();
        let late = !self.early;
        // Only this page's errors decide; the buffer also holds the site's other pages.
        let here = page_key(&url);
        // Read or not, but not from before it was loaded again: those may be mended by now.
        let ours = |e: &&Value| get_str(e, "page") == here && e["before"] != true;
        let entries = self.recorded(scripts::CONSOLE_KEY, true)?;
        let errors: Vec<Value> = entries.iter().filter(ours).filter(|e| matches!(get_str(e, "kind"), "error" | "rejection" | "load" | "csp")).cloned().collect();
        let requests = self.recorded(scripts::NET_KEY, true)?;
        let failed: Vec<Value> = requests.iter().filter(ours).filter(|e| format::failed_request(e)).cloned().collect();
        let (links, dead) = if check_links { self.link_report(true, false, 200, 8.0)? } else { ("(not checked: --no-links)".into(), vec![]) };
        let size = shot.rsplit_once(".png ").map(|(_, size)| size).unwrap_or_default();
        let report = Report { url: &url, title: title.as_str().unwrap_or_default(), shot: size, errors: &errors, dead: &dead, failed: &failed, late };
        let all = Requests { limit: 200, failed: false, find: None, body: true };
        let files = [
            ("console.txt", format::console(&entries, 200) + if late { "\n(recording began after the page loaded)" } else { "" }),
            ("controls.txt", self.controls(true, None, None, 500)?),
            ("links.txt", links),
            ("net.txt", format::requests(&requests, &here, &all)),
            ("page.txt", self.text()?),
            ("report.md", report.text()),
        ];
        self.enter_frame()?;
        for (name, text) in &files {
            fs::write(dir.join(name), format!("{}\n", text.trim_end()))?;
            private(&dir.join(name))?;
        }
        private(&dir.join("page.png"))?;
        let verdict = report.verdict();
        let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
        let summary = format!("{}: {verdict}\n{}\npage.png", dir.display(), names.join("\n"));
        if verdict != "PASS" {
            show(&summary);
            bail!("{verdict}");
        }
        Ok(summary)
    }

    /// Screenshot each width and name what makes the page scroll sideways. The viewport goes
    /// back to what it was (or fills the screen) after. Fails when any width overflows.
    pub fn responsive(&mut self, dir: &Path, widths: &[i64], height: i64, full: bool, force: bool) -> Result<String> {
        evidence_dir(dir, force)?;
        let before = self.state.viewport;
        let (mut rows, mut over, mut unset) = (Vec::new(), 0, 0);
        self.may_act()?;
        for &w in widths {
            let size = format!("{w}x{height}");
            if let Err(e) = self.viewport(Some([w, height])) {
                unset += 1; // one the window can't take: say so, keep going
                rows.push(format!("{size} not measured: {e}"));
                continue;
            }
            self.settle(3.0);
            self.to_page()?;
            let got = self.js(scripts::OVERFLOW, json!([]));
            let path = dir.join(format!("{w}.png"));
            let shot = self.shot(full, Some(path.clone()), None, None);
            self.enter_frame()?;
            let got = got?;
            shot?;
            private(&path)?;
            let path = path.display();
            rows.push(match got["over"].as_f64().filter(|o| *o > 0.0) {
                Some(px) => {
                    over += 1;
                    let items: Vec<String> =
                        got["items"].as_array().into_iter().flatten().map(|i| format!("{} ({}px)", shown(get_str(i, "path"), 200), i["width"])).collect();
                    let what = if items.is_empty() { "no single element found (margins or transforms?)".into() } else { items.join("; ") };
                    format!("{size} overflow +{px}px: {what}  {path}")
                }
                None => format!("{size} ok{}  {path}", if got["hidden"] == true { " (overflow hidden by html/body)" } else { "" }),
            });
        }
        let _ = self.viewport(before); // the sweep's own result matters more; `viewport` shows where it ended
        let text = rows.join("\n");
        if over + unset > 0 {
            show(&text);
            let unset = if unset > 0 { format!("{unset} of {} widths not measured", widths.len()) } else { String::new() };
            let over = if over > 0 { format!("{over} of {} widths overflow", widths.len()) } else { String::new() };
            bail!("{}", [over, unset].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", "));
        }
        Ok(text)
    }

    /// Static audit plus an optional Tab walk; fails on any finding.
    pub fn a11y(&mut self, tabs: usize, contrast: bool, limit: usize, sel: Option<&str>) -> Result<String> {
        const START: &str = "const t = document.createElement('span'); t.tabIndex = 1; t.setAttribute('data-agent-start', '');
             t.style.cssText = 'position:fixed;top:0;left:0;width:1px;height:1px'; document.body.prepend(t); t.focus();";
        const STARTED: &str = "document.querySelectorAll('[data-agent-start]').forEach(e => e.remove());";
        let got = self.js(scripts::A11Y, json!([contrast, sel, 400]))?;
        if let Some(error) = got["error"].as_str() {
            return stale(error);
        }
        let mut order = Vec::new();
        if tabs > 0 {
            // Start where a fresh page starts: from a throwaway first element with tabindex 1, the
            // lowest positive, so the walk visits positive tabindex stops first, as the browser
            // would. (From a tabindex 0 or -1 element it skips them.)
            self.js(START, json!([]))?;
            let walk = (0..tabs).try_for_each(|i| -> Result<()> {
                self.press_tab()?;
                if i == 0 {
                    self.js(STARTED, json!([]))?;
                }
                sleep(0.05);
                order.push(self.js(scripts::FOCUS, json!([]))?);
                Ok(())
            });
            let clean = "for (const e of document.querySelectorAll('[data-agent-focus]')) e.removeAttribute('data-agent-focus');";
            self.js(&format!("{STARTED}{clean}"), json!([]))?;
            walk?;
        }
        let text = format::a11y(&got, &order, limit);
        let found = got["findings"].as_array().is_some_and(|f| !f.is_empty());
        if found || order.iter().any(|f| !f.is_null() && (f["ring"] != true || f["shown"] != true)) || !format::tab_stuck(&order).is_empty() {
            show(&text);
            bail!("accessibility findings");
        }
        Ok(text)
    }
}
