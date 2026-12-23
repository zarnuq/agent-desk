//! XKB key names, Shift-level chords and the input-only RFB client.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::raw::{c_char, c_int};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};

use crate::util::monotonic;

#[link(name = "xkbcommon")]
unsafe extern "C" {
    fn xkb_keysym_from_name(name: *const c_char, flags: c_int) -> u32;
    fn xkb_keysym_to_utf32(keysym: u32) -> u32;
}

pub fn keysym(name: &str) -> Result<u32> {
    let name = match name {
        "Ctrl" | "Control" => "Control_L",
        "Alt" => "Alt_L",
        "Super" => "Super_L",
        "Shift" => "Shift_L",
        "Enter" => "Return",
        "Esc" => "Escape",
        "Space" => "space",
        other => other,
    };
    let c = CString::new(name).map_err(|_| anyhow!("unknown key {name:?}; use XKB key names"))?;
    match unsafe { xkb_keysym_from_name(c.as_ptr(), 0) } {
        0 => bail!("unknown key {name:?}; use XKB key names"),
        value => Ok(value),
    }
}

/// WayVNC presses the keycode for a keysym at that keysym's own level and
/// rewrites the modifiers to reach it: Shift+q arrives as a bare q, dropping
/// Shift *and* Ctrl/Super. A real keyboard with Shift held produces the level-2
/// symbol, so send that one (wayvnc.conf fixes the layout to us).
pub const SHIFTED: [(&str, &str); 22] = [
    ("1", "exclam"), ("2", "at"), ("3", "numbersign"), ("4", "dollar"), ("5", "percent"),
    ("6", "asciicircum"), ("7", "ampersand"), ("8", "asterisk"), ("9", "parenleft"), ("0", "parenright"),
    ("minus", "underscore"), ("equal", "plus"), ("bracketleft", "braceleft"), ("bracketright", "braceright"),
    ("backslash", "bar"), ("semicolon", "colon"), ("apostrophe", "quotedbl"), ("grave", "asciitilde"),
    ("comma", "less"), ("period", "greater"), ("slash", "question"), ("Tab", "ISO_Left_Tab"),
];

pub fn chord_symbols(chord: &str) -> Result<Vec<u32>> {
    let mut names: Vec<String> = chord.split('+').map(str::to_owned).collect();
    let n = names.len();
    if names[..n - 1].iter().any(|m| m == "Shift") {
        let last = &names[n - 1];
        let mut chars = last.chars();
        names[n - 1] = match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_alphabetic() => c.to_uppercase().collect(),
            _ => SHIFTED.iter().find(|(b, _)| b == last).map(|(_, s)| s.to_string()).unwrap_or_else(|| last.clone()),
        };
    }
    names.iter().map(|n| keysym(n)).collect()
}

/// The US-layout chord that types CHAR on a real keyboard: `Shift+grave` for ~.
/// For `type --keycodes`: remote consoles (noVNC, Guacamole, browser VM consoles)
/// forward the physical key and the Shift press, not the symbol.
pub fn us_chord(ch: char) -> Result<String> {
    match ch {
        ' ' => return Ok("space".into()),
        '\n' => return Ok("Return".into()),
        '\t' => return Ok("Tab".into()),
        c if c.is_ascii_lowercase() => return Ok(c.to_string()),
        c if c.is_ascii_uppercase() => return Ok(format!("Shift+{}", c.to_ascii_lowercase())),
        _ => {}
    }
    let char_of = |name: &str| keysym(name).ok().and_then(|k| char::from_u32(unsafe { xkb_keysym_to_utf32(k) }));
    for (base, shifted) in SHIFTED.iter().filter(|(b, _)| *b != "Tab") {
        if char_of(base) == Some(ch) {
            return Ok(base.to_string());
        }
        if char_of(shifted) == Some(ch) {
            return Ok(format!("Shift+{base}"));
        }
    }
    bail!("type --keycodes sends US-layout keys only; {ch:?} has none")
}

/// Only input messages over a private WayVNC Unix socket; no frames, no clipboard.
pub struct Rfb {
    sock: UnixStream,
    pub width: u16,
    pub height: u16,
    pub x: u16,
    pub y: u16,
    pub buttons: u8,
    pub keys: BTreeSet<u32>,
    pub last_input: f64,
}

impl Rfb {
    pub fn connect(path: &Path) -> Result<Self> {
        let mut sock = UnixStream::connect(path)?;
        sock.set_read_timeout(Some(Duration::from_secs(5)))?;
        sock.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut version = [0u8; 12];
        sock.read_exact(&mut version)?;
        if &version != b"RFB 003.008\n" {
            bail!("unsupported RFB version {:?}", String::from_utf8_lossy(&version));
        }
        sock.write_all(&version)?;
        let mut count = [0u8; 1];
        sock.read_exact(&mut count)?;
        let mut types = vec![0u8; count[0] as usize];
        sock.read_exact(&mut types)?;
        if count[0] == 0 || !types.contains(&1) {
            bail!("private WayVNC did not offer unauthenticated Unix-socket access");
        }
        sock.write_all(&[1])?;
        let mut result = [0u8; 4];
        sock.read_exact(&mut result)?;
        if result != [0; 4] {
            bail!("private WayVNC handshake failed");
        }
        sock.write_all(&[1])?; // shared connection
        let mut init = [0u8; 24];
        sock.read_exact(&mut init)?;
        let name_len = u32::from_be_bytes([init[20], init[21], init[22], init[23]]) as usize;
        let mut name = vec![0u8; name_len];
        sock.read_exact(&mut name)?;
        // No framebuffer requests or clipboard extensions. grim captures frames.
        sock.write_all(&[2, 0, 0, 0])?;
        Ok(Self {
            sock,
            width: u16::from_be_bytes([init[0], init[1]]),
            height: u16::from_be_bytes([init[2], init[3]]),
            x: 0,
            y: 0,
            buttons: 0,
            keys: BTreeSet::new(),
            last_input: monotonic(),
        })
    }

    pub fn key(&mut self, symbol: u32, down: bool) -> Result<()> {
        let mut msg = [4, down as u8, 0, 0, 0, 0, 0, 0];
        msg[4..].copy_from_slice(&symbol.to_be_bytes());
        self.sock.write_all(&msg)?;
        if down {
            self.keys.insert(symbol);
        } else {
            self.keys.remove(&symbol);
        }
        self.last_input = monotonic();
        Ok(())
    }

    pub fn pointer(&mut self, x: Option<i64>, y: Option<i64>, buttons: Option<u8>) -> Result<()> {
        let x = x.unwrap_or(self.x as i64);
        let y = y.unwrap_or(self.y as i64);
        if !(0..self.width as i64).contains(&x) || !(0..self.height as i64).contains(&y) {
            bail!("pointer must be inside {}x{}", self.width, self.height);
        }
        self.x = x as u16;
        self.y = y as u16;
        if let Some(b) = buttons {
            self.buttons = b;
        }
        let [xh, xl] = self.x.to_be_bytes();
        let [yh, yl] = self.y.to_be_bytes();
        self.sock.write_all(&[5, self.buttons, xh, xl, yh, yl])?;
        self.last_input = monotonic();
        Ok(())
    }

    pub fn release(&mut self) -> Result<()> {
        for key in self.keys.clone() {
            self.key(key, false)?;
        }
        self.pointer(None, None, Some(0))
    }

    pub fn close(&mut self) {
        let _ = self.release();
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

pub fn press(rfb: &mut Rfb, symbols: &[u32], hold: f64) -> Result<()> {
    for &s in symbols {
        rfb.key(s, true)?;
    }
    crate::util::sleep(hold);
    for &s in symbols.iter().rev() {
        rfb.key(s, false)?;
    }
    Ok(())
}
