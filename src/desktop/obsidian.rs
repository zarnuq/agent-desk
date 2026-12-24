//! The private Obsidian: the real vault with a config folder of its own.

use std::os::unix::process::CommandExt;

use super::*;

/// Private Obsidian opens the real vault (files 1:1) with its own config folder,
/// a per-device override, so the host app's workspace and plugin builds are
/// never touched.
/// The vault the private Obsidian opens: `$AGENT_DESK_VAULT`, else the one the
/// host Obsidian has open (its obsidian.json), else its most recent, else ~/notes.
pub(super) fn notes() -> PathBuf {
    if let Some(v) = std::env::var("AGENT_DESK_VAULT").ok().filter(|v| !v.is_empty()) {
        return expand_user(&v);
    }
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    vault_from(&read_json(&config.join("obsidian/obsidian.json")).unwrap_or_default()).unwrap_or_else(|| home().join("notes"))
}

/// The open vault in an obsidian.json, else the most recently opened one.
pub(super) fn vault_from(config: &Value) -> Option<PathBuf> {
    let vaults = config["vaults"].as_object()?;
    let path = |v: &Value| v["path"].as_str().map(PathBuf::from);
    vaults
        .values()
        .find(|v| v["open"].as_bool() == Some(true))
        .and_then(path)
        .or_else(|| vaults.values().max_by_key(|v| v["ts"].as_i64().unwrap_or(0)).and_then(path))
}
/// Per session: two Obsidians on one config folder would overwrite each other's
/// workspace and plugin build, so a comparison would compare one build with itself.
pub(super) fn agent_config(root: &Path) -> String {
    match session_of(root).as_str() {
        MAIN => ".obsidian-agent".into(),
        name => format!(".obsidian-agent-{name}"),
    }
}

/// Copy a folder over another, what symlinks point to as files, without workspace*.json and sync
/// conflicts.
pub(super) fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).map_err(|e| anyhow!("{}: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| anyhow!("{}: {e}", src.display()))?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if (name.starts_with("workspace") && name.ends_with(".json")) || name.contains(".sync-conflict-") {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        unlink(&to)?;
        match fs::metadata(&from) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {} // a link to a plugin build that is gone
            Ok(m) if m.is_dir() => copy_tree(&from, &to)?,
            _ => _ = fs::copy(&from, &to).map_err(|e| anyhow!("{}: {e}", from.display()))?,
        }
    }
    Ok(())
}

/// Remove a link, never what it points to. Copying through one into a plugin's own source would
/// empty the file being copied.
fn unlink(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
        fs::remove_file(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// The plugin `obsidian`/`obsidian-reload` install: `--plugin-dir PATH` must be a
/// plugin build (an explicit path that isn't one is an error, not a silent launch
/// without it); with no argument, the last one installed, else none.
pub(super) fn plugin_dir(args: &[String], command: &str, state: &Path) -> Result<Option<PathBuf>> {
    if args.is_empty() {
        let last = read_json(&state.join("plugin-build.json")).ok().map(|b| PathBuf::from(get_str(&b, "source")));
        return Ok(last.filter(|d| d.join("main.js").is_file() && d.join("manifest.json").is_file()));
    }
    if args.len() != 2 || args[0] != "--plugin-dir" {
        bail!("{command} accepts --plugin-dir PATH");
    }
    let dir = std::path::absolute(expand_user(&args[1]))?;
    for name in ["manifest.json", "main.js"] {
        if !dir.join(name).is_file() {
            bail!("{} has no {name}: not a built Obsidian plugin", dir.display());
        }
    }
    Ok(Some(dir))
}

/// Copy a plugin build into the agent's vault config and enable it; returns what
/// plugin-build.json records. styles.css is optional (many plugins have none).
pub(super) fn install_plugin(plugin: &Path, config: &Path, state: &Path, notes: &Path) -> Result<Value> {
    let manifest = read_json(&plugin.join("manifest.json"))?;
    let plugin_id = get_str(&manifest, "id").to_owned();
    if plugin_id.is_empty() || !plugin_id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        bail!("invalid plugin id {plugin_id:?} in {}", plugin.join("manifest.json").display());
    }
    let target = config.join("plugins").join(&plugin_id);
    unlink(&target)?;
    fs::create_dir_all(&target)?;
    let mut hashes = serde_json::Map::new();
    for name in ["main.js", "manifest.json", "styles.css"] {
        match fs::read(plugin.join(name)) {
            Ok(data) => {
                unlink(&target.join(name))?;
                fs::write(target.join(name), &data)?;
                hashes.insert(name.into(), hex(&Sha256::digest(&data)).into());
            }
            Err(e) if name == "styles.css" && e.kind() == std::io::ErrorKind::NotFound => {
                let _ = fs::remove_file(target.join(name)); // not a stale copy of an old build
            }
            Err(e) => return Err(anyhow!("{}: {e}", plugin.join(name).display())),
        }
    }
    let enabled = config.join("community-plugins.json");
    let mut entries: Vec<Value> =
        if enabled.exists() { read_json(&enabled)?.as_array().cloned().unwrap_or_default() } else { Vec::new() };
    if !entries.iter().any(|e| e.as_str() == Some(&plugin_id)) {
        entries.push(plugin_id.clone().into());
    }
    let mut seen = Vec::new();
    entries.retain(|e| if seen.contains(e) { false } else { seen.push(e.clone()); true });
    write_json(&enabled, &Value::Array(entries))?;
    let build = json!({"source": plugin.display().to_string(), "id": plugin_id, "version": manifest["version"],
                       "vault": notes.display().to_string(), "config": config.file_name().map(|n| n.to_string_lossy().into_owned()), "sha256": hashes});
    write_json(&state.join("plugin-build.json"), &build)?;
    Ok(build)
}

impl Desktop {
    pub(super) fn owned_obsidian(&mut self) -> Vec<i32> {
        self.procs.iter_mut().filter(|p| p.obsidian).filter_map(|p| p.alive().then(|| p.pid())).collect()
    }

    /// The private Obsidian, ready to be asked.
    pub(super) fn loaded_obsidian(&mut self) -> Result<Vec<i32>> {
        let owners = self.owned_obsidian();
        if owners.is_empty() {
            bail!("no private Obsidian is running; start it with `agent-desk obsidian`");
        }
        if owners.iter().any(|pid| preparing(i64::from(*pid))) {
            bail!("the private Obsidian doesn't answer its CLI yet: it is being prepared");
        }
        Ok(owners)
    }

    /// Where the client asks it. Asking from here would hold up every other request, a pause
    /// included, for as long as a plugin takes.
    fn obsidian_at(&self, owners: Vec<i32>) -> Value {
        json!({"runtime": self.env.get("XDG_RUNTIME_DIR"), "vault": notes().display().to_string(), "owners": owners})
    }

    pub(super) fn obsidian_cli(&mut self, args: &[String]) -> Result<Value> {
        match args.first() {
            None => bail!("obsidian-cli requires a command"),
            Some(a) if a.starts_with("vault=") => bail!("the private Obsidian has one vault, {}: leave vault= out", notes().display()),
            Some(_) => {}
        }
        let owners = self.loaded_obsidian()?;
        Ok(json!({"ok": true, "ask": self.obsidian_at(owners)}))
    }

    /// The command that opens the vault: Obsidian itself if one runs already, else `prepare`.
    pub(super) fn obsidian_command(&mut self, args: &[String]) -> Result<Vec<String>> {
        let state = session_state(&self.root);
        let plugin = plugin_dir(args, "obsidian", &state)?;
        let notes = notes();
        if !notes.is_dir() {
            bail!("no vault at {}; `start` the desktop with AGENT_DESK_VAULT set to yours", notes.display());
        }
        private_dir(&state)?;
        if self.owned_obsidian().is_empty() {
            let plugin = plugin.unwrap_or_default();
            let paths = [&self.root, &state, &notes, &plugin].map(|p| p.display().to_string());
            return Ok(["/proc/self/exe".to_owned(), PREPARE.to_owned()].into_iter().chain(paths).collect());
        }
        // Handing the vault to a scratch Obsidian would open it without the override.
        self.loaded_obsidian()?;
        if let Some(plugin) = &plugin {
            install_plugin(plugin, &notes.join(agent_config(&self.root)), &state, &notes)?;
        }
        Ok(obsidian_args(&state.join("obsidian"), &notes, true))
    }

    pub(super) fn reload_plugin(&mut self, args: &[String]) -> Result<Value> {
        // The edit-build-test loop without a restart: copy the build again and
        // turn the plugin off and on in the running private Obsidian.
        let owners = self.loaded_obsidian()?;
        let plugin =
            plugin_dir(args, "obsidian-reload", &session_state(&self.root))?.ok_or_else(|| anyhow!("no plugin to reload; pass --plugin-dir PATH"))?;
        let build = install_plugin(&plugin, &notes().join(agent_config(&self.root)), &session_state(&self.root), &notes())?;
        Ok(json!({"ok": true, "id": build["id"], "ask": self.obsidian_at(owners)}))
    }
}

/// `obsidian-cli ARGS` and `obsidian-reload`, once the supervisor has allowed them with REPLY.
pub fn ask_allowed(reply: &Value, args: &[String]) -> Result<String> {
    let at = &reply["ask"];
    if at.is_null() {
        return Ok(get_str(reply, "output").to_owned()); // a supervisor from before an update did it itself
    }
    let owners: Vec<i32> = at["owners"].as_array().into_iter().flatten().filter_map(|p| p.as_i64().map(|p| p as i32)).collect();
    let ask = |args: &[String]| ask_obsidian(Path::new(get_str(at, "runtime")), args, Path::new(get_str(at, "vault")), &owners);
    let Some(id) = reply["id"].as_str() else { return ask(args) };
    let code = format!(
        "(async () => {{ const p = app.plugins; await p.disablePlugin({id:?}); await p.loadManifests(); await p.enablePlugin({id:?}); \
         return p.plugins[{id:?}] ? 'loaded ' + p.plugins[{id:?}].manifest.version : 'not loaded'; }})()"
    );
    let output = ask(&["eval".into(), format!("code={code}")])?;
    if !output.contains("loaded ") || output.contains("not loaded") {
        bail!("{id} did not load after the reload: {}", output.trim());
    }
    Ok(format!("reloaded {id}: {}\n", output.trim().trim_start_matches("=> ")))
}

/// What `obsidian` starts as: bring the profile, the vault's own config folder and the plugin up to
/// date, then become Obsidian. In a process of its own, since the scratch launches take seconds and
/// nothing else, a pause included, would be answered meanwhile.
pub const PREPARE: &str = "_obsidian";

/// Is this process still at it? Its command line is empty for a moment after it starts.
pub fn preparing(pid: i64) -> bool {
    fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.is_empty() || c.split(|b| *b == 0).nth(1) == Some(PREPARE.as_bytes()))
}

pub fn prepare(argv: &[String]) -> Result<()> {
    let [_, root, state, notes, plugin] = argv else { bail!("this command is agent-desk's own") };
    let (root, state, notes) = (Path::new(root), Path::new(state), Path::new(notes));
    let scratch = state.join("vault"); // only to bootstrap the profile
    fs::create_dir_all(scratch.join(".obsidian"))?;
    let profile = state.join("obsidian");
    fs::create_dir_all(&profile)?;
    let profile_config = profile.join("obsidian.json");
    let mut settings = if profile_config.exists() { read_json(&profile_config)? } else { json!({}) };
    if !settings.is_object() {
        settings = json!({});
    }
    if let Some(vaults) = settings.as_object_mut().unwrap().entry("vaults").or_insert_with(|| json!({})).as_object_mut() {
        for vault in [scratch.as_path(), notes] {
            vaults.entry(vault_id(vault)).or_insert_with(|| json!({"path": vault.display().to_string(), "ts": (epoch() * 1000.0) as i64}));
        }
    }
    settings["cli"] = true.into();
    settings["updateDisabled"] = true.into();
    write_json(&profile_config, &settings)?;
    // The real settings, theme, snippets, hotkeys and plugins as they are now; workspace stays the
    // agent's own. Symlinked dev plugins are copied so their data.json writes stay here.
    let (real, config) = (notes.join(".obsidian"), notes.join(agent_config(root)));
    fs::create_dir_all(&config)?;
    if real.is_dir() {
        copy_tree(&real, &config)?;
    }
    if !plugin.is_empty() {
        install_plugin(Path::new(plugin), &config, state, notes)?;
    }
    override_config(&profile, &scratch, &vault_id(notes), &agent_config(root))?;
    let args = obsidian_args(&profile, notes, true);
    Err(Command::new(&args[0]).args(&args[1..]).exec().into())
}

/// What the profile's obsidian.json calls a vault.
fn vault_id(vault: &Path) -> String {
    hex(&Sha256::digest(vault.display().to_string().as_bytes()))[..16].to_owned()
}

/// Not SHOWN: without a window. river 0.5.2 crashes when one closes before it was drawn
/// (patches/river), and on a busy machine the scratch one always did.
fn obsidian_args(profile: &Path, vault: &Path, shown: bool) -> Vec<String> {
    let profile = format!("--user-data-dir={}", profile.display());
    let how: &[&str] = match shown {
        true => &["--ozone-platform=wayland", "--enable-features=UseOzonePlatform", "--force-renderer-accessibility"],
        false => &["--ozone-platform=headless", "--disable-gpu"],
    };
    let vault = vault.display().to_string();
    strings(&[&["obsidian", &profile], how, &[&vault]].concat())
}

/// Make sure the vault's per-device config folder and plugin trust are in the profile's
/// localStorage before the vault opens: without them Obsidian uses (and writes) the real
/// .obsidian. Checked from the scratch vault on every launch (about 1 s); written only when
/// missing, then read back by a fresh process, since a killed renderer loses unflushed localStorage.
fn override_config(profile: &Path, scratch: &Path, notes_id: &str, config: &str) -> Result<()> {
    let keys = [(format!("{notes_id}-config"), config), (format!("enable-plugin-{notes_id}"), "true")].map(|(k, v)| (Value::from(k), Value::from(v)));
    let read = format!("JSON.stringify([{}])", keys.iter().map(|(k, _)| format!("localStorage.getItem({k})")).collect::<Vec<_>>().join(","));
    let write: String = keys.iter().map(|(k, v)| format!("localStorage.setItem({k},{v});")).collect();
    let expected = Value::from_iter(keys.iter().map(|(_, v)| v.clone()));
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default());
    let group = [std::process::id() as i32]; // the scratch Obsidian stays in this one
    for attempt in ["check", "write", "verify"] {
        let args = obsidian_args(profile, scratch, false);
        let mut app = Command::new(&args[0]).args(&args[1..]).spawn().map_err(|e| anyhow!("obsidian: {e}"))?;
        let eval = |code: &str| ask_obsidian(&runtime, &["eval".into(), format!("code={code}")], scratch, &group);
        let code = if attempt == "write" { format!("{write}{read}") } else { read.clone() };
        let deadline = monotonic() + 25.0;
        let output = loop {
            match eval(&code) {
                Ok(output) => break output,
                Err(_) if monotonic() < deadline && matches!(app.try_wait(), Ok(None)) => sleep(0.1),
                Err(e) => {
                    let _ = app.kill();
                    bail!("the scratch Obsidian that sets the vault's config folder did not start: {e}");
                }
            }
        };
        let ok = serde_json::from_str::<Value>(output.strip_prefix("=> ").unwrap_or(&output)).is_ok_and(|v| v == expected);
        let _ = eval("window.close()"); // a clean quit flushes localStorage to disk
        let quit = monotonic() + 10.0;
        while matches!(app.try_wait(), Ok(None)) {
            if monotonic() > quit {
                let _ = app.kill();
                bail!("the scratch Obsidian did not quit");
            }
            sleep(0.02);
        }
        if ok && attempt != "write" {
            return Ok(());
        }
        if !ok && attempt != "check" {
            bail!("private Obsidian config override failed to {attempt}: {output:?}");
        }
    }
    Ok(())
}

/// One command to the CLI of an Obsidian whose process group is one of OWNERS, for this VAULT. It
/// goes by its id, since by the working directory Obsidian takes the first vault that holds it: with
/// a vault above the scratch one, that is the real one, before it has its override.
fn ask_obsidian(runtime: &Path, args: &[String], vault: &Path, owners: &[i32]) -> Result<String> {
    const PATIENCE: u64 = 60;
    let mut cli =
        UnixStream::connect(runtime.join(".obsidian-cli.sock")).map_err(|e| anyhow!("the private Obsidian doesn't answer its CLI yet: {e}"))?;
    cli.set_read_timeout(Some(Duration::from_secs(PATIENCE)))?;
    cli.set_write_timeout(Some(Duration::from_secs(15)))?;
    let (peer, uid) = peer_cred(cli.as_raw_fd())?;
    // Electron rewrites its process title/environment memory, so /proc/PID/environ
    // is not a reliable instance identity.
    if uid != unsafe { libc::getuid() } || !owners.contains(&unsafe { libc::getpgid(peer) }) {
        bail!("Obsidian CLI peer is not an owned private-session process");
    }
    let argv: Vec<String> = [format!("vault={}", vault_id(vault))].into_iter().chain(args.iter().cloned()).collect();
    let msg = json!({"argv": argv, "tty": false, "cwd": vault.display().to_string()});
    cli.write_all(format!("{msg}\n").as_bytes())?;
    const MOST: u64 = 1024 * 1024;
    let mut output = Vec::new();
    cli.take(MOST + 1).read_to_end(&mut output).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock => anyhow!("Obsidian gave no answer within {PATIENCE} s; it may still be at it"),
        _ => e.into(),
    })?;
    if output.len() as u64 > MOST {
        bail!("Obsidian CLI output exceeds 1 MiB");
    }
    let output = String::from_utf8(output)?;
    if ["Error:", "Command line interface is not enabled.", "Vault not found."].iter().any(|p| output.starts_with(p)) {
        bail!("{}", output.trim());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_prefers_the_open_one() {
        let c = json!({"vaults": {"a": {"path": "/v/old", "ts": 1}, "b": {"path": "/v/new", "ts": 9}, "c": {"path": "/v/open", "ts": 5, "open": true}}});
        assert_eq!(vault_from(&c), Some(PathBuf::from("/v/open")));
        let c = json!({"vaults": {"a": {"path": "/v/old", "ts": 1}, "b": {"path": "/v/new", "ts": 9}}});
        assert_eq!(vault_from(&c), Some(PathBuf::from("/v/new")));
        assert_eq!(vault_from(&json!({})), None);
    }

    #[test]
    fn install_plugin_copies_and_enables_once() {
        let dir = std::env::temp_dir().join(format!("agent-desk-plugin-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (plugin, config, state) = (dir.join("src"), dir.join("cfg"), dir.join("state"));
        for d in [&plugin, &config, &state] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(plugin.join("manifest.json"), r#"{"id": "doc-works", "version": "1.2.3"}"#).unwrap();
        fs::write(plugin.join("main.js"), "module.exports = {}").unwrap();
        fs::write(config.join("community-plugins.json"), r#"["other", "doc-works", "doc-works"]"#).unwrap();
        let build = install_plugin(&plugin, &config, &state, &dir).unwrap();
        assert_eq!(build["id"], "doc-works");
        assert!(config.join("plugins/doc-works/main.js").is_file());
        assert!(!config.join("plugins/doc-works/styles.css").exists(), "styles.css is optional");
        assert_eq!(read_json(&config.join("community-plugins.json")).unwrap(), json!(["other", "doc-works"]));
        fs::write(plugin.join("manifest.json"), r#"{"id": "../evil"}"#).unwrap();
        assert!(install_plugin(&plugin, &config, &state, &dir).is_err());
        assert!(plugin_dir(&["--plugin-dir".into(), dir.join("nope").display().to_string()], "obsidian", &state).is_err());
        assert!(plugin_dir(&["--plugin-dir".into(), config.display().to_string()], "obsidian", &state).is_err(), "no main.js");
        // A plugin linked to its source from both config folders.
        let copy = dir.join("copy/plugins");
        fs::create_dir_all(&copy).unwrap();
        for at in [config.join("plugins/linked"), copy.join("linked")] {
            std::os::unix::fs::symlink(&plugin, at).unwrap();
        }
        std::os::unix::fs::symlink("/nowhere", config.join("plugins/dangling")).unwrap();
        fs::write(config.join("workspace.json"), "{}").unwrap();
        copy_tree(&config, &dir.join("copy")).unwrap();
        assert!(dir.join("copy/plugins/doc-works/main.js").is_file() && !dir.join("copy/workspace.json").exists());
        assert!(copy.join("linked/main.js").is_file() && !copy.join("linked").is_symlink());
        assert_eq!(fs::read_to_string(plugin.join("main.js")).unwrap(), "module.exports = {}", "its source is left alone");
        assert!(copy_tree(&dir.join("gone"), &dir.join("copy")).unwrap_err().to_string().contains("gone"));
        let _ = fs::remove_dir_all(&dir);
    }
}
