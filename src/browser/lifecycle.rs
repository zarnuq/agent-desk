//! Starting, stopping and attaching to the browser, and what is remembered between commands.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use super::engine::{is_chromium, targets, unpacked_id, ChromeDriver, Engine, Marionette};
use super::page::path_name;
use super::text::*;
use super::{scripts, signed_in, Browser};
use crate::cli::usage;
use crate::util::*;

pub const LOAD_MS: u64 = 40_000; // a dev server's first answer can take half a minute
const DEFAULT_PORT: u16 = 2899; // other workers use Marionette's 2828+N on the same desktop

/// What the profiles with a copy of the user's sign-ins are called.
const SIGNED_IN: &str = "signed-in-";

const USER_JS: &str = "// agent-desk: rewritten on every start";

/// Firefox's toolbars hold the window at 500 px or wider; phone viewports need less.
const MIN_WIDTH_CSS: &str = "/* agent-desk: lets `browser viewport` go below 500 px (rewritten on start) */
:root, #navigator-toolbox, #nav-bar, #nav-bar-customization-target, #TabsToolbar, #urlbar-container, #urlbar,
#search-container { min-width: 0 !important; }
";

pub fn downloads() -> PathBuf {
    home().join("Downloads/agent-desk")
}

/// How a browser is to be started.
#[derive(Default)]
pub struct Launch<'a> {
    pub profile: Option<PathBuf>,
    pub binary: Option<&'a str>,
    pub plain: bool,
    pub url: Option<&'a str>,
    pub extensions: &'a [PathBuf],
    /// What pages are told to look like, whatever the desktop is: light or dark.
    pub scheme: Option<&'a str>,
    /// In a profile with a copy of the user's sign-ins.
    pub signed_in: bool,
}

/// What a control's number stood for when it was last printed: its role, its name, and the row it is in where
/// several share the name (else "").
pub type Was = (String, String, String);

/// browser-state-PORT.json: the tab and frame commands work in, and what the numbers meant.
#[derive(Default)]
pub struct State {
    /// The next control number; it only grows, so no number ever means two controls.
    pub next: u64,
    pub handle: String,
    pub frame: Vec<usize>,
    pub url: String,
    pub viewport: Option<[i64; 2]>,
    /// The page as it was before the action that opened the dialog now on screen.
    pub mark: Value,
    /// One list for all pages, as no number is used twice. Not by tab: Firefox renames those for each verb.
    refs: BTreeMap<u64, Was>,
}

impl State {
    fn load(path: &Path) -> State {
        let v = read_json(path).unwrap_or_default();
        let was = |p: &Value| Some((p[0].as_str()?.to_owned(), p[1].as_str()?.to_owned(), p[2].as_str().unwrap_or_default().to_owned()));
        State {
            next: v["next"].as_u64().unwrap_or(1),
            handle: get_str(&v, "handle").into(),
            frame: v["frame"].as_array().map(|f| f.iter().filter_map(|i| Some(i.as_u64()? as usize)).collect()).unwrap_or_default(),
            url: get_str(&v, "url").into(),
            viewport: v["viewport"][0].as_i64().zip(v["viewport"][1].as_i64()).map(|(w, h)| [w, h]),
            mark: v["mark"].clone(),
            // [[KEY, {N: WAS}], …]: the file once had a list for each tab and frame.
            refs: v["refs"].as_array().into_iter().flatten().filter_map(|r| r[1].as_object()).flatten().filter_map(|(n, p)| Some((n.parse().ok()?, was(p)?))).collect(),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        let refs: serde_json::Map<_, _> = self.refs.iter().map(|(n, was)| (n.to_string(), json!(was))).collect();
        write_json(
            path,
            &json!({"next": self.next, "handle": self.handle, "frame": self.frame, "url": self.url, "viewport": self.viewport, "mark": self.mark, "refs": [["", refs]]}),
        )
    }

    pub fn known(&self, n: u64) -> Option<&Was> {
        self.refs.get(&n)
    }

    /// These were printed, so their numbers stand for this now. One that changed without being printed again
    /// keeps what it stood for: a press on it is refused, not done to something else.
    pub fn printed(&mut self, now: impl IntoIterator<Item = (u64, Was)>) {
        self.refs.extend(now);
        while self.refs.len() > 10_000 {
            self.refs.pop_first();
        }
    }
}

/// A profile per session: one profile can't be open in two browsers at once.
fn default_profile(root: &Path, chromium: bool) -> PathBuf {
    session_state(root).join(if chromium { "chromium" } else { "firefox" })
}

fn port_open(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(500)).is_ok()
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port())
}

fn alive(pid: i64) -> bool {
    pid > 0 && process_identity(pid).is_ok()
}

fn binary_name(binary: &str) -> &str {
    binary.rsplit('/').next().unwrap_or_default()
}

impl Browser {
    pub fn new(root: PathBuf, port: Option<u16>) -> Result<Browser> {
        let named = match std::env::var("AGENT_DESK_BROWSER_PORT").ok().filter(|p| !p.is_empty()) {
            Some(p) => Some(p.parse().map_err(|_| anyhow!("AGENT_DESK_BROWSER_PORT is not a port: {p:?}"))?),
            None => None,
        };
        let info = read_json(&root.join("browser.json")).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
        let started = info["port"].as_u64().map(|p| p as u16);
        let mut b = Browser {
            root, info, port: DEFAULT_PORT, explicit: port.or(named).is_some(), state: State::default(), engine: None, handles: Vec::new(), early: false,
            turn: None, claim: Value::Null, lost: None, beyond: 0,
        };
        // The session's own running browser is where it was started; the variable says where to start one.
        let own = started.filter(|_| b.running());
        b.port = port.or(own).or(named).or(started).unwrap_or(DEFAULT_PORT);
        b.state = State::load(&b.state_file());
        Ok(b)
    }

    fn state_file(&self) -> PathBuf {
        self.root.join(format!("browser-state-{}.json", self.port))
    }

    pub fn save_state(&self) -> Result<()> {
        self.state.save(&self.state_file())
    }

    pub fn binary(&self) -> &str {
        Some(get_str(&self.info, "binary")).filter(|b| !b.is_empty()).unwrap_or("firefox")
    }

    pub fn chromium(&self) -> bool {
        is_chromium(self.binary())
    }

    fn pid(&self) -> i64 {
        self.info["pid"].as_i64().unwrap_or(0)
    }

    fn plain_run(&self) -> bool {
        self.info["plain"] == true
    }

    /// The recorded browser is alive: its PID runs with our profile (PIDs get reused).
    fn running(&self) -> bool {
        let profile = get_str(&self.info, "profile");
        let line = fs::read(format!("/proc/{}/cmdline", self.pid())).unwrap_or_default();
        !profile.is_empty() && line.split(|b| *b == 0).any(|a| a == profile.as_bytes() || a.ends_with(format!("={profile}").as_bytes()))
    }

    /// Wait for this port's turn and keep it until this command ends.
    fn take_turn(&mut self) -> Result<()> {
        if self.turn.as_ref().is_some_and(|(port, _)| *port == self.port) {
            return Ok(());
        }
        fs::DirBuilder::new().recursive(true).mode(0o700).create(state_dir())?;
        let file = File::create(state_dir().join(format!("port-{}.lock", self.port)))?;
        let until = monotonic() + 90.0;
        while let Err(e) = file.try_lock() {
            if monotonic() > until {
                bail!("another browser command has kept port {} busy for 90 s ({e})", self.port);
            }
            sleep(0.05);
        }
        self.turn = Some((self.port, file));
        if self.engine.is_none() {
            self.state = State::load(&self.state_file()); // the one before may have changed it
        }
        Ok(())
    }

    /// May this verb still act? The person can take control, or another agent the desktop, while a long one runs.
    /// Asked without an entry in the history.
    pub fn may_act(&self) -> Result<()> {
        let now = connected(request("status", &[]))?;
        if now["paused"] == true {
            bail!("stopped halfway: agent input is paused; resume explicitly before acting");
        }
        match &now["claim"]["name"] {
            Value::String(name) if self.claim != json!(name) => bail!("stopped halfway: agent desktop is claimed by {name} now"),
            _ => Ok(()),
        }
    }

    /// The chromedriver outlives a Chromium that crashed or whose window was closed by hand.
    fn end_driver(&self) {
        if let Some(driver) = self.info["driver_pid"].as_i64().filter(|p| alive(*p)) {
            let _ = request("kill", &[driver.to_string()]); // refused unless it is ours
        }
    }

    fn save_info(&self) -> Result<()> {
        write_json(&self.root.join("browser.json"), &self.info)
    }

    pub fn status(&self) -> String {
        if !self.running() {
            return "stopped".into();
        }
        let plain = if self.plain_run() { " (plain: without automation)" } else { "" };
        let page = Some(&self.state.url).filter(|u| !u.is_empty()).map(|u| format!("\n{u}")).unwrap_or_default();
        let plain = format!("{plain}{}", self.info["scheme"].as_str().map(|s| format!(" ({s})")).unwrap_or_default());
        format!("running {} pid {} port {} profile {}{plain}{page}", binary_name(self.binary()), self.pid(), self.port, get_str(&self.info, "profile"))
    }

    /// What it said, and whether a browser was already running.
    pub fn start(&mut self, want: Launch) -> Result<(String, bool)> {
        let Launch { mut profile, binary, plain, url, extensions, scheme, signed_in } = want;
        if signed_in && profile.is_some() {
            return usage("--signed-in has a profile of its own: leave out --profile");
        }
        let own = signed_in.then(|| signed_in::own(&home(), binary)).transpose()?;
        let binary = binary.or(own.as_ref().map(|(command, _)| command.as_str()));
        if !self.running() && self.pid() != 0 {
            self.end_driver();
            self.info = json!({}); // it died without `browser stop`: its browser and profile are no default
        }
        let mut running = self.running();
        if running && binary.is_some_and(|b| binary_name(b) != binary_name(self.binary())) {
            bail!("running {}; `browser stop` first", self.binary());
        }
        if !extensions.is_empty() && !is_chromium(binary.unwrap_or(self.binary())) {
            return usage("--extension needs Chromium: browser start --binary chromium --extension DIR");
        }
        if let Some(p) = profile.as_ref().filter(|p| running && p.as_os_str() != get_str(&self.info, "profile")) {
            bail!("running with profile {}, not {}; `browser stop` first", get_str(&self.info, "profile"), p.display());
        }
        let mut wanted: Vec<String> = extensions.iter().map(|e| e.display().to_string()).collect();
        wanted.sort();
        let recolour = running && scheme.is_some_and(|s| self.info["scheme"] != s);
        let sign_in = signed_in && !(running && self.has_sign_ins());
        // The same page again, if only its colours or its sign-ins were to change.
        let shown = Some(self.state.url.clone()).filter(|u| (recolour || (running && sign_in)) && url.is_none() && !u.is_empty());
        if recolour || (running && sign_in) || (running && ((!wanted.is_empty() && json!(wanted) != self.info["extensions"]) || self.plain_run() != plain)) {
            if (recolour || sign_in) && wanted.is_empty() {
                wanted = self.info["extensions"].as_array().into_iter().flatten().filter_map(|e| Some(e.as_str()?.to_owned())).collect();
            }
            self.stop()?; // extensions load, and colours are chosen, at startup only
            running = false;
        }
        let url = url.or(shown.as_deref());
        if running {
            let plain = if plain { " (plain)" } else { "" };
            return Ok((format!("running {} pid {} port {}{plain}", binary_name(self.binary()), self.pid(), self.info["port"]), true));
        }
        if session_of(&self.root) != MAIN && !self.explicit {
            self.port = free_port()?; // ports are shared by all sessions; 2899 is main's
        }
        // Held from "is it free?" until our browser listens: two sessions starting on one port
        // would otherwise both take the first listener for their own.
        self.turn = None; // of the port it had before, if any
        self.take_turn()?;
        self.state.handle.clear(); // the tab and frame of a browser that is gone
        self.state.frame.clear();
        self.state.viewport = None;
        self.state.mark = Value::Null;
        self.state.url = url.unwrap_or_default().into(); // `status`, the history and a --scheme straight after go by it
        self.save_state()?;
        if port_open(self.port) {
            bail!("port {} is already taken (another worker's browser?); pass --port N, before or after `start`", self.port); // never drive that one
        }
        let binary = binary.unwrap_or(self.binary()).to_owned();
        let chromium = is_chromium(&binary);
        if let Some((_, theirs)) = own.as_ref().filter(|_| sign_in) {
            let ours = session_state(&self.root).join(format!("{SIGNED_IN}{}", binary_name(&binary)));
            signed_in::copy(theirs, &ours)?;
            profile = Some(ours);
        }
        let last = Some(get_str(&self.info, "profile")).filter(|p| !p.is_empty() && self.chromium() == chromium).map(PathBuf::from);
        let profile = profile.or(last).unwrap_or_else(|| default_profile(&self.root, chromium));
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&profile)?;
        fs::create_dir_all(downloads())?;
        let said = if chromium {
            self.start_chromium(&binary, &profile, plain, url.unwrap_or("about:blank"), &wanted, scheme)?
        } else {
            self.start_firefox(&binary, &profile, plain, url.unwrap_or("about:blank"), scheme)?
        };
        self.info["scheme"] = json!(scheme);
        self.save_info()?;
        let said = said + &scheme.map(|s| format!("\npages see a {s} desktop")).unwrap_or_default();
        let said = said + if sign_in { "\nsigned in where the user is, as of now; no saved passwords" } else { "" };
        if chromium && !plain {
            self.drawn();
        }
        Ok((said, false))
    }

    /// Does it work with the user's sign-ins?
    pub fn has_sign_ins(&self) -> bool {
        binary_name(get_str(&self.info, "profile")).starts_with(SIGNED_IN)
    }

    /// Until the page has had two frames. river ends the whole session when a window closes that it never
    /// showed (patches/river), and a Chromium stopped at once was one.
    fn drawn(&mut self) {
        const FRAMES: &str = "return Promise.race([new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))), new Promise(r => setTimeout(r, 2000))])";
        if self.connect().is_ok() {
            let _ = self.js(FRAMES, json!([]));
        }
    }

    /// Run it on the desktop and wait for its port.
    fn launch(&mut self, args: &[String], opens: Option<&str>) -> Result<i64> {
        let pid = connected(request("run", args))?["pid"].as_i64().unwrap_or(0);
        self.info["pid"] = json!(pid);
        self.save_info()?;
        if let Some(what) = opens {
            self.await_port(self.port, pid, what, 30.0)?;
        }
        Ok(pid)
    }

    fn await_port(&self, port: u16, pid: i64, what: &str, timeout: f64) -> Result<()> {
        let until = monotonic() + timeout;
        while !port_open(port) {
            if monotonic() > until || !alive(pid) {
                // What it said before it died: the reason is there, not in our timeout.
                let log = fs::read_to_string(self.root.join(format!("app-{pid}.log"))).unwrap_or_default();
                let lines: Vec<&str> = log.trim().lines().collect();
                let tail = lines[lines.len().saturating_sub(8)..].join("\n");
                bail!("{what} did not open port {port}; {}", if tail.is_empty() { "it wrote nothing".into() } else { format!("app-{pid}.log ends:\n{tail}") });
            }
            sleep(0.1);
        }
        Ok(())
    }

    fn start_firefox(&mut self, binary: &str, profile: &Path, plain: bool, url: &str, scheme: Option<&str>) -> Result<String> {
        // Never over a person's own settings: a file from before the first line said whose it is begins with this pref.
        let settings = profile.join("user.js");
        if fs::read_to_string(&settings).map_or_else(|e| e.kind() != ErrorKind::NotFound, |t| !t.starts_with(USER_JS) && !t.starts_with("user_pref(\"browser.aboutwelcome.enabled\", false);")) {
            return usage(format!("{} is not agent-desk's, and starting would replace it; use another folder for --profile", settings.display()));
        }
        let mut prefs = vec![
            ("browser.aboutwelcome.enabled", json!(false)), ("browser.startup.homepage_override.mstone", json!("ignore")),
            ("browser.shell.checkDefaultBrowser", json!(false)), ("browser.sessionstore.resume_from_crash", json!(false)),
            ("datareporting.policy.dataSubmissionPolicyBypassNotification", json!(true)), ("toolkit.telemetry.reportingpolicy.firstRun", json!(false)),
            ("browser.tabs.warnOnClose", json!(false)), ("signon.rememberSignons", json!(false)), ("zen.welcome-screen.seen", json!(true)),
            ("marionette.port", json!(self.port)), ("browser.download.folderList", json!(2)), ("browser.download.dir", json!(downloads())),
            ("browser.download.useDownloadDir", json!(true)), ("browser.download.always_ask_before_handling_new_types", json!(false)),
            // Always written, as the profile keeps the last one: dark, light, or as the desktop is.
            ("layout.css.prefers-color-scheme.content-override", json!(match scheme { Some("dark") => 0, Some(_) => 1, None => 2 })),
        ];
        let css = profile.join("chrome/userChrome.css");
        let ours = |text: String| text.starts_with(MIN_WIDTH_CSS.lines().next().unwrap_or_default());
        // Never a person's own stylesheet (one that can't be read included), nor its on/off pref.
        if fs::symlink_metadata(&css).is_err() || fs::read_to_string(&css).is_ok_and(ours) {
            fs::create_dir_all(profile.join("chrome"))?;
            fs::write(&css, MIN_WIDTH_CSS)?;
            prefs.push(("toolkit.legacyUserProfileCustomizations.stylesheets", json!(true)));
        }
        fs::write(&settings, USER_JS.to_owned() + "\n" + &prefs.iter().map(|(k, v)| format!("user_pref({}, {v});\n", json!(k))).collect::<String>())?;
        let profile_arg = profile.display().to_string();
        let mut args = strings(&["env", "MOZ_CRASHREPORTER_DISABLE=1", binary, "--no-remote"]);
        args.extend((!plain).then(|| "--marionette".into()));
        args.extend(strings(&["--profile", &profile_arg, if plain { url } else { "about:blank" }]));
        self.info = json!({"port": self.port, "profile": profile_arg, "binary": binary, "plain": plain});
        let pid = self.launch(&args, (!plain).then_some("Firefox"))?;
        if plain {
            return Ok(format!("started pid {pid} (plain: without automation)"));
        }
        // Firefox takes an unsigned extension only while it runs, so the first page waits for it.
        let recorder = write_recorder(profile)?;
        let mut m = Engine::Firefox(Marionette::new(self.port)?);
        m.cmd("WebDriver:NewSession", json!({"pageLoadStrategy": "none"}))?;
        // Refused by an older engine: `console` and `net` then say that they began late.
        let _ = m.cmd("Addon:Install", json!({"path": recorder, "temporary": true}));
        let gone = if url == "about:blank" { Ok(Value::Null) } else { m.cmd("WebDriver:Navigate", json!({"url": url})) };
        m.close();
        gone?;
        Ok(format!("started pid {pid} port {}", self.port))
    }

    /// Chromium with its DevTools port on 127.0.0.1 (as open to local processes as Marionette's).
    fn start_chromium(&mut self, binary: &str, profile: &Path, plain: bool, url: &str, extensions: &[String], scheme: Option<&str>) -> Result<String> {
        if let Some(e) = extensions.iter().find(|e| !Path::new(e).join("manifest.json").is_file()) {
            return usage(format!("{e} has no manifest.json: not an unpacked extension"));
        }
        let file = profile.join("Default/Preferences");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(profile.join("Default"))?;
        let mut prefs = read_json(&file).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
        for (group, key, value) in [
            ("download", "default_directory", json!(downloads())), ("download", "prompt_for_download", json!(false)),
            ("browser", "check_default_browser", json!(false)), ("profile", "exit_type", json!("Normal")), // no "restore pages?" after a kill
        ] {
            if !prefs[group].is_object() {
                prefs[group] = json!({});
            }
            prefs[group][key] = value;
        }
        // Else the second file of a page that saves several waits for a click on a browser prompt.
        let sites = &mut prefs["profile"]["default_content_setting_values"];
        if !sites.is_object() {
            *sites = json!({});
        }
        sites["automatic_downloads"] = json!(1);
        write_json(&file, &prefs)?;
        let profile_arg = profile.display().to_string();
        let mut args = strings(&[
            binary, &format!("--user-data-dir={profile_arg}"), "--no-first-run", "--no-default-browser-check", "--ozone-platform=wayland",
            // After a crash it asks to restore pages, in a window of its own over the page.
            "--disable-features=TranslateUI", "--password-store=basic", "--hide-crash-restore-bubble",
        ]);
        args.extend(scheme.map(|s| format!("--blink-settings=preferredColorScheme={}", if s == "dark" { 0 } else { 1 })));
        let mut load = extensions.to_vec();
        if !plain {
            args.extend([format!("--remote-debugging-port={}", self.port), "--remote-debugging-address=127.0.0.1".into()]);
            load.push(write_recorder(profile)?.display().to_string());
        }
        if !load.is_empty() {
            args.push(format!("--load-extension={}", load.join(",")));
        }
        args.push(url.into());
        self.info = json!({"port": self.port, "profile": profile_arg, "binary": binary, "plain": plain, "engine": "chromium", "extensions": extensions});
        let pid = self.launch(&args, (!plain).then_some("Chromium"))?;
        if !plain {
            let exe = std::env::var("AGENT_DESK_CHROMEDRIVER").ok().filter(|e| !e.is_empty()).map(PathBuf::from).or_else(|| which("chromedriver", None));
            let exe = exe.unwrap_or_else(|| home().join(".local/share/grabbit/bin/chromedriver")).display().to_string();
            let port = free_port()?;
            let driver = connected(request("run", &[exe, format!("--port={port}"), "--allowed-ips=127.0.0.1".into()]))
                .map_err(|e| anyhow!("chromedriver did not start ({e}); install it or set AGENT_DESK_CHROMEDRIVER"))?["pid"]
                .as_i64()
                .unwrap_or(0);
            self.info["driver_pid"] = json!(driver);
            self.info["driver_port"] = json!(port);
            self.save_info()?;
            self.await_port(port, driver, "chromedriver", 10.0)?;
        }
        let end = if plain { " (plain: without automation)".into() } else { format!(" port {}", self.port) };
        Ok(format!("started chromium pid {pid}{end}{}", extensions.iter().map(|e| format!("\nextension {e}")).collect::<String>()))
    }

    /// Loaded extensions with their ids and the pages to open, from the DevTools target list.
    pub fn extensions(&mut self) -> Result<String> {
        if !self.chromium() {
            return usage("extensions: only for a Chromium started with `browser start --binary chromium`");
        }
        let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for t in targets(self.port)? {
            if let Some(rest) = get_str(&t, "url").strip_prefix("chrome-extension://") {
                let id = rest.split('/').next().unwrap_or_default();
                found.entry(id.into()).or_default().push(format!("{}: chrome-extension://{rest}", get_str(&t, "type")));
            }
        }
        let mut rows = Vec::new();
        let mut row = |head: String, mut pages: Vec<String>| {
            pages.sort();
            pages.dedup();
            rows.push(head + &pages.iter().map(|p| format!("\n  {p}")).collect::<String>());
        };
        // Ours are listed even without a page or worker of their own.
        for src in self.info["extensions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let Ok(manifest) = read_json(&Path::new(src).join("manifest.json")) else { continue };
            let id = unpacked_id(src);
            let mut pages = found.remove(&id).unwrap_or_default();
            let own = [("popup", &manifest["action"]["default_popup"]), ("popup", &manifest["browser_action"]["default_popup"]),
                       ("options", &manifest["options_page"]), ("options", &manifest["options_ui"]["page"])];
            pages.extend(own.iter().filter_map(|(what, page)| Some(format!("{what}: chrome-extension://{id}/{}", page.as_str()?))));
            row(format!("{id} {} ({src})", get_str(&manifest, "name")), pages);
        }
        for (id, pages) in found {
            row(format!("{id} (built in or from the profile)"), pages);
        }
        Ok(if rows.is_empty() { "no extensions (one from the profile shows only while a page or worker of it is open)".into() } else { rows.join("\n") })
    }

    /// Quit cleanly, so it writes cookies and session to the profile first (a killed Firefox
    /// lost a fresh sign-in): Marionette's Quit, or closing its windows. Kill only if it hangs.
    pub fn stop(&mut self) -> Result<String> {
        self.close();
        if self.running() {
            let chromium = self.chromium();
            // Not to be had while a page loads or a prompt is open: then by its windows, too.
            let quits = !chromium && port_open(self.port) && Marionette::new(self.port).and_then(|mut m| {
                m.cmd("WebDriver:NewSession", json!({}))?;
                m.cmd("Marionette:Quit", json!({"flags": ["eAttemptQuit"]}))
            }).is_ok();
            let app = binary_name(self.binary()).split('-').next().unwrap_or_default().to_owned();
            let (until, mut closed) = (monotonic() + 15.0, Vec::new());
            while self.running() && monotonic() < until {
                if !quits || !port_open(self.port) {
                    // Its window may not be on screen yet: keep looking.
                    for w in connected(request("windows", &[]))?["windows"].as_array().into_iter().flatten() {
                        if get_str(w, "appId").to_lowercase().contains(&app) && !closed.contains(&w["id"]) {
                            connected(request("close", &[w["id"].to_string()]))?;
                            closed.push(w["id"].clone());
                        }
                    }
                }
                sleep(0.1);
            }
            if self.running() {
                request("kill", &[self.pid().to_string()])?;
            }
        }
        self.end_driver();
        let _ = fs::remove_file(self.root.join("browser.json"));
        if let Some(info) = self.info.as_object_mut() {
            info.retain(|k, _| matches!(k.as_str(), "profile" | "binary" | "extensions"));
        }
        Ok("stopped".into())
    }

    pub fn connect(&mut self) -> Result<()> {
        if !self.explicit && !self.running() {
            bail!("no agent browser is running; run `agent-desk browser start`");
        }
        if !port_open(self.port) {
            if self.plain_run() && self.running() {
                bail!("the browser runs without automation (sign-in); `browser start` after it");
            }
            bail!("no browser on port {}; run `agent-desk browser start`", self.port);
        }
        self.take_turn()?;
        if self.info["port"] != self.port {
            self.info = json!({}); // not the browser this session started
        }
        let session = self.info["session"].as_str().map(str::to_owned);
        self.engine = Some(if self.chromium() {
            Engine::Chromium(ChromeDriver::new(self.port, self.info["driver_port"].as_u64().unwrap_or(0) as u16, session.clone())?)
        } else {
            Engine::Firefox(Marionette::new(self.port)?)
        });
        // Flat: Marionette ignores the W3C {capabilities: {alwaysMatch}} form. 'ignore' leaves a
        // page's alert open for `dialog`; the default dismisses it at the next command.
        // The time a page gets to answer is less than the one an answer from the browser gets.
        let timeouts = json!({"pageLoad": LOAD_MS, "script": 30_000});
        let began = self.cmd("WebDriver:NewSession", json!({"pageLoadStrategy": "eager", "unhandledPromptBehavior": "ignore", "timeouts": timeouts}));
        // It waits for a page that is loading, and forever under a prompt.
        if !self.chromium() && began.as_ref().is_err_and(|e| e.is::<std::io::Error>()) {
            bail!("Firefox takes no commands while a page is still loading or a prompt of its own is open, such as a site's sign-in: `agent-desk shot` shows which, `agent-desk key Escape` ends either");
        }
        began?;
        // A session left in chrome scope fails every content command with "privileged scope".
        self.cmd("Marionette:SetContext", json!({"value": "content"}))?;
        // Not Browser.setDownloadBehavior: it saves over a file of the same name. The profile's
        // preferences send downloads to `downloads()`, each under a name of its own.
        if let Some(Engine::Chromium(c)) = &self.engine
            && c.session != session
        {
            self.info["session"] = json!(c.session);
            self.save_info()?;
        }
        self.handles = self.window_handles()?;
        let known = self.handles.contains(&self.state.handle);
        if known {
            self.to_tab(&self.state.handle.clone())?;
            if self.dialog().is_some() {
                return Ok(()); // the URL can't be read under an alert: stay on this tab
            }
        }
        let mut url = self.url();
        // Marionette's names for tabs last one session; it starts in the tab that is shown.
        if !known && !self.state.handle.is_empty() && self.chromium() {
            self.lost = Some("the tab these commands worked in is closed; `browser tabs` lists the others".into());
        }
        if !known || url.is_none() {
            if url.is_none() {
                // A privileged tab: use the last ordinary one.
                for h in self.handles.clone().iter().rev() {
                    self.to_tab(h)?;
                    url = self.url();
                    if url.is_some() {
                        break;
                    }
                }
            }
            self.state.handle = self.cmd("WebDriver:GetWindowHandle", json!({}))?.as_str().unwrap_or_default().into();
            if strip_fragment(url.as_deref().unwrap_or_default()) != strip_fragment(&self.state.url) {
                self.state.frame.clear();
            }
        }
        let frame = path_name(&self.state.frame);
        self.enter_frame()?;
        if self.state.frame.is_empty() && !frame.is_empty() && self.lost.is_none() {
            self.lost = Some(format!("frame {frame} is gone; commands work in the page itself now"));
        }
        Ok(())
    }

    pub fn close(&mut self) {
        if self.engine.is_none() {
            return;
        }
        if let Ok(url) = self.cmd("WebDriver:GetCurrentURL", json!({})) {
            self.state.url = url.as_str().unwrap_or_default().into();
        }
        if let Some(mut engine) = self.engine.take() {
            engine.close();
        }
        let _ = self.save_state();
    }

    /// Hand the window to the person for a sign-in. Google and Cloudflare refuse one while
    /// Marionette runs (navigator.webdriver is true), so the same profile restarts without
    /// it, the person signs in under Take control, and it restarts with it on that page. The
    /// session cookies stay in the profile.
    pub fn signin(&mut self, url: &str, message: &str) -> Result<String> {
        let scheme = self.info["scheme"].as_str().map(str::to_owned);
        self.stop()?;
        self.start(Launch { plain: true, url: Some(url), ..Launch::default() })?;
        let message = if message.is_empty() { format!("Please sign in at {url}, then press Resume") } else { message.to_owned() };
        // Take control only: View would return at once and end the sign-in.
        let answer = crate::steps::ask(&message, true, 1800.0, true);
        // Back under Marionette even if the request was dismissed.
        if let Err(e) = self.stop().and_then(|_| self.start(Launch { url: Some(url), scheme: scheme.as_deref(), ..Launch::default() })) {
            let answer = answer.unwrap_or_else(|e| e.to_string());
            bail!("{answer}; the browser still runs without automation ({e}). After Resume: `agent-desk browser start`");
        }
        let answer = answer?;
        self.connect()?;
        self.settle(8.0);
        Ok(format!("{answer}; back under automation at {}\n{}", self.url().unwrap_or_default(), self.in_view()?))
    }
}

/// The recorder: a small unpacked extension that runs hook.js before a page's own scripts, so
/// `console`, `net` and `report` see what goes wrong while it loads. Without it recording
/// begins with the first command on a page.
fn write_recorder(profile: &Path) -> Result<PathBuf> {
    let dir = profile.join("agent-desk-recorder");
    fs::create_dir_all(&dir)?;
    let manifest = json!({
        "manifest_version": 3, "name": "agent-desk recorder", "version": "1.0",
        "description": "Lets agent-desk see errors and requests from while a page loads. In this browser profile only.",
        "browser_specific_settings": {"gecko": {"id": "recorder@agent-desk"}},
        "host_permissions": ["<all_urls>"],
        "content_scripts": [{"matches": ["<all_urls>"], "js": ["record.js"], "run_at": "document_start", "world": "MAIN",
                             "all_frames": true, "match_about_blank": true, "match_origin_as_fallback": true}],
    });
    fs::write(dir.join("manifest.json"), manifest.to_string())?;
    File::create(dir.join("record.js"))?.write_all(scripts::RECORDER.as_bytes())?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(info: Value) -> Browser {
        Browser {
            root: "/run/user/1/agent-desk".into(), info, port: 1, explicit: true, state: State::default(), engine: None, handles: vec![], early: false,
            turn: None, claim: Value::Null, lost: None, beyond: 0,
        }
    }

    #[test]
    fn a_profile_for_each_session() {
        let main = Path::new("/run/user/1/agent-desk");
        assert!(default_profile(main, false).ends_with("agent-desk/firefox"));
        assert!(default_profile(&main.join("sessions/x"), true).ends_with("agent-desk/sessions/x/chromium"));
    }

    #[test]
    fn running_means_our_profile_in_that_process() {
        let me = std::process::id();
        assert!(!with(json!({})).running());
        assert!(!with(json!({"pid": me, "profile": "/p"})).running(), "a reused pid");
        assert!(!with(json!({"pid": 0, "profile": ""})).running());
        assert_eq!((with(json!({})).binary(), with(json!({"binary": "/usr/bin/chromium"})).chromium()), ("firefox", true));
    }

    #[test]
    fn numbers_keep_what_they_were_printed_as() {
        let one = |name: &str| [(1, ("button".to_owned(), name.to_owned(), "Ada".to_owned()))];
        let mut s = State { handle: "h".into(), ..State::default() };
        s.printed(one("Save"));
        s.printed([(2, ("link".to_owned(), "x".to_owned(), String::new()))]);
        assert_eq!(s.known(1).unwrap().1, "Save", "not printed again");
        s.printed(one("Delete"));
        assert_eq!(s.known(1).unwrap().1, "Delete");
        s.handle = "another".into();
        assert!(s.known(2).is_some(), "Firefox has a new name for the tab in each session");
        let file = std::env::temp_dir().join(format!("agent-desk-state-{}.json", std::process::id()));
        s.frame = vec![8];
        s.save(&file).unwrap();
        let back = State::load(&file);
        assert_eq!((back.known(1), back.frame.as_slice(), back.handle.as_str()), (s.known(1), &[8][..], "another"));
        fs::remove_file(file).unwrap();
    }
}
