//! Bringing a session up: its environment and Reach config, river, the two WayVNC
//! servers, and what river runs first (`init`).

use super::*;
pub(super) const HOST_ENDPOINTS: [&str; 16] = [
    "DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DBUS_SESSION_BUS_ADDRESS", "AT_SPI_BUS_ADDRESS", "SWAYSOCK",
    "REACH_AGENT_SOCKET", "YDOTOOL_SOCKET", "DBUS_STARTER_ADDRESS", "DBUS_STARTER_BUS_TYPE", "SESSION_MANAGER",
    "XAUTHORITY", "DESKTOP_STARTUP_ID", "XDG_ACTIVATION_TOKEN", "QT_IM_MODULE", "GTK_IM_MODULE",
];

pub fn host_env() -> Env {
    std::env::vars().collect()
}

pub fn base_env() -> Env {
    let mut env = host_env();
    for key in HOST_ENDPOINTS {
        env.remove(key);
    }
    env.remove("AGENT_DESK_SESSION"); // would outrank the AGENT_DESK_RUNTIME apps get
    for (k, v) in [
        ("XDG_SESSION_TYPE", "wayland"),
        ("XDG_CURRENT_DESKTOP", "river"),
        ("QT_QPA_PLATFORM", "wayland"),
        ("GDK_BACKEND", "wayland"),
        ("ELECTRON_OZONE_PLATFORM_HINT", "wayland"),
    ] {
        env.insert(k.into(), v.into());
    }
    env
}

pub(super) fn shim_dir() -> PathBuf {
    state_dir().join("bin")
}

/// `_init`, run by river inside the private session: publish the session
/// environment, then become Reach.
pub fn init(root: &Path, reach: &str) -> Result<()> {
    let keys: Vec<&str> = session_keys().filter(|k| std::env::var_os(k).is_some()).collect();
    // Update only the private bus created by dbus-run-session so its activated
    // portals know the compositor's generated socket name.
    run_checked(Command::new("dbus-update-activation-environment").args(&keys), Duration::from_secs(5))?;
    let published: serde_json::Map<String, Value> =
        keys.iter().map(|k| (k.to_string(), Value::from(std::env::var(k).unwrap_or_default()))).collect();
    write_json(&root.join("environment.json"), &Value::Object(published))?;
    let err = std::os::unix::process::CommandExt::exec(&mut Command::new(reach));
    Err(anyhow!("cannot exec {reach}: {err}"))
}

impl Desktop {
    pub fn start(&mut self) -> Result<()> {
        for program in ["river", "grim", "dbus-run-session", "wlr-randr", "wtype"] {
            if which(program, None).is_none() {
                bail!("missing {program}");
            }
        }
        if !is_executable(&self.reach) {
            bail!("Reach is not executable: {}", self.reach.display());
        }
        // Each session starts with fresh logs (they used to append across
        // sessions, so an old session's lines read like the current one's).
        for entry in fs::read_dir(&self.root)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stale = (name.ends_with(".log") && name != "supervisor.log") // the client truncated that one
                || name.starts_with("capture-") || name.starts_with("ocr-") || name == "activity.jsonl";
            if stale {
                let _ = fs::remove_file(entry.path());
            }
        }
        let config = self.root.join("config/reach");
        if config.exists() {
            fs::remove_dir_all(&config)?;
        }
        fs::create_dir_all(&config)?;
        if self.real_config {
            // The host's top-level *.zon (Reach merges them by name). monitors.zon names
            // physical heads. Dropped: brightness binds (Reach drives the host's real
            // backlight even when headless), the reload bind (it would re-read the host's
            // config, as .env below names its XDG_CONFIG_HOME), and kitty's
            // --single-instance (its socket is per user: the window opens on the host).
            let host = PathBuf::from(app_dirs()[0].1.clone()).join("reach");
            for entry in fs::read_dir(&host).map_err(|e| anyhow!("--real-config: {}: {e}", host.display()))?.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".zon") || name == "monitors.zon" {
                    continue;
                }
                let text = fs::read_to_string(entry.path())?;
                let kept: String = text
                    .split_inclusive('\n')
                    .filter(|l| !l.contains(".action = .{ .brightness") && !l.contains(".action = .reload"))
                    .collect();
                fs::write(config.join(&name), kept.replace(" --single-instance", ""))?;
            }
        } else {
            fs::write(config.join("config.zon"), include_str!("../session.zon"))?;
        }
        // Loaded last ("zz"): what holds for both. .env replaces the host's (its bus, its
        // BROWSER) and puts the logging xdg-open first for apps a bind starts; the host's
        // autostart runs runsvdir and loads dconf; shake reads host /dev/input; headless
        // outputs have no gamma LUT.
        let path = format!("{}:{}", shim_dir().display(), std::env::var("PATH").unwrap_or_default());
        let dirs: String = app_dirs()
            .iter()
            .cloned()
            .chain([("PATH", path)])
            .map(|(k, v)| format!("  .{{ \"{k}\", {} }},\n", serde_json::to_string(&v).unwrap()))
            .collect();
        fs::write(
            config.join("zz-agent-desk.zon"),
            format!(
                ".{{\n .env = .{{\n  .{{ \"XDG_CURRENT_DESKTOP\", \"river\" }}, .{{ \"XDG_SESSION_TYPE\", \"wayland\" }},\n  .{{ \"QT_QPA_PLATFORM\", \"wayland\" }},\n{dirs} }},\n .autostart = .{{}},\n .gamma = .{{ .temperature = 6500 }},\n .cursor = .{{ .shake = .{{ .enabled = false }} }},\n}}\n"
            ),
        )?;
        private_dir(&self.root.join("session"))?;
        throwaway::clear(&self.root); // left by a supervisor that was killed
        let root = self.root.display().to_string();
        let mut env = base_env();
        env.insert("XDG_RUNTIME_DIR".into(), format!("{root}/session"));
        env.insert("XDG_CONFIG_HOME".into(), format!("{root}/config"));
        env.insert("XDG_CACHE_HOME".into(), format!("{root}/cache"));
        env.insert("REACH_AGENT_SOCKET".into(), format!("{root}/session/agent.sock"));
        env.insert("AGENT_DESK_RUNTIME".into(), root.clone());
        env.insert("WLR_BACKENDS".into(), "headless".into());
        env.insert("WLR_HEADLESS_OUTPUTS".into(), "1".into());
        // Prevent stale inherited renderer/backend options from adding devices.
        env.remove("WLR_DRM_DEVICES");
        env.remove("WLR_RENDER_DRM_DEVICE");
        let init = [exe().display().to_string(), "_init".into(), root.clone(), self.reach.display().to_string()]
            .iter()
            .map(|w| shell_quote(w))
            .collect::<Vec<_>>()
            .join(" ");
        let river = self.spawn(&strings(&["dbus-run-session", "--", "river", "-log-level", "info", "-c", &init]), &env, "river")?;
        self.river = Some(river);
        self.wait_file(&self.root.join("environment.json"), river, 12.0)?;
        self.env = base_env();
        if let Value::Object(map) = read_json(&self.root.join("environment.json"))? {
            for (k, v) in map {
                self.env.insert(k, v.as_str().unwrap_or_default().to_owned());
            }
        }
        let agent_sock = PathBuf::from(self.env.get("REACH_AGENT_SOCKET").cloned().unwrap_or_default());
        self.wait_file(&agent_sock, river, 12.0)?;
        let bus = run_checked(
            Command::new("gdbus")
                .args(["call", "--session", "--dest", "org.a11y.Bus", "--object-path", "/org/a11y/bus", "--method", "org.a11y.Bus.GetAddress"])
                .env_clear()
                .envs(&self.env),
            Duration::from_secs(8),
        )?;
        // gdbus prints a GVariant tuple: ('unix:path=…,guid=…',)
        let text = String::from_utf8_lossy(&bus.stdout);
        let address = text.split('\'').nth(1).ok_or_else(|| anyhow!("unexpected a11y bus reply {text:?}"))?;
        self.env.insert("AT_SPI_BUS_ADDRESS".into(), address.to_owned());
        let published: serde_json::Map<String, Value> =
            session_keys().filter_map(|k| self.env.get(k).map(|v| (k.to_owned(), Value::from(v.clone())))).collect();
        write_json(&self.root.join("environment.json"), &Value::Object(published))?;
        let info = reach_request(&self.env, "list")?;
        if info["protocol"].as_i64() != Some(1) {
            bail!("Reach agent protocol 1 is required");
        }
        self.reach_pid = info["pid"].as_i64().unwrap_or(0);
        self.reach_identity = process_identity(self.reach_pid)?;
        self.reach_sha256 = hex(&Sha256::digest(fs::read(&self.reach)?));
        run_checked(
            Command::new("wlr-randr")
                .args(["--output", "HEADLESS-1", "--custom-mode", &format!("{}x{}@60Hz", self.width, self.height), "--scale", "1"])
                .env_clear()
                .envs(&self.env),
            Duration::from_secs(8),
        )?;
        fs::write(self.root.join("wayvnc.conf"), "enable_auth=false\nxkb_layout=us\n")?;
        self.vnc = Some(self.start_vnc("input")?);
        let rfb = Rfb::connect(&self.root.join("input.vnc"))?;
        if (rfb.width as u32, rfb.height as u32) != (self.width, self.height) {
            bail!("virtual output did not reach the requested size");
        }
        self.rfb = Some(rfb);
        // One writable view server for the whole session: taking control used to restart
        // it read-write, which dropped every viewer. The pane sends no input unless manual.
        // The input server is already an unauthenticated writable socket in this 0700 dir.
        self.viewer_server = Some(self.start_vnc("view")?);
        // $XDG_RUNTIME_DIR is mounted noexec here, so the shim lives in state.
        let bin = shim_dir();
        fs::create_dir_all(&bin)?;
        let shim = bin.join("xdg-open");
        fs::write(&shim, "#!/bin/sh\nprintf '%s\\t%s\\n' \"$(date -Is)\" \"$*\" >> \"$AGENT_DESK_RUNTIME/opened.log\"\n")?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
        if which("xdg-open", self.app_env().get("PATH").map(String::as_str)) != Some(shim.clone()) {
            bail!("{} is not what apps would run as xdg-open (noexec mount?)", shim.display());
        }
        Ok(())
    }

    pub(super) fn start_vnc(&mut self, name: &str) -> Result<usize> {
        let path = self.root.join(format!("{name}.vnc"));
        let ctl = self.root.join(format!("{name}.ctl"));
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&ctl);
        // The viewer gets 60 fps; wayvnc encodes only damaged frames over a local
        // socket, so an idle desktop costs nothing. The input server streams no frames.
        let fps = if name == "view" { "60" } else { "15" };
        let args = strings(&[
            &self.wayvnc.display().to_string(),
            "-r",
            "-C",
            &self.root.join("wayvnc.conf").display().to_string(),
            "-S",
            &ctl.display().to_string(),
            "-R",
            "-f",
            fps,
            "-o",
            "HEADLESS-1",
            "-n",
            "Agent desktop",
            "-u",
            &path.display().to_string(),
        ]);
        let mut env = self.env.clone();
        env.insert("WAYVNC_NO_CURSOR_CAPTURE".into(), "1".into());
        let idx = self.spawn(&args, &env, name)?;
        self.wait_file(&path, idx, 12.0)?;
        Ok(idx)
    }
}
