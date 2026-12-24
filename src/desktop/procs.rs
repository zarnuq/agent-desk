//! The processes a session owns: spawning, exit codes and ending a whole group.

use super::*;

const KEEP_EXITED: usize = 200; // apps whose exit code `wait exit` and `ps` can still tell

/// An owned child: its own session and process group.
pub(super) struct Proc {
    child: Child,
    pub(super) program: String,
    exited: Option<OwnedFd>,          // a pidfd: readable once it exits, dropped once that is seen
    pub(super) app: bool,             // started by run/obsidian: the only ones `kill` may end
    pub(super) kitty: Option<String>, // its control socket, for `text`
    pub(super) obsidian: bool,        // the private one, on the vault; not just any Obsidian from `run`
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
            if monotonic() >= deadline {
                return false;
            }
            sleep(0.02);
        }
        true
    }

    /// End its whole group: asked first, killed after 3 s.
    pub(super) fn terminate(&mut self) {
        if !self.alive() {
            return;
        }
        let pid = self.pid();
        unsafe { libc::killpg(pid, libc::SIGTERM) };
        if !self.wait(3.0) {
            unsafe { libc::killpg(pid, libc::SIGKILL) };
            self.wait(3.0);
        }
    }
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

    /// The running app with this PID.
    pub(super) fn app(&mut self, pid: i32) -> Option<&mut Proc> {
        self.all.values_mut().filter(|p| p.app && p.pid() == pid).find_map(|p| p.alive().then_some(p))
    }

    /// (id, pidfd) of what still runs, to poll for exits.
    pub(super) fn exits(&self) -> Vec<(usize, RawFd)> {
        self.all.iter().filter_map(|(id, p)| Some((*id, p.exited.as_ref()?.as_raw_fd()))).collect()
    }

    pub(super) fn terminate_all(&mut self) {
        self.all.values_mut().rev().for_each(Proc::terminate);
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
        let child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow!("{}: no such program", args[0]),
            _ => anyhow!("{}: {e}", args[0]),
        })?;
        let exited = pidfd(child.id());
        Ok(self.procs.add(Proc { child, program: args[0].clone(), exited, app: false, kitty: None, obsidian: false }))
    }

    pub(super) fn wait_file(&mut self, path: &Path, id: usize, timeout: f64) -> Result<()> {
        let deadline = monotonic() + timeout;
        while monotonic() < deadline {
            let proc = self.procs.get(id)?;
            if let Some(code) = proc.exit() {
                bail!("{} exited {code}; see {}", proc.program, self.root.display());
            }
            if path.exists() {
                return Ok(());
            }
            sleep(0.05);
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
        Proc { child, program: program.into(), exited, app, kitty: None, obsidian: false }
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
}
