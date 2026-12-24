//! The private Obsidian: the real vault with a config folder of its own.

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
        match fs::metadata(&from) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {} // a link to a plugin build that is gone
            Ok(m) if m.is_dir() => copy_tree(&from, &to)?,
            _ => _ = fs::copy(&from, &to).map_err(|e| anyhow!("{}: {e}", from.display()))?,
        }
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
    fs::create_dir_all(&target)?;
    let mut hashes = serde_json::Map::new();
    for name in ["main.js", "manifest.json", "styles.css"] {
        match fs::read(plugin.join(name)) {
            Ok(data) => {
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
        let ours = |p: &Proc| p.app && Path::new(&p.program).file_name().is_some_and(|n| n == "obsidian");
        self.procs.iter_mut().filter(|p| ours(p)).filter_map(|p| p.alive().then(|| p.pid())).collect()
    }

    pub(super) fn obsidian_cli(&mut self, args: &[String], cwd: &Path, owners: &[i32]) -> Result<String> {
        let path = PathBuf::from(self.env.get("XDG_RUNTIME_DIR").cloned().unwrap_or_default()).join(".obsidian-cli.sock");
        let mut cli = UnixStream::connect(&path).map_err(|e| anyhow!("the private Obsidian doesn't answer its CLI yet: {e}"))?;
        cli.set_read_timeout(Some(Duration::from_secs(15)))?;
        cli.set_write_timeout(Some(Duration::from_secs(15)))?;
        let (peer, uid) = peer_cred(cli.as_raw_fd())?;
        // Electron rewrites its process title/environment memory, so /proc/PID/environ
        // is not a reliable instance identity.
        if uid != unsafe { libc::getuid() } || !owners.contains(&unsafe { libc::getpgid(peer) }) {
            bail!("Obsidian CLI peer is not an owned private-session process");
        }
        let msg = json!({"argv": args, "tty": false, "cwd": cwd.display().to_string()});
        cli.write_all(format!("{msg}\n").as_bytes())?;
        let mut chunks = Vec::new();
        let mut block = [0u8; 65536];
        loop {
            let n = cli.read(&mut block)?;
            if n == 0 {
                break;
            }
            chunks.extend_from_slice(&block[..n]);
            if chunks.len() > 1024 * 1024 {
                bail!("Obsidian CLI output exceeds 1 MiB");
            }
        }
        let output = String::from_utf8(chunks)?;
        if ["Error:", "Command line interface is not enabled.", "Vault not found."].iter().any(|p| output.starts_with(p)) {
            bail!("{}", output.trim());
        }
        Ok(output)
    }

    /// Bring the profile, the vault's own config folder and the plugin up to date; the
    /// command that then opens the vault.
    pub(super) fn obsidian_command(&mut self, args: &[String]) -> Result<Vec<String>> {
        let state = session_state(&self.root);
        let plugin = plugin_dir(args, "obsidian", &state)?;
        if !notes().is_dir() {
            bail!("no vault at {}; `start` the desktop with AGENT_DESK_VAULT set to yours", notes().display());
        }
        private_dir(&state)?;
        let scratch = state.join("vault"); // only to bootstrap the profile
        fs::create_dir_all(scratch.join(".obsidian"))?;
        let profile = state.join("obsidian");
        fs::create_dir_all(&profile)?;
        let profile_config = profile.join("obsidian.json");
        let mut settings = if profile_config.exists() { read_json(&profile_config)? } else { json!({}) };
        if !settings.is_object() {
            settings = json!({});
        }
        let notes = notes();
        let mut ids = BTreeMap::new();
        {
            let vaults = settings.as_object_mut().unwrap().entry("vaults").or_insert_with(|| json!({}));
            for vault in [&scratch, &notes] {
                let id = hex(&Sha256::digest(vault.display().to_string().as_bytes()))[..16].to_owned();
                if let Some(map) = vaults.as_object_mut() {
                    map.entry(id.clone())
                        .or_insert_with(|| json!({"path": vault.display().to_string(), "ts": (epoch() * 1000.0) as i64}));
                }
                ids.insert(vault.clone(), id);
            }
        }
        settings["cli"] = true.into();
        settings["updateDisabled"] = true.into();
        write_json(&profile_config, &settings)?;
        let config = notes.join(agent_config(&self.root));
        let running = !self.owned_obsidian().is_empty();
        if !running {
            // The real settings, theme, snippets, hotkeys and plugins as they are now;
            // workspace stays the agent's own. Symlinked dev plugins are copied so
            // their data.json writes stay here.
            let real = notes.join(".obsidian");
            fs::create_dir_all(&config)?;
            if real.is_dir() {
                copy_tree(&real, &config)?;
            }
        }
        if let Some(plugin) = &plugin {
            install_plugin(plugin, &config, &state, &notes)?;
        }
        if !running {
            self.obsidian_override(&profile, &scratch, &ids[&notes])?;
        }
        Ok(Self::obsidian_args(&profile, &notes))
    }

    pub(super) fn reload_plugin(&mut self, args: &[String]) -> Result<Value> {
        // The edit-build-test loop without a restart: copy the build again and
        // turn the plugin off and on in the running private Obsidian.
        let owners = self.owned_obsidian();
        if owners.is_empty() {
            bail!("no private Obsidian is running; start it with `agent-desk obsidian`");
        }
        let plugin =
            plugin_dir(args, "obsidian-reload", &session_state(&self.root))?.ok_or_else(|| anyhow!("no plugin to reload; pass --plugin-dir PATH"))?;
        let build = install_plugin(&plugin, &notes().join(agent_config(&self.root)), &session_state(&self.root), &notes())?;
        let id = get_str(&build, "id").to_owned();
        let code = format!(
            "(async () => {{ const p = app.plugins; await p.disablePlugin({id:?}); await p.loadManifests(); await p.enablePlugin({id:?}); \
             return p.plugins[{id:?}] ? 'loaded ' + p.plugins[{id:?}].manifest.version : 'not loaded'; }})()"
        );
        let output = self.obsidian_cli(&["eval".into(), format!("code={code}")], &notes(), &owners)?;
        if !output.contains("loaded ") || output.contains("not loaded") {
            bail!("{id} did not load after the reload: {}", output.trim());
        }
        Ok(json!({"ok": true, "id": id, "output": format!("reloaded {id}: {}\n", output.trim().trim_start_matches("=> "))}))
    }

    pub(super) fn obsidian_args(profile: &Path, vault: &Path) -> Vec<String> {
        strings(&[
            "obsidian",
            &format!("--user-data-dir={}", profile.display()),
            "--ozone-platform=wayland",
            "--enable-features=UseOzonePlatform",
            "--force-renderer-accessibility",
            &vault.display().to_string(),
        ])
    }

    /// Make sure the vault's per-device config folder and plugin trust are in the
    /// profile's localStorage before the vault opens: without them Obsidian uses (and
    /// writes) the real .obsidian. Checked from the scratch vault on every launch
    /// (~4 s); written only when missing, then read back by a fresh process, since a
    /// killed renderer loses unflushed localStorage.
    pub(super) fn obsidian_override(&mut self, profile: &Path, scratch: &Path, notes_id: &str) -> Result<()> {
        let keys = [(format!("{notes_id}-config"), agent_config(&self.root)), (format!("enable-plugin-{notes_id}"), "true".to_owned())];
        let read = format!(
            "JSON.stringify([{}])",
            keys.iter().map(|(k, _)| format!("localStorage.getItem({})", Value::from(k.clone()))).collect::<Vec<_>>().join(",")
        );
        let write: String = keys
            .iter()
            .map(|(k, v)| format!("localStorage.setItem({},{});", Value::from(k.clone()), Value::from(v.clone())))
            .collect();
        let expected: Vec<Value> = keys.iter().map(|(_, v)| Value::from(v.clone())).collect();
        for attempt in ["check", "write", "verify"] {
            let env = self.app_env();
            let idx = self.spawn(&Self::obsidian_args(profile, scratch), &env, "app")?;
            let pid = self.procs.get(idx)?.pid();
            let mut result = Ok(false);
            let mut output = String::new();
            let deadline = monotonic() + 25.0;
            while monotonic() < deadline {
                let code = format!("code={}{read}", if attempt == "write" { write.as_str() } else { "" });
                match self.obsidian_cli(&strings(&["eval", &code]), scratch, &[pid]) {
                    Ok(out) => {
                        output = out;
                        break;
                    }
                    Err(_) => sleep(0.5),
                }
            }
            let parsed: Option<Value> = serde_json::from_str(output.strip_prefix("=> ").unwrap_or(&output)).ok();
            let ok = parsed.as_ref().and_then(Value::as_array).is_some_and(|a| *a == expected);
            // river 0.5.2 crashes when a window closes before it was drawn (patches/river), and
            // Reach lists one earlier than that. Two animation frames mean the first was drawn.
            let drawn = "code=new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(() => r('drawn'), 150))))";
            let _ = self.obsidian_cli(&strings(&["eval", drawn]), scratch, &[pid]);
            // a clean quit flushes localStorage to disk
            let _ = self.obsidian_cli(&strings(&["eval", "code=window.close()"]), scratch, &[pid]);
            if !self.procs.get(idx)?.wait(10.0) {
                result = Err(anyhow!("scratch Obsidian did not quit; see app.log"));
            }
            self.procs.terminate(Some(idx));
            result?;
            if ok && attempt != "write" {
                return Ok(());
            }
            if !ok && attempt != "check" {
                bail!("private Obsidian config override failed to {attempt}: {output:?}");
            }
        }
        Ok(())
    }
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
        std::os::unix::fs::symlink("/nowhere", config.join("plugins/dangling")).unwrap();
        fs::write(config.join("workspace.json"), "{}").unwrap();
        copy_tree(&config, &dir.join("copy")).unwrap();
        assert!(dir.join("copy/plugins/doc-works/main.js").is_file() && !dir.join("copy/workspace.json").exists());
        assert!(copy_tree(&dir.join("gone"), &dir.join("copy")).unwrap_err().to_string().contains("gone"));
        let _ = fs::remove_dir_all(&dir);
    }
}
