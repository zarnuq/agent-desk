//! Bringing a session up: its environment and Reach config, river, the two WayVNC
//! servers, and what river runs first (`init`).

use super::*;
/// What leads an app back to the user's own desktop, browser, keys or terminal, and what whoever ran
/// `start` had set for agent-desk itself.
const HOST_ENDPOINTS: [&str; 27] = [
    "DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DBUS_SESSION_BUS_ADDRESS", "AT_SPI_BUS_ADDRESS", "SWAYSOCK",
    "REACH_AGENT_SOCKET", "YDOTOOL_SOCKET", "DBUS_STARTER_ADDRESS", "DBUS_STARTER_BUS_TYPE", "SESSION_MANAGER",
    "XAUTHORITY", "DESKTOP_STARTUP_ID", "XDG_ACTIVATION_TOKEN", "QT_IM_MODULE", "GTK_IM_MODULE",
    "BROWSER", "SSH_AUTH_SOCK", "KITTY_LISTEN_ON", "KITTY_PID", "KITTY_WINDOW_ID", "KITTY_PUBLIC_KEY", "TMUX",
    "AGENT_DESK_AS", "AGENT_DESK_CLAIM", "AGENT_DESK_AS_USER",
    "AGENT_DESK_SESSION", // would outrank the AGENT_DESK_RUNTIME apps get
];

pub fn host_env() -> Env {
    std::env::vars().collect()
}

/// For everything in the session, the compositor and what the private bus starts included: a portal
/// asked to open a link looks for its handler and config where an app would.
pub fn base_env() -> Env {
    let mut env = host_env();
    for key in HOST_ENDPOINTS {
        env.remove(key);
    }
    let path = env.get("PATH").cloned().unwrap_or_default();
    env.insert("PATH".into(), format!("{}:{path}", shim_dir().display()));
    env.extend(app_dirs().into_iter().chain(opener_env()).map(|(k, v)| (k.to_owned(), v)));
    for (k, v) in [
        ("XDG_SESSION_TYPE", "wayland"),
        ("QT_QPA_PLATFORM", "wayland"),
        ("GDK_BACKEND", "wayland"),
        ("ELECTRON_OZONE_PLATFORM_HINT", "wayland"),
    ] {
        env.insert(k.into(), v.into());
    }
    env
}

/// `_init`, run by river inside the private session: publish the session
/// environment, then become Reach. That one alone gets a config directory of the session's: GTK reads
/// dark mode from there, and fontconfig and most apps their settings.
pub fn init(root: &Path, reach: &str) -> Result<()> {
    let keys: Vec<&str> = session_keys().filter(|k| std::env::var_os(k).is_some()).collect();
    // Update only the private bus created by dbus-run-session so its activated
    // portals know the compositor's generated socket name.
    run_checked(Command::new("dbus-update-activation-environment").args(&keys), Duration::from_secs(5))?;
    let published: serde_json::Map<String, Value> =
        keys.iter().map(|k| (k.to_string(), Value::from(std::env::var(k).unwrap_or_default()))).collect();
    write_json(&root.join("environment.json"), &Value::Object(published))?;
    let err = std::os::unix::process::CommandExt::exec(Command::new(reach).env("XDG_CONFIG_HOME", root.join("config")).env("XDG_CACHE_HOME", root.join("cache")));
    Err(anyhow!("cannot exec {reach}: {err}"))
}

/// What gives apps the passwords of the person: a second keyring daemon would work on the same files
/// as the host's, and its prompt would take what an agent types.
const KEYRINGS: [&str; 5] =
    ["org.freedesktop.secrets", "org.gnome.keyring", "org.freedesktop.impl.portal.Secret", "org.kde.kwalletd5", "org.kde.kwalletd6"];

/// The bus looks in its runtime directory first for what to start. Keyrings fail there, installed or
/// not (one can be while the session runs), and apps fall back to a store of their own. Settings
/// changed through dconf stay in the session, or `gsettings set` here would restyle the host's desktop.
fn own_services(root: &Path) -> Result<()> {
    let dir = root.join(throwaway::SERVICES);
    fs::create_dir_all(&dir)?;
    for name in KEYRINGS {
        fs::write(dir.join(format!("{name}.service")), format!("[D-BUS Service]\nName={name}\nExec=/bin/false\n"))?;
    }
    let Ok(service) = fs::read_to_string("/usr/share/dbus-1/services/ca.desrt.dconf.service") else { return Ok(()) };
    let Some(exec) = service.lines().find_map(|l| l.strip_prefix("Exec=")) else { return Ok(()) };
    let config = shell_quote(&format!("XDG_CONFIG_HOME={}", root.join("config").display()));
    Ok(fs::write(dir.join(throwaway::DCONF), format!("[D-BUS Service]\nName=ca.desrt.dconf\nExec=/usr/bin/env {config} {exec}\n"))?)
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
        for old in [self.root.join("session"), self.root.join("config/reach")] {
            if old.exists() {
                if let Err(e) = remove_tree(&old) {
                    say(format!("left from before: {e}"));
                }
            }
        }
        let config = self.root.join("config/reach");
        fs::create_dir_all(&config)?;
        let host = PathBuf::from(app_dirs()[0].1.clone()).join("reach");
        if self.real_config {
            // The host's top-level *.zon (Reach merges them by name). monitors.zon names
            // physical heads. Dropped: brightness binds (Reach drives the host's real
            // backlight even when headless), the reload bind (it would re-read the host's
            // config, as .env below names its XDG_CONFIG_HOME), and kitty's
            // --single-instance (its socket is per user: the window opens on the host).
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
            // Only the border's colours, so that it follows the theme. Reach skips a broken one.
            if let Ok(colors) = fs::read(host.join("colors.zon")) {
                fs::write(config.join("colors.zon"), colors)?;
            }
        }
        // Loaded last ("zz"): what holds for both. .env replaces the host's (its bus, its
        // BROWSER) and puts the logging xdg-open first for apps a bind starts; the host's
        // autostart runs runsvdir and loads dconf; shake reads host /dev/input; headless
        // outputs have no gamma LUT.
        let mut env = base_env();
        let dirs: String = app_dirs()
            .into_iter()
            .chain(opener_env())
            .chain([("PATH", env["PATH"].clone())])
            .map(|(k, v)| format!("  .{{ \"{k}\", {} }},\n", serde_json::to_string(&v).unwrap()))
            .collect();
        fs::write(
            config.join("zz-agent-desk.zon"),
            format!(
                ".{{\n .env = .{{\n  .{{ \"XDG_SESSION_TYPE\", \"wayland\" }},\n  .{{ \"QT_QPA_PLATFORM\", \"wayland\" }},\n{dirs} }},\n .autostart = .{{}},\n .gamma = .{{ .temperature = 6500 }},\n .cursor = .{{ .shake = .{{ .enabled = false }} }},\n}}\n"
            ),
        )?;
        private_dir(&self.root.join("session"))?;
        own_services(&self.root)?;
        throwaway::clear(&self.root); // left by a supervisor that was killed
        let root = self.root.display().to_string();
        env.insert("XDG_RUNTIME_DIR".into(), format!("{root}/session"));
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
        let compositor = crate::sessions::river().0.display().to_string();
        let river = self.spawn(&strings(&["dbus-run-session", "--", &compositor, "-log-level", "info", "-c", &init]), &env, "river")?;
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
        let shim = opening::install()?;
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
