//! `run --throwaway`: an app that sees the real home but whose writes there land in a
//! private overlay, so it can be tried for real and leaves nothing behind. `changes PID`
//! says what it would have changed. Only the home is covered, not the rest of the disk.

use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};

use crate::util::*;

const DIR: &str = "throwaway";
const LIMIT: usize = 200;
/// Services the session's bus starts in place of the system's.
pub const SERVICES: &str = "session/dbus-1/services";
pub const DCONF: &str = "ca.desrt.dconf.service";

/// The command that runs ARGV with a throwaway home and/or no network. The overlay's
/// folder is called NAME until `named` links it to the PID.
pub fn wrap(root: &Path, name: &str, throwaway: bool, offline: bool, argv: Vec<String>) -> Result<Vec<String>> {
    if which("bwrap", None).is_none() {
        bail!("missing bwrap (sys-apps/bubblewrap)");
    }
    // grabbit's Arch and Kali apps set up a sandbox with a setuid helper, which is powerless in one.
    let program = which(&argv[0], None).unwrap_or_else(|| argv[0].clone().into());
    if fs::metadata(&program).is_ok_and(|m| m.len() < 4096) && fs::read(&program).is_ok_and(|t| String::from_utf8_lossy(&t).contains(".grabbit-run")) {
        bail!("{} runs in a grabbit environment, which can't start inside --throwaway or --offline", argv[0]);
    }
    let mut out: Vec<String> = ["bwrap", "--die-with-parent", "--dev-bind", "/", "/", "--unshare-pid", "--proc", "/proc"].map(str::to_owned).to_vec();
    // (Its own PIDs: whatever it leaves in the background ends with it.)
    if offline {
        out.push("--unshare-net".into());
    }
    if throwaway {
        let dir = root.join(DIR).join(name);
        fs::create_dir_all(dir.join("up"))?;
        fs::create_dir_all(dir.join("work"))?;
        let home = home().display().to_string();
        out.extend(["--overlay-src".into(), home.clone(), "--overlay".into()]);
        out.extend([dir.join("up").display().to_string(), dir.join("work").display().to_string(), home]);
        let dconf = root.join(SERVICES).join(DCONF);
        if dconf.exists() {
            out.extend(["--ro-bind".into(), "/dev/null".into(), dconf.display().to_string()]); // its settings go to its own home
        }
    }
    // Its own bus: what the session's starts for it (dconf, a portal) has the real home and the network.
    out.extend(["--", "dbus-run-session", "--"].map(str::to_owned));
    out.extend(argv);
    Ok(out)
}

pub fn named(root: &Path, name: &str, pid: i32) -> Result<()> {
    Ok(symlink(name, root.join(DIR).join(format!("pid-{pid}")))?)
}

/// Remove every overlay.
pub fn clear(root: &Path) {
    let dir = root.join(DIR);
    if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        if let Err(e) = remove_tree(&dir) {
            say(format!("throwaway homes left behind: {e}"));
        }
    }
}

fn opaque(dir: &Path) -> bool {
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    let mut value = [0u8; 1];
    let n = unsafe { libc::lgetxattr(path.as_ptr(), c"user.overlay.opaque".as_ptr(), value.as_mut_ptr().cast(), 1) };
    n == 1 && value[0] == b'y'
}

fn mode(path: &Path) -> Option<u32> {
    fs::symlink_metadata(path).ok().map(|m| m.mode())
}

fn same(a: &Path, b: &Path) -> bool {
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(x), Ok(y)) if x.is_symlink() && y.is_symlink() => fs::read_link(a).ok() == fs::read_link(b).ok(),
        (Ok(x), Ok(y)) => {
            x.is_file() && y.is_file() && x.len() == y.len() && x.mode() == y.mode() && same_bytes(a, b).unwrap_or(false)
        }
        _ => false,
    }
}

/// By pieces: a disk image that was only touched is copied whole.
fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut x, mut y) = (Vec::new(), Vec::new());
    loop {
        (x.clear(), y.clear());
        (&mut a).take(1 << 20).read_to_end(&mut x)?;
        (&mut b).take(1 << 20).read_to_end(&mut y)?;
        if x != y || x.is_empty() {
            return Ok(x == y);
        }
    }
}

/// What differs between UPPER and the HOME under it, as (what, path in home).
fn differences(upper: &Path, home: &Path) -> Vec<(&'static str, PathBuf)> {
    let (mut out, mut todo) = (Vec::new(), vec![PathBuf::new()]);
    while let Some(dir) = todo.pop() {
        let names = match fs::read_dir(upper.join(&dir)) {
            Ok(names) => names,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue, // the app may still be running
            Err(_) => {
                out.push(("unreadable", dir));
                continue;
            }
        };
        for entry in names.flatten() {
            let path = dir.join(entry.file_name());
            let (new, real) = (upper.join(&path), home.join(&path));
            let there = fs::symlink_metadata(&real).is_ok();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_char_device() && fs::symlink_metadata(&new).is_ok_and(|m| m.rdev() == 0) {
                if there {
                    out.push(("deleted", path));
                }
            } else if kind.is_dir() {
                if there && opaque(&new) {
                    out.push(("replaced", path.clone()));
                } else if !there {
                    out.push(("added", path.join(""))); // ends in /
                } else if mode(&new) != mode(&real) {
                    out.push(("changed the permissions of", path.join("")));
                }
                todo.push(path);
            } else if !there {
                out.push(("added", path));
            } else if !same(&new, &real) {
                out.push(("changed", path));
            }
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

pub fn changes(root: &Path, pid: &str) -> Result<String> {
    let upper = fs::canonicalize(root.join(DIR).join(format!("pid-{pid}")))
        .map_err(|_| anyhow!("{pid} was not started with `run --throwaway` in this session"))?
        .join("up");
    let all = differences(&upper, &home());
    let (cache, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|(_, p)| p.starts_with(".cache"));
    let mut out = format!("its copies are in {}\n", upper.display());
    for (what, path) in rest.iter().take(LIMIT) {
        out.push_str(&format!("{what} ~/{}\n", safe_name(&path.display().to_string())));
    }
    if rest.is_empty() {
        out.push_str("nothing changed\n");
    }
    if rest.len() > LIMIT {
        out.push_str(&format!("\u{2026} {} more\n", rest.len() - LIMIT));
    }
    if !cache.is_empty() {
        out.push_str(&format!("and {} under ~/.cache\n", cache.len()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn only_real_differences_are_listed() {
        let dir = std::env::temp_dir().join(format!("ad-throwaway-{}", std::process::id()));
        let (up, home) = (dir.join("up"), dir.join("home"));
        for d in [up.join("a"), up.join("new"), home.join("a")] {
            fs::create_dir_all(d).unwrap();
        }
        for (path, text) in [("up/a/same", "x"), ("home/a/same", "x"), ("up/a/other", "y"), ("home/a/other", "x"), ("up/new/f", "")] {
            fs::write(dir.join(path), text).unwrap();
        }
        fs::create_dir_all(up.join("shut")).unwrap();
        fs::set_permissions(up.join("shut"), fs::Permissions::from_mode(0)).unwrap();
        fs::set_permissions(up.join("a"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(home.join("a"), fs::Permissions::from_mode(0o755)).unwrap();
        let got: Vec<String> = differences(&up, &home).iter().map(|(w, p)| format!("{w} {}", p.display())).collect();
        fs::set_permissions(up.join("shut"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(!wrap(&dir, "x", false, true, vec!["true".into()]).is_ok_and(|w| !w.contains(&"dbus-run-session".to_owned())), "offline has a bus of its own");
        assert_eq!(got, ["changed the permissions of a/", "changed a/other", "added new/", "added new/f", "added shut/", "unreadable shut"]);
    }
}
