//! The supervisor's loop: one request at a time from the control socket, and the
//! state pushed to `watch` clients in between.

use super::*;
pub(super) const MAX_WATCHERS: usize = 32;

pub(super) static STOP: AtomicBool = AtomicBool::new(false);

pub(super) extern "C" fn on_signal(_: libc::c_int) {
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
pub(super) fn reach_events(root: &Path) -> Option<UnixStream> {
    let sock = UnixStream::connect(root.join("session/reach.sock")).ok()?;
    sock.set_nonblocking(true).ok()?;
    Some(sock)
}

/// The reply, and whether the client stays for more (`watch`).
pub(super) fn handle_connection(desktop: &mut Desktop, conn: &mut UnixStream, watchers: usize) -> (Value, bool) {
    let mut watch = false;
    let result = (|| -> Result<(Value, Option<(String, String, Option<String>)>)> {
        let (_, uid) = peer_cred(conn.as_raw_fd())?;
        if uid != unsafe { libc::getuid() } {
            bail!("wrong user");
        }
        // 2 s for the whole request, not per read: the loop serves one client at a time.
        let message = receive_line(&mut Deadline { sock: conn, until: Instant::now() + Duration::from_secs(2) }, REQUEST_LIMIT)?;
        let command = message["command"].as_str().ok_or_else(|| anyhow!("'command'"))?.to_owned();
        let args: Vec<String> = message["args"]
            .as_array()
            .map(|a| a.iter().map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string())).collect())
            .unwrap_or_default();
        let token = message["claim"].as_str().map(str::to_owned);
        let user = message["user"].as_bool() == Some(true);
        let cwd = message["cwd"].as_str().map(PathBuf::from);
        if command == "watch" && watchers >= MAX_WATCHERS {
            // Not an error of this function: those release the agent's held input.
            return Ok((json!({"ok": false, "error": format!("{MAX_WATCHERS} clients are watching already")}), None));
        }
        watch = command == "watch";
        let entry = desktop.describe(&command, &args, user);
        let result = desktop.handle(&command, &args, token.as_deref(), user, cwd.as_deref());
        Ok((result.unwrap_or_else(|e| { desktop.release_input(); json!({"ok": false, "error": e.to_string()}) }), entry))
    })();
    let value = match result {
        Ok((value, entry)) => {
            if let Some((who, text, by)) = entry {
                // What `press` and `fill` print can hold a field's value; the history must not.
                let error = match (value["ok"].as_bool(), value["code"].as_i64()) {
                    (Some(true), None | Some(0)) => None,
                    (Some(true), Some(2)) => Some("typed wrong"),
                    (Some(true), Some(3)) => Some("not found, ambiguous or changed"),
                    (Some(true), Some(4)) => Some("refused by a guard"),
                    (Some(true), _) => Some("it did not take"),
                    _ => value["error"].as_str(),
                };
                let _ = desktop.log_activity(&who, &text, by.as_deref(), error);
            }
            value
        }
        Err(e) => {
            desktop.release_input();
            json!({"ok": false, "error": e.to_string()})
        }
    };
    (value, watch)
}

/// Why river is gone, as far as its log tells.
fn river_end(root: &Path) -> String {
    let log = fs::read(root.join("river.log")).unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    match log.lines().find_map(|l| l.split_once(" panic: ")) {
        Some((_, why)) => format!("river crashed: {why}; see river.log"),
        None => "private river exited; see river.log".into(),
    }
}

pub fn serve(root: PathBuf, reach: &str, width: u32, height: u32, wayvnc: &str, options: &Value) -> Result<()> {
    unsafe {
        libc::umask(0o077);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
    let me = std::process::id() as i64;
    let record = json!({"pid": me, "starttime": process_identity(me)?});
    write_json(&root.join("supervisor.json"), &record)?;
    let mut desktop = Desktop::new(root.clone(), reach, width, height, wayvnc, options["real_config"].as_bool() == Some(true));
    let mut failure: Option<String> = None;
    let outcome = (|| -> Result<()> {
        desktop.start()?;
        desktop.log_activity("system", "Agent desktop started", None, None)?;
        let listener = UnixListener::bind(root.join("control.sock"))?;
        write_json(&root.join("supervisor.json"), &record)?;
        let mut last_status = String::new();
        let mut last_pushed = Value::Null;
        let mut watchers: Vec<Watcher> = Vec::new();
        let mut reach = reach_events(&root);
        let mut reach_tried = Instant::now();
        // Refreshed when Reach or an app's exit says something changed, after every
        // command, and once a second for what nothing announces (a move or resize, the
        // pane opening, a claim lapsing). After a command also every 100 ms for a moment:
        // its effect lands just after its reply. Longer without Reach's events.
        let mut changed = true;
        let mut last_refresh = Instant::now();
        let mut burst_until = Instant::now();
        while desktop.running && !STOP.load(Ordering::SeqCst) {
            let every = Duration::from_millis(if changed {
                20 // a title that changes every frame doesn't need a `list` for each
            } else if Instant::now() < burst_until {
                100
            } else {
                1000
            });
            if last_refresh.elapsed() >= every || last_status.is_empty() {
                changed = false;
                let status = desktop.status()?;
                last_refresh = Instant::now(); // after a slow `list`, so commands get their turn
                let snapshot = status.to_string();
                if snapshot != last_status {
                    write_json(&root.join("status.json"), &status)?;
                    last_status = snapshot;
                }
                let news = news(&status);
                if news != last_pushed {
                    watchers.retain_mut(|w| w.push(&last_status));
                    last_pushed = news;
                }
                if reach.is_none() && reach_tried.elapsed() >= Duration::from_secs(1) {
                    reach_tried = Instant::now();
                    reach = reach_events(&root);
                }
                continue; // `every` is another now
            }
            if let Some(rfb) = desktop.rfb.as_mut() {
                if (!rfb.keys.is_empty() || rfb.buttons != 0) && monotonic() - rfb.last_input > 5.0 {
                    if let Err(e) = rfb.release() {
                        // Not worth the session. A timeout may leave the keys down on a live
                        // socket, so keep them held and try again in 5 s; any other error is a
                        // dead socket, where there is nothing left to release.
                        eprintln!("agent-desk supervisor: releasing held input failed: {e}");
                        let timed_out = e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                            matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
                        });
                        if timed_out {
                            rfb.last_input = monotonic();
                        } else {
                            rfb.keys.clear();
                            rfb.buttons = 0;
                        }
                    }
                }
            }
            let exits = desktop.procs.exits();
            let mut fds = vec![(listener.as_raw_fd(), libc::POLLIN), (reach.as_ref().map_or(-1, |r| r.as_raw_fd()), libc::POLLIN)];
            fds.extend(exits.iter().map(|&(_, fd)| (fd, libc::POLLIN)));
            fds.extend(watchers.iter().map(|w| (w.sock.as_raw_fd(), libc::POLLIN | if w.wants_write() { libc::POLLOUT } else { 0 })));
            let ready = ready(&fds, every.saturating_sub(last_refresh.elapsed()))?;
            if ready[1] {
                changed = true;
                if !reach.as_ref().is_some_and(drain) {
                    reach = None; // it drops a reader that was busy too long; the refresh reconnects
                }
            }
            for (&(i, _), _) in exits.iter().zip(&ready[2..]).filter(|(_, r)| **r) {
                changed = true;
                desktop.procs.alive(Some(i)); // drops its pidfd
            }
            let mut writable = ready[2 + exits.len()..].iter();
            watchers.retain_mut(|w| !writable.next().is_some_and(|r| *r) || (w.connected() && w.resume(&last_status)));
            if !ready[0] {
                if !desktop.procs.alive(desktop.river) {
                    bail!("{}", river_end(&desktop.root));
                }
                continue;
            }
            let mut conn = listener.accept()?.0;
            let (result, watch) = handle_connection(&mut desktop, &mut conn, watchers.len());
            changed = true;
            last_refresh = Instant::now() - Duration::from_secs(10);
            burst_until = Instant::now() + Duration::from_millis(if reach.is_some() { 300 } else { 2000 });
            if watch {
                last_pushed = Value::Null; // it has seen this state, not the last one pushed
                if let Ok(mut w) = Watcher::new(conn) {
                    if w.push(&result.to_string()) {
                        watchers.push(w);
                    }
                }
                continue;
            }
            let mut reply = Deadline { sock: &conn, until: Instant::now() + Duration::from_secs(2) };
            let _ = reply.write_all(format!("{result}\n").as_bytes());
        }
        Ok(())
    })();
    if let Err(e) = &outcome {
        failure = Some(e.to_string());
        let _ = write_json(&root.join("error.json"), &json!({"error": e.to_string()}));
        eprintln!("agent-desk supervisor: {e}");
    }
    desktop.stop();
    let _ = write_json(
        &root.join("status.json"),
        &json!({"ok": failure.is_none(), "running": false, "paused": false, "manual": false, "windows": [], "error": failure}),
    );
    let _ = fs::remove_file(root.join("control.sock"));
    let _ = fs::remove_file(root.join("supervisor.json"));
    outcome
}
