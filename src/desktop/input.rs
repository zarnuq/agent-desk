//! Keyboard and pointer commands, sent over the private input-only VNC connection.

use super::*;

/// TEXT in pieces of at most 12 different characters. wtype gives each character the
/// next key code, and Chromium and X11 apps act on the code as well as the character:
/// past the digit row they are Backspace, Tab, and in time F1, which opens a help page.
pub(super) fn typed_parts(text: &str) -> Vec<&str> {
    let (mut parts, mut start, mut seen) = (Vec::new(), 0, Vec::new());
    for (at, c) in text.char_indices() {
        if !seen.contains(&c) {
            if seen.len() == 12 {
                parts.push(&text[start..at]);
                start = at;
                seen.clear();
            }
            seen.push(c);
        }
    }
    parts.push(&text[start..]);
    parts
}

/// --hold/--delay in ms (delay defaults to 15). zq: a long sequence blocks the
/// single-threaded supervisor (pause/stop wait for it) and the client's 90 s socket
/// timeout, so one call is capped at 60 s; a cancellable worker thread would lift that.
pub(super) fn timing(opts: &BTreeMap<String, String>, count: usize) -> Result<(f64, f64)> {
    let ms = |name: &str, default: f64| -> Result<f64> {
        opts.get(name).map(|v| v.parse::<f64>().map_err(|_| anyhow!("{name} needs a number"))).transpose().map(|v| v.unwrap_or(default) / 1000.0)
    };
    let (hold, delay) = (ms("--hold", 0.0)?, ms("--delay", 15.0)?);
    if !((0.0..=2.0).contains(&hold) && (0.0..=2.0).contains(&delay)) {
        bail!("--hold and --delay must be 0..2000 ms");
    }
    if count as f64 * (hold + delay) > 60.0 {
        bail!("{count} keys at --hold + --delay would take over 60 s; split the call");
    }
    Ok((hold, delay))
}

impl Desktop {
    pub(super) fn rfb(&mut self) -> Result<&mut Rfb> {
        self.rfb.as_mut().ok_or_else(|| anyhow!("agent desktop input is not connected"))
    }

    pub fn release_input(&mut self) {
        if let Some(rfb) = self.rfb.as_mut() {
            let _ = rfb.release();
        }
    }

    pub(super) fn input(&mut self, command: &str, args: &[String]) -> Result<()> {
        match command {
            "type" => {
                let (opts, rest) = leading_options(args, &["--keycodes"], &["--hold", "--delay"])?;
                if rest.len() != 1 || rest[0].chars().count() > 4000 {
                    bail!("type requires one literal string, at most 4000 characters");
                }
                let display = self.env.get("DISPLAY").cloned().unwrap_or_default();
                let rfb = self.rfb()?;
                if !rfb.keys.is_empty() || rfb.buttons != 0 {
                    bail!("release held input before typing text");
                }
                let x11 = !opts.contains_key("--keycodes") && crate::x11::focused(&display);
                if x11 && rest[0].chars().any(|c| us_chord(c).is_err()) {
                    bail!("this X11 window takes only characters on a US keyboard from type; use `clip set` and `key Ctrl+v`");
                }
                if x11 || opts.contains_key("--keycodes") {
                    let chords: Vec<Vec<u32>> =
                        rest[0].chars().map(|c| us_chord(c).and_then(|ch| chord_symbols(&ch))).collect::<Result<_>>()?; // all checked before any key
                    let (hold, delay) = timing(&opts, chords.len())?;
                    if x11 {
                        // The first key after another keyboard's loses its Shift there.
                        press(rfb, &chord_symbols("Shift_L")?, hold)?;
                        sleep(0.03);
                    }
                    for symbols in chords {
                        press(rfb, &symbols, hold)?;
                        sleep(delay);
                    }
                    return Ok(());
                }
                if !opts.is_empty() {
                    bail!("--hold/--delay apply to type --keycodes only");
                }
                // Seed an unheld Escape release so Chromium doesn't discard a leading
                // space assigned to wtype's first generated keycode.
                for part in typed_parts(&rest[0]) {
                    run_checked(
                        Command::new("wtype").args(["-p", "Escape", "-d", "2", "--", part]).env_clear().envs(&self.env),
                        Duration::from_secs(20),
                    )?;
                }
            }
            "key" => {
                let (opts, rest) = leading_options(args, &["--down", "--up"], &["--hold", "--delay", "--repeat"])?;
                let repeat: i64 = opts.get("--repeat").map(|r| r.parse()).transpose().map_err(|_| anyhow!("--repeat needs a number"))?.unwrap_or(1);
                if rest.is_empty() || !(1..=100).contains(&repeat) {
                    bail!("key requires chords, e.g. Ctrl+Shift+p Return; --repeat 1..100");
                }
                let edge = opts.contains_key("--down") || opts.contains_key("--up");
                if edge && (opts.len() > 1 || rest.len() > 1) {
                    bail!("key --down/--up take one chord and no other option");
                }
                let one: Vec<Vec<u32>> = rest.iter().map(|c| chord_symbols(c)).collect::<Result<_>>()?;
                let chords: Vec<Vec<u32>> = (0..repeat).flat_map(|_| one.clone()).collect();
                let rfb = self.rfb()?;
                if opts.contains_key("--down") {
                    for &s in &chords[0] {
                        rfb.key(s, true)?;
                    }
                } else if opts.contains_key("--up") {
                    for &s in chords[0].iter().rev() {
                        rfb.key(s, false)?;
                    }
                } else {
                    let (hold, delay) = timing(&opts, chords.len())?;
                    for (i, symbols) in chords.iter().enumerate() {
                        press(rfb, symbols, hold)?;
                        if i + 1 < chords.len() {
                            sleep(delay);
                        }
                    }
                }
            }
            "move" => {
                if args.len() != 2 {
                    bail!("move requires X Y");
                }
                let (x, y) = (int(&args[0])?, int(&args[1])?);
                self.rfb()?.pointer(Some(x), Some(y), None)?;
            }
            "click" => {
                let button = match args.first().map(String::as_str).unwrap_or("left") {
                    "left" => 1,
                    "middle" => 2,
                    "right" => 4,
                    other => bail!("unknown button {other:?}; left|middle|right"),
                };
                let times = args.get(1).map(|n| int(n)).transpose()?.unwrap_or(1);
                if !(1..=3).contains(&times) || args.len() > 3 {
                    bail!("click takes BUTTON [1..3 times] [KEYS held]");
                }
                let held = args.get(2).map(|c| chord_symbols(c)).transpose()?.unwrap_or_default();
                let rfb = self.rfb()?;
                for &key in &held {
                    rfb.key(key, true)?;
                }
                if !held.is_empty() {
                    sleep(0.03); // the app must know the modifier before the press
                }
                for _ in 0..times {
                    rfb.pointer(None, None, Some(button))?;
                    sleep(0.035);
                    rfb.pointer(None, None, Some(0))?;
                    sleep(if times > 1 { 0.04 } else { 0.0 });
                }
                if !held.is_empty() {
                    sleep(0.03);
                }
                for &key in held.iter().rev() {
                    rfb.key(key, false)?;
                }
            }
            "scroll" => {
                if args.is_empty() || args.len() > 2 {
                    bail!("scroll requires up|down|left|right [count]");
                }
                let button = match args[0].as_str() {
                    "up" => 8,
                    "down" => 16,
                    "left" => 32,
                    "right" => 64,
                    other => bail!("unknown scroll direction {other:?}"),
                };
                let count = if args.len() == 2 { int(&args[1])? } else { 1 };
                if !(1..=100).contains(&count) {
                    bail!("scroll count must be 1..100");
                }
                let rfb = self.rfb()?;
                for _ in 0..count {
                    rfb.pointer(None, None, Some(button))?;
                    rfb.pointer(None, None, Some(0))?;
                    sleep(0.01);
                }
            }
            "drag" => {
                if args.len() != 4 {
                    bail!("drag requires X1 Y1 X2 Y2");
                }
                let v: Vec<i64> = args.iter().map(|a| int(a)).collect::<Result<_>>()?;
                let (x1, y1, x2, y2) = (v[0], v[1], v[2], v[3]);
                let rfb = self.rfb()?;
                if !((0..rfb.width as i64).contains(&x2) && (0..rfb.height as i64).contains(&y2)) {
                    bail!("drag endpoint is outside the virtual output");
                }
                rfb.pointer(Some(x1), Some(y1), Some(0))?;
                rfb.pointer(None, None, Some(1))?;
                let mut result = Ok(());
                for i in 1..=20 {
                    let x = (x1 as f64 + (x2 - x1) as f64 * i as f64 / 20.0).round() as i64;
                    let y = (y1 as f64 + (y2 - y1) as f64 * i as f64 / 20.0).round() as i64;
                    if let Err(e) = rfb.pointer(Some(x), Some(y), None) {
                        result = Err(e);
                        break;
                    }
                    sleep(0.015);
                }
                rfb.pointer(None, None, Some(0))?;
                result?;
            }
            "release" => self.rfb()?.release()?,
            other => bail!("unknown command {other}"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_is_split_by_different_characters() {
        assert_eq!(typed_parts("aaaaaaaaaaaaaaaa bbbbbbbbbbbbb"), ["aaaaaaaaaaaaaaaa bbbbbbbbbbbbb"]);
        assert_eq!(typed_parts("abcdefghijkl\u{e9}a"), ["abcdefghijkl", "\u{e9}a"]);
        assert_eq!(typed_parts(""), [""]);
    }
}
