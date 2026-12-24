//! The command table: what each command takes. Parsing, `--help`, the list of commands,
//! shell completions and "did you mean" all come from here, so they can't disagree.

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{anyhow, Result};

/// A mistake in how a command was typed: exit 2, so a script can tell it from an answer
/// like `diff`'s 1.
#[derive(Debug)]
pub struct Usage(pub String);

impl fmt::Display for Usage {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Usage {}

pub fn usage<T>(text: impl Into<String>) -> Result<T> {
    Err(Usage(text.into()).into())
}

/// What was asked for isn't there, or is there more than once: exit 3.
#[derive(Debug)]
pub struct Missing(pub String);

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Missing {}

pub fn missing<T>(text: impl Into<String>) -> Result<T> {
    Err(Missing(text.into()).into())
}

pub fn exit_code(e: &anyhow::Error) -> i32 {
    if e.is::<Usage>() { 2 } else if e.is::<Missing>() { 3 } else { 1 }
}

pub struct Opt {
    pub name: &'static str,
    /// Its values' names, separated by spaces; "" for a flag.
    pub values: &'static str,
    pub help: &'static str,
    /// Smallest and largest number it takes.
    range: Option<(f64, f64)>,
}

impl Opt {
    fn count(&self) -> usize {
        self.values.split_whitespace().count()
    }

    pub const fn within(mut self, least: f64, most: f64) -> Self {
        self.range = Some((least, most));
        self
    }
}

pub struct Command {
    pub name: &'static str,
    pub operands: &'static str,
    pub about: &'static str,
    pub options: &'static [Opt],
    /// Fewest and most operands.
    pub takes: (usize, usize),
    /// Options come before the first operand; what follows is passed on as it is.
    pub literal: bool,
    pub more: &'static str,
}

pub const ANY: usize = usize::MAX;

pub const fn o(name: &'static str, values: &'static str, help: &'static str) -> Opt {
    Opt { name, values, help, range: None }
}

pub const fn c(name: &'static str, operands: &'static str, takes: (usize, usize), about: &'static str, options: &'static [Opt]) -> Command {
    Command { name, operands, about, options, takes, literal: false, more: "" }
}

impl Command {
    const fn literal(mut self) -> Self {
        self.literal = true;
        self
    }
    pub const fn more(mut self, more: &'static str) -> Self {
        self.more = more;
        self
    }
}

const JSON: Opt = o("--json", "", "print JSON");
const WINDOW: Opt = o("--window", "ID", "only this window");
const REGION: Opt = o("--region", "X Y W H", "only this part of the screen");
const EXACT: Opt = o("--exact", "", "TEXT is the whole app id, not part of it or the title");
const TOLERANCE: Opt = o("--tolerance", "F", "share of pixels that may differ (0..1)").within(0.0, 1.0);
const LEVEL: Opt = o("--level", "N", "a colour channel may change this much (default 24)").within(0.0, 255.0);
const PLUGIN: Opt = o("--plugin-dir", "P", "a built plugin to install in the private vault config");

pub const GROUPS: &[(&str, &[Command])] = &[
    ("Sessions", &[
        c("sessions", "", (0, 0), "every session and its state", &[JSON]),
        c("remove", "", (0, 0), "forget a stopped session: -s NAME remove", &[
            o("--profiles", "", "its browser and Obsidian profiles too (sign-ins are lost)"),
        ]),
        c("diff", "A B", (2, 2), "do two sessions show the same? exit 1 if not", &[
            TOLERANCE, LEVEL, o("--diff", "OUT", "write an image with the changes in red"),
            o("--mask", "X Y W H", "ignore this part (repeatable)"), o("--text", "", "compare the words on screen too"),
            o("--timeout", "S", "keep looking this long until they agree"),
        ]),
    ]),
    ("Lifecycle", &[
        c("start", "", (0, 0), "start the desktop, or report the one running", &[
            o("--width", "N", "default 1920").within(320.0, 7680.0), o("--height", "N", "default 1200").within(240.0, 4320.0),
            o("--real-config", "", "your Reach config instead of the built-in one"),
            o("--reach", "PATH", "another Reach"), o("--wayvnc", "PATH", "another private WayVNC"),
        ]),
        c("status", "", (0, 0), "running, paused or under manual control", &[JSON]),
        c("stop", "", (0, 0), "end the desktop and every app in it", &[]),
        c("pause", "", (0, 0), "refuse agent input until `resume`", &[]),
        c("resume", "", (0, 0), "hand the desktop back to the agent", &[]),
        c("view", "", (0, 0), "open the viewer", &[
            o("--control", "", "and take over: the agent is paused"), o("--no-open", "", "only print the VNC socket"),
        ]),
        c("pane", "", (0, 0), "the viewer and control window itself", &[]),
        c("watch", "", (0, 0), "print the state on every change", &[JSON]),
        c("history", "[N]", (0, 1), "the last N things done here (default 20)", &[JSON]),
        c("doctor", "", (0, 0), "check what agent-desk needs from this machine", &[]),
    ]),
    ("Steps", &[
        c("do", "STEP , STEP , ...", (0, ANY), "commands in one call; stops at the first that fails, then looks", &[
            o("--file", "PATH", "read the steps from a file, one per line (- is stdin)"),
        ]).literal().more("Example: agent-desk do click 300 400 , type -- 'some text' , key Return\nA comma that is no separator: '\\,'. Before a `type` that follows another step, the screen settles first."),
        c("look", "[PATH]", (0, 1), "what changed since the last look, once the screen settles", &[
            o("--full", "", "the whole screen"), o("--text", "", "also read the text in it"),
            o("--scale", "F", "0.05..1").within(0.05, 1.0), o("--timeout", "S", "longest wait for it to settle (default 3)"),
        ]),
        c("ask", "MESSAGE", (1, 1), "notify the user, with buttons that open the desktop", &[
            o("--wait", "", "block until they are done"), o("--timeout", "S", "longest wait (default 1800)"),
            o("--control-only", "", "no View button"),
        ]),
    ]),
    ("Apps", &[
        c("run", "[--] CMD...", (1, ANY), "start an app in the desktop; prints its PID", &[
            o("--wait-window", "TEXT", "wait for its window and print PID and window id"),
            o("--timeout", "S", "for --wait-window (default 20)"),
            o("--throwaway", "", "its writes to the home go to a copy, see `changes`"), o("--offline", "", "without network"),
        ]).literal(),
        c("ps", "", (0, 0), "the apps started here, running and exited", &[JSON]),
        c("logs", "[PID]", (0, 1), "what an app printed (the newest without PID)", &[
            o("--tail", "N", "lines (default 40)").within(1.0, 1e9), o("--follow", "", "keep printing until it exits"),
        ]),
        c("kill", "PID", (1, 1), "end an app and its children", &[]),
        c("changes", "PID", (1, 1), "what a --throwaway app wrote", &[]),
        c("opened", "", (0, 0), "links and files apps tried to open", &[]),
        c("windows", "", (0, 0), "open windows: id, focus, app, title, desktop", &[JSON]),
        c("focus", "ID", (1, 1), "focus a window, and show its desktop", &[]),
        c("close", "ID", (1, 1), "ask a window to close", &[]),
        c("geometry", "ID X Y W H", (5, 5), "float a window at this place and size", &[]),
        c("desktop", "N", (1, 1), "show desktop N", &[]),
        c("send", "ID N", (2, 2), "move a window to desktop N", &[]),
        c("wait", "CONDITION|SECONDS", (1, ANY), "wait for something, exit 1 if it doesn't happen", &[
            o("--timeout", "S", "longest wait (default 20)"), EXACT,
        ]).more("Conditions:\n  window TEXT    a window whose app id or title contains TEXT; prints its id\n  gone TEXT|ID   no such window is left\n  exit PID       an app ends; prints its exit code\n  text TEXT      TEXT can be read on the screen; prints X Y\n  SECONDS        nothing: just wait\n  unclaimed      no agent holds the desktop\n  resumed        the desktop isn't paused"),
        c("wait-window", "TEXT", (1, 1), "same as `wait window TEXT`", &[o("--timeout", "S", "default 20"), EXACT]),
        c("text", "[PID]", (0, 1), "a kitty's text, exactly", &[
            o("--all", "", "with the scrollback"), o("--wait", "TEXT", "wait until it contains TEXT"),
            o("--timeout", "S", "for --wait (default 20)"),
        ]),
    ]),
    ("Controls by name", &[
        c("controls", "", (0, 0), "buttons, fields and menus of the focused app, numbered", &[
            o("--find", "TEXT", "only those with TEXT in their name or value"), o("--app", "NAME", "another app"), o("--all", "", "hidden and plain ones too"),
        ]),
        c("press", "NAME|N", (1, 1), "press a control", &[
            o("--action", "A", "another of its actions"), o("--app", "NAME", "another app"), o("--confirmed", "", "for one that deletes, sends or buys"),
        ]),
        c("fill", "NAME=VALUE...", (1, ANY), "set fields", &[
            o("--app", "NAME", "another app"), o("--confirmed", "", "for one that deletes, sends or buys"),
        ]),
        c("a11y", "[apps|tree]", (0, 1), "the raw accessibility tree as JSON", &[
            o("--depth", "N", "how deep (4 for tree)"),
            o("--limit", "N", "how many nodes (300); left_out counts the rest"),
        ]),
    ]),
    ("Input", &[
        c("click", "[left|middle|right] [X Y]", (0, 3), "click there, on --text, or where the pointer is", &[
            o("--text", "TEXT", "on this text, found by OCR"), o("--window", "ID", "look for the text in this window"),
            o("--timeout", "S", "wait this long for the text"), o("--double", "", "double click"), o("--triple", "", "triple click"),
            o("--with", "KEYS", "hold these, e.g. Ctrl or Ctrl+Shift"),
            o("--force", "", "even if the spot changed since the last look (otherwise exit 3)"),
        ]),
        c("move", "X Y", (2, 2), "move the pointer", &[]),
        c("scroll", "up|down|left|right [N]", (1, 2), "scroll N notches where the pointer is", &[o("--at", "X Y", "move there first")]),
        c("drag", "X1 Y1 X2 Y2", (4, 4), "press, move and let go", &[]),
        c("type", "[--] TEXT", (1, 1), "type text into the focused window", &[
            o("--keycodes", "", "US-layout keys, for remote consoles and VMs"), o("--hold", "MS", "with --keycodes"), o("--delay", "MS", "with --keycodes"),
        ]).literal(),
        c("key", "CHORD...", (1, ANY), "press keys: Return, Ctrl+Shift+p, Ctrl++, F5", &[
            o("--repeat", "N", "1..100 times").within(1.0, 100.0), o("--hold", "MS", "keep each down"), o("--delay", "MS", "between keys (default 15)"),
            o("--down", "", "press and don't let go (released after 5 s)"), o("--up", "", "let go"),
        ]).literal(),
        c("release", "", (0, 0), "let go of every key and button", &[]),
    ]),
    ("Screen", &[
        c("shot", "[PATH]", (0, 1), "screenshot (.png, .jpg or .ppm); prints the path", &[
            WINDOW, REGION, o("--desktop", "N", "of another desktop, without staying there").within(1.0, 9.0), o("--scale", "F", "0.05..4").within(0.05, 4.0), o("--cursor", "", "changes nothing: the pointer is always in it"),
        ]),
        c("ocr", "", (0, 0), "read the text on screen", &[WINDOW, REGION, o("--psm", "N", "tesseract's page mode (default 6)").within(3.0, 13.0)]),
        c("find-text", "TEXT", (1, 1), "X Y of TEXT on screen", &[
            WINDOW, o("--all", "", "every place"), o("--timeout", "S", "keep looking this long"),
        ]),
        c("wait-idle", "", (0, 0), "until the screen stops changing", &[
            o("--timeout", "S", "default 15"), o("--quiet", "S", "still for this long (default 0.5)"), o("--threshold", "F", "share of pixels that may change").within(0.0, 1.0), WINDOW, REGION,
        ]),
        c("compare", "A B", (2, 2), "do two images show the same? exit 1 if not", &[
            TOLERANCE, LEVEL, o("--diff", "OUT", "write an image with the changes in red"), o("--mask", "X Y W H", "ignore this part (repeatable)"),
        ]),
        c("record", "start PATH | stop", (1, 2), "record a video", &[]),
    ]),
    ("Clipboard and claims", &[
        c("clip", "set TEXT | get | types | clear", (1, 2), "the desktop's own clipboard", &[
            o("--type", "MIME", "default: text, or what --file's extension says"), o("--file", "PATH", "`set` from a file, any type and size (- is stdin)"),
            o("--out", "PATH", "`get` into a file"),
        ]),
        c("claim", "NAME [IDLE_S]", (1, 2), "keep other agents out; eval what it prints, or use --as NAME", &[]),
        c("unclaim", "", (0, 0), "let other agents in again", &[]),
    ]),
    ("Browser and Obsidian", &[
        c("browser", "VERB ...", (0, ANY), "drive a page by its fields and buttons, see `browser --help`", &[]).literal(),
        c("obsidian", "", (0, 0), "open your vault in a private Obsidian", &[
            PLUGIN, o("--wait-window", "TEXT", "wait for its window and print PID and window id"), o("--timeout", "S", "for --wait-window (default 20)"),
        ]),
        c("obsidian-reload", "", (0, 0), "install the plugin build again and reload it", &[PLUGIN]),
        c("obsidian-cli", "CMD...", (1, ANY), "a command of Obsidian's own CLI", &[]).literal(),
        c("obsidian-reveal", "PATH", (1, 1), "show a file in the explorer; prints its X Y", &[]),
    ]),
    ("Other", &[
        c("completions", "zsh", (1, 1), "print shell completions", &[]),
        c("help", "[COMMAND]", (0, 1), "this list, or one command's options", &[]),
    ]),
];

const HEAD: &str = "agent-desk: a private desktop for agents to work on, beside yours

usage: agent-desk [-s SESSION[,SESSION...]|all] [--as NAME] COMMAND [ARGS]

  -s NAME    another desktop with its own display, input, clipboard and browser (default: main);
             with several names COMMAND runs in each at once, and {} in ARGS becomes the name
  --as NAME  act as this agent: claims the desktop when needed, so nothing has to be exported
";

const TAIL: &str = "
Exit codes: 0 done, 1 failed (or \"no\" from wait, diff, compare), 2 typed wrong,
            3 not found, stale or ambiguous, or the spot to click changed since the last look,
            4 refused until --confirmed
More on one command: agent-desk COMMAND --help";

pub fn commands() -> impl Iterator<Item = &'static Command> {
    GROUPS.iter().flat_map(|(_, all)| all.iter())
}

pub fn find(name: &str) -> Option<&'static Command> {
    commands().find(|c| c.name == name)
}

impl Command {
    fn signature(&self) -> String {
        let options = self.options.iter().map(|o| if o.values.is_empty() { format!("[{}]", o.name) } else { format!("[{} {}]", o.name, o.values) });
        let mut words = vec![self.name.to_owned()];
        words.extend(options);
        words.extend(Some(self.operands.to_owned()).filter(|o| !o.is_empty()));
        words.join(" ")
    }

    /// OF is what comes before the name: "browser " for its verbs.
    pub fn help(&self, of: &str) -> String {
        let mut out = format!("usage: agent-desk {of}{}\n\n{}\n", self.signature(), capital(self.about));
        if !self.options.is_empty() {
            out.push('\n');
        }
        for o in self.options {
            out.push_str(&format!("  {:<24} {}\n", format!("{} {}", o.name, o.values).trim(), o.help));
        }
        if !self.more.is_empty() {
            out.push_str(&format!("\n{}\n", self.more));
        }
        out
    }
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Every command with its options' names; what they mean is in the command's own help.
pub fn help() -> String {
    overview(HEAD, GROUPS) + TAIL
}

pub fn overview(head: &str, groups: &[(&str, &[Command])]) -> String {
    let mut out = head.to_owned();
    for (group, all) in groups {
        out.push_str(&format!("\n{group}\n"));
        for c in *all {
            let flags: Vec<String> = c.options.iter().map(|o| format!("{} {}", o.name, o.values).trim_end().to_owned()).collect();
            let head = format!("{} {}", c.name, c.operands);
            out.push_str(&format!("  {:<28} {}\n", head.trim_end(), c.about));
            if !flags.is_empty() {
                out.push_str(&wrap(&flags.join(" | "), 31, 100));
            }
        }
    }
    out
}

fn wrap(text: &str, indent: usize, width: usize) -> String {
    let (mut out, mut line) = (String::new(), String::new());
    for part in text.split(" | ") {
        if !line.is_empty() && indent + line.len() + part.len() + 3 > width {
            out.push_str(&format!("{:indent$}{line}\n", ""));
            line.clear();
        }
        if !line.is_empty() {
            line.push_str(" | ");
        }
        line.push_str(part);
    }
    out + &format!("{:indent$}{line}\n", "")
}

/// What people type for a command that has another name here.
const OTHER_NAMES: &[(&str, &str)] = &[
    ("screenshot", "shot"), ("capture", "shot"), ("list", "windows"), ("ls", "windows"), ("open", "run"), ("launch", "run"), ("exec", "run"),
    ("quit", "stop"), ("exit", "stop"), ("shutdown", "stop"), ("tap", "click"), ("doubleclick", "click --double"), ("double-click", "click --double"),
    ("rightclick", "click right"), ("right-click", "click right"), ("copy", "clip set"), ("paste", "clip get"), ("clipboard", "clip"),
    ("write", "type"), ("keys", "key"), ("hotkey", "key"), ("sleep", "wait"), ("log", "logs"), ("processes", "ps"), ("apps", "ps"),
    ("activity", "history"), ("check", "doctor"), ("batch", "do"), ("steps", "do"), ("read", "ocr"), ("video", "record"), ("restart", "stop` and `start"),
    ("mouse", "move"), ("mousemove", "move"), ("hover", "move"), ("swipe", "drag"), ("state", "status"), ("info", "status"), ("resize", "geometry"),
    ("move-window", "geometry"), ("maximize", "geometry"), ("fullscreen", "key Super+Shift+f"), ("list-windows", "windows"), ("tree", "controls"),
    ("elements", "controls"), ("ui", "controls"), ("inspect", "controls"), ("dump", "controls"), ("snapshot", "look"), ("observe", "look"), ("see", "look"),
    ("describe", "look"), ("image", "shot"), ("find", "find-text"), ("read-text", "ocr"), ("get-text", "ocr"), ("keypress", "key"), ("press-key", "key"),
    ("send-keys", "key"), ("enter", "key Return"), ("input", "type"), ("wait-for", "wait"), ("wait-text", "wait text"), ("new", "start"), ("create", "start"),
    ("notify", "ask"), ("rm", "remove"), ("delete", "remove"), ("session", "sessions"), ("firefox", "browser start"), ("chromium", "browser start --binary chromium"), ("goto", "browser open"),
];

/// "; did you mean `shot`?", or nothing when nothing comes close.
pub fn suggestion<'a>(typed: &str, known: impl Iterator<Item = &'a str>) -> Option<String> {
    let typed = typed.to_lowercase();
    if let Some((_, name)) = OTHER_NAMES.iter().find(|(other, _)| *other == typed) {
        return Some((*name).to_owned());
    }
    nearest(&typed, known)
}

pub fn nearest<'a>(typed: &str, known: impl Iterator<Item = &'a str>) -> Option<String> {
    let typed = typed.to_lowercase();
    let limit = 1 + typed.trim_start_matches('-').chars().count() / 4;
    known.map(|k| (distance(&typed, k), k)).filter(|(d, _)| *d <= limit).min_by_key(|(d, _)| *d).map(|(_, k)| k.to_owned())
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let next = (corner + (x != *y) as usize).min(row[j] + 1).min(row[j + 1] + 1);
            corner = std::mem::replace(&mut row[j + 1], next);
        }
    }
    row[b.len()]
}

pub fn unknown_command<T>(name: &str, args: &[String]) -> Result<T> {
    let browser = |a: &String| a.contains("://") || a.starts_with("www.") || matches!(a.as_str(), "firefox" | "chromium" | "browser");
    let hint = match args.first() {
        Some(a) if matches!(name, "open" | "launch" | "goto" | "start-app") && browser(a) => Some("browser start [URL]` or `browser open URL".to_owned()),
        _ => suggestion(name, commands().map(|c| c.name)),
    };
    let hint = hint.map(|s| format!("; did you mean `{s}`?")).unwrap_or_default();
    usage(format!("unknown command {name:?}{hint} (`agent-desk --help` lists them)"))
}

/// Parsed arguments of one command.
#[derive(Debug, Default)]
pub struct Parsed {
    opts: BTreeMap<&'static str, Vec<Vec<String>>>, // an option's values, for each time it was given
    pub rest: Vec<String>,
}

impl Parsed {
    pub fn flag(&self, name: &str) -> bool {
        self.opts.contains_key(name)
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.opts.get(name)?.last()?.first().map(String::as_str)
    }

    fn parsed<T>(&self, name: &str, what: &str, read: impl Fn(&str) -> Option<T>) -> Result<Option<T>> {
        let Some(v) = self.value(name) else { return Ok(None) };
        read(v).map(Some).ok_or_else(|| Usage(format!("{name} needs {what}, not {v:?}")).into())
    }

    pub fn f64(&self, name: &str, default: f64) -> Result<f64> {
        Ok(self.parsed(name, "a number", number)?.unwrap_or(default))
    }

    pub fn seconds(&self, name: &str, default: f64) -> Result<f64> {
        Ok(self.parsed(name, "a number of seconds", |v| number(v).filter(|n| (0.0..=1e7).contains(n)))?.unwrap_or(default))
    }

    pub fn i64(&self, name: &str) -> Result<Option<i64>> {
        self.parsed(name, "a whole number", |v| v.parse().ok())
    }

    /// A count within RANGE.
    pub fn count(&self, name: &str, default: usize, range: std::ops::RangeInclusive<usize>) -> Result<usize> {
        let what = format!("a whole number from {} to {}", range.start(), range.end());
        Ok(self.parsed(name, &what, |v| v.parse().ok().filter(|n| range.contains(n)))?.unwrap_or(default))
    }

    /// The values of an option that can be given several times.
    pub fn each(&self, name: &str) -> Vec<&str> {
        self.opts.get(name).map(|uses| uses.iter().flatten().map(String::as_str).collect()).unwrap_or_default()
    }

    /// Every use of an option that takes X Y W H (or X Y).
    pub fn all<const N: usize>(&self, name: &str) -> Result<Vec<[i64; N]>> {
        let uses = self.opts.get(name).map(Vec::as_slice).unwrap_or_default();
        uses.iter()
            .map(|v| {
                let n: Option<Vec<i64>> = v.iter().map(|s| s.parse().ok()).collect();
                n.and_then(|n| n.try_into().ok()).ok_or_else(|| Usage(format!("{name} needs whole numbers, not {:?}", v.join(" "))).into())
            })
            .collect()
    }

    pub fn exclusive(&self, a: &str, b: &str) -> Result<()> {
        if self.flag(a) && self.flag(b) {
            return usage(format!("{a} and {b} can't be combined"));
        }
        Ok(())
    }
}

fn number(v: &str) -> Option<f64> {
    v.parse().ok().filter(|n: &f64| n.abs() < 1e9) // `inf` would panic as a duration
}

/// Why VALUE can't be what the table calls WHAT, None if it can.
fn misfit(what: &str, value: &str, range: Option<(f64, f64)>) -> Option<String> {
    let inside = |n: f64| range.is_none_or(|(least, most)| (least..=most).contains(&n));
    let span = range.map(|(a, b)| if b < 1e9 { format!(" from {a} to {b}") } else { format!(" from {a} up") }).unwrap_or_default();
    let whole = |least: i64| value.parse::<i64>().is_ok_and(|n| n >= least && inside(n as f64));
    let (fits, wanted) = match what {
        "N" | "ID" | "PID" | "MS" => (whole(0), format!("a whole number{span}")),
        "W" | "H" => (whole(1), format!("a whole number{span}")),
        "X" | "Y" | "X1" | "Y1" | "X2" | "Y2" => (whole(i64::MIN), "a whole number".into()),
        "F" => (number(value).is_some_and(inside), format!("a number{span}")),
        "S" | "IDLE_S" => (number(value).is_some_and(|n| (0.0..=1e7).contains(&n)), "a number of seconds".into()),
        "TEXT" | "NAME" | "NAME|N" | "PATH" | "OUT" | "P" | "KEYS" | "MIME" | "MESSAGE" | "CHORD" | "A" | "B" => (!value.trim().is_empty(), "some text".into()),
        _ if what.contains('|') && what.bytes().all(|b| b.is_ascii_lowercase() || b == b'|') => (what.split('|').any(|w| w == value), what.replace('|', ", ")),
        _ => return None,
    };
    (!fits).then_some(wanted)
}

impl Command {
    /// Is this a request for the command's help? In a literal command only before its
    /// operands: `type -- --help` types it.
    pub fn wants_help(&self, args: &[String]) -> bool {
        let mut args = args.iter().map(String::as_str).take_while(|a| *a != "--");
        let help = |a: &str| a == "--help" || a == "-h";
        if self.literal { args.next().is_some_and(help) } else { args.any(help) }
    }

    pub fn parse(&self, args: &[String]) -> Result<Parsed> {
        let mut p = Parsed::default();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if a == "--" {
                p.rest.extend_from_slice(&args[i + 1..]);
                break;
            }
            if self.literal && !p.rest.is_empty() {
                p.rest.extend_from_slice(&args[i..]);
                break;
            }
            // `--timeout=5` too; the rest of a value may hold an = of its own.
            let (name, attached) = match a.split_once('=').filter(|_| a.starts_with("--")) {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (a.as_str(), None),
            };
            if let Some(opt) = self.options.iter().find(|o| o.name == name) {
                let n = opt.count();
                let mut values: Vec<String> = attached.into_iter().collect();
                if n == 0 && !values.is_empty() {
                    return usage(format!("{name} takes no value"));
                }
                let more = n - values.len();
                if i + 1 + more > args.len() {
                    return usage(format!("{name} needs {}", opt.values));
                }
                values.extend_from_slice(&args[i + 1..i + 1 + more]);
                let bad = opt.values.split_whitespace().zip(&values).find_map(|(what, v)| Some((what, v, misfit(what, v, opt.range)?)));
                if let Some((what, v, wanted)) = bad {
                    let which = if n > 1 { format!("{}, {what} being", opt.values) } else { String::new() };
                    return usage(format!("{name} needs {which}{}{wanted}, not {v:?}", if n > 1 { " " } else { "" }));
                }
                p.opts.entry(opt.name).or_default().push(values);
                i += 1 + more;
                continue;
            }
            if a.starts_with("--") {
                if let Some(hint) = self.goes_first(name) {
                    return usage(format!("{} has no option {name}; {hint}", self.name));
                }
                let hint = suggestion(name, self.options.iter().map(|o| o.name)).filter(|s| s.starts_with("--"));
                let hint = hint.map(|s| format!("; did you mean {s}?")).unwrap_or_default();
                let hint = if hint.is_empty() && self.takes.1 > 0 { " (words that start with -- go after a lone --)".into() } else { hint };
                return usage(format!("{} has no option {name}{hint}", self.name));
            }
            p.rest.push(a.clone());
            i += 1;
        }
        let (least, most) = self.takes;
        if p.rest.len() < least {
            return usage(format!("{} needs {}", self.name, self.operands));
        }
        if p.rest.len() > most {
            let extra = &p.rest[most];
            // `stop fix-42` once stopped main.
            let session = most == 0 && crate::util::check_name(extra).is_ok();
            let hint = match self.goes_first(extra) {
                Some(hint) => format!("; {hint}"),
                None if session => format!("; for a session called that: agent-desk -s {extra} {}", self.name),
                None => String::new(),
            };
            return usage(format!("{} takes {}, so not {extra:?}{hint}", self.name, if most == 0 { "nothing" } else { self.operands }));
        }
        if !self.literal || self.name == "key" {
            self.check_operands(&p.rest)?;
        }
        Ok(p)
    }

    /// Options of agent-desk itself, given after the command.
    fn goes_first(&self, option: &str) -> Option<String> {
        matches!(option, "-s" | "--session" | "--as").then(|| format!("it goes before the command: agent-desk {option} NAME {}", self.name))
    }

    /// As far as the table says what they are: one name per operand, the last for all that follow.
    /// Those with forms to choose from are read by the command.
    fn check_operands(&self, given: &[String]) -> Result<()> {
        let names: Vec<&str> = self.operands.split_whitespace().map(|n| n.trim_matches(['[', ']']).trim_end_matches("...")).collect();
        if names.contains(&"|") || matches!(self.name, "click" | "wait") {
            return Ok(());
        }
        for (i, v) in given.iter().enumerate() {
            let Some(what) = names.get(i).or(names.last()) else { break };
            if let Some(wanted) = misfit(what, v, None) {
                let which = if names.len() > 1 { format!("{}, {what} being ", self.operands) } else { format!("{what}, ") };
                return usage(format!("{} needs {which}{wanted}, not {v:?}", self.name));
            }
        }
        Ok(())
    }
}

/// Words of a line as a shell splits them: quotes and backslashes, no expansions.
pub fn split_words(line: &str) -> Result<Vec<String>> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None::<char>);
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => word.get_or_insert_default().push(c),
            (_, '\\') => {
                let next = chars.next().ok_or_else(|| anyhow!("a line can't end in \\"))?;
                if quote.is_some() && !matches!(next, '"' | '\\' | '$' | '`') {
                    word.get_or_insert_default().push('\\');
                }
                word.get_or_insert_default().push(next);
            }
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(ch);
                word.get_or_insert_default(); // '' is a word too
            }
            (None, '#') if word.is_none() => break,
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    if let Some(q) = quote {
        return Err(anyhow!("no closing {q}"));
    }
    words.extend(word);
    Ok(words)
}

/// A `_agent-desk` file for zsh: commands, their options, sessions after -s.
pub fn completions_zsh() -> String {
    let quote = |text: &str| text.replace('\'', "'\\''").replace([':', '['], " ").replace(']', "");
    let mut out = String::from(
        "#compdef agent-desk\n\
         _agent-desk() {\n  local -a commands sessions\n  local command i=2\n  \
         while [[ ${words[i]} == (-s|--session|--as) ]]; do (( i += 2 )); done\n  \
         if [[ ${words[CURRENT-1]} == (-s|--session) ]]; then\n    \
         sessions=(all ${(f)\"$(_call_program sessions agent-desk sessions 2>/dev/null | cut -d' ' -f1)\"})\n    compadd -a sessions; return\n  fi\n  \
         if (( CURRENT <= i )); then\n    commands=(\n",
    );
    for c in commands() {
        out.push_str(&format!("      '{}:{}'\n", c.name, quote(c.about)));
    }
    out.push_str("    )\n    _describe command commands; return\n  fi\n  command=${words[i]}\n  shift $(( i - 1 )) words; (( CURRENT -= i - 1 ))\n  case $command in\n");
    let verbs: Vec<String> = crate::browser::verbs().map(|v| format!("'{}:{}'", v.name, quote(v.about))).collect();
    out.push_str(&format!("    browser) if (( CURRENT == 2 )); then local -a verbs=({}); _describe verb verbs; else _files; fi ;;\n", verbs.join(" ")));
    for c in commands().filter(|c| !c.options.is_empty()) {
        let specs: Vec<String> = c
            .options
            .iter()
            .map(|o| {
                let values: String = o
                    .values
                    .split_whitespace()
                    .map(|v| format!(":{v}:{}", if matches!(v, "PATH" | "OUT" | "P") { "_files" } else { " " }))
                    .collect();
                format!("'*{}[{}]{values}'", o.name, quote(o.help))
            })
            .collect();
        let rest = if c.literal { "'*:: :_normal'" } else { "'*:: :_files'" };
        out.push_str(&format!("    {}) _arguments {} {rest} ;;\n", c.name, specs.join(" ")));
    }
    out.push_str("    *) _files ;;\n  esac\n}\ncompdef _agent-desk agent-desk\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    fn parse(line: &[&str]) -> Result<Parsed> {
        find(line[0]).unwrap().parse(&v(&line[1..]))
    }

    #[test]
    fn a_wrong_word_is_never_ignored() {
        for bad in [
            &["stop", "fix-42"][..], &["status", "--jsn"], &["shot", "--region", "1", "2", "3"], &["shot", "a.png", "b.png"], &["wait-window"],
            &["click", "--text"], &["move", "1"], &["stop", "--force"], &["status", "--json=1"], &["claim"],
        ] {
            let e = parse(bad).expect_err(&format!("{bad:?}"));
            assert!(e.downcast_ref::<Usage>().is_some(), "{bad:?}: exit 2");
        }
        let e = parse(&["stop", "fix-42"]).unwrap_err().to_string();
        assert!(e.contains("agent-desk -s fix-42 stop"), "{e}");
    }

    #[test]
    fn literal_commands_keep_what_follows() {
        let p = parse(&["run", "--timeout", "5", "kitty", "--timeout", "9", "--", "x"]).unwrap();
        assert_eq!((p.value("--timeout"), &p.rest), (Some("5"), &v(&["kitty", "--timeout", "9", "--", "x"])));
        assert_eq!(parse(&["type", "--", "--help"]).unwrap().rest, v(&["--help"]));
        assert_eq!(parse(&["type", "-x"]).unwrap().rest, v(&["-x"]));
        let c = |n| find(n).unwrap();
        assert!(c("claim").wants_help(&v(&["--help"])) && c("shot").wants_help(&v(&["a.png", "-h"])));
        assert!(!c("run").wants_help(&v(&["kitty", "--help"])) && !c("type").wants_help(&v(&["--", "--help"])));
    }

    #[test]
    fn options_repeat_attach_and_check_their_values() {
        let p = parse(&["diff", "a", "b", "--mask", "1", "2", "3", "4", "--mask", "5", "6", "7", "8", "--timeout=2"]).unwrap();
        assert_eq!(p.all::<4>("--mask").unwrap(), [[1, 2, 3, 4], [5, 6, 7, 8]]);
        assert_eq!(p.seconds("--timeout", 0.0).unwrap(), 2.0);
        for bad in ["-1", "inf", "nan", "x"] {
            assert!(parse(&["wait-idle", "--timeout", bad]).is_err(), "{bad}");
        }
    }

    #[test]
    fn values_are_checked_by_what_the_table_calls_them() {
        for (bad, says) in [
            (&["shot", "--region", "a", "0", "1", "1"][..], "X being a whole number"), (&["shot", "--region", "0", "0", "0", "1"], "W being"),
            (&["shot", "--scale", "9"], "from 0.05 to 4"), (&["compare", "a", "b", "--tolerance", "2"], "from 0 to 1"), (&["logs", "--tail", "0"], "from 1 up"),
            (&["run", "--wait-window", "", "x"], "some text"), (&["wait-window", " "], "some text"), (&["move", "1", "y"], "Y being a whole number"),
            (&["geometry", "1", "2", "3", "4", "x"], "H being"), (&["focus", "kitty"], "a whole number"), (&["key", "a", ""], "some text"),
            (&["scroll", "sideways"], "up, down, left, right"), (&["a11y", "nodes"], "apps, tree"), (&["claim", "me", "soon"], "seconds"), (&["press", ""], "some text"),
            (&["status", "-s", "x"], "before the command"), (&["status", "--session", "x"], "before the command"), (&["start", "--as", "x"], "before the command"),
        ] {
            let e = parse(bad).expect_err(&format!("{bad:?}"));
            assert!(e.is::<Usage>() && e.to_string().contains(says), "{bad:?}: {e}");
        }
        for good in [&["geometry", "1", "-5", "0", "9", "9"][..], &["scroll", "down"], &["type", ""], &["press", "7"], &["run", ""], &["claim", "me", "1.5"], &["diff", "a", "b", "--level", "0"]] {
            assert!(parse(good).is_ok(), "{good:?}: {:?}", parse(good).err());
        }
    }

    #[test]
    fn opening_a_page_is_the_browsers() {
        let said = |line: &str| unknown_command::<()>("open", &split_words(line).unwrap()).unwrap_err().to_string();
        assert!(said("https://x.test").contains("browser open URL") && said("firefox").contains("browser start") && said("gimp").contains("`run`"));
    }

    #[test]
    fn a_near_miss_gets_a_hint() {
        let hint = |t: &str| suggestion(t, commands().map(|c| c.name));
        for (typed, want) in [("screenshot", "shot"), ("wndows", "windows"), ("clck", "click"), ("Status", "status"), ("find_text", "find-text")] {
            assert_eq!(hint(typed).as_deref(), Some(want), "{typed}");
        }
        assert_eq!(hint("xyzzy"), None);
        assert!(parse(&["shot", "--windw", "3"]).unwrap_err().to_string().contains("--window"));
    }

    #[test]
    fn every_command_is_described_once() {
        let mut names: Vec<&str> = commands().map(|c| c.name).collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n);
        for c in commands() {
            assert!(!c.about.is_empty() && c.takes.0 <= c.takes.1, "{}", c.name);
            assert!(help().contains(&format!("\n  {}", c.name)));
        }
        assert!(help().lines().all(|l| l.chars().count() <= 118), "{:?}", help().lines().find(|l| l.chars().count() > 118));
        for name in OTHER_NAMES.iter().map(|(_, n)| n.split([' ', '`']).next().unwrap()) {
            assert!(find(name).is_some(), "{name}");
        }
    }

    #[test]
    fn lines_split_like_a_shell_does() {
        let w = |l: &str| split_words(l).unwrap();
        assert_eq!(w(r#"type -- 'it is' "a \"b\" $x" c\ d '' # not this"#), v(&["type", "--", "it is", r#"a "b" $x"#, "c d", ""]));
        assert_eq!(w("  # only a comment"), v(&[]));
        assert_eq!(w("a#b"), v(&["a#b"]));
        assert!(split_words("'open").is_err() && split_words("x\\").is_err());
    }
}
