//! `agent-desk browser`: work web pages in a Firefox or Chromium on the agent desktop by their
//! fields and buttons (no OCR, no pixels).
//!
//! The window is an ordinary one, so the person can watch it or take over at any time. Each
//! command opens a session with the browser and ends it again. A control keeps its number
//! while it exists, every action reports what changed, fields are read back after filling, and
//! guards refuse secrets, pastes and destructive buttons.

mod audit;
mod engine;
mod forms;
mod format;
mod lifecycle;
mod page;
mod scripts;
mod signed_in;
mod table;
mod text;

use std::fmt;
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::cli::{usage, Command, Parsed, Usage};
use crate::util::*;
use engine::Engine;
use lifecycle::{Launch, State};
use text::*;

pub use table::verbs;

/// A verb that ends with its own exit code: 3 not there, stale or ambiguous; 4 refused by a guard.
#[derive(Debug)]
struct Stop(i32, String);

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.1)
    }
}

impl std::error::Error for Stop {}

fn stale<T>(text: impl Into<String>) -> Result<T> {
    Err(Stop(3, text.into()).into())
}

fn refused<T>(text: impl Into<String>) -> Result<T> {
    Err(Stop(4, text.into()).into())
}

/// One session's browser.
pub struct Browser {
    root: PathBuf,
    /// browser.json: pid, port, profile, binary and what else `start` recorded.
    info: Value,
    port: u16,
    /// The port was asked for, so it may be a browser agent-desk didn't start.
    explicit: bool,
    state: State,
    engine: Option<Engine>,
    handles: Vec<String>,
    /// Did the recorder begin before this page's own scripts?
    early: bool,
    /// Held while a verb works: two at once would share a tab, a frame and the control numbers.
    turn: Option<(u16, File)>,
    /// Who held the desktop when this verb was let through.
    claim: Value,
    /// The chosen tab or frame is gone, so commands no longer work where they did.
    lost: Option<String>,
    /// Controls past the most a listing takes.
    beyond: usize,
}

/// Print what a verb found before it fails.
fn show(text: &str) {
    println!("{}", hide_keys(text));
    let _ = std::io::stdout().flush();
}

pub fn run(args: &[String]) -> i32 {
    match carry_out(args) {
        Ok(()) => 0,
        Err(e) => {
            let said = plain(&e);
            eprintln!("agent-desk browser: {said}");
            if e.is::<Usage>() { 2 } else { e.downcast_ref::<Stop>().map_or(if said.ends_with(REPLACED) { 3 } else { 1 }, |s| s.0) }
        }
    }
}

const REPLACED: &str = "the page replaced that control meanwhile; list the controls again";

/// An engine's error the way a person would say it.
fn plain(e: &anyhow::Error) -> String {
    let text = e.to_string();
    if text.contains("unexpected alert open") {
        return "a dialog is open; read it and answer with `browser dialog accept|dismiss [--text T]`".into();
    }
    if e.downcast_ref::<std::io::Error>().is_some_and(|e| matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)) {
        return "the browser did not answer in time; `agent-desk shot` shows what it is doing".into();
    }
    if text.starts_with("stale element reference") || text.starts_with("no such element") {
        return REPLACED.into();
    }
    let word = |s: &str| s.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect::<String>();
    for page in ["about:neterror?e=", "about:certerror?e="] {
        if let Some((_, rest)) = text.split_once(page) {
            let url = rest.split_once("&u=").map(|(_, u)| decode(u.split(['&', ' ']).next().unwrap_or_default())).unwrap_or_default();
            return format!("could not load {url}: {}", word(rest));
        }
    }
    if let Some((_, rest)) = text.split_once("net::ERR_") {
        return format!("could not load the page: ERR_{}", word(rest));
    }
    text
}

/// What a command line asks for.
enum Asked {
    Help(String),
    Verb(Option<u16>, &'static Command, Parsed),
}

/// Can `browser ARGS` be a step of `do`? Nothing is done.
pub fn check(args: &[String]) -> Result<()> {
    asked(args).map(|_| ())
}

fn asked(args: &[String]) -> Result<Asked> {
    let mut args = args.to_vec();
    let asks_help = |a: &String| a == "--help" || a == "-h";
    if args.is_empty() || asks_help(&args[0]) || args == ["help"] {
        return Ok(Asked::Help(table::help() + "\n"));
    }
    let mut port = None;
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    if let Some(i) = args[..end].iter().position(|a| a == "--port") {
        // Before the verb or after it.
        port = args.get(i + 1).and_then(|p| p.parse::<u16>().ok()).filter(|p| *p > 0);
        if port.is_none() || args.len() < 3 {
            return usage("--port needs a port number, then goes with a verb");
        }
        args.drain(i..i + 2);
    }
    let help = args[0] == "help";
    let verb = table::find(&args[if help { 1 } else { 0 }])?;
    if help || args[1..].iter().take_while(|a| *a != "--").any(asks_help) {
        return Ok(Asked::Help(verb.help("browser ")));
    }
    Ok(Asked::Verb(port, verb, verb.parse(&args[1..])?))
}

fn carry_out(args: &[String]) -> Result<()> {
    let (port, verb, p) = match asked(args)? {
        Asked::Help(text) => {
            print!("{text}");
            return Ok(());
        }
        Asked::Verb(port, verb, p) => (port, verb, p),
    };
    let mut b = Browser::new(runtime(), port)?;
    if verb.name != "status" {
        // The supervisor refuses while the person has control (paused) or another agent holds
        // the claim, as it does for every input command.
        connected(request("browser", &[verb.name.to_owned(), describe(verb.name, &p, &b.state.url)]))?;
        b.claim = request("status", &[]).map(|mut s| s["claim"]["name"].take()).unwrap_or_default();
    }
    if matches!(verb.name, "start" | "stop" | "status" | "signin") {
        let out = b.offline(verb.name, &p);
        b.close();
        println!("{}", hide_keys(&out?));
        return Ok(());
    }
    b.connect()?;
    // Asked first: under a sign-in prompt of the browser's own, a script gets no answer instead of an error.
    let asked = b.dialog();
    if let Some(asked) = asked.as_ref().filter(|_| !matches!(verb.name, "dialog" | "wait" | "tabs" | "tab" | "close" | "extensions")) {
        b.close();
        return Err(dialog_open(asked));
    }
    let recording = asked.is_none() && !matches!(verb.name, "console" | "net"); // those two say whether it had begun
    if recording {
        b.hook(); // errors and requests this verb causes are recorded
    }
    let mut out = match b.lost.take() {
        // Where it was working is gone. Only what doesn't depend on it goes on.
        Some(why) if !matches!(verb.name, "open" | "back" | "forward" | "reload" | "tabs" | "tab" | "close" | "frames" | "frame" | "dialog" | "viewport" | "extensions") => {
            stale(why)
        }
        _ => b.verb(verb.name, &p),
    };
    if out.as_ref().is_err_and(|e| e.to_string().contains("unexpected alert open"))
        && let Some(asked) = b.dialog()
    {
        out = Err(dialog_open(&asked));
    }
    if recording {
        b.hook(); // and in the page it led to
    }
    b.close();
    println!("{}", hide_keys(&out?));
    Ok(())
}

fn dialog_open(asked: &str) -> anyhow::Error {
    Stop(1, format!("a dialog is open: {} (answer: browser dialog accept|dismiss [--text T])", quote(asked))).into()
}

/// What happened, for the person who reads the desktop's history: from the parsed command
/// line alone, never typed text, field values, script source or a query string.
fn describe(verb: &str, p: &Parsed, url: &str) -> String {
    let words = &p.rest;
    let label = |raw: &str| normalize_url(raw).map(|u| page_label(&u)).unwrap_or_default();
    let on = Some(page_label(url)).filter(|l| !l.is_empty()).map(|l| format!(" on {l}")).unwrap_or_default();
    let first = cut(words.first().map(String::as_str).unwrap_or_default(), 40);
    let second = cut(words.get(1).map(String::as_str).unwrap_or_default(), 40);
    let line = match verb {
        "start" if p.flag("--extension") => "Started the browser with an extension".into(),
        "start" => "Started the browser".into(),
        "stop" => "Stopped the browser".into(),
        "signin" => format!("Asked for a sign-in at {}", label(first)),
        "extensions" => "Listed the browser extensions".into(),
        "viewport" => match first {
            "" => "Read the viewport size".into(),
            "reset" => "Reset the viewport".into(),
            size => format!("Set the viewport to {size}"),
        },
        "open" => format!("Opened {}", label(words.first().map(String::as_str).unwrap_or_default())),
        "back" => format!("Went back{on}"),
        "forward" => format!("Went forward{on}"),
        "reload" => format!("Reloaded the page{on}"),
        "tabs" => "Listed the tabs".into(),
        "tab" => format!("Switched to tab {first}"),
        "close" => "Closed a tab".into(),
        "frames" => format!("Listed the frames{on}"),
        "frame" if first == "top" => format!("Left the frame{on}"),
        "frame" => format!("Chose frame {first}{on}"),
        "scroll" => format!("Scrolled the page{on}"),
        "controls" => format!("Listed the controls{on}"),
        "read" => format!("Read the page{on}"),
        "table" => format!("Read a table{on}"),
        "wait" => format!("Waited for the page{on}"),
        "shot" => format!("Took a page screenshot{on}"),
        "pdf" => format!("Saved the page as a PDF{on}"),
        "press" if p.flag("--text") => format!("Filled '{first}'{on}"),
        "press" => format!("Pressed '{first}'{on}"),
        "fill" => {
            // A word without = is a mistake, and may be the value.
            let names: Vec<String> = words.iter().filter_map(|w| w.split_once('=')).take(6).map(|(name, _)| format!("'{}'", cut(name, 30))).collect();
            format!("Filled {}{on}", if names.is_empty() { "a form".into() } else { names.join(", ") })
        }
        "type" => format!("Typed into the page{on}"),
        // One character after another is typing by another name, and a mistyped word may be one, too.
        "key" if words.iter().all(|w| forms::is_named(w)) => format!("Pressed {}{on}", words.iter().take(4).map(|w| cut(w, 20)).collect::<Vec<_>>().join(" ")),
        "key" => format!("Pressed {} key{}{on}", words.len(), s(words.len())),
        "hover" => format!("Hovered '{first}'{on}"),
        "drag" => format!("Dragged '{first}' onto '{second}'{on}"),
        "upload" => {
            let n = words.len() - !p.flag("--sel") as usize;
            format!("Attached {n} file{}{on}", s(n))
        }
        "download" => format!("Downloaded '{first}'{on}"),
        "dialog" => format!("{} a dialog{on}", if first == "dismiss" { "Dismissed" } else { "Accepted" }),
        "js" => format!("Ran a page script{on}"),
        "console" => format!("Read the page console{on}"),
        "net" => format!("Read the page requests{on}"),
        "perf" => format!("Measured how the page loads{on}"),
        "links" if p.flag("--check") => format!("Checked links{on}"),
        "links" => format!("Listed links{on}"),
        "a11y" => format!("Audited accessibility{on}"),
        "responsive" => format!("Checked the layout at several widths{on}"),
        "report" => format!("Wrote a QA report{on}"),
        "storage" if first == "clear" => format!("Cleared stored site data{on}"),
        "storage" => format!("Listed stored site data{on}"),
        other => format!("Used the browser ({other})"),
    };
    cut(&squeeze(&line), 100).to_owned()
}

/// Without the line break `echo` ends it with.
fn stdin_text() -> Result<String> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    if text.ends_with('\n') {
        text.truncate(text.len() - if text.ends_with("\r\n") { 2 } else { 1 });
    }
    Ok(text)
}

impl Browser {
    /// Verbs that start, stop or only look at the browser process.
    fn offline(&mut self, name: &str, p: &Parsed) -> Result<String> {
        match name {
            "stop" => self.stop(),
            "status" => Ok(self.status()),
            "signin" => self.signin(&normalize_url(&p.rest[0])?, &p.rest[1..].join(" ")),
            _ => {
                let url = p.rest.first().map(|u| normalize_url(u)).transpose()?;
                let plain = p.flag("--plain");
                let extensions: Vec<PathBuf> = p.each("--extension").into_iter().map(expand).collect();
                let (profile, binary, scheme) = (p.value("--profile").map(expand), p.value("--binary"), p.value("--scheme"));
                let signed_in = p.flag("--signed-in");
                let (said, running) = self.start(Launch { profile, binary, plain, url: url.as_deref(), extensions: &extensions, scheme, signed_in })?;
                match url {
                    Some(url) if running && !plain => {
                        self.connect()?;
                        Ok(format!("{said}\n{}", self.open(&url, false)?))
                    }
                    _ => Ok(said),
                }
            }
        }
    }

    fn verb(&mut self, name: &str, p: &Parsed) -> Result<String> {
        let first = p.rest.first().map(String::as_str);
        let word = first.unwrap_or_default();
        let confirmed = p.flag("--confirmed");
        match name {
            "extensions" => self.extensions(),
            "viewport" => match first {
                None => self.viewport_now(),
                Some("reset") => self.viewport(None),
                Some(size) => {
                    let wh: Vec<i64> = size.split('x').filter_map(|n| n.parse().ok()).filter(|n| (100..=8000).contains(n)).collect();
                    match (wh.as_slice(), size.split('x').count()) {
                        ([w, h], 2) => self.viewport(Some([*w, *h])),
                        _ => usage("viewport takes WxH in CSS px, 100..8000 each, e.g. 390x844; or reset"),
                    }
                }
            },
            "open" => self.open(&normalize_url(word)?, p.flag("--new-tab")),
            "back" => self.travel("WebDriver:Back", json!({})),
            "forward" => self.travel("WebDriver:Forward", json!({})),
            "reload" => self.travel("WebDriver:Refresh", json!({})),
            "tabs" => self.tabs(),
            "tab" => self.switch_tab(word),
            "close" => self.close_tab(first),
            "frames" => {
                let all = self.frames()?;
                Ok(if all.is_empty() { "(no iframes)".into() } else { all.join("\n") })
            }
            "frame" => {
                let path: Option<Vec<usize>> = if word == "top" { Some(vec![]) } else { word.split('/').map(|i| i.parse().ok()).collect() };
                let Some(path) = path else { return usage("frame takes a number from `frames`, N/M for one inside another, or top") };
                self.choose_frame(path)?;
                Ok(format!("later commands work in {}\n{}", if word == "top" { "the page itself".into() } else { format!("frame {word}") }, self.in_view()?))
            }
            "scroll" => {
                let (to, control) = (p.value("--to"), p.value("--control"));
                let pages = p.rest.get(1).map(|n| n.parse::<u32>().ok().filter(|n| (1..1000).contains(n)));
                let direction = matches!(first, None | Some("down" | "up" | "top" | "bottom"));
                let good = direction && pages != Some(None) && !(pages.is_some() && matches!(word, "top" | "bottom"));
                if !good || to.is_some_and(|t| t.trim().is_empty() || first.is_some() || control.is_some()) {
                    return usage("scroll [down|up|top|bottom] [PAGES] [--control N|NAME], or scroll --to TEXT");
                }
                match to {
                    Some(text) => self.scroll_to(text),
                    None => self.scroll(first.unwrap_or("down"), pages.flatten().unwrap_or(1), control),
                }
            }
            "controls" => self.controls(p.flag("--all"), p.value("--find"), p.value("--role"), p.count("--limit", 60, 1..=100000)?),
            "read" => {
                let (text, limit) = (self.text()?, p.count("--limit", 4000, 1..=10_000_000)?);
                let more = text.chars().count().saturating_sub(limit);
                let frames = self.shown_frames();
                // Its lines are its own; what a terminal would act on is not text.
                let plain: String = cut(&text, limit).chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
                Ok(plain
                    + &if more > 0 { format!("\n…[{more} more chars: read --limit N]") } else { String::new() }
                    + &if frames > 0 { format!("\n(what its {frames} iframe{} hold{} is not in this: `frames`, then `frame N`)", s(frames), if frames == 1 { "s" } else { "" }) } else { String::new() })
            }
            "table" => {
                let which = first.map(|n| n.parse::<usize>()).transpose().map_err(|_| Usage(format!("table takes a number from `table`, not {word:?}")))?;
                self.table(which, p.flag("--json"), p.count("--limit", 200, 1..=100000)?)
            }
            "wait" => {
                let conditions = ["--text", "--gone", "--control", "--url", "--sel"].map(|c| p.value(c));
                if conditions.iter().all(Option::is_none) || conditions.contains(&Some("")) {
                    return usage("wait needs at least one of --text, --gone, --control, --url, --sel");
                }
                self.wait(conditions, seconds(p, "--timeout", 10.0, 300.0)?)
            }
            "shot" => {
                let (full, control, sel) = (p.flag("--full"), p.value("--control"), p.value("--sel"));
                if full as u8 + control.is_some() as u8 + sel.is_some() as u8 > 1 {
                    return usage("shot takes one of --full, --control and --sel");
                }
                let out = p.value("--out").map(|o| page::out_path(o, "png")).transpose()?;
                self.shot(full, out, control, sel)
            }
            "pdf" => self.pdf(&page::out_path(word, "pdf")?, p.flag("--landscape")),
            "press" => {
                let (double, right) = (p.flag("--double"), p.flag("--right"));
                if (double && right) || ((double || right) && (p.flag("--text") || p.flag("--enter"))) {
                    return usage("--double and --right go alone");
                }
                let click = if double { forms::Click::Double } else if right { forms::Click::Right } else { forms::Click::Once };
                let text = p.value("--text").map(|t| if t == "-" { stdin_text() } else { Ok(t.to_owned()) }).transpose()?;
                self.press(word, text.as_deref(), p.flag("--enter"), p.value("--role"), confirmed, click)
            }
            "fill" => self.fill(&forms::parse_fill(&p.rest, p.value("--json"))?, confirmed),
            "type" => self.type_text(word, p.flag("--editor"), p.flag("--clear")),
            "key" => self.keys(&p.rest, confirmed),
            "hover" => self.hover(word, p.value("--role")),
            "drag" => self.drag(word, &p.rest[1], confirmed),
            "upload" => match p.value("--sel") {
                Some(sel) => self.upload(None, Some(sel), &p.rest, confirmed),
                None if p.rest.len() < 2 => usage("upload N|NAME PATH..., or upload --sel CSS PATH..."),
                None => self.upload(first, None, &p.rest[1..], confirmed),
            },
            "download" => self.download(word, p.value("--to"), seconds(p, "--timeout", 60.0, 3600.0)?, confirmed),
            "dialog" => {
                let accept = match word {
                    "accept" => true,
                    "dismiss" => false,
                    _ => return usage("dialog takes accept or dismiss"),
                };
                self.answer(accept, p.value("--text"), confirmed)
            }
            "js" => {
                let mut text = self.js(word, json!([]))?.to_string();
                // A cookie is as good as a password where the user is signed in.
                if self.has_sign_ins() && std::env::var("AGENT_DESK_SECRET_FIELDS").as_deref() != Ok("allow") {
                    for c in self.cmd("WebDriver:GetCookies", json!({})).unwrap_or_default().as_array().into_iter().flatten() {
                        if let Some(value) = c["value"].as_str().filter(|v| v.len() >= 8) {
                            text = text.replace(value, "[hidden cookie]");
                        }
                    }
                }
                if text == "null" && !word.contains("return") {
                    eprintln!("(null: the script has no `return`)");
                }
                let more = text.chars().count().saturating_sub(100_000);
                Ok(cut(&text, 100_000).to_owned() + &if more > 0 { format!(" …[{more} more chars]") } else { String::new() })
            }
            "console" => self.console(p.flag("--keep"), p.count("--limit", 50, 1..=100000)?),
            "net" => {
                let what = format::Requests { limit: p.count("--limit", 50, 1..=100000)?, failed: p.flag("--failed"), find: p.value("--match"), body: p.flag("--body") };
                self.net(p.flag("--keep"), &what)
            }
            "perf" => self.perf(),
            "links" => {
                let (check, external) = (p.flag("--check"), p.flag("--external"));
                if external && !check {
                    return usage("--external goes with --check");
                }
                self.links(check, external, p.count("--limit", 200, 1..=100000)?, seconds(p, "--timeout", 8.0, 60.0)?)
            }
            "a11y" => self.a11y(p.count("--tab", 0, 0..=200)?, !p.flag("--no-contrast"), p.count("--limit", 50, 1..=100000)?, p.value("--sel")),
            "responsive" => {
                let widths = format::widths(p.value("--widths").unwrap_or("360,390,768,1024,1440"))?;
                self.responsive(&expand(word), &widths, p.count("--height", 900, 100..=8000)? as i64, p.flag("--full"), p.flag("--force"))
            }
            "report" => self.report(&expand(word), !p.flag("--no-links"), p.flag("--force")),
            "storage" => {
                let kinds: Vec<&str> = ["cookies", "local", "session", "idb"].into_iter().filter(|k| p.flag(&format!("--{k}"))).collect();
                match word {
                    "clear" => self.storage(Some(if kinds.is_empty() { vec!["cookies", "idb", "local", "session"] } else { kinds }), confirmed),
                    "" | "list" if kinds.is_empty() => self.storage(None, false),
                    _ => usage("storage [list], or storage clear [--cookies] [--local] [--session] [--idb] --confirmed"),
                }
            }
            other => bail!("{other} is not written"), // no verb of the table comes here
        }
    }
}

/// Seconds above 0 and at most MOST.
fn seconds(p: &Parsed, name: &str, default: f64, most: f64) -> Result<f64> {
    let s = p.seconds(name, default)?;
    if s <= 0.0 || s > most {
        return usage(format!("{name} needs seconds, more than 0 and at most {most}"));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(line: &[&str], url: &str) -> String {
        let verb = table::find(line[0]).unwrap();
        describe(verb.name, &verb.parse(&strings(&line[1..])).unwrap(), url)
    }

    #[test]
    fn the_history_never_holds_what_was_typed() {
        for (line, url, want) in [
            (&["press", "Name", "--text", "hunter2"][..], "https://x.org/login?next=1", "Filled 'Name' on x.org/login"),
            (&["press", "--text", "hunter2", "Name"], "", "Filled 'Name'"),
            (&["fill", "Name=Ada", "Card=4111"], "file:///tmp/f.html", "Filled 'Name', 'Card' on f.html"),
            (&["type", "my secret"], "", "Typed into the page"),
            (&["open", "localhost:3000/a?token=abc#x"], "", "Opened localhost:3000/a"),
            (&["open", "https://me:pw@x.org/a"], "", "Opened x.org/a"),
            (&["press", "Save"], "", "Pressed 'Save'"),
            (&["viewport", "reset"], "", "Reset the viewport"),
            (&["js", "return document.cookie"], "http://h/p", "Ran a page script on h/p"),
            (&["upload", "File", "/tmp/a", "/tmp/b"], "", "Attached 2 files"),
            (&["upload", "--sel", "input", "/tmp/a"], "", "Attached 1 file"),
            (&["wait", "--text", "Welcome back Ada"], "", "Waited for the page"),
            (&["fill", "Password", "hunter2"], "", "Filled a form"),
            (&["key", "Tab", "ctrl+a"], "", "Pressed Tab ctrl+a"),
            (&["key", "h", "u", "n"], "", "Pressed 3 keys"),
            (&["key", "hunter2"], "", "Pressed 1 key"),
            (&["open", "data:text/html,secret"], "", "Opened a data: page"),
        ] {
            assert_eq!(said(line, url), want);
        }
        for v in verbs().filter(|v| v.name != "status") {
            assert!(!describe(v.name, &Parsed::default(), "").starts_with("Used the browser"), "{}", v.name);
        }
    }

    #[test]
    fn errors_are_said_plainly() {
        let say = |t: &str| plain(&anyhow::anyhow!(t.to_owned()));
        assert_eq!(
            say("unknown error: Reached error page: about:neterror?e=connectionFailure&u=http%3A//localhost%3A9/&c=UTF-8&d=Firefox%20can"),
            "could not load http://localhost:9/: connectionFailure"
        );
        assert_eq!(say("unknown error: net::ERR_CONNECTION_REFUSED\n (Session info)"), "could not load the page: ERR_CONNECTION_REFUSED");
    }

    #[test]
    fn mistakes_need_no_desktop() {
        for (line, code) in [
            (&["--help"][..], 0), (&["press", "--help"], 0), (&["help", "press"], 0), (&[], 0), (&["nope"], 2), (&["help", "nope"], 2), (&["press"], 2),
            (&["--port", "x", "read"], 2), (&["read", "--port"], 2), (&["--port", "1"], 2),
        ] {
            assert_eq!(run(&strings(line)), code, "{line:?}");
        }
    }
}
