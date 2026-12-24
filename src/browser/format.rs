//! How the testing verbs print what they found.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use serde_json::Value;

use super::text::*;
use crate::cli::usage;
use crate::util::get_str;

/// What starts a line is one of our own words, whatever the page has put in its storage.
fn kind(e: &Value) -> &'static str {
    let of = get_str(e, "kind");
    ["error", "rejection", "load", "console", "warn", "csp"].into_iter().find(|k| *k == of).unwrap_or("?")
}

fn method(e: &Value) -> &str {
    Some(get_str(e, "method")).filter(|m| (1..=16).contains(&m.len()) && m.bytes().all(|b| b.is_ascii_uppercase())).unwrap_or("?")
}

/// Entries in time order, a run of the same message folded into ×N.
pub fn console(entries: &[Value], limit: usize) -> String {
    let mut rows: Vec<(String, usize)> = Vec::new();
    for e in by_time(entries) {
        // From the page's own storage, all of it: it could have written there itself.
        let src = Some(get_str(e, "src")).filter(|s| !s.is_empty()).map(|s| format!("  ({})", shown(s, 100))).unwrap_or_default();
        let row = format!("{:<9} {}{src}", kind(e), shown(get_str(e, "msg"), 520));
        match rows.last_mut() {
            Some((last, n)) if *last == row => *n += 1,
            _ => rows.push((row, 1)),
        }
    }
    let rows = rows.into_iter().map(|(r, n)| if n > 1 { format!("{r}  ×{n}") } else { r }).collect();
    newest(rows, limit, "no errors or warnings")
}

fn by_time(entries: &[Value]) -> Vec<&Value> {
    let mut all: Vec<&Value> = entries.iter().collect();
    all.sort_by_key(|e| e["t"].as_i64().unwrap_or(0));
    all
}

fn newest(rows: Vec<String>, limit: usize, none: &str) -> String {
    if rows.is_empty() {
        return none.into();
    }
    let extra = rows.len().saturating_sub(limit);
    rows[extra..].join("\n") + &if extra > 0 { format!("\n… {extra} earlier (--limit N)") } else { String::new() }
}

pub fn failed_request(e: &Value) -> bool {
    e["status"].as_u64().is_some_and(|s| s == 0 || s >= 400)
}

pub fn request_line(e: &Value) -> String {
    let status = match &e["status"] {
        Value::Number(n) if n.as_u64() == Some(0) => "ERR".into(),
        Value::String(word) => shown(word, 20),
        other => other.to_string(),
    };
    let size = e["size"].as_u64().map(|n| format!("{n} B")).unwrap_or_default();
    let meta: Vec<&str> = [get_str(e, "type"), &size].into_iter().filter(|s| !s.is_empty()).collect();
    let meta = if meta.is_empty() { String::new() } else { format!(" ({})", shown(&meta.join(", "), 120)) };
    let error = Some(shown(get_str(e, "error"), 200)).filter(|t| !t.is_empty()).map(|t| format!(" — {t}")).unwrap_or_default();
    format!("{:<6} {status} {}ms {}{meta}{error}", method(e), e["ms"].as_f64().unwrap_or(0.0), shown(get_str(e, "url"), 220))
}

/// Which of the recorded requests to show.
pub struct Requests<'a> {
    pub limit: usize,
    pub failed: bool,
    pub find: Option<&'a str>,
    pub body: bool,
}

/// Requests in time order; other pages of the site than HERE named in brackets.
pub fn requests(entries: &[Value], here: &str, what: &Requests) -> String {
    let mut rows = Vec::new();
    for e in by_time(entries) {
        if (what.failed && !failed_request(e)) || what.find.is_some_and(|f| !get_str(e, "url").contains(f)) {
            continue;
        }
        let mut row = other_page(get_str(e, "page"), here) + &request_line(e);
        let body = squeeze(get_str(e, "body"));
        if what.body && !body.is_empty() {
            row += &format!("\n    {}", shown(&body, 300));
        }
        rows.push(row);
    }
    newest(rows, what.limit, if what.failed { "no failed requests" } else { "no requests" })
}

/// "[path] " for an entry of another page of the site.
pub fn other_page(page: &str, here: &str) -> String {
    if page.is_empty() || here.is_empty() || page == here {
        return String::new();
    }
    let path = page.splitn(4, '/').nth(3).unwrap_or(page);
    format!("[{}] ", if path.is_empty() { "/".into() } else { shown(path, 100) })
}

/// report.md: the verdict on line 3, then what failed, then the files.
pub struct Report<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub shot: &'a str,
    pub errors: &'a [Value],
    pub dead: &'a [String],
    pub failed: &'a [Value],
    /// The recorder came after the page had loaded.
    pub late: bool,
}

impl Report<'_> {
    pub fn verdict(&self) -> String {
        match (self.errors.len(), self.dead.len()) {
            (0, 0) => "PASS".into(),
            (e, d) => format!("FAIL: {e} page error{}, {d} dead reference{}", s(e), s(d)),
        }
    }

    pub fn text(&self) -> String {
        let list = |rows: Vec<String>| if rows.is_empty() { "(none)".into() } else { rows.join("\n") };
        let src = |e: &Value| Some(get_str(e, "src")).filter(|s| !s.is_empty()).map(|s| format!(" ({})", shown(s, 100))).unwrap_or_default();
        let title = if self.title.is_empty() { "(untitled)".into() } else { shown(self.title, 200) };
        let mut out = format!("# {title}\n<{}>\n{}\n\n## Page errors\n", self.url, self.verdict());
        out += &list(self.errors.iter().map(|e| format!("- {}: {}{}", kind(e), shown(get_str(e, "msg"), 520), src(e))).collect());
        if self.late {
            out += "\n(recording began after the page loaded: earlier errors were not seen; reload and report again)";
        }
        out += &format!("\n\n## Dead references\n{}", list(self.dead.iter().map(|d| format!("- {d}")).collect()));
        if !self.failed.is_empty() {
            // Listed, not counted: an app can expect a 401 or 404.
            out += "\n\n## Failed requests (not in the verdict)\n";
            out += &list(self.failed.iter().map(|e| format!("- {}", request_line(e))).collect());
        }
        out + &format!("\n\n## Files\n- page.png ({})\n- console.txt, net.txt, links.txt, controls.txt, page.txt\n", self.shot)
    }
}

/// "360,390,768": 100..8000, duplicates dropped, at most 8.
pub fn widths(text: &str) -> Result<Vec<i64>> {
    let mut out = Vec::new();
    for part in text.split(',') {
        match part.trim().parse().ok().filter(|w| (100..=8000).contains(w)) {
            Some(w) if out.contains(&w) => {}
            Some(w) => out.push(w),
            None => return usage(format!("--widths takes CSS widths 100..8000 separated by commas, not {}", quote(part.trim()))),
        }
    }
    if out.len() > 8 {
        return usage("--widths: at most 8");
    }
    Ok(out)
}

const A11Y_RULES: &[&str] =
    &["lang", "title", "no-name", "label", "img-alt", "contrast", "heading-skip", "dup-id", "tabindex", "hidden-focusable"];

fn rank(rule: &str) -> usize {
    A11Y_RULES.iter().position(|r| *r == rule).unwrap_or(99)
}

/// Tab presses that left focus where it was (a trap), by position.
pub fn tab_stuck(order: &[Value]) -> Vec<usize> {
    (1..order.len()).filter(|&i| !order[i].is_null() && !order[i - 1].is_null() && order[i]["id"] == order[i - 1]["id"]).collect()
}

/// Findings grouped by rule, then the Tab order with its flags.
pub fn a11y(got: &Value, order: &[Value], limit: usize) -> String {
    let mut found: Vec<&Value> = got["findings"].as_array().into_iter().flatten().collect();
    found.sort_by_key(|f| rank(get_str(f, "rule")));
    let mut counts: BTreeMap<(usize, &str), usize> = BTreeMap::new();
    for f in &found {
        *counts.entry((rank(get_str(f, "rule")), get_str(f, "rule"))).or_default() += 1;
    }
    let counts: Vec<String> = counts.iter().map(|((_, rule), n)| format!("{rule} {n}")).collect();
    let more = if got["full"] == true { "+" } else { "" };
    let mut lines = vec![if found.is_empty() { "no static findings".into() } else { format!("{}{more} finding{}: {}", found.len(), s(found.len()), counts.join(", ")) }];
    let text = |f: &Value, key: &str| shown(get_str(f, key), 300);
    lines.extend(found.iter().take(limit).map(|f| format!("{:16} {}  {}", get_str(f, "rule"), text(f, "where"), text(f, "detail"))));
    if found.len() > limit {
        lines.push(format!("… {} more (--limit N)", found.len() - limit));
    }
    if let Some(n) = got["unknown"].as_u64().filter(|n| *n > 0) {
        lines.push(format!("(contrast not judged for {n} text element{} over an image, gradient or unparsed colour)", s(n as usize)));
    }
    if !order.is_empty() {
        let stuck = tab_stuck(order);
        lines.extend([String::new(), "Tab order:".into()]);
        for (i, f) in order.iter().enumerate() {
            if f.is_null() {
                lines.push(format!("{:3} (focus left the page)", i + 1));
                continue;
            }
            let flags = [("no focus ring", f["ring"] != true), ("hidden", f["shown"] != true), ("stuck", stuck.contains(&i))];
            let flags: Vec<&str> = flags.iter().filter(|(_, bad)| *bad).map(|(what, _)| *what).collect();
            let flags = if flags.is_empty() { String::new() } else { format!("  ⚠ {}", flags.join(", ")) };
            lines.push(format!("{:3} {} '{}'{flags}", i + 1, text(f, "role"), text(f, "name")));
        }
    }
    lines.join("\n")
}

fn bytes(n: u64) -> String {
    match n {
        0..1000 => format!("{n} B"),
        1000..1_000_000 => format!("{:.0} kB", n as f64 / 1e3),
        _ => format!("{:.1} MB", n as f64 / 1e6),
    }
}

/// The numbers people quote for a page load, marked where web.dev calls them poor.
pub fn perf(p: &Value) -> String {
    let ms = |key: &str, poor: f64| match p[key].as_f64() {
        None => "not measured".to_owned(),
        Some(n) if n > poor => format!("{n} ms  POOR (over {poor} ms)"),
        Some(n) => format!("{n} ms"),
    };
    const HERE: &str = "not measured by this browser";
    let largest = Some(squeeze(get_str(p, "lcpOf"))).filter(|t| !t.is_empty()).map(|t| format!("  ({})", shown(&t, 100))).unwrap_or_default();
    let shift = p["cls"].as_f64().map_or(HERE.into(), |n| format!("{n:.3}{}", if n > 0.25 { "  POOR (over 0.25)" } else { "" }));
    let blocked = p["long"][1].as_f64().map_or(HERE.into(), |n| format!("{n} ms in {} long tasks", p["long"][0]));
    let files: Vec<&Value> = p["files"].as_array().into_iter().flatten().collect();
    let size = |f: &Value| f["bytes"].as_u64().unwrap_or(0);
    let mut kinds: HashMap<&str, (u64, u64)> = HashMap::new();
    for f in &files {
        let kind = kinds.entry(get_str(f, "kind")).or_default();
        *kind = (kind.0 + 1, kind.1 + size(f));
    }
    let mut kinds: Vec<(&str, (u64, u64))> = kinds.into_iter().collect();
    kinds.sort_by_key(|(name, (_, b))| (std::cmp::Reverse(*b), *name));
    let kinds: Vec<String> = kinds.iter().map(|(kind, (n, b))| format!("{kind} {n} ({})", bytes(*b))).collect();
    let total = p["page"].as_u64().unwrap_or(0) + files.iter().map(|f| size(f)).sum::<u64>();
    let mut out = vec![
        format!("loaded         {}", if p["load"].as_f64().unwrap_or(0.0) > 0.0 { ms("load", f64::MAX) } else { "not finished yet".into() }),
        format!("first byte     {}", ms("first", 1800.0)),
        format!("DOM ready      {}", ms("ready", f64::MAX)),
        format!("first paint    {}", ms("fcp", 3000.0)),
        format!("largest paint  {}{largest}", ms("lcp", 4000.0)),
        format!("layout shift   {shift}"),
        format!("blocked        {blocked}"),
        format!("page           {} elements, {} in {} files{}{}", p["nodes"], bytes(total), files.len() + 1, if kinds.is_empty() { "" } else { ": " }, kinds.join(", ")),
    ];
    let mut slow = files.clone();
    slow.sort_by_key(|f| std::cmp::Reverse(f["ms"].as_u64().unwrap_or(0)));
    if !slow.is_empty() {
        out.push("slowest files:".into());
    }
    for f in slow.iter().take(5) {
        let blocks = if f["blocking"] == true { " (blocks the first paint)" } else { "" };
        out.push(format!("  {:>5} ms  {:>7}  {}{blocks}", f["ms"].as_u64().unwrap_or(0), bytes(size(f)), cut(get_str(f, "url"), 100)));
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn console_folds_runs() {
        let entries = [
            json!({"t": 3, "kind": "console", "msg": "again"}), json!({"t": 1, "kind": "error", "msg": "Error: boom", "src": "a.js:4"}),
            json!({"t": 4, "kind": "console", "msg": "again"}), json!({"t": 2, "kind": "console", "msg": "again"}),
        ];
        assert_eq!(console(&entries, 50), "error     Error: boom  (a.js:4)\nconsole   again  ×3");
        assert_eq!(console(&[], 50), "no errors or warnings");
        let many: Vec<Value> = (0..3).map(|i| json!({"t": i, "kind": "warn", "msg": i.to_string()})).collect();
        assert!(console(&many, 2).ends_with("… 1 earlier (--limit N)"));
    }

    #[test]
    fn requests_in_order_with_the_page_they_came_from() {
        let net = [
            json!({"t": 2, "method": "GET", "url": "/ok.json?…", "status": 200, "ms": 4, "type": "application/json", "size": 12, "page": "http://h/a"}),
            json!({"t": 1, "method": "POST", "url": "/api/login", "status": 401, "ms": 9, "type": "text/html", "size": 23, "body": "<html>\n  login</html>", "page": "http://h/b"}),
            json!({"t": 3, "method": "GET", "url": "http://127.0.0.1:1/nope", "status": 0, "ms": 1, "error": "TypeError: x", "page": "http://h/a"}),
            json!({"t": 4, "method": "GET", "url": "/img", "status": "opaque", "ms": 2, "page": "http://h/a"}),
        ];
        let all = Requests { limit: 50, failed: false, find: None, body: false };
        assert_eq!(
            requests(&net, "http://h/a", &all),
            "[b] POST   401 9ms /api/login (text/html, 23 B)\nGET    200 4ms /ok.json?… (application/json, 12 B)\n\
             GET    ERR 1ms http://127.0.0.1:1/nope — TypeError: x\nGET    opaque 2ms /img"
        );
        assert_eq!(
            requests(&net, "http://h/b", &Requests { failed: true, body: true, ..all }),
            "POST   401 9ms /api/login (text/html, 23 B)\n    <html> login</html>\n[a] GET    ERR 1ms http://127.0.0.1:1/nope — TypeError: x"
        );
        assert_eq!(requests(&net, "", &Requests { find: Some("ok.json"), ..all }), "GET    200 4ms /ok.json?… (application/json, 12 B)");
        assert!(requests(&net, "http://h/a", &Requests { limit: 1, ..all }).ends_with("… 3 earlier (--limit N)"));
        assert_eq!((requests(&[], "", &all).as_str(), requests(&[], "", &Requests { failed: true, ..all }).as_str()), ("no requests", "no failed requests"));
    }

    #[test]
    fn a_report_leads_with_its_verdict() {
        let clean = Report { url: "http://x/", title: "T", shot: "10x10", errors: &[], dead: &[], failed: &[], late: false };
        assert_eq!((clean.text().lines().nth(2), clean.text().matches("(none)").count()), (Some("PASS"), 2));
        let errors = [json!({"kind": "error", "msg": "boom", "src": "a.js:1"})];
        let bad = Report { title: "", errors: &errors, dead: &["404 link http://x/n 'N'".into()], late: true, ..clean }.text();
        assert_eq!(bad.lines().nth(2), Some("FAIL: 1 page error, 1 dead reference"));
        assert!(bad.contains("- error: boom (a.js:1)") && bad.contains("- 404 link http://x/n 'N'") && bad.contains("recording began"));
    }

    #[test]
    fn widths_are_checked() {
        assert_eq!(widths("360,390,360, 768").unwrap(), [360, 390, 768]);
        for bad in ["", "99", "360,abc", "8001", "100,101,102,103,104,105,106,107,108"] {
            assert!(widths(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a11y_findings_then_the_tab_order() {
        let got = json!({"unknown": 1, "findings": [
            {"rule": "contrast", "where": "p.low", "detail": "1.26:1, needs 4.5:1"}, {"rule": "lang", "where": "page", "detail": "<html> has no lang"},
            {"rule": "label", "where": "input 'q'", "detail": "no\nlabel"}]});
        let search = json!({"id": "b", "role": "entry", "name": "Search", "ring": false, "shown": true});
        let order = [json!({"id": "a", "role": "link", "name": "jump", "ring": true, "shown": true}), search.clone(), search, Value::Null];
        assert_eq!(
            a11y(&got, &order, 2),
            "3 findings: lang 1, label 1, contrast 1\nlang             page  <html> has no lang\nlabel            input 'q'  no label\n\
             … 1 more (--limit N)\n(contrast not judged for 1 text element over an image, gradient or unparsed colour)\n\nTab order:\n  \
             1 link 'jump'\n  2 entry 'Search'  ⚠ no focus ring\n  3 entry 'Search'  ⚠ no focus ring, stuck\n  4 (focus left the page)"
        );
        assert_eq!((tab_stuck(&order), a11y(&json!({}), &[], 9)), (vec![2], "no static findings".into()));
    }

    #[test]
    fn perf_marks_what_is_poor() {
        let page = json!({"first": 12, "ready": 230, "load": 812, "fcp": 245, "lcp": 4100, "lcpOf": "img#hero Sea", "cls": null, "long": [2, 90],
            "page": 2000, "nodes": 40, "files": [{"url": "/a.js", "kind": "script", "ms": 300, "bytes": 1500000, "blocking": true},
                                                 {"url": "/b.png", "kind": "img", "ms": 20, "bytes": 900, "blocking": false}]});
        let text = perf(&page);
        for part in [
            "loaded         812 ms", "4100 ms  POOR (over 4000 ms)  (img#hero Sea)", "layout shift   not measured", "90 ms in 2 long tasks",
            "40 elements, 1.5 MB in 3 files: script 1 (1.5 MB), img 1 (900 B)", "/a.js (blocks the first paint)",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        assert!(perf(&json!({"load": 0, "nodes": 1})).contains("not finished yet"));
    }
}
