//! The processes a session owns: spawning, exit codes and ending a whole group.

use super::*;

const KEEP_EXITED: usize = 200; // apps whose exit code `wait exit` and `ps` can still tell
const PATIENCE: f64 = 3.0; // seconds an app has to end once asked, before it is killed

/// An owned child: its own session and process group.
pub(super) struct Proc {
    child: Child,
    pub(super) program: String,
    log: String,                      // the name of its log, without .log
    exited: Option<OwnedFd>,          // a pidfd: readable once it exits, dropped once that is seen
    pub(super) app: bool,             // started by run/obsidian: the only ones `kill` may end
    pub(super) kitty: Option<String>, // its control socket, for `text`
    pub(super) obsidian: bool,        // the private one, on the vault; not just any Obsidian from `run`
    kill_at: Option<f64>,             // asked to end: killed when it still runs by then
}

impl Proc {
    pub(super) fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    pub(super) fn exit(&mut self) -> Option<i32> {
        let code = match self.child.try_wait() {
            Ok(Some(status)) => Some(status.code().unwrap_or_else(|| -std::os::unix::process::ExitStatusExt::signal(&status).unwrap_or(0))),
            Ok(None) => None,
            Err(_) => Some(-1),
        };
        if code.is_some() {
            self.exited = None;
        }
        code
    }

    pub(super) fn alive(&mut self) -> bool {
        self.exit().is_none()
    }

    /// Wait up to `timeout` seconds; true once it has exited.
    pub(super) fn wait(&mut self, timeout: f64) -> bool {
        let deadline = monotonic() + timeout;
        while self.alive() {
            let left = deadline - monotonic();
            if left <= 0.0 {
                return false;
            }
            match &self.exited {
                Some(fd) => _ = ready(&[(fd.as_raw_fd(), libc::POLLIN)], Duration::from_secs_f64(left)),
                None => sleep(left.min(0.02)),
            }
        }
        true
    }

    fn signal(&mut self, signal: libc::c_int) {
        if self.alive() {
            unsafe { libc::killpg(self.pid(), signal) };
        }
    }

    /// End its whole group and wait for that: asked first, killed after 3 s.
    pub(super) fn terminate(&mut self) {
        end(std::iter::once(self));
    }

}

/// End them all at once: one after another, five that ignore the request would take 15 s.
fn end<'a>(procs: impl Iterator<Item = &'a mut Proc>) {
    let mut procs: Vec<&mut Proc> = procs.collect();
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        procs.retain_mut(|p| p.alive());
        procs.iter_mut().for_each(|p| p.signal(signal));
        let until = monotonic() + PATIENCE;
        procs.iter_mut().for_each(|p| _ = p.wait(until - monotonic()));
    }
}

/// What still runs with this session's private runtime directory, bar this process, or only what
/// is in this process GROUP: apps that went
/// into the background, and all that a killed supervisor left. By their environment, since they
/// may have left every process group and parent we know. Each with a pidfd taken before the look, so
/// a pid that is reused meanwhile isn't mistaken for it.
fn strays(root: &Path, group: Option<i32>) -> Vec<OwnedFd> {
    let mark = format!("XDG_RUNTIME_DIR={}/session", root.display());
    let is = |pid: u32| {
        let read = |what: &str| fs::read(format!("/proc/{pid}/{what}")).unwrap_or_default();
        // Another session can be started from a terminal in this one; it lives on.
        read("environ").split(|b| *b == 0).any(|v| v == mark.as_bytes()) && read("cmdline").split(|b| *b == 0).nth(1) != Some(b"_serve")
    };
    let all = fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
    let all = all.filter(|pid| *pid != std::process::id() && group.is_none_or(|g| unsafe { libc::getpgid(*pid as i32) } == g));
    all.filter_map(|pid| Some((pid, pidfd(pid)?))).filter(|(pid, _)| is(*pid)).map(|(_, fd)| fd).collect()
}

/// End those, and what they start meanwhile: asked first, then killed. How many there were.
pub fn end_strays(root: &Path) -> usize {
    let mut most = 0;
    for signal in [libc::SIGTERM, libc::SIGKILL, libc::SIGKILL] {
        let strays = strays(root, None);
        most = most.max(strays.len());
        for fd in &strays {
            unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), signal, std::ptr::null::<libc::siginfo_t>(), 0) };
        }
        let until = Instant::now() + Duration::from_secs(2);
        for fd in &strays {
            let _ = ready(&[(fd.as_raw_fd(), libc::POLLIN)], until.saturating_duration_since(Instant::now()));
        }
        if strays.is_empty() {
            break;
        }
    }
    most
}

/// None if the kernel has none to give: the exit is then seen by the next refresh.
fn pidfd(pid: u32) -> Option<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// Everything spawned, by an id that is never reused. One that has exited may be gone
/// from here, so an id that isn't found counts as exited.
#[derive(Default)]
pub(super) struct Procs {
    all: BTreeMap<usize, Proc>,
    next: usize,
}

impl Procs {
    fn add(&mut self, proc: Proc) -> usize {
        self.next += 1;
        self.all.insert(self.next, proc);
        self.next
    }

    /// The id the next one will have.
    pub(super) fn next_id(&self) -> usize {
        self.next + 1
    }

    pub(super) fn get(&mut self, id: usize) -> Result<&mut Proc> {
        self.all.get_mut(&id).ok_or_else(|| anyhow!("that process has ended"))
    }

    pub(super) fn alive(&mut self, id: Option<usize>) -> bool {
        id.and_then(|i| self.all.get_mut(&i)).is_some_and(Proc::alive)
    }

    pub(super) fn terminate(&mut self, id: Option<usize>) {
        if let Some(p) = id.and_then(|i| self.all.get_mut(&i)) {
            p.terminate();
        }
    }

    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut Proc> {
        self.all.values_mut()
    }

    /// Ask the app with this PID to end, and whatever else is in its group; `overdue` insists.
    /// Its id; None if nothing of it runs. A pid is only reused once its group is gone too, so
    /// one that lost its leader must show that it is ours.
    pub(super) fn kill(&mut self, pid: i32, root: &Path) -> Option<usize> {
        let (id, p) = self.all.iter_mut().rev().find(|(_, p)| p.app && p.pid() == pid)?;
        if !p.alive() && strays(root, Some(pid)).is_empty() {
            return None;
        }
        unsafe { libc::killpg(pid, libc::SIGTERM) };
        p.kill_at = Some(monotonic() + PATIENCE);
        Some(*id)
    }

    /// How one of the session's own ended: None while it runs.
    pub(super) fn end_of(&mut self, id: Option<usize>, root: &Path) -> Option<String> {
        let p = id.and_then(|i| self.all.get_mut(&i))?;
        let code = p.exit()?;
        let how = if code < 0 { format!("was killed by signal {}", -code) } else { format!("exited {code}") };
        let log = root.join(format!("{}.log", p.log));
        let text = fs::read(&log).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        // river says why it crashed first and dumps its stack after that; others end with it.
        let why = text.lines().find_map(|l| l.split_once(" panic: ")).map(|(_, why)| why).or(text.lines().rfind(|l| !l.trim().is_empty()));
        let why = why.map(|w| format!(": {}", w.trim().chars().take(200).collect::<String>())).unwrap_or_default();
        Some(format!("{how}{why}; see {}", log.display()))
    }

    /// (id, pidfd) of what still runs, to poll for exits.
    pub(super) fn exits(&self) -> Vec<(usize, RawFd)> {
        self.all.iter().filter_map(|(id, p)| Some((*id, p.exited.as_ref()?.as_raw_fd()))).collect()
    }

    /// The apps while they still have a desktop, then the rest.
    pub(super) fn terminate_all(&mut self) {
        end(self.all.values_mut().filter(|p| p.app));
        end(self.all.values_mut());
    }

    /// Kill what was asked to end and didn't.
    pub(super) fn overdue(&mut self, root: &Path) {
        for p in self.all.values_mut().filter(|p| p.kill_at.is_some_and(|at| monotonic() > at)) {
            p.kill_at = None;
            if p.alive() || !strays(root, Some(p.pid())).is_empty() {
                unsafe { libc::killpg(p.pid(), libc::SIGKILL) };
            }
        }
    }

    /// Forget exited helpers (each `clip set` starts one) and the oldest exited apps:
    /// kept for ever, they would fill the status every client reads.
    pub(super) fn prune(&mut self, keep: &[Option<usize>]) {
        self.all.retain(|id, p| p.app || keep.contains(&Some(*id)) || p.alive());
        let gone: Vec<usize> = self.all.iter_mut().filter_map(|(id, p)| (p.app && !p.alive()).then_some(*id)).collect();
        for id in gone.iter().take(gone.len().saturating_sub(KEEP_EXITED)) {
            self.all.remove(id);
        }
    }
}

impl Desktop {
    pub(super) fn spawn(&mut self, args: &[String], env: &Env, name: &str) -> Result<usize> {
        self.spawn_in(args, env, name, &home())
    }

    pub(super) fn spawn_in(&mut self, args: &[String], env: &Env, name: &str, cwd: &Path) -> Result<usize> {
        self.spawn_with(args, env, name, cwd, Stdio::null())
    }

    pub(super) fn spawn_reading(&mut self, args: &[String], env: &Env, name: &str, input: File) -> Result<usize> {
        self.spawn_with(args, env, name, &home(), input.into())
    }

    fn spawn_with(&mut self, args: &[String], env: &Env, name: &str, cwd: &Path, input: Stdio) -> Result<usize> {
        let path = self.root.join(format!("{name}.log"));
        let log = OpenOptions::new().create(true).append(true).mode(0o600).open(&path)?;
        let mut cmd = Command::new(&args[0]);
        cmd.args(&args[1..])
            .env_clear()
            .envs(env)
            .current_dir(cwd)
            .stdin(input)
            .stdout(log.try_clone()?)
            .stderr(log);
        new_session(&mut cmd);
        if clipboard::BRIDGE.contains(&name) {
            // With the host's environment, `end_strays` wouldn't find what a killed supervisor left.
            unsafe { std::os::unix::process::CommandExt::pre_exec(&mut cmd, || if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }) };
        }
        let child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow!("{}: no such program", args[0]),
            _ => anyhow!("{}: {e}", args[0]),
        })?;
        let exited = pidfd(child.id());
        Ok(self.procs.add(Proc { child, program: args[0].clone(), log: name.to_owned(), exited, app: false, kitty: None, obsidian: false, kill_at: None }))
    }

    pub(super) fn wait_file(&mut self, path: &Path, id: usize, timeout: f64) -> Result<()> {
        let deadline = monotonic() + timeout;
        while monotonic() < deadline {
            if let Some(end) = self.procs.end_of(Some(id), &self.root) {
                bail!("{} {end}", self.procs.get(id)?.program);
            }
            if path.exists() {
                return Ok(());
            }
            if STOP.load(Ordering::SeqCst) {
                bail!("stopped while it was starting");
            }
            sleep(0.005);
        }
        bail!("timed out waiting for {}; see {}", path.display(), self.root.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(program: &str, app: bool) -> Proc {
        let mut cmd = Command::new(program);
        new_session(cmd.arg("30"));
        let child = cmd.spawn().unwrap();
        let exited = pidfd(child.id());
        Proc { child, program: program.into(), log: String::new(), exited, app, kitty: None, obsidian: false, kill_at: None }
    }

    #[test]
    fn exited_helpers_are_forgotten_and_apps_are_not() {
        let mut procs = Procs::default();
        let (helper, app, river, live) =
            (procs.add(started("true", false)), procs.add(started("true", true)), procs.add(started("true", false)), procs.add(started("sleep", false)));
        for id in [helper, app, river] {
            assert!(procs.get(id).unwrap().wait(5.0));
        }
        procs.prune(&[Some(river)]);
        assert!(procs.get(helper).is_err() && !procs.alive(Some(helper)), "an id that is gone counts as exited");
        assert_eq!(procs.get(app).unwrap().exit(), Some(0), "`wait exit` still finds it");
        assert!(procs.get(river).is_ok() && procs.alive(Some(live)));
        assert_eq!(procs.exits().len(), 1);
        let next = procs.add(started("true", false));
        assert!(next > live, "ids are never reused");
        procs.terminate_all();
        assert!(!procs.alive(Some(live)));
    }

    #[test]
    fn what_ignores_the_request_is_killed_all_at_once() {
        let mut procs = Procs::default();
        for app in [true, true, true, false] {
            let mut cmd = Command::new("sh");
            new_session(cmd.args(["-c", "trap '' TERM; echo; while :; do sleep 1; done"]).stdout(Stdio::piped()));
            let mut child = cmd.spawn().unwrap();
            child.stdout.take().unwrap().read_exact(&mut [0]).unwrap(); // it has set the trap
            let exited = pidfd(child.id());
            procs.add(Proc { child, program: "sh".into(), log: String::new(), exited, app, kitty: None, obsidian: false, kill_at: None });
        }
        let began = Instant::now();
        procs.terminate_all();
        assert!(procs.iter_mut().all(|p| p.exit() == Some(-9)));
        assert!(began.elapsed() < Duration::from_secs(8), "{:?}", began.elapsed());
    }

    #[test]
    fn strays_are_found_by_their_runtime_directory() {
        let root = std::env::temp_dir().join(format!("ad-strays-{}", std::process::id()));
        let sleeper = |dir: PathBuf, seconds: &str| Command::new("sleep").arg(seconds).env("XDG_RUNTIME_DIR", dir).spawn().unwrap();
        let (mut ours, mut other) = (sleeper(root.join("session"), "31"), sleeper(root.join("session2"), "32"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("_serve"), "read x").unwrap();
        let mut nested = Command::new("sh").arg("_serve").current_dir(&root).env("XDG_RUNTIME_DIR", root.join("session")).stdin(Stdio::piped()).spawn().unwrap();
        sleep(0.1);
        assert_eq!(end_strays(&root), 1);
        assert_eq!(ours.wait().unwrap().code(), None);
        assert!(matches!(nested.try_wait(), Ok(None)), "the supervisor of a session started from this one");
        assert!(matches!(other.try_wait(), Ok(None)), "another session's");
        nested.kill().unwrap();
        nested.wait().unwrap();
        fs::remove_dir_all(&root).unwrap();
        other.kill().unwrap();
        other.wait().unwrap();
    }
}
