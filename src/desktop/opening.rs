//! What an app opens elsewhere (a link, a file) is written to opened.log and goes no further: the
//! person's browser, Obsidian and the rest would start here on their real profiles.
//!
//! Apps ask in two ways. Qt, Electron and scripts run `xdg-open`, and find a shim first in PATH.
//! GTK apps look up the default app for the type themselves, and an app from a grabbit
//! environment gets a PATH of its own. For those, one that logs is the default for every type, in
//! a list that only counts where XDG_CURRENT_DESKTOP names agent-desk. The entry and what it runs
//! are in the person's data directory, the one place such an environment also looks.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;

use super::*;

const ENTRY: &str = "agent-desk-opened.desktop";

pub(super) fn shim_dir() -> PathBuf {
    state_dir().join("bin")
}

fn data_home() -> PathBuf {
    env_dir("XDG_DATA_HOME", ".local/share")
}

/// What marks an app as one of a session's, besides the shim in PATH. Python and git ask BROWSER first.
pub(super) fn opener_env() -> [(&'static str, String); 2] {
    [("XDG_CURRENT_DESKTOP", "agent-desk:river".into()), ("BROWSER", shim_dir().join("xdg-open").display().to_string())]
}

/// Logs what it is given, one line each: a link without its sign-in, query and fragment, which can
/// hold secrets, and nothing that would start a line of its own.
const LOGGER: &str = r##"#!/bin/sh
for a; do
  case $a in
    data:*) a=data: ;;
    mailto:*) a=${a%%\?*} ;;
    *://*)
      a=${a%%[?#]*}
      rest=${a#*://}
      host=${rest%%/*}
      a=${a%%://*}://${host##*@}${rest#"$host"} ;;
  esac
  printf '%s\t%s\n' "$(date -Is)" "$(printf %s "$a" | tr '\000-\037\177' ' ')" >> "${AGENT_DESK_RUNTIME:?}/opened.log"
done
"##;

/// Every type and link scheme an app here could look up.
fn known_types() -> BTreeSet<String> {
    let mut types: BTreeSet<String> = ["http", "https", "mailto", "ftp", "tel", "about", "unknown"].map(|s| format!("x-scheme-handler/{s}")).into();
    let system = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let read = |path: PathBuf| fs::read_to_string(path).unwrap_or_default();
    for dir in std::iter::once(data_home()).chain(system.split(':').map(PathBuf::from)) {
        types.extend(read(dir.join("mime/types")).lines().map(str::to_owned));
        for list in ["mimeapps.list", "mimeinfo.cache"] {
            types.extend(types_of(&read(dir.join("applications").join(list))));
        }
    }
    types.extend(types_of(&read(env_dir("XDG_CONFIG_HOME", ".config").join("mimeapps.list"))));
    types
}

/// The types in a list of `TYPE=app.desktop;` lines.
fn types_of(list: &str) -> impl Iterator<Item = String> + '_ {
    list.lines().filter_map(|l| l.split_once('=')).map(|(kind, _)| kind.trim().to_owned()).filter(|kind| kind.contains('/'))
}

/// Write only what differs: other sessions' apps may be reading it.
fn put(path: &Path, text: &str) -> Result<()> {
    if fs::read_to_string(path).is_ok_and(|now| now == text) {
        return Ok(());
    }
    fs::create_dir_all(path.parent().unwrap_or(path))?;
    let new = path.with_extension(format!("new-{}", std::process::id()));
    fs::write(&new, text)?;
    fs::rename(new, path).map_err(|e| anyhow!("{}: {e}", path.display()))
}

/// Put it all in place; returns the shim. That one lives in state: $XDG_RUNTIME_DIR is mounted
/// noexec.
pub(super) fn install() -> Result<PathBuf> {
    let (shim, opened) = (shim_dir().join("xdg-open"), data_home().join("agent-desk/opened"));
    for script in [&shim, &opened] {
        put(script, LOGGER)?;
        fs::set_permissions(script, fs::Permissions::from_mode(0o700))?;
    }
    // No quotes unless it needs them, as xdg-open can't read them. No MimeType, or file managers
    // outside would offer it.
    let exec = opened.display().to_string();
    let exec = if exec.contains(|c: char| c.is_whitespace()) { format!("\"{exec}\"") } else { exec };
    let entry = format!("[Desktop Entry]\nType=Application\nName=agent-desk: only log it\nExec={exec} %U\nNoDisplay=true\n");
    put(&data_home().join("applications").join(ENTRY), &entry)?;
    let list: String = known_types().iter().map(|t| format!("{t}={ENTRY}\n")).collect();
    let note = "# Written by agent-desk, for apps on agent desktops only: what they open is logged, not opened.\n";
    put(&env_dir("XDG_CONFIG_HOME", ".config").join("agent-desk-mimeapps.list"), &format!("{note}[Default Applications]\n{list}"))?;
    Ok(shim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opened_links_are_logged_without_their_secrets() {
        let dir = std::env::temp_dir().join(format!("ad-opened-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let links = ["https://me:pw@x.test/a@b?token=1#frag", "/tmp/what?.png", "mailto:a@x.test?body=secret", "https://x.test#t", "data:text/html,secret", "/tmp/a\nforged"];
        assert!(Command::new("sh").args(["-c", LOGGER, "opened"]).args(links).env("AGENT_DESK_RUNTIME", &dir).status().unwrap().success());
        let log = fs::read_to_string(dir.join("opened.log")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let said: Vec<&str> = log.lines().map(|l| l.split_once('\t').unwrap().1).collect();
        assert_eq!(said, ["https://x.test/a@b", "/tmp/what?.png", "mailto:a@x.test", "https://x.test", "data:", "/tmp/a forged"]);
    }

    #[test]
    fn every_type_that_has_an_app_is_covered() {
        let list = "[Default Applications]\ntext/html=zen.desktop\nx-scheme-handler/obsidian=o.desktop;\n# a=b\nDefault=x\n";
        assert_eq!(types_of(list).collect::<Vec<_>>(), ["text/html", "x-scheme-handler/obsidian"]);
        assert!(known_types().contains("x-scheme-handler/https"));
    }
}
