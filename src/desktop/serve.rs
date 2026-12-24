//! The supervisor's loop: requests from the control socket one at a time, and the state pushed to
//! `watch` clients in between. It waits for no client: one that says nothing, or never reads its
//! reply, costs a place in a list.

use super::*;

const MAX_WATCHERS: usize = 32;
const MAX_CALLERS: usize = 64; // still talking; more wait in the socket's queue
const PATIENCE: Duration = Duration::from_secs(10); // for a caller to finish its request, or take its reply

pub(super) static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// Sleep until one of `fds` is ready or `timeout` passes; true where it is.
pub(super) fn ready(fds: &[(RawFd, libc::c_short)], timeout: Duration) -> Result<Vec<bool>> {
    let mut set: Vec<libc::pollfd> = fds.iter().map(|&(fd, events)| libc::pollfd { fd, events, revents: 0 }).collect();
    let ms = timeout.as_micros().div_ceil(1000) as i32; // rounded down, the last ms would spin
    if unsafe { libc::poll(set.as_mut_ptr(), set.len() as libc::nfds_t, ms) } < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e.into());
        }
        return Ok(vec![false; fds.len()]);
    }
    Ok(set.iter().map(|p| p.revents != 0).collect())
}

/// Reach's state socket: a line whenever a window, title, focus or desktop changes. Only
/// the wakeup is used; `list` also has geometry. None: an older Reach, or it hung up.
fn reach_events(root: &Path) -> Option<UnixStream> {
    let sock = UnixStream::connect(root.join("session/reach.sock")).ok()?;
    sock.set_nonblocking(true).ok()?;
    Some(sock)
}

/// A client whose request isn't whole yet.
struct Caller {
    sock: UnixStream,
    said: Vec<u8>,
    until: Instant,
}

impl Caller {
    fn new(sock: UnixStream) -> Result<Self> {
        let (_, uid) = peer_cred(sock.as_raw_fd())?;
        if uid != unsafe { libc::getuid() } {
            bail!("wrong user");
        }
        sock.set_nonblocking(true)?;
        Ok(Self { sock, said: Vec::new(), until: Instant::now() + PATIENCE })
    }

    /// Take what has come. The request once it is whole, or why there will be none; nothing
    /// to say to one that hung up.
    fn hear(&mut self) -> Option<Result<Value>> {
        let mut block = [0u8; 65536];
        let n = match (&self.sock).read(&mut block) {
            Ok(0) => return Some(Err(anyhow!("hung up"))),
            Ok(n) => n,
            Err(e) if waits(&e) => return None,
            Err(e) => return Some(Err(e.into())),
        };
        let end = block[..n].iter().position(|b| *b == b'\n');
        self.said.extend_from_slice(&block[..end.unwrap_or(n)]);
        if self.said.len() > REQUEST_LIMIT {
            return Some(Err(anyhow!("message exceeds {} KB", REQUEST_LIMIT / 1024)));
        }
        end.map(|_| serde_json::from_slice(&self.said).map_err(|e| anyhow!("a request is one line of JSON: {e}")))
    }
}

/// A reply on its way, or held back until a process has ended.
struct Reply {
    to: Watcher,
    text: String,
    after: Option<usize>,
    until: Instant,
}

impl Desktop {
    /// The reply to one request.
    fn answer(&mut self, message: &Value) -> Value {
        let Some(command) = message["command"].as_str() else {
            return json!({"ok": false, "error": "a request needs a \"command\""});
        };
        let word = |v: &Value| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string());
        let args: Vec<String> = match &message["args"] {
            Value::Array(all) => all.iter().map(word).collect(),
            Value::Null => Vec::new(),
            _ => return json!({"ok": false, "error": "\"args\" must be a list"}),
        };
        let user = message["user"].as_bool() == Some(true);
        let entry = self.describe(command, &args, user);
        // A mistake of ours in one command must not take the desktop and its windows along.
        let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.handle(command, &args, message["claim"].as_str(), user, message["cwd"].as_str().map(Path::new))
        }));
        let value = match handled {
            Ok(result) => result.unwrap_or_else(|e| json!({"ok": false, "error": e.to_string()})),
            Err(_) => json!({"ok": false, "error": format!("{command} failed inside agent-desk; see {}", self.root.join("supervisor.log").display())}),
        };
        if let Some((who, text, by)) = entry {
            let error = history::error_of(command, &value);
            // One refused because another holds the desktop is not that other's doing.
            let by = by.filter(|_| !error.is_some_and(|e| e.starts_with("agent desktop is claimed")));
            let _ = self.log_activity(&who, &text, by.as_deref(), error);
        }
        value
    }

    /// Let go of what an agent forgot. Failing is not worth the session. A timeout may leave the
    /// keys down on a live socket, so keep them held and try again in 5 s; any other error is a
    /// dead socket, where there is nothing left to release.
    fn release_forgotten(&mut self) {
        let Some(rfb) = self.rfb.as_mut().filter(|r| (!r.keys.is_empty() || r.buttons != 0) && monotonic() - r.last_input > 5.0) else { return };
        if let Err(e) = rfb.release() {
            say(format!("releasing held input failed: {e}"));
            let late = |e: &std::io::Error| matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut);
            if e.downcast_ref().is_some_and(late) {
                rfb.last_input = monotonic();
            } else {
                rfb.keys.clear();
                rfb.buttons = 0;
            }
        }
    }
}

struct Server<'a> {
    desktop: &'a mut Desktop,
    listener: UnixListener,
    callers: Vec<Caller>,
    replies: Vec<Reply>,
    watchers: Vec<Watcher>,
    reach: Option<UnixStream>,
    reach_tried: Instant,
    state: String,               // the last one read
    written: String,             // what status.json holds
    pushed: Value,               // what every watcher has seen, without what changes by itself
    refreshed: Option<Instant>,  // None: at once
    changed: bool,               // something was announced since
    trimmed: Instant,
    burst_until: Instant,
}

impl<'a> Server<'a> {
    fn new(desktop: &'a mut Desktop) -> Result<Self> {
        // Under its name only once it listens: between the two, a client was refused.
        let (new, path) = (desktop.root.join("control.new"), desktop.root.join("control.sock"));
        let _ = fs::remove_file(&new);
        let listener = UnixListener::bind(&new)?;
        fs::rename(&new, &path)?;
        listener.set_nonblocking(true)?;
        let (now, reach) = (Instant::now(), reach_events(&desktop.root));
        Ok(Self {
            desktop, listener, reach, callers: Vec::new(), replies: Vec::new(), watchers: Vec::new(), reach_tried: now, state: String::new(),
            written: String::new(), pushed: Value::Null, refreshed: None, changed: false, trimmed: now, burst_until: now,
        })
    }

    /// The state is refreshed when Reach or an app's exit says something changed, after every
    /// command, and once a second for what nothing announces (a move or resize, the pane
    /// opening, a claim lapsing). After a command also every 100 ms for a moment: its effect
    /// lands just after its reply.
    fn run(&mut self) -> Result<()> {
        while self.desktop.running && !STOP.load(Ordering::SeqCst) {
            let every = Duration::from_millis(match self.changed {
                true => 20, // a title that changes every frame doesn't need a `list` for each
                false if Instant::now() < self.burst_until => 100,
                false => 1000,
            });
            let left = self.refreshed.map_or(Duration::ZERO, |at| every.saturating_sub(at.elapsed()));
            if left.is_zero() {
                self.refresh()?;
                continue; // `every` is another now
            }
            self.desktop.release_forgotten();
            self.desktop.procs.overdue(&self.desktop.root);
            self.wait(left)?;
            if !self.desktop.procs.alive(self.desktop.river) {
                let end = self.desktop.procs.end_of(self.desktop.river, &self.desktop.root).unwrap_or_default();
                bail!("{}", self.desktop.crash().unwrap_or_else(|| format!("river, the compositor, {end}")));
            }
        }
        Ok(())
    }

    fn refresh(&mut self) -> Result<()> {
        self.changed = false;
        self.desktop.heal();
        let status = self.desktop.status()?;
        self.refreshed = Some(Instant::now()); // after a slow `list`, so commands get their turn
        self.state = status.to_string();
        if self.state != self.written {
            // A full disk costs the bar its news, not the user the desktop.
            match write_json(&self.desktop.root.join("status.json"), &status) {
                Ok(()) => self.written.clone_from(&self.state),
                Err(e) if !self.written.is_empty() => {
                    say(e);
                    self.written.clear(); // said once
                }
                Err(_) => {}
            }
        }
        let news = news(&status);
        if news != self.pushed {
            self.watchers.retain_mut(|w| w.push(&self.state));
            self.pushed = news;
        }
        if self.reach.is_none() && self.reach_tried.elapsed() >= Duration::from_secs(1) {
            self.reach_tried = Instant::now();
            self.reach = reach_events(&self.desktop.root);
        }
        if self.trimmed.elapsed() >= Duration::from_secs(1) {
            self.trimmed = Instant::now();
            history::trim_logs(&self.desktop.root);
        }
        Ok(())
    }

    /// Sleep until something happens, for `most` at the longest, and see to it.
    fn wait(&mut self, most: Duration) -> Result<()> {
        let exits = self.desktop.procs.exits();
        let writes = |w: &Watcher| if w.wants_write() { libc::POLLOUT } else { 0 };
        let mut fds = vec![
            (if self.callers.len() < MAX_CALLERS { self.listener.as_raw_fd() } else { -1 }, libc::POLLIN),
            (self.reach.as_ref().map_or(-1, |r| r.as_raw_fd()), libc::POLLIN),
        ];
        fds.extend(exits.iter().map(|&(_, fd)| (fd, libc::POLLIN)));
        fds.extend(self.watchers.iter().map(|w| (w.sock.as_raw_fd(), libc::POLLIN | writes(w))));
        fds.extend(self.replies.iter().map(|r| (r.to.sock.as_raw_fd(), writes(&r.to))));
        fds.extend(self.callers.iter().map(|c| (c.sock.as_raw_fd(), libc::POLLIN)));
        let mut ready = ready(&fds, most)?.into_iter();
        let mut next = || ready.next().unwrap_or(false);

        let (calls, reach_spoke) = (next(), next());
        if reach_spoke {
            self.changed = true;
            if !self.reach.as_ref().is_some_and(drain) {
                self.reach = None; // it drops a reader that was busy too long; the refresh reconnects
            }
        }
        for (id, _) in exits {
            if next() {
                self.changed = true;
                self.desktop.procs.alive(Some(id)); // drops its pidfd
            }
        }
        self.watchers.retain_mut(|w| !next() || (w.connected() && w.resume(&self.state)));
        let (now, procs) = (Instant::now(), &mut self.desktop.procs);
        self.replies.retain_mut(|r| {
            let ready = next();
            if r.after.is_some_and(|id| procs.alive(Some(id)) && now < r.until) {
                return !ready; // nothing was asked of it, so it hung up
            }
            let sent = if r.after.take().is_some() { r.to.push(&r.text) } else { r.to.resume("") };
            sent && r.to.wants_write() && now < r.until
        });
        let mut whole = Vec::new();
        for mut caller in std::mem::take(&mut self.callers) {
            match if next() { caller.hear() } else { None } {
                Some(request) => whole.push((caller.sock, request)),
                None if now > caller.until => whole.push((caller.sock, Err(anyhow!("no whole request within {} s", PATIENCE.as_secs())))),
                None => self.callers.push(caller),
            }
        }
        if calls {
            match self.listener.accept() {
                Ok((sock, _)) => self.callers.extend(Caller::new(sock)),
                Err(e) if waits(&e) => {}
                Err(e) => {
                    say(format!("could not take a request: {e}")); // out of files, say; it is asked again
                    sleep(0.05);
                }
            }
        }
        for (sock, request) in whole {
            if self.desktop.running && !STOP.load(Ordering::SeqCst) {
                self.serve(sock, request)?;
            }
        }
        Ok(())
    }

    fn serve(&mut self, sock: UnixStream, request: Result<Value>) -> Result<()> {
        let mut to = Watcher::new(sock)?;
        let message = match request {
            Ok(message) => message,
            Err(e) => {
                to.push(&json!({"ok": false, "error": e.to_string()}).to_string());
                return Ok(());
            }
        };
        let watch = message["command"] == "watch";
        let value = if watch && self.watchers.len() >= MAX_WATCHERS {
            json!({"ok": false, "error": format!("{MAX_WATCHERS} clients are watching already")})
        } else {
            self.desktop.answer(&message)
        };
        (self.changed, self.refreshed) = (true, None);
        self.burst_until = Instant::now() + Duration::from_millis(if self.reach.is_some() { 300 } else { 2000 });
        if let Some(id) = self.desktop.ending.take() {
            self.replies.push(Reply { to, text: value.to_string(), after: Some(id), until: Instant::now() + PATIENCE });
        } else if !to.push(&value.to_string()) {
            // gone
        } else if watch && value["ok"] == true {
            self.pushed = Value::Null; // it has seen this state, not the last one pushed
            self.watchers.push(to);
        } else if to.wants_write() {
            self.replies.push(Reply { to, text: String::new(), after: None, until: Instant::now() + PATIENCE });
        }
        Ok(())
    }
}

pub fn serve(root: PathBuf, reach: &str, width: u32, height: u32, wayvnc: &str, options: &Value) -> Result<()> {
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
    let me = std::process::id() as i64;
    write_json(&root.join("supervisor.json"), &json!({"pid": me, "starttime": process_identity(me)?}))?;
    let mut desktop = Desktop::new(root.clone(), reach, width, height, wayvnc, options["real_config"].as_bool() == Some(true));
    let outcome = desktop.start().and_then(|()| {
        let _ = desktop.log_activity("system", "Agent desktop started", None, None);
        Server::new(&mut desktop)?.run()
    });
    let failure = outcome.as_ref().err().map(ToString::to_string);
    if let Some(why) = &failure {
        let _ = write_json(&root.join("error.json"), &json!({"error": why}));
        say(why);
    }
    desktop.stop();
    stopped_state(&root, failure.as_deref());
    outcome
}

/// What the directory of a stopped session says, whoever stopped it.
pub fn stopped_state(root: &Path, failure: Option<&str>) {
    let state = json!({"ok": failure.is_none(), "running": false, "paused": false, "manual": false, "windows": [], "error": failure});
    let _ = write_json(&root.join("status.json"), &state);
    for name in ["control.sock", "supervisor.json"] {
        let _ = fs::remove_file(root.join(name));
    }
}
