//! Paths, the control-socket client, process identity and small process helpers
//! shared by the CLI, the supervisor and the pane.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

pub type Env = BTreeMap<String, String>;

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn env_dir(key: &str, fallback: &str) -> PathBuf {
    std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(fallback))
}

pub fn runtime() -> PathBuf {
    if let Some(base) = std::env::var_os("AGENT_DESK_RUNTIME").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(base);
        let base = match base.strip_prefix("~") {
            Ok(rest) => home().join(rest),
            Err(_) => base,
        };
        return std::path::absolute(&base).unwrap_or(base);
    }
    let run = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
    run.join("agent-desk")
}

/// The session every command uses unless one is named: it lives in the base
/// runtime dir itself, the others in `sessions/NAME` below it.
pub const MAIN: &str = "main";

/// The runtime dir all sessions share: `runtime()` without its `sessions/NAME`.
pub fn base_of(root: &Path) -> PathBuf {
    match (root.parent(), session_of(root)) {
        (Some(dir), name) if name != MAIN => dir.parent().unwrap_or(dir).to_path_buf(),
        _ => root.to_path_buf(),
    }
}

/// The session a runtime dir belongs to.
pub fn session_of(root: &Path) -> String {
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let named = root.parent().and_then(Path::file_name).is_some_and(|d| d == "sessions");
    if named && check_name(&name).is_ok() { name } else { MAIN.into() }
}

pub fn session_root(base: &Path, name: &str) -> PathBuf {
    if name == MAIN { base.to_path_buf() } else { base.join("sessions").join(name) }
}

/// Session names become directories, socket paths (108 bytes at most) and vault
/// config folders, so they stay short and plain.
pub fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 24
        && !name.starts_with('-')
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !ok || name == "all" {
        bail!("bad session name {name:?}: 1..24 of a-z 0-9 - _, not starting with -, and not \"all\"");
    }
    Ok(())
}

/// `main`, then every named session with a runtime dir (running or stopped), by name.
pub fn session_names(base: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(base.join("sessions"))
        .map(|dir| {
            dir.flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n != MAIN && check_name(n).is_ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names.insert(0, MAIN.into());
    names
}

/// status.json and control.sock outlive a killed supervisor; its process does not.
pub fn supervisor_alive(root: &Path) -> bool {
    let Ok(record) = read_json(&root.join("supervisor.json")) else { return false };
    let (Some(pid), Some(start)) = (record["pid"].as_i64(), record["starttime"].as_str()) else { return false };
    process_identity(pid).ok().as_deref() == Some(start)
}

/// Where a session keeps what must outlast it (browser and Obsidian profiles):
/// main's own dir is `state_dir()`, as before there were others.
pub fn session_state(root: &Path) -> PathBuf {
    match session_of(root).as_str() {
        MAIN => state_dir(),
        name => state_dir().join("sessions").join(name),
    }
}

/// `~/.local/state/agent-desk`: profiles, the xdg-open shim, pane.log.
pub fn state_dir() -> PathBuf {
    env_dir("XDG_STATE_HOME", ".local/state").join("agent-desk")
}

/// `~/.config/agent-desk`: the pane's style.css.
pub fn config_dir() -> PathBuf {
    env_dir("XDG_CONFIG_HOME", ".config").join("agent-desk")
}

/// The host's config/cache dirs. Reach runs with private ones (its config),
/// but apps must read the user's real GTK/dconf/fontconfig/app settings.
pub fn app_dirs() -> [(&'static str, String); 2] {
    [
        ("XDG_CONFIG_HOME", env_dir("XDG_CONFIG_HOME", ".config").display().to_string()),
        ("XDG_CACHE_HOME", env_dir("XDG_CACHE_HOME", ".cache").display().to_string()),
    ]
}

pub fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() || info.uid() != unsafe { libc::getuid() } || info.mode() & 0o7777 != 0o700 {
        bail!("{} must be an owned directory with mode 0700", path.display());
    }
    Ok(())
}

/// Atomic: a temp file beside it (same name, `.tmp` suffix), mode 0600, renamed over.
pub fn write_json(path: &Path, value: &Value) -> Result<()> {
    let temp = path.with_extension("tmp");
    fs::write(&temp, serde_json::to_vec(value)?)?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&temp, path)?;
    Ok(())
}

pub fn read_json(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// starttime from /proc/PID/stat: disambiguates reused PIDs (comm may hold spaces or ')').
pub fn process_identity(pid: i64) -> Result<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let rest = stat.rsplit_once(')').map(|(_, r)| r).ok_or_else(|| anyhow!("bad /proc/{pid}/stat"))?;
    rest.split_whitespace().nth(19).map(str::to_owned).ok_or_else(|| anyhow!("bad /proc/{pid}/stat"))
}

pub fn receive_line(sock: &mut impl Read, limit: usize) -> Result<Value> {
    let mut data = Vec::new();
    let mut block = [0u8; 65536];
    while !data.contains(&b'\n') {
        let n = sock.read(&mut block[..(limit + 1 - data.len()).min(65536)])?;
        if n == 0 {
            bail!("session closed the connection");
        }
        data.extend_from_slice(&block[..n]);
        if data.len() > limit {
            bail!("message exceeds {} KB", limit / 1024);
        }
    }
    let line = data.split(|&b| b == b'\n').next().unwrap_or_default();
    Ok(serde_json::from_slice(line)?)
}

/// A socket whose reads and writes share one deadline. Per-call timeouts reset on
/// every byte, so a client dripping one byte at a time could hold a single-threaded
/// server for hours; this caps the whole exchange.
pub struct Deadline<'a> {
    pub sock: &'a UnixStream,
    pub until: Instant,
}

impl Deadline<'_> {
    fn arm(&self, write: bool) -> io::Result<()> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "client too slow: deadline passed"));
        }
        if write { self.sock.set_write_timeout(Some(left)) } else { self.sock.set_read_timeout(Some(left)) }
    }

    fn timed<T>(r: io::Result<T>) -> io::Result<T> {
        r.map_err(|e| match e.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => io::Error::new(io::ErrorKind::TimedOut, "client too slow: deadline passed"),
            _ => e,
        })
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.arm(false)?;
        Self::timed((&mut &*self.sock).read(buf))
    }
}

impl Write for Deadline<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.arm(true)?;
        Self::timed((&mut &*self.sock).write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Did connecting fail because no supervisor is listening (stopped desktop)?
pub fn not_running(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused))
}

/// One request to the supervisor. Errors from the supervisor become this error's text.
pub fn request_at(root: &Path, command: &str, args: &[String]) -> Result<Value> {
    request_within(root, command, args, 90.0) // a big copy or a slow app may take its time
}

/// `request_at` that gives up on a busy supervisor after `timeout` seconds.
pub fn request_within(root: &Path, command: &str, args: &[String], timeout: f64) -> Result<Value> {
    let claim = std::env::var("AGENT_DESK_CLAIM").ok().filter(|c| !c.is_empty());
    let result = request_with(root, command, args, claim.as_deref(), timeout);
    // A supervisor from before sessions compares the whole variable: offer it each token.
    match (&result, &claim) {
        (Err(e), Some(all)) if all.contains(',') && e.to_string().contains("claimed by ") => {
            all.split(',').map(|one| request_with(root, command, args, Some(one), timeout)).find(Result::is_ok).unwrap_or(result)
        }
        _ => result,
    }
}

/// The longest request a supervisor reads (64 KB before API 2).
pub const REQUEST_LIMIT: usize = 1024 * 1024;

fn request_with(root: &Path, command: &str, args: &[String], claim: Option<&str>, timeout: f64) -> Result<Value> {
    let mut sock = UnixStream::connect(root.join("control.sock"))?;
    sock.set_read_timeout(Some(Duration::from_secs_f64(timeout)))?;
    sock.set_write_timeout(Some(Duration::from_secs_f64(timeout)))?;
    // The pane's runner sets this for the user's own run/close/focus: those skip the
    // agent's claim and pause gates. Advisory, like the history (same uid).
    let user = std::env::var("AGENT_DESK_AS_USER").is_ok_and(|v| v == "1");
    // `run` starts the app here, not wherever the desktop happened to be started.
    let cwd = std::env::current_dir().ok().map(|d| d.display().to_string());
    let msg = serde_json::json!({"command": command, "args": args, "claim": claim, "user": user, "cwd": cwd});
    let msg = format!("{msg}\n");
    if msg.len() > REQUEST_LIMIT {
        bail!("too long for one request ({} KB); for the clipboard use `clip set --file PATH`", msg.len() / 1024);
    }
    sock.write_all(msg.as_bytes())?;
    let result = receive_line(&mut sock, 1024 * 1024)?;
    if result["ok"].as_bool() != Some(true) {
        bail!("{}", result["error"].as_str().unwrap_or("session request failed"));
    }
    Ok(result)
}

pub fn request(command: &str, args: &[String]) -> Result<Value> {
    request_at(&runtime(), command, args)
}

/// The supervisor has its own working directory, so paths leave the client absolute.
pub fn absolute(path: &str) -> Result<String> {
    Ok(std::path::absolute(path)?.display().to_string())
}

/// A request's result, saying which session is stopped when none answers.
pub fn connected<T>(r: Result<T>) -> Result<T> {
    r.map_err(|e| if not_running(&e) { stopped() } else { e })
}

fn stopped() -> anyhow::Error {
    let root = runtime();
    let error = read_json(&root.join("error.json")).unwrap_or_default();
    let why = error["error"].as_str().map(|e| format!(" ({e})")).unwrap_or_default();
    match session_of(&root).as_str() {
        MAIN => anyhow!("agent desktop is stopped{why}; run agent-desk start"),
        name => anyhow!("session {name} is stopped{why}; run agent-desk -s {name} start"),
    }
}

pub fn strings<S: AsRef<str>>(items: &[S]) -> Vec<String> {
    items.iter().map(|s| s.as_ref().to_owned()).collect()
}

/// PATH lookup, like shutil.which.
pub fn which(name: &str, path: Option<&str>) -> Option<PathBuf> {
    if name.contains('/') {
        return Some(PathBuf::from(name)).filter(|p| is_executable(p));
    }
    let path = path.map(str::to_owned).or_else(|| std::env::var("PATH").ok())?;
    path.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join(name)).find(|p| is_executable(p))
}

pub fn is_executable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) else { return false };
    let ok = unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0;
    ok && path.is_file()
}

/// POSIX shell quoting, like shlex.quote.
pub fn shell_quote(word: &str) -> String {
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c)) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\"'\"'"))
    }
}

/// New session and process group for a child: every owned child is a group leader,
/// so killpg reaches whatever it forks.
pub fn new_session(cmd: &mut Command) -> &mut Command {
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    }
}

/// Run with captured output and a timeout (the child is killed when it expires).
pub fn run_timeout(cmd: &mut Command, timeout: Duration) -> Result<Output> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {program}"))?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let out_t = thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let err_t = thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err.read_to_end(&mut v);
        v
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} timed out after {} s", timeout.as_secs_f64());
        }
        thread::sleep(Duration::from_millis(10));
    };
    Ok(Output { status, stdout: out_t.join().unwrap_or_default(), stderr: err_t.join().unwrap_or_default() })
}

/// run_timeout that fails on a non-zero exit, with the program's stderr.
pub fn run_checked(cmd: &mut Command, timeout: Duration) -> Result<Output> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = run_timeout(cmd, timeout)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("{program} exited {}: {}", out.status.code().unwrap_or(-1), stderr.trim());
    }
    Ok(out)
}

/// (pid, uid) of a Unix socket's peer.
pub fn peer_cred(fd: RawFd) -> Result<(i32, u32)> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len)
    };
    if rc != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok((cred.pid, cred.uid))
}

/// One request on Reach's agent socket (SOCK_SEQPACKET: one datagram each way).
pub fn reach_request(env: &Env, command: &str) -> Result<Value> {
    let path = env.get("REACH_AGENT_SOCKET").ok_or_else(|| anyhow!("no Reach agent socket"))?;
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let sock = unsafe { OwnedFd::from_raw_fd(fd) };
    let timeout = libc::timeval { tv_sec: 5, tv_usec: 0 };
    for opt in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                opt,
                &timeout as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
    }
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_bytes();
    if bytes.len() >= addr.sun_path.len() {
        bail!("Reach agent socket path is too long");
    }
    for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = *src as libc::c_char;
    }
    let len = (std::mem::size_of::<libc::sa_family_t>() + bytes.len() + 1) as libc::socklen_t;
    if unsafe { libc::connect(sock.as_raw_fd(), &addr as *const _ as *const libc::sockaddr, len) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    if unsafe { libc::send(sock.as_raw_fd(), command.as_ptr() as *const libc::c_void, command.len(), 0) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut buf = vec![0u8; 1024 * 1024];
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr() as *mut libc::c_void, iov_len: buf.len() };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    let n = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if msg.msg_flags & libc::MSG_TRUNC != 0 {
        bail!("Reach response was truncated");
    }
    let result: Value = serde_json::from_slice(&buf[..n as usize])?;
    if result["ok"].as_bool() != Some(true) {
        bail!("{}", result["error"].as_str().unwrap_or("Reach command failed"));
    }
    Ok(result)
}

pub fn monotonic() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

pub fn epoch() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn sleep(seconds: f64) {
    if seconds > 0.0 {
        thread::sleep(Duration::from_secs_f64(seconds));
    }
}

pub fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("agent-desk"))
}

/// Which build a process runs: its binary's hash, readable even after an update deleted
/// the file. The version number doesn't move between builds.
pub fn build_of(pid: i64) -> Result<String> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(fs::read(format!("/proc/{pid}/exe"))?);
    Ok(digest.iter().take(6).map(|b| format!("{b:02x}")).collect())
}

/// Does this session's supervisor run another build than this command? An update
/// replaces the binary, never a session that is already running.
pub fn outdated(root: &Path, status: &Value) -> bool {
    // The usual case, without reading 16 MB: the same file.
    let file = |p: String| fs::metadata(p).map(|m| (m.dev(), m.ino())).ok();
    let pid = read_json(&root.join("supervisor.json")).ok().and_then(|r| r["pid"].as_i64()).unwrap_or(0);
    if file(format!("/proc/{pid}/exe")).is_some_and(|f| Some(f) == file("/proc/self/exe".into())) {
        return false;
    }
    let theirs = status["build"].as_str().map(str::to_owned).or_else(|| {
        build_of(pid).ok() // from before `build`
    });
    theirs.is_some_and(|t| build_of(std::process::id() as i64).is_ok_and(|ours| ours != t))
}

/// Python-style float formatting for values echoed into argv (`0.5`, `2.0`).
pub fn py_float(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e16 { format!("{v:.1}") } else { format!("{v}") }
}

pub fn get_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_paths_round_trip() {
        let base = Path::new("/run/user/1/agent-desk");
        assert_eq!(session_root(base, MAIN), base);
        let named = session_root(base, "fix-42");
        assert_eq!(named, Path::new("/run/user/1/agent-desk/sessions/fix-42"));
        assert_eq!((session_of(&named).as_str(), base_of(&named).as_path()), ("fix-42", base));
        assert_eq!((session_of(base).as_str(), base_of(base).as_path()), (MAIN, base));
    }

    #[test]
    fn session_names_stay_inside_the_runtime_dir() {
        for bad in ["", "..", "a/b", "A", "-x", "all", "a b", "a,b", "abcdefghijklmnopqrstuvwxy"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        for good in ["a", "main", "fix-42", "x_1"] {
            assert!(check_name(good).is_ok(), "{good:?}");
        }
    }
}
