//! What each browser verb takes. Same shape as the commands in `cli.rs`, so parsing, help
//! and "did you mean" work alike.

use anyhow::Result;

use crate::cli::{self, c, o, usage, Command, Opt, ANY};

const CONFIRMED: Opt = o("--confirmed", "", "the person agreed: for what deletes, sends or buys (exit 4 before that)");
const ROLE: Opt = o("--role", "R", "only controls of this role, as listed: button, link, entry ...");
const LIMIT: Opt = o("--limit", "N", "print more or fewer");
const KEEP: Opt = o("--keep", "", "leave them for the next read");
const PORT: Opt = o("--port", "N", "its control port, if 2899 (main) or $AGENT_DESK_BROWSER_PORT is taken; the other verbs find it");
const FORCE: Opt = o("--force", "", "write into DIR although it isn't empty");

pub const GROUPS: &[(&str, &[Command])] = &[
    ("Browser", &[
        c("start", "[URL]", (0, 1), "start a browser on the desktop, or use the one running", &[
            o("--binary", "B", "firefox (default), zen-browser, chromium ..."), o("--profile", "DIR", "default: one per session, which keeps its sign-ins"),
            o("--extension", "DIR", "(Chromium) load an unpacked extension (repeatable)"), o("--plain", "", "without automation: only a person can use it"), PORT,
            o("--signed-in", "", "with a copy of the user's own sign-ins (Zen, Firefox, LibreWolf), without saved passwords"),
            o("--scheme", "light|dark", "what pages take the desktop to be; on a running browser, restarts it on the same page"),
        ]),
        c("stop", "", (0, 0), "quit it, so its profile is saved", &[]),
        c("status", "", (0, 0), "which browser runs, where, and on what page", &[]),
        c("signin", "URL [MESSAGE]", (1, ANY), "hand the window to the person to sign in; the profile keeps it", &[]),
        c("extensions", "", (0, 0), "(Chromium) loaded extensions: id, name and pages", &[]),
        c("viewport", "[WxH|reset]", (0, 1), "show or set the page size in CSS px (390x844 is a phone)", &[]),
    ]),
    ("Going places", &[
        c("open", "URL", (1, 1), "go there (localhost:3000, /path, example.com); lists the controls", &[o("--new-tab", "", "in a new tab")]),
        c("back", "", (0, 0), "the page before", &[]),
        c("forward", "", (0, 0), "the page after", &[]),
        c("reload", "", (0, 0), "load it again", &[]),
        c("tabs", "", (0, 0), "the open tabs; * is the current one", &[]),
        c("tab", "N", (1, 1), "switch to tab N", &[]),
        c("close", "[N]", (0, 1), "close a tab (the current one)", &[]),
        c("frames", "", (0, 0), "the page's iframes, numbered for `frame`", &[]),
        c("frame", "N|N/M|top", (1, 1), "work inside an iframe from now on", &[]),
        c("scroll", "[down|up|top|bottom] [PAGES]", (0, 2), "the page, or a list in it; says how far", &[
            o("--control", "N|NAME", "the list this control is in"), o("--to", "TEXT", "bring the first visible match into view"),
        ]),
    ]),
    ("Reading", &[
        c("controls", "", (0, 0), "fields, buttons and links in view, numbered", &[
            o("--all", "", "also what is out of view (^ above, v below, < > beside)"), o("--find", "TEXT", "search all of it"), ROLE, LIMIT,
        ]),
        c("read", "", (0, 0), "the page's text", &[o("--limit", "CHARS", "default 4000")]),
        c("table", "[N]", (0, 1), "the page's tables, or one of them as tab-separated rows", &[
            o("--json", "", "rows as a JSON list"), o("--limit", "N", "rows (default 200)"),
        ]).more("Several tables: without N a line for each. Cells that span are repeated, so every row has the same columns."),
        c("wait", "", (0, 0), "until all of these hold; exit 3 when they don't", &[
            o("--text", "T", "the page shows T"), o("--gone", "T", "it no longer does"), o("--control", "NAME", "a control of that name is there"),
            o("--url", "PART", "the address contains PART"), o("--sel", "CSS", "an element matches"), o("--timeout", "S", "default 10, at most 300"),
        ]),
        c("shot", "", (0, 0), "screenshot of the page; works while it is covered", &[
            o("--full", "", "the whole page"), o("--control", "N|NAME", "only this control"), o("--sel", "CSS", "only this element"), o("--out", "PATH", "a .png"),
        ]),
        c("pdf", "PATH", (1, 1), "the page as a PDF", &[o("--landscape", "", "wide pages")]),
    ]),
    ("Acting", &[
        c("press", "N|NAME", (1, 1), "press a control, or with --text fill it; says what changed", &[
            o("--text", "T", "put this in it (- reads it from stdin)"), o("--enter", "", "press Enter in it afterwards"), ROLE,
            o("--double", "", "double click"), o("--right", "", "right click: the page's own menu"), CONFIRMED,
        ]),
        c("fill", "N|NAME=VALUE...", (0, ANY), "several fields, all checked before any is typed; read back", &[
            o("--json", "FILE", "an object of {\"field\": \"value\"} (- is stdin)"), CONFIRMED,
        ]).more("Check boxes take on or off; a <select> its option's text (several, comma-separated, where it allows that);\ndates and times 2026-12-31 and 14:30; colours #rrggbb. Submit with `press`."),
        c("type", "TEXT", (1, 1), "into the focused field", &[o("--clear", "", "replace what it holds"), o("--editor", "", "Monaco, Ace or CodeMirror")]),
        c("key", "COMBO...", (1, ANY), "Enter Tab Escape ctrl+a shift+Tab ctrl+plus ...", &[CONFIRMED]),
        c("hover", "N|NAME", (1, 1), "menus and tooltips that open on hover", &[ROLE]),
        c("drag", "FROM TO", (2, 2), "one control onto another (sliders, sortables, drop zones)", &[CONFIRMED]),
        c("upload", "[N|NAME] PATH...", (1, ANY), "files into a file input, without its dialog", &[
            o("--sel", "CSS", "an input that isn't listed, instead of N|NAME"),
            o("--confirmed", "", "the person agreed to send files from outside /tmp, here and ~/Downloads/agent-desk"),
        ]),
        c("download", "N|NAME", (1, 1), "press it and wait for the files", &[
            o("--to", "DIR", "default ~/Downloads/agent-desk"), o("--timeout", "S", "default 60"), CONFIRMED,
        ]),
        c("dialog", "accept|dismiss", (1, 1), "answer the page's alert, confirm or prompt", &[o("--text", "T", "the prompt's answer"), CONFIRMED]),
        c("js", "'return ...'", (1, 1), "setup and assertions only: it bypasses every guard", &[]),
    ]),
    ("Testing", &[
        c("console", "", (0, 0), "errors, rejections, failed loads, console.error/warn since the last read", &[KEEP, LIMIT]),
        c("net", "", (0, 0), "fetch and XHR since the last read: method, status, ms, path", &[
            o("--failed", "", "only those"), o("--match", "TEXT", "whose address contains TEXT"), o("--body", "", "the start of each failed response"), KEEP, LIMIT,
        ]),
        c("perf", "", (0, 0), "how the page loaded: timings, layout shift, weight, slowest files", &[]),
        c("links", "", (0, 0), "its links, images, styles, scripts", &[
            o("--check", "", "find dead ones (exit 1), on this site"), o("--external", "", "with --check: other hosts too"), LIMIT, o("--timeout", "S", "for each (default 8)"),
        ]),
        c("a11y", "", (0, 0), "names, labels, alt, contrast, headings, ids; exit 1 on findings", &[
            o("--tab", "N", "also press Tab N times: is there a focus ring, a trap?"), o("--no-contrast", "", "leave contrast out"), o("--sel", "CSS", "only in this part"), LIMIT,
        ]),
        c("responsive", "DIR", (1, 1), "a shot per width and what overflows sideways (exit 1)", &[
            o("--widths", "W,W", "default 360,390,768,1024,1440"), o("--height", "H", "default 900"), o("--full", "", "whole pages"), FORCE,
        ]),
        c("report", "DIR", (1, 1), "evidence folder: screenshot, console, requests, links, controls, text", &[o("--no-links", "", "don't check them"), FORCE])
            .more("Exit 1 on page errors or dead references."),
        c("storage", "[list|clear]", (0, 1), "this site's stored state, names only; clear for a clean run", &[
            o("--cookies", "", "clear only these kinds"), o("--local", "", "localStorage"), o("--session", "", "sessionStorage"), o("--idb", "", "IndexedDB"),
            o("--confirmed", "", "the person agreed: clearing ends sign-ins"),
        ]),
    ]),
];

/// Words people and agents use for a verb that has another name here.
const ALIASES: &[(&str, &str)] = &[
    ("click", "press"), ("goto", "open"), ("navigate", "open"), ("screenshot", "shot"), ("eval", "js"), ("refresh", "reload"), ("go", "open"), ("print", "pdf"),
];

const HEAD: &str = "usage: agent-desk browser VERB ...   (a Firefox or Chromium on the agent desktop)\n";
const TAIL: &str = "
N|NAME is a control: its number in the last listing, or (part of) its name.
Exit codes: 0 done, 1 failed, 2 typed wrong, 3 not found, stale or ambiguous, 4 refused by a guard
More on one verb: agent-desk browser VERB --help";

pub fn verbs() -> impl Iterator<Item = &'static Command> {
    GROUPS.iter().flat_map(|(_, all)| all.iter())
}

pub fn help() -> String {
    cli::overview(HEAD, GROUPS) + TAIL
}

pub fn find(name: &str) -> Result<&'static Command> {
    let real = ALIASES.iter().find(|(other, _)| *other == name).map_or(name, |(_, real)| real);
    if let Some(verb) = verbs().find(|v| v.name == real) {
        return Ok(verb);
    }
    let hint = cli::nearest(name, verbs().map(|v| v.name)).map(|s| format!("; did you mean `{s}`?")).unwrap_or_default();
    usage(format!("unknown verb {name:?}{hint} (`agent-desk browser --help` lists them)"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Parsed, Usage};

    fn parse(line: &[&str]) -> Result<Parsed> {
        find(line[0])?.parse(&line[1..].iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn options_go_anywhere() {
        let p = parse(&["press", "--role", "button", "Save", "--enter"]).unwrap();
        assert_eq!((p.rest.len(), p.value("--role"), p.flag("--enter"), p.flag("--confirmed")), (1, Some("button"), true, false));
        assert_eq!(parse(&["press", "Name", "--text=a=b --c"]).unwrap().value("--text"), Some("a=b --c"));
        assert_eq!(parse(&["type", "--clear", "--", "--not-a-flag"]).unwrap().rest, ["--not-a-flag"]);
        assert_eq!(parse(&["start", "--extension", "a", "--extension", "b"]).unwrap().each("--extension"), ["a", "b"]);
    }

    /// `check_operands` reads them one word at a time: `[down|up [PAGES]|top]` once refused `top`.
    #[test]
    fn operands_are_one_word_each() {
        let whole = |w: &str| w.matches('[').count() == w.matches(']').count();
        assert!(verbs().all(|v| v.operands.split_whitespace().all(whole)), "{:?}", verbs().find(|v| !v.operands.split_whitespace().all(whole)).map(|v| v.name));
        for word in ["down", "up", "top", "bottom"] {
            assert!(parse(&["scroll", word]).is_ok(), "{word}");
        }
    }

    #[test]
    fn mistakes_are_named() {
        for (line, says) in [
            (&["controls", "--bogus"][..], "no option --bogus"), (&["press", "x", "--confirm"], "did you mean --confirmed?"), (&["open", "a.com", "extra"], "\"extra\""),
            (&["open"], "open needs URL"), (&["press", "x", "--text"], "--text needs T"), (&["press", "x", "--enter=1"], "takes no value"),
            (&["type", "--oops"], "after a lone --"), (&["opne"], "did you mean `open`?"), (&["xyzzy"], "--help"),
        ] {
            let e = parse(line).map(|_| ()).unwrap_err();
            assert!(e.is::<Usage>() && e.to_string().contains(says), "{line:?}: {e}");
        }
    }

    #[test]
    fn every_verb_is_described_once() {
        let mut names: Vec<&str> = verbs().map(|v| v.name).chain(ALIASES.iter().map(|(other, _)| *other)).collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n);
        assert!(ALIASES.iter().all(|(other, _)| find(other).is_ok()));
        assert!(verbs().all(|v| help().contains(&format!("\n  {}", v.name)) && v.help("browser ").contains(&format!("agent-desk browser {}", v.name))));
        assert!(help().lines().all(|l| l.chars().count() <= 118), "{:?}", help().lines().find(|l| l.chars().count() > 118));
    }
}
