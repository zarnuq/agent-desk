//! `browser start --signed-in`: a profile with a copy of the user's sign-ins, for work on their
//! accounts. Their own can't be used: it opens only once, and they have it open.

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Result};

use super::engine::is_chromium;
use crate::cli::usage;
use crate::util::*;

/// The names each starts by, and where it keeps its profiles below HOME.
const BROWSERS: [(&[&str], &[&str]); 3] = [
    (&["zen-browser", "zen", "zen-bin"], &[".zen", ".config/zen"]),
    (&["firefox", "firefox-bin", "firefox-esr"], &[".mozilla/firefox", ".config/mozilla/firefox"]),
    (&["librewolf"], &[".librewolf", ".config/librewolf/librewolf"]),
];
/// What keeps a person signed in. Not here: logins.json and key4.db (saved passwords), cert9.db
/// (client certificates), autofill-profiles.json (cards), signedInUser.json (Sync, which has them all).
const DATABASES: [&str; 5] = ["cookies.sqlite", "webappsstore.sqlite", "permissions.sqlite", "storage.sqlite", "storage/ls-archive.sqlite"];
/// Sites keep downloads and caches of many megabytes in their storage, but no sign-in.
const MOST: u64 = 4 << 20;

/// The browser whose sign-ins to take, BINARY or else the one used last, and its profile.
pub fn own(home: &Path, binary: Option<&str>) -> Result<(String, PathBuf)> {
    if binary.is_some_and(is_chromium) {
        return usage("--signed-in works with Zen, Firefox and LibreWolf: Chromium's sign-ins are locked with the keyring, which stays out of reach here");
    }
    let name = binary.map(|b| b.rsplit('/').next().unwrap_or(b));
    let mut found: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for (names, dirs) in BROWSERS.iter().filter(|(names, _)| name.is_none_or(|n| names.contains(&n))) {
        let command = binary.map(str::to_owned).or_else(|| names.iter().find(|n| which(n, None).is_some()).map(|n| n.to_string()));
        let Some(command) = command else { continue };
        for dir in *dirs {
            let dir = home.join(dir);
            found.extend(profile_in(&dir).and_then(|p| Some((used(&p)?, command.clone(), p))));
        }
    }
    match found.into_iter().max() {
        Some((_, command, profile)) => Ok((command, profile)),
        None => bail!("no {} profile with sign-ins was found", name.unwrap_or("Zen, Firefox or LibreWolf")),
    }
}

/// When its cookies last changed.
fn used(profile: &Path) -> Option<SystemTime> {
    let changed = |name: &str| fs::metadata(profile.join(name)).and_then(|m| m.modified()).ok();
    changed("cookies.sqlite").max(changed("cookies.sqlite-wal"))
}

/// The profile it opens by itself: the installation's, else the one used last.
fn profile_in(dir: &Path) -> Option<PathBuf> {
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap_or_default();
    let values = |text: &str, key: &str| -> Vec<PathBuf> {
        text.lines().filter_map(|l| l.strip_prefix(key)).filter(|v| *v != "1").map(|v| dir.join(v.trim())).filter(|p| used(p).is_some()).collect()
    };
    let last = |all: Vec<PathBuf>| all.into_iter().max_by_key(|p| used(p));
    last(values(&read("installs.ini"), "Default=")).or_else(|| last(values(&read("profiles.ini"), "Path=")))
}

/// Bring the sign-ins of FROM into TO, a profile of agent-desk's, in place of those it had.
pub fn copy(from: &Path, to: &Path) -> Result<()> {
    let sites = Path::new("storage/default");
    if to.join(sites).exists() {
        remove_tree(&to.join(sites))?;
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(to.join(sites))?;
    for name in DATABASES {
        copy_database(&from.join(name), &to.join(name))?;
    }
    if fs::copy(from.join("containers.json"), to.join("containers.json")).is_err() {
        let _ = fs::remove_file(to.join("containers.json"));
    }
    copy_sites(&from.join(sites), &to.join(sites));
    Ok(())
}

/// A database and what is not written into it yet. Its browser is running: again, if it wrote meanwhile.
fn copy_database(from: &Path, to: &Path) -> Result<()> {
    let with = |p: &Path, end: &str| PathBuf::from(format!("{}{end}", p.display()));
    let stamp = || ["", "-wal"].map(|end| fs::metadata(with(from, end)).and_then(|m| Ok((m.len(), m.modified()?))).ok());
    for end in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(with(to, end));
    }
    for _ in 0..20 {
        let before = stamp();
        for (end, there) in ["", "-wal"].iter().zip(&before) {
            if there.is_some() {
                fs::copy(with(from, end), with(to, end))?;
            } else {
                let _ = fs::remove_file(with(to, end));
            }
        }
        if stamp() == before {
            return Ok(());
        }
        sleep(0.05);
    }
    bail!("{} never held still to be copied; try again", from.display())
}

/// What sites keep: no caches, nothing of extensions (a password manager is one). A file that goes away
/// or can't be read costs that site's sign-in, not the start.
fn copy_sites(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).into_iter().flatten().flatten() {
        let (name, Ok(kind)) = (entry.file_name(), entry.file_type()) else { continue };
        let target = to.join(&name);
        if kind.is_dir() && name != "cache" && !name.to_string_lossy().starts_with("moz-extension") {
            if fs::DirBuilder::new().mode(0o700).create(&target).is_ok() {
                copy_sites(&entry.path(), &target);
            }
        } else if kind.is_file() && entry.metadata().is_ok_and(|m| m.len() <= MOST) {
            let _ = fs::copy(entry.path(), target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_ins_come_along_and_passwords_do_not() {
        let tmp = PathBuf::from(format!("/tmp/agent-desk-signed-in-{}", std::process::id()));
        let put = |path: &str, text: &str| {
            let path = tmp.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let theirs = "home/.mozilla/firefox/b.default-release";
        put("home/.mozilla/firefox/installs.ini", "[4F96]\nDefault=b.default-release\nLocked=1\n");
        put("home/.mozilla/firefox/profiles.ini", "[Profile0]\nPath=a.default\nDefault=1\n\n[Profile1]\nPath=b.default-release\n");
        for name in ["cookies.sqlite", "cookies.sqlite-wal", "storage.sqlite", "containers.json", "logins.json", "key4.db", "cert9.db", "signedInUser.json", "places.sqlite",
            "storage/default/https+++x.test/ls/data.sqlite", "storage/default/https+++x.test/cache/morgue/1", "storage/default/moz-extension+++1/idb/vault.sqlite"] {
            put(&format!("{theirs}/{name}"), name);
        }
        put(&format!("{theirs}/storage/default/https+++x.test/idb/big"), &"x".repeat(MOST as usize + 1));
        put("home/.mozilla/firefox/a.default/cookies.sqlite", "newer, but not what Firefox opens");
        let (_, profile) = own(&tmp.join("home"), Some("/usr/bin/firefox")).unwrap();
        assert_eq!(profile, tmp.join(theirs));
        // What an earlier copy left is replaced.
        put("ours/cookies.sqlite-shm", "old");
        put("ours/webappsstore.sqlite", "old");
        put("ours/storage/default/https+++old.test/ls/data.sqlite", "old");
        put("ours/user.js", "kept");
        copy(&profile, &tmp.join("ours")).unwrap();
        let out = std::process::Command::new("find").args([".", "-type", "f"]).current_dir(tmp.join("ours")).output().unwrap();
        let mut got: Vec<String> = String::from_utf8(out.stdout).unwrap().lines().map(str::to_owned).collect();
        got.sort();
        assert_eq!(got, ["./containers.json", "./cookies.sqlite", "./cookies.sqlite-wal", "./storage.sqlite", "./storage/default/https+++x.test/ls/data.sqlite", "./user.js"]);
        assert!(own(&tmp.join("home"), Some("librewolf")).unwrap_err().to_string().contains("no librewolf profile"));
        assert!(own(&tmp.join("home"), Some("chromium")).unwrap_err().to_string().contains("keyring"));
        remove_tree(&tmp).unwrap();
    }
}
