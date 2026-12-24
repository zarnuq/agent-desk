//! The JavaScript the verbs run in the page, from js/: one function body each, some with
//! shared helpers in front.

macro_rules! script {
    ($($name:literal),+) => { concat!($(include_str!(concat!("js/", $name, ".js"))),+) };
}

/// Where the recorder keeps what it saw, in the page's sessionStorage (names shared with hook.js).
pub const CONSOLE_KEY: &str = "__agent_desk_console";
pub const NET_KEY: &str = "__agent_desk_net";

pub const DEEP: &str = script!("deep");
pub const SNAPSHOT: &str = script!("deep", "names", "snapshot");
pub const A11Y: &str = script!("deep", "names", "a11y");
pub const FOCUS: &str = script!("deep", "names", "focus");
pub const TEXT: &str = script!("deep", "text");
pub const LINKS: &str = script!("deep", "links");
pub const CHECK: &str = concat!("return (async () => {", include_str!("js/check.js"), "})()");
pub const HOOK: &str = script!("hook");
pub const RECORDED: &str = script!("recorded");
pub const SHOW: &str = script!("deep", "show");
pub const SEEN: &str = script!("deep", "names", "seen");
pub const OVERFLOW: &str = script!("deep", "overflow");
pub const READ_VALUE: &str = script!("deep", "read_value");
pub const CHOOSE: &str = script!("deep", "choose");
pub const SET_VALUE: &str = script!("deep", "set_value");
pub const TABLES: &str = script!("deep", "names", "tables");
pub const PERF: &str = script!("perf");
pub const COVER: &str = script!("deep", "names", "cover");
pub const SCROLL: &str = script!("deep", "scrollers", "scroll");
pub const SCROLL_TO: &str = script!("deep", "scrollers", "scroll_to");
pub const CHECKED: &str = script!("deep", "checked");
pub const HTML5_DRAG: &str = script!("html5_drag");
pub const FOCUSED: &str = script!("deep", "names", "focused");
/// The name of the button that Enter in control N presses.
pub const SUBMITS: &str = concat!(script!("deep", "names"), "const e = byRef(arguments[0]), b = e && submitOf(e); return b ? nameOf(b) : null;");

/// The content script of the recorder extension: hook.js before the page's own scripts.
pub const RECORDER: &str = concat!(
    "(() => {\nif (window.__agentDeskEarly) return;\nObject.defineProperty(window, '__agentDeskEarly', {value: true});\n(() => {\n",
    include_str!("js/hook.js"),
    "\n})();\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recorder_uses_the_same_names() {
        for key in [CONSOLE_KEY, NET_KEY] {
            assert!(HOOK.contains(&format!("'{key}'")));
        }
    }

    /// Each is a function body; node, where there is one, says whether it compiles.
    #[test]
    fn page_scripts_parse() {
        let all = serde_json::json!({
            "SNAPSHOT": SNAPSHOT, "A11Y": A11Y, "FOCUS": FOCUS, "TEXT": TEXT, "LINKS": LINKS, "CHECK": CHECK, "HOOK": HOOK, "OVERFLOW": OVERFLOW,
            "READ_VALUE": READ_VALUE, "CHOOSE": CHOOSE, "SET_VALUE": SET_VALUE, "TABLES": TABLES, "PERF": PERF, "COVER": COVER, "SCROLL": SCROLL,
            "SCROLL_TO": SCROLL_TO, "CHECKED": CHECKED, "HTML5_DRAG": HTML5_DRAG, "FOCUSED": FOCUSED, "SUBMITS": SUBMITS, "RECORDER": RECORDER,
            "RECORDED": RECORDED, "SHOW": SHOW, "SEEN": SEEN,
        });
        let check = "const b = JSON.parse(process.argv[1]); for (const k in b) try { new Function(b[k]) } catch (e) { console.log(k + ': ' + e) }";
        match std::process::Command::new("node").args(["-e", check, &all.to_string()]).output() {
            Ok(out) => assert_eq!(String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr), ""),
            Err(_) => eprintln!("skipped: no node"),
        }
    }
}
