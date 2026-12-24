//! The session's own clipboard, and the bridge to the host's under manual control.

use super::*;

/// From the host, and to it.
pub(super) const BRIDGE: [&str; 2] = ["clip-in", "clip-out"];

impl Desktop {
    /// Sync text between the host clipboard and the private one while the user has control.
    /// Direct Wayland-to-Wayland: the VNC clipboard depends on the host's Xwayland bridge,
    /// which doesn't serve the selection here.
    pub(super) fn set_clip_bridge(&mut self, on: bool) -> Result<()> {
        if !on {
            for i in std::mem::take(&mut self.clip_bridge) {
                self.procs.terminate(Some(i));
            }
            return Ok(());
        }
        if self.clip_bridge.iter().any(|i| self.procs.alive(Some(*i))) {
            return Ok(());
        }
        // wl-paste --watch runs this per change with the new text on stdin; copy it to the other
        // side only if it differs, so the reverse watcher's echo stops there. An image or an empty
        // clipboard arrives as no text, which would wipe the other side.
        let sync = "new=$(cat; printf x); \
            [ \"$new\" = x ] && exit 0; \
            cur=$(WAYLAND_DISPLAY=\"$DST_WD\" XDG_RUNTIME_DIR=\"$DST_RT\" wl-paste -n --type text 2>/dev/null; printf x); \
            [ \"$new\" = \"$cur\" ] && exit 0; \
            printf %s \"${new%x}\" | WAYLAND_DISPLAY=\"$DST_WD\" XDG_RUNTIME_DIR=\"$DST_RT\" $OWN wl-copy --type text/plain";
        let host = host_env();
        let private = self.env.clone();
        for (name, src, dst, delay) in [(BRIDGE[0], &host, &private, "0"), (BRIDGE[1], &private, &host, "1")] {
            let mut env = src.clone();
            env.insert("DST_WD".into(), dst.get("WAYLAND_DISPLAY").cloned().unwrap_or_default());
            env.insert("DST_RT".into(), dst.get("XDG_RUNTIME_DIR").cloned().unwrap_or_default());
            // What was copied here for the host outlives the bridge, whose process group ends when the
            // person hands back. What came from the host, a password perhaps, doesn't.
            env.insert("OWN".into(), if name == BRIDGE[1] { "setsid" } else { "" }.into());
            // The outbound watcher starts a second later, so its first event sees the synced value.
            let script = format!("sleep {delay}; exec wl-paste --type text --watch sh -c '{sync}'");
            let i = self.spawn(&strings(&["sh", "-c", &script]), &env, name)?;
            self.clip_bridge.push(i);
        }
        Ok(())
    }

    /// The private desktop's own clipboard; never bridged to the host's except under
    /// manual control. `--file` and `--out` carry anything, bytes or size.
    pub(super) fn clip(&mut self, args: &[String]) -> Result<Value> {
        let usage = "clip set TEXT | set --file PATH | get [--out PATH] | types | clear  [--type MIME]";
        // Options come before '--'; everything after it is literal text.
        let (mut words, literal) = match args.iter().position(|a| a == "--") {
            Some(i) => (args[..i].to_vec(), args[i + 1..].to_vec()),
            None => (args.to_vec(), Vec::new()),
        };
        let mut option = |name: &str| -> Result<Option<String>> {
            let Some(i) = words.iter().position(|a| a == name) else { return Ok(None) };
            let value = words.get(i + 1).cloned().ok_or_else(|| anyhow!("{name} needs a value"))?;
            words.drain(i..i + 2);
            Ok(Some(value))
        };
        let (mime, file, out) = (option("--type")?, option("--file")?, option("--out")?);
        words.extend(literal);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        match (words.as_slice(), file, out) {
            (["set"], Some(file), None) => {
                let file = PathBuf::from(file);
                // Not blocking: opening a pipe waits for its writer.
                let data = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&file).map_err(|e| anyhow!("{}: {e}", file.display()))?;
                if !data.metadata()?.is_file() {
                    bail!("{} is not a regular file", file.display());
                }
                self.clip_set(data, &mime.unwrap_or_else(|| mime_of(&file)))
            }
            (["set", text], None, None) => {
                // Through a file, not an argument: /proc shows those to every user, and 128 KB is
                // the most one can hold.
                let path = self.root.join("clip.data");
                let _ = fs::remove_file(&path);
                OpenOptions::new().create_new(true).write(true).mode(0o600).open(&path)?.write_all(text.as_bytes())?;
                let data = File::open(&path)?;
                fs::remove_file(&path)?;
                self.clip_set(data, &mime.unwrap_or_else(|| TEXT.into()))
            }
            (["get"], None, out) => {
                let mime = mime.unwrap_or_else(|| TEXT.into());
                let data = self.wl_paste(&["--no-newline", "--type", &mime])?;
                if let Some(path) = out {
                    fs::write(&path, &data).map_err(|e| anyhow!("{path}: {e}"))?;
                    return Ok(json!({"ok": true, "output": format!("{path} {} bytes {mime}\n", data.len())}));
                }
                match String::from_utf8(data) {
                    Ok(text) if text.len() < 512 * 1024 => Ok(json!({"ok": true, "output": text})),
                    Ok(_) => bail!("the clipboard holds too much to print; use `clip get --out PATH`"),
                    Err(_) => bail!("{mime} is not text; use `clip get --type {mime} --out PATH`"),
                }
            }
            (["types"], None, None) => {
                let types = self.wl_paste(&["--list-types"]).unwrap_or_default();
                Ok(json!({"ok": true, "output": String::from_utf8_lossy(&types)}))
            }
            (["clear"], None, None) => {
                self.procs.terminate(self.clip_proc);
                let _ = run_timeout(Command::new("wl-copy").arg("--clear").env_clear().envs(&self.env), Duration::from_secs(5));
                Ok(json!({"ok": true}))
            }
            _ => bail!("{usage}"),
        }
    }

    fn wl_paste(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = run_timeout(Command::new("wl-paste").args(args).env_clear().envs(&self.env), Duration::from_secs(5))?;
        if out.stdout.len() >= MOST_OUTPUT {
            bail!("the clipboard holds more than {} MB", MOST_OUTPUT >> 20);
        }
        if !out.status.success() {
            let e = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            bail!("{}", if e.is_empty() || e == "Nothing is copied" { "clipboard is empty".to_owned() } else { e });
        }
        Ok(out.stdout)
    }

    fn clip_set(&mut self, input: File, mime: &str) -> Result<Value> {
        self.procs.terminate(self.clip_proc);
        let env = self.env.clone();
        self.clip_proc = Some(self.spawn_reading(&strings(&["wl-copy", "--foreground", "--type", mime]), &env, "clip", input)?);
        let base = mime.split(';').next().unwrap_or_default();
        let deadline = monotonic() + 5.0;
        loop {
            let types = self.wl_paste(&["--list-types"]).unwrap_or_default();
            if String::from_utf8_lossy(&types).split_whitespace().any(|t| t.starts_with(base)) {
                return Ok(json!({"ok": true}));
            }
            if monotonic() > deadline || !self.procs.alive(self.clip_proc) {
                bail!("clipboard did not take it; see clip.log");
            }
            sleep(0.05);
        }
    }
}

const TEXT: &str = "text/plain;charset=utf-8";

/// The type an app expects for a file's contents, by its extension.
fn mime_of(path: &Path) -> String {
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "html" | "htm" => "text/html".into(),
        "svg" => "image/svg+xml".into(),
        "pdf" => "application/pdf".into(),
        "rtf" => "text/rtf".into(),
        _ => image::ImageFormat::from_path(path).map_or(TEXT, |f| f.to_mime_type()).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_names_its_clipboard_type() {
        for (path, mime) in [("/a/b.PNG", "image/png"), ("x.jpg", "image/jpeg"), ("x.html", "text/html"), ("notes.md", TEXT), ("Makefile", TEXT)] {
            assert_eq!(mime_of(Path::new(path)), mime);
        }
    }
}
