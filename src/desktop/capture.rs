//! Screenshots and recordings of the virtual output.

use super::*;

impl Desktop {
    /// Screenshot another desktop without leaving this one: requests are serialized,
    /// so nothing else runs while it is up.
    pub(super) fn shot(&mut self, args: &[String]) -> Result<Value> {
        let Some(i) = args.iter().position(|a| a == "--desktop") else { return self.shot_here(args) };
        let wanted = int(args.get(i + 1).ok_or_else(|| anyhow!("--desktop needs a number"))?)?;
        let mut args = args.to_vec();
        args.drain(i..i + 2);
        let list = reach_request(&self.env, "list")?;
        let Some(current) = current_desktop(&list) else {
            bail!("this Reach doesn't say which empty desktop is on screen, so there is no way back to it; use `desktop N` and `shot`");
        };
        if wanted == current {
            return self.shot_here(&args);
        }
        reach_request(&self.env, &format!("desktop {wanted}"))?;
        sleep(0.15); // river presents the switch, windows keep their last frame
        let result = self.shot_here(&args);
        let back = reach_request(&self.env, &format!("desktop {current}"));
        // `desktop` focuses the top window, which need not be the one that had focus.
        if let Some(id) = list["windows"].as_array().and_then(|ws| ws.iter().find(|w| w["focused"] == true)).and_then(|w| w["id"].as_i64()) {
            let _ = reach_request(&self.env, &format!("focus {id}"));
        }
        back?;
        result
    }

    pub(super) fn shot_here(&mut self, args: &[String]) -> Result<Value> {
        let cursor = args.iter().any(|a| a == "--cursor");
        let mut args: Vec<String> = args.iter().filter(|a| *a != "--cursor").cloned().collect();
        let mut region = strings(&["-o", "HEADLESS-1"]);
        let mut scale = Vec::new();
        if args.first().map(String::as_str) == Some("--scale") && args.len() > 1 {
            let s: f64 = args[1].parse().map_err(|_| anyhow!("--scale needs a number"))?;
            if !(0.05..=4.0).contains(&s) {
                bail!("--scale must be 0.05..4");
            }
            scale = vec!["-s".to_owned(), py_float(s)];
            args.drain(..2);
        }
        if args.first().map(String::as_str) == Some("--region") && args.len() > 4 {
            let v: Vec<i64> = args[1..5].iter().map(|a| a.parse()).collect::<Result<_, _>>().map_err(|_| anyhow!("--region needs X Y W H"))?;
            region = vec!["-g".into(), self.on_screen(v[0], v[1], v[2], v[3])?];
            args.drain(..5);
        }
        if args.first().map(String::as_str) == Some("--window") && args.len() > 1 {
            let wid: i64 = args[1].parse().map_err(|_| anyhow!("--window needs an id"))?;
            args.drain(..2);
            let list = reach_request(&self.env, "list")?;
            let w = list["windows"].as_array().and_then(|ws| ws.iter().find(|w| w["id"].as_i64() == Some(wid)).cloned());
            match w {
                Some(w) if w["visible"].as_bool() == Some(true) => {
                    let n = |key: &str| w[key].as_i64().unwrap_or(0);
                    region = vec!["-g".into(), self.on_screen(n("x"), n("y"), n("width"), n("height"))?];
                }
                _ => bail!("window {wid} is not visible; focus it first"),
            }
        }
        if args.len() != 1 {
            bail!("shot requires one path, ending in .png, .jpg or .ppm");
        }
        let target = std::path::absolute(PathBuf::from(&args[0]))?.display().to_string();
        let mut cmd = Command::new("grim");
        if cursor {
            cmd.arg("-c");
        }
        let extension = Path::new(&target).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        match extension.as_str() {
            "ppm" => cmd.args(["-t", "ppm"]), // uncompressed: fast for polling
            "jpg" | "jpeg" => cmd.args(["-t", "jpeg", "-q", "90"]),
            "png" | "" => cmd.args(["-l", "1"]), // a third faster than grim's 6, 7% larger
            other => bail!("shot can't write .{other}; use .png, .jpg or .ppm"),
        };
        if let Some(dir) = Path::new(&target).parent().filter(|d| !d.is_dir()) {
            bail!("{} is not a directory", dir.display());
        }
        cmd.args(&scale).args(&region).arg(&target).env_clear().envs(&self.env);
        run_checked(&mut cmd, Duration::from_secs(10))?;
        Ok(json!({"ok": true, "path": target}))
    }

    /// A grim geometry, cut to the output: grim would fill what lies outside with nothing.
    fn on_screen(&self, x: i64, y: i64, w: i64, h: i64) -> Result<String> {
        let (left, top) = (x.max(0), y.max(0));
        let (right, bottom) = ((x + w).min(self.width as i64), (y + h).min(self.height as i64));
        if w < 1 || h < 1 || right <= left || bottom <= top {
            bail!("{w}x{h} at {x} {y} is not on the {}x{} screen", self.width, self.height);
        }
        Ok(format!("{left},{top} {}x{}", right - left, bottom - top))
    }

    pub(super) fn record(&mut self, args: &[String]) -> Result<Value> {
        if args.len() == 2 && args[0] == "start" {
            if self.procs.alive(self.recorder) {
                bail!("already recording; record stop first");
            }
            let target = std::path::absolute(PathBuf::from(&args[1]))?.display().to_string();
            if let Some(dir) = Path::new(&target).parent().filter(|d| !d.is_dir()) {
                bail!("{} is not a directory", dir.display());
            }
            let env = self.env.clone();
            let idx = self.spawn(&strings(&["wf-recorder", "-y", "-o", "HEADLESS-1", "-f", &target]), &env, "record")?;
            self.recorder = Some(idx);
            sleep(0.5);
            if !self.procs.alive(self.recorder) {
                let log = fs::read_to_string(self.root.join("record.log")).unwrap_or_default();
                let why = log.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("it says nothing");
                bail!("wf-recorder ended at once: {}", crate::words::cut(why.trim(), 200));
            }
            self.recording_path = target.clone();
            return Ok(json!({"ok": true, "path": target}));
        }
        if args == ["stop"] {
            let Some(id) = self.recorder.take() else { bail!("not recording") };
            if !self.procs.alive(Some(id)) {
                bail!("the recording had ended by itself; {} holds what there was", self.recording_path);
            }
            if !self.end_recording(id)? {
                bail!("the recorder did not end by itself, so {} may be cut short", self.recording_path);
            }
            return Ok(json!({"ok": true, "path": self.recording_path}));
        }
        bail!("record start PATH | record stop")
    }

    /// Lets the recorder finish its file. It takes a frame only when the screen changes, and sees that it should
    /// end only at the next one: the pointer steps aside and back for that. The frame before makes the video as
    /// long as it was. In a person's hand the pointer is moved only if nothing else will do.
    pub(super) fn end_recording(&mut self, id: usize) -> Result<bool> {
        if !self.manual {
            self.nudge();
            sleep(0.1);
        }
        unsafe { libc::killpg(self.procs.get(id)?.pid(), libc::SIGINT) };
        for wait in [0.05, 0.5, 2.0] {
            if self.procs.get(id)?.wait(wait) {
                return Ok(true);
            }
            self.nudge();
        }
        let ended = self.procs.get(id)?.wait(3.0);
        self.procs.terminate(Some(id));
        Ok(ended)
    }

    fn nudge(&mut self) {
        let _ = self.rfb().and_then(|r| r.nudge());
    }
}
