//! The installed applications for the runner's Apps menu: every visible
//! `.desktop` entry in the XDG data dirs, as a name and a shell command.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct DesktopApp {
    pub name: String,
    /// For `sh -c`: Exec with its field codes removed (`kitty -e …` when Terminal=true).
    pub command: String,
    pub comment: String,
    /// The Icon= value: a theme icon name or an absolute path.
    pub icon: String,
}

/// `$XDG_DATA_HOME/applications` first, then each of `$XDG_DATA_DIRS`: the
/// first file with a given desktop id wins, as in every launcher.
fn dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
    let data_dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::iter::once(data_home).chain(data_dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from)).map(|d| d.join("applications")).collect()
}

pub fn load() -> Vec<DesktopApp> {
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for dir in dirs() {
        let mut files = Vec::new();
        collect(&dir, &dir, &mut files);
        for (id, path) in files {
            if !seen.insert(id) {
                continue; // shadowed by an earlier dir (a user override, or a hide)
            }
            if let Some(app) = fs::read_to_string(&path).ok().and_then(|t| parse(&t)) {
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps.dedup_by(|a, b| a.name == b.name && a.command == b.command);
    apps
}

/// (desktop id, path) for every .desktop under `dir`; subdirectory names join
/// the id with '-' (`kde4/foo.desktop` is `kde4-foo.desktop`).
fn collect(base: &PathBuf, dir: &PathBuf, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        if path.is_dir() {
            collect(base, &path, out);
        } else if path.extension().is_some_and(|x| x == "desktop") {
            let id = path.strip_prefix(base).unwrap_or(&path).to_string_lossy().replace('/', "-");
            out.push((id, path));
        }
    }
}

/// The [Desktop Entry] group of one file, or None for anything a launcher
/// wouldn't list (not an Application, NoDisplay, Hidden, no Exec).
pub fn parse(text: &str) -> Option<DesktopApp> {
    let (mut name, mut exec, mut comment, mut icon) = (None, None, String::new(), String::new());
    let (mut terminal, mut in_entry) = (false, false);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            if in_entry {
                break; // actions and other groups come after
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        match key.trim() {
            "Type" if value != "Application" => return None,
            "NoDisplay" | "Hidden" if value == "true" => return None,
            "Name" => name = Some(value.to_owned()),
            "Exec" => exec = Some(value.to_owned()),
            "Comment" => comment = value.to_owned(),
            "Icon" => icon = value.to_owned(),
            "Terminal" => terminal = value == "true",
            _ => {}
        }
    }
    let command = strip_field_codes(&exec?);
    if command.is_empty() {
        return None;
    }
    Some(DesktopApp {
        name: name.filter(|n| !n.is_empty())?,
        command: if terminal { format!("kitty -e {command}") } else { command },
        comment,
        icon,
    })
}

/// Exec with no files to open: `%f %F %u %U %i %c %k` and the deprecated codes
/// dropped, `%%` kept as `%`.
fn strip_field_codes(exec: &str) -> String {
    let mut out = String::new();
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('%') => out.push('%'),
                Some(_) | None => {} // a field code: nothing to pass
            }
        } else {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Case-insensitive match on the name, then on the command.
pub fn matches(app: &DesktopApp, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || app.name.to_lowercase().contains(&q) || app.command.to_lowercase().contains(&q)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_entry_group_only() {
        let app = parse(
            "[Desktop Entry]\nType=Application\nName=Firefox\nName[de]=Feuerfuchs\nComment=Browse\nExec=firefox %u\n\
             [Desktop Action new]\nName=New Window\nExec=firefox --new-window %u\n",
        )
        .unwrap();
        assert_eq!(app, DesktopApp { name: "Firefox".into(), command: "firefox".into(), comment: "Browse".into(), icon: String::new() });
    }

    #[test]
    fn skips_what_launchers_hide() {
        assert!(parse("[Desktop Entry]\nType=Application\nName=X\nExec=x\nNoDisplay=true\n").is_none());
        assert!(parse("[Desktop Entry]\nType=Link\nName=X\nURL=https://x\n").is_none());
        assert!(parse("[Desktop Entry]\nType=Application\nName=X\nHidden=true\nExec=x\n").is_none());
        assert!(parse("[Desktop Entry]\nType=Application\nName=X\n").is_none());
    }

    #[test]
    fn terminal_apps_and_field_codes() {
        let app = parse("[Desktop Entry]\nName=htop\nExec=htop %F\nTerminal=true\n").unwrap();
        assert_eq!(app.command, "kitty -e htop");
        assert_eq!(strip_field_codes("sh -c 'echo 100%%' %U"), "sh -c 'echo 100%'");
    }

    #[test]
    fn filter() {
        let app = DesktopApp { name: "GNU Image Manipulation".into(), command: "gimp-2.10".into(), comment: String::new(), icon: String::new() };
        assert!(matches(&app, "gimp") && matches(&app, "image") && matches(&app, "") && !matches(&app, "krita"));
    }
}
