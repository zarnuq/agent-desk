//! XKB key names, Shift-level chords and the input-only RFB client.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::raw::{c_char, c_int, c_void};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::ptr::null;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};

use crate::util::monotonic;

#[link(name = "xkbcommon")]
unsafe extern "C" {
    fn xkb_keysym_from_name(name: *const c_char, flags: c_int) -> u32;
    fn xkb_keysym_to_utf32(keysym: u32) -> u32;
    fn xkb_utf32_to_keysym(ucs: u32) -> u32;
    fn xkb_context_new(flags: c_int) -> *mut c_void;
    fn xkb_keymap_new_from_names(context: *mut c_void, names: *const RuleNames, flags: c_int) -> *mut c_void;
    fn xkb_keymap_min_keycode(keymap: *mut c_void) -> u32;
    fn xkb_keymap_max_keycode(keymap: *mut c_void) -> u32;
    fn xkb_keymap_num_levels_for_key(keymap: *mut c_void, key: u32, layout: u32) -> u32;
    fn xkb_keymap_key_get_syms_by_level(keymap: *mut c_void, key: u32, layout: u32, level: u32, syms: *mut *const u32) -> c_int;
}

#[repr(C)]
struct RuleNames {
    rules: *const c_char,
    model: *const c_char,
    layout: *const c_char,
    variant: *const c_char,
    options: *const c_char,
}

/// Every symbol a key of the US keymap gives, at any level; none if the keymap can't be read.
fn us_symbols() -> &'static BTreeSet<u32> {
    static ALL: OnceLock<BTreeSet<u32>> = OnceLock::new();
    ALL.get_or_init(|| unsafe {
        let names = RuleNames { rules: c"evdev".as_ptr(), model: c"pc105".as_ptr(), layout: c"us".as_ptr(), variant: null(), options: null() };
        let context = xkb_context_new(0);
        let map = if context.is_null() { context } else { xkb_keymap_new_from_names(context, &names, 0) }; // both kept: made once
        let mut all = BTreeSet::new();
        if map.is_null() {
            return all;
        }
        for key in xkb_keymap_min_keycode(map)..=xkb_keymap_max_keycode(map) {
            for level in 0..xkb_keymap_num_levels_for_key(map, key, 0) {
                let mut found = null();
                let n = xkb_keymap_key_get_syms_by_level(map, key, 0, level, &mut found);
                all.extend((0..n.max(0) as usize).map(|i| *found.add(i)));
            }
        }
        all
    })
}

const CASE_INSENSITIVE: c_int = 1;

/// What people call a key, in lower case without `_` or `-`, and XKB's name for it.
const ALIASES: [(&str, &str); 32] = [
    ("ctrl", "Control_L"), ("control", "Control_L"), ("alt", "Alt_L"), ("option", "Alt_L"), ("shift", "Shift_L"),
    ("super", "Super_L"), ("win", "Super_L"), ("meta", "Super_L"), ("cmd", "Super_L"), ("altgr", "ISO_Level3_Shift"),
    ("enter", "Return"), ("return", "Return"), ("esc", "Escape"), ("escape", "Escape"), ("space", "space"), ("tab", "Tab"),
    ("backspace", "BackSpace"), ("del", "Delete"), ("delete", "Delete"), ("ins", "Insert"), ("insert", "Insert"),
    ("pageup", "Prior"), ("pgup", "Prior"), ("pagedown", "Next"), ("pgdn", "Next"), ("pgdown", "Next"),
    ("arrowup", "Up"), ("arrowdown", "Down"), ("arrowleft", "Left"), ("arrowright", "Right"), ("printscreen", "Print"), ("contextmenu", "Menu"),
];

/// A key by its XKB name, by what people call it, or by the character on it.
pub fn keysym(name: &str) -> Result<u32> {
    let unknown = || anyhow!("unknown key {name:?}; a key is one character or a name like Return, Page_Down, F5 or plus");
    let lookup = |name: &str, flags: c_int| -> Option<u32> {
        let c = CString::new(name).ok()?;
        Some(unsafe { xkb_keysym_from_name(c.as_ptr(), flags) }).filter(|k| *k != 0)
    };
    let mut chars = name.chars();
    let symbol = match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_ascii_alphanumeric() => unsafe { xkb_utf32_to_keysym(c as u32) },
        _ => {
            let plain: String = name.chars().filter(|c| !matches!(c, '_' | '-')).collect::<String>().to_lowercase();
            let alias = ALIASES.iter().find(|(a, _)| *a == plain).and_then(|(_, x)| lookup(x, 0));
            alias.or_else(|| lookup(name, 0)).or_else(|| lookup(name, CASE_INSENSITIVE)).ok_or_else(unknown)?
        }
    };
    // WayVNC drops what its US keymap has no key for, without a word.
    match char::from_u32(unsafe { xkb_keysym_to_utf32(symbol) }) {
        _ if symbol == 0 => Err(unknown()),
        Some(c) if !c.is_ascii() => bail!("{name:?} is on no US keyboard, which `key` presses; use `type`"),
        _ if !us_symbols().is_empty() && !us_symbols().contains(&symbol) => bail!("{name:?} is on no US keyboard, so no app here can get it"),
        _ => Ok(symbol),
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

/// `Ctrl+Shift+p`, `Ctrl++` and `+` into their keys.
fn chord_names(chord: &str) -> Result<Vec<String>> {
    let (held, last) = match chord.strip_suffix('+') {
        Some("") => ("", "+"),
        Some(rest) => match rest.strip_suffix('+') {
            Some(held) => (held, "+"),
            None => bail!("{chord:?} names no key after its +; the plus key is Ctrl++ or Ctrl+plus"),
        },
        None => chord.rsplit_once('+').unwrap_or(("", chord)),
    };
    let held = held.split('+').filter(|_| !held.is_empty()).map(str::to_owned);
    Ok(held.chain([last.to_owned()]).collect())
}

/// The keysyms to press in order for a chord.
pub fn chord_symbols(chord: &str) -> Result<Vec<u32>> {
    let names = chord_names(chord)?;
    let mut symbols: Vec<u32> = names.iter().map(|n| keysym(n)).collect::<Result<_>>()?;
    let last = symbols.pop().unwrap_or_default();
    let shift = keysym("Shift_L")?;
    let char_of = |k: u32| char::from_u32(unsafe { xkb_keysym_to_utf32(k) }).filter(|c| c.is_ascii_graphic());
    let shifted = |k: u32| SHIFTED.iter().find(|(base, _)| keysym(base).is_ok_and(|b| b == k)).map(|(_, s)| keysym(s));
    let last = if symbols.contains(&shift) {
        match char_of(last) {
            Some(c) if c.is_ascii_lowercase() => keysym(&c.to_ascii_uppercase().to_string())?,
            _ => shifted(last).unwrap_or(Ok(last))?,
        }
    } else if symbols.is_empty() {
        last
    } else {
        match char_of(last) {
            // Ctrl+C as it is printed on menus: the C key, no Shift.
            Some(c) if c.is_ascii_uppercase() => keysym(&c.to_ascii_lowercase().to_string())?,
            // Ctrl+plus: Shift is how the key gives a plus.
            Some(c) if us_chord(c).is_ok_and(|u| u.starts_with("Shift+")) => {
                symbols.push(shift);
                last
            }
            _ => last,
        }
    };
    symbols.push(last);
    Ok(symbols)
}

/// Held with Super: for the window manager, not for an app.
pub fn is_shortcut(chord: &str) -> bool {
    chord_symbols(chord).is_ok_and(|all| all.iter().any(|s| Ok(*s) == keysym("Super_L").map_err(|_| ())))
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
        let moves = buttons.is_none() && (x, y) == (self.x as i64, self.y as i64);
        self.x = x as u16;
        self.y = y as u16;
        if let Some(b) = buttons {
            self.buttons = b;
        }
        if moves {
            // WayVNC takes the pointer to be at 0 0 at first, which it isn't, and drops a move there.
            // So come from the pixel beside it.
            self.send_pointer(self.beside(), self.y)?;
        }
        self.send_pointer(self.x, self.y)?;
        self.last_input = monotonic();
        Ok(())
    }

    /// A pixel aside and back, slowly enough that the screen is drawn in between.
    pub fn nudge(&mut self) -> Result<()> {
        self.send_pointer(self.beside(), self.y)?;
        std::thread::sleep(Duration::from_millis(50));
        self.send_pointer(self.x, self.y)
    }

    fn beside(&self) -> u16 {
        if self.x > 0 { self.x - 1 } else { 1 }
    }

    fn send_pointer(&mut self, x: u16, y: u16) -> Result<()> {
        let ([xh, xl], [yh, yl]) = (x.to_be_bytes(), y.to_be_bytes());
        Ok(self.sock.write_all(&[5, self.buttons, xh, xl, yh, yl])?)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn same(a: &str, b: &str) {
        assert_eq!(chord_symbols(a).unwrap(), chord_symbols(b).unwrap(), "{a} and {b}");
    }

    #[test]
    fn keys_go_by_character_and_by_what_people_call_them() {
        for (a, b) in [("enter", "Return"), ("esc", "Escape"), ("PageDown", "Next"), ("pgup", "Page_Up"), ("Del", "Delete"), ("ctrl+c", "Ctrl+c"),
            ("Backspace", "BackSpace"), ("f5", "F5"), ("/", "slash"), (".", "period"), ("ArrowUp", "Up"), ("Win+a", "Super+a"), ("home", "Home")] {
            same(a, b);
        }
        assert_ne!(chord_symbols("a").unwrap(), chord_symbols("A").unwrap(), "a lone letter keeps its case");
    }

    #[test]
    fn the_plus_key_can_be_in_a_chord() {
        same("+", "plus");
        same("Ctrl++", "Ctrl+plus");
        same("Ctrl++", "Ctrl+Shift+equal");
        same("Ctrl+-", "Ctrl+minus");
        same("Ctrl+Shift++", "Ctrl+Shift+plus");
        assert!(chord_symbols("Ctrl+").is_err() && chord_symbols("").is_err());
    }

    #[test]
    fn shift_sends_the_symbol_a_real_key_would() {
        same("Shift+q", "Shift+Q");
        same("Shift+1", "Shift+exclam");
        same("Ctrl+C", "Ctrl+c");
        assert_eq!(chord_symbols("Shift+Tab").unwrap()[1], keysym("ISO_Left_Tab").unwrap());
    }

    #[test]
    fn a_key_no_us_keyboard_has_is_refused() {
        for bad in ["\u{e9}", "eacute", "NoSuchKey", "\u{1f600}", "dead_acute", "F13"] {
            assert!(keysym(bad).is_err(), "{bad}");
        }
        assert!(keysym("XF86AudioMute").is_ok() && keysym("KP_1").is_ok());
    }
}
