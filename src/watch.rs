//! State, pushed: the supervisor sends `watch` clients one complete status line on
//! connect and another on every change, so nothing has to ask on a timer.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::util::*;

const LINE_LIMIT: usize = 1024 * 1024;

/// The supervisor's side of one `watch` client. Writes never block: a client that
/// reads slowly skips states, but the next line it gets is always the current one.
pub struct Watcher {
    pub sock: UnixStream,
    out: Vec<u8>,
    behind: bool,
}

impl Watcher {
    pub fn new(sock: UnixStream) -> Result<Self> {
        sock.set_nonblocking(true)?;
        Ok(Self { sock, out: Vec::new(), behind: false })
    }

    pub fn wants_write(&self) -> bool {
        !self.out.is_empty()
    }

    /// Send the current state, or remember to once the last line is out. False: client gone.
    pub fn push(&mut self, line: &str) -> bool {
        if self.wants_write() {
            self.behind = true;
            return true;
        }
        self.behind = false;
        self.out = format!("{line}\n").into_bytes();
        self.flush()
    }

    fn flush(&mut self) -> bool {
        while !self.out.is_empty() {
            match (&self.sock).write(&self.out) {
                Ok(0) => return false,
                Ok(n) => drop(self.out.drain(..n)),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }

    /// The socket is writable again: finish the line, then catch up. False: client gone.
    pub fn resume(&mut self, current: &str) -> bool {
        self.flush() && (self.wants_write() || !self.behind || self.push(current))
    }

    /// A client has nothing to say: one that closed, or that sends anything, is dropped.
    pub fn connected(&self) -> bool {
        matches!((&self.sock).read(&mut [0u8; 1]), Err(e) if waits(&e))
    }
}

/// Nothing to read or no room to write just now, rather than an end.
pub fn waits(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted)
}

/// Discard some of what a non-blocking socket holds; poll says if there is more, so a
/// sender that never stops can't keep the caller here. False: the other end closed it.
pub fn drain(mut sock: &UnixStream) -> bool {
    match sock.read(&mut [0u8; 65536]) {
        Ok(n) => n > 0,
        Err(e) => waits(&e),
    }
}

/// A state without what changes by itself: a claim counting down isn't news.
pub fn news(state: &Value) -> Value {
    let mut news = state.clone();
    if let Some(claim) = news["claim"].as_object_mut() {
        claim.remove("expires_in");
    }
    news
}

/// Does this session's supervisor know `watch` and `look`?
pub fn pushes(root: &Path) -> bool {
    read_json(&root.join("status.json")).is_ok_and(|s| s["build"].is_string())
}

/// The client's side: one connection's stream of states.
pub struct Feed {
    sock: UnixStream,
    buf: Vec<u8>,
}

impl Feed {
    /// None: a supervisor from before `watch` (its status.json has no `build`). It isn't
    /// asked, since it answers an unknown command by releasing the agent's held input.
    pub fn open(root: &Path) -> Result<Option<Self>> {
        if !pushes(root) {
            return Ok(None); // not even connected to: hanging up counts as a failed command there
        }
        let mut sock = UnixStream::connect(root.join("control.sock"))?;
        sock.set_write_timeout(Some(Duration::from_secs(5)))?;
        sock.write_all(format!("{}\n", json!({"command": "watch", "args": []})).as_bytes())?;
        Ok(Some(Self { sock, buf: Vec::new() }))
    }

    /// The next state, or None after `timeout` seconds; one that isn't `ok` is a refusal
    /// (too many watchers). An error: the desktop stopped.
    pub fn next(&mut self, timeout: f64) -> Result<Option<Value>> {
        let until = monotonic() + timeout;
        let mut block = [0u8; 65536];
        loop {
            if let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=end).collect();
                return Ok(Some(serde_json::from_slice(&line)?));
            }
            if self.buf.len() > LINE_LIMIT {
                bail!("session response exceeds limit");
            }
            let left = until - monotonic();
            if left <= 0.0 {
                return Ok(None);
            }
            self.sock.set_read_timeout(Some(Duration::from_secs_f64(left.max(0.001))))?;
            match self.sock.read(&mut block) {
                Ok(0) => bail!("the agent desktop stopped"),
                Ok(n) => self.buf.extend_from_slice(&block[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// States for the CLI: pushed, or polled from a supervisor that can't (or won't) push.
pub struct States {
    root: PathBuf,
    feed: Option<Feed>,
    asked: bool,
}

impl States {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self { root: root.to_owned(), feed: Feed::open(root)?, asked: false })
    }

    pub fn next(&mut self, timeout: f64) -> Result<Option<Value>> {
        if let Some(feed) = &mut self.feed {
            match feed.next(timeout)? {
                Some(state) if state["ok"].as_bool() != Some(true) => self.feed = None, // refused: ask instead
                other => return Ok(other),
            }
        }
        if timeout <= 0.0 {
            return Ok(None);
        }
        if self.asked {
            sleep(timeout.min(0.2));
        }
        self.asked = true;
        request_at(&self.root, "status", &[]).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_watcher_skips_to_the_current_state() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut w = Watcher::new(ours).unwrap();
        let big = |n: usize| json!({"ok": true, "n": n, "pad": "x".repeat(400_000)}).to_string();
        for n in 0..50 {
            assert!(w.push(&big(n)), "never blocks, never drops a live client");
        }
        assert!(w.wants_write());
        let mut feed = Feed { sock: theirs, buf: Vec::new() };
        let mut seen = Vec::new();
        while seen.last() != Some(&49) {
            assert!(w.resume(&big(49)));
            if let Some(s) = feed.next(0.01).unwrap() {
                seen.push(s["n"].as_i64().unwrap());
            }
        }
        assert_eq!(seen, [0, 49]);
        assert!(!w.wants_write());
    }

    #[test]
    fn a_closed_end_is_noticed() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut w = Watcher::new(ours).unwrap();
        assert!(w.connected());
        drop(theirs);
        assert!(!w.connected());
        assert!(!w.push("{}"));

        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut feed = Feed { sock: theirs, buf: Vec::new() };
        assert!(feed.next(0.01).unwrap().is_none(), "quiet is a timeout, not an error");
        drop(ours);
        assert!(feed.next(1.0).is_err());
    }
}
