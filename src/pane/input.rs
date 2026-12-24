//! The person's mouse and keyboard, sent to the sessions under their control.

use super::rfb;
use super::session::Screen;
use crate::keys::chord_symbols;
use crate::util::{read_json, request_at, run_timeout};

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, Vec2};

const SHIFT_L: u32 = 0xffe1;
const CONTROL_L: u32 = 0xffe3;
const ALT_L: u32 = 0xffe9;

/// A session input can go to: its runtime dir and its view connection.
pub type Target = (PathBuf, Arc<rfb::Shared>);

pub struct Input {
    /// The sessions input goes to right now; everything held down is held in all of them.
    driving: Vec<Target>,
    sent_pos: Option<(u16, u16)>,
    sent_mask: u8,
    /// A press began on the view: what follows belongs to it until all buttons are up.
    pub captured: bool,
    /// The view has the keyboard, not one of the pane's own fields.
    pub keys: bool,
    scroll_acc: Vec2,
    /// Keysym sent for each pressed key, so its release matches whatever modifiers are up then.
    held_keys: HashMap<Key, u32>,
    held_mods: [bool; 3],
    notes: mpsc::Sender<(PathBuf, String)>,
    last_note: Option<(&'static str, Instant)>,
    debug: bool,
}

impl Input {
    pub fn new() -> Self {
        // `note` requests on a thread of their own: the supervisor serializes commands, so
        // a long one of the agent's must not stall the UI.
        let (notes, queue) = mpsc::channel::<(PathBuf, String)>();
        thread::spawn(move || {
            for (root, text) in queue {
                let _ = request_at(&root, "note", &[text]);
            }
        });
        Self {
            driving: Vec::new(),
            sent_pos: None,
            sent_mask: 0,
            captured: false,
            keys: false,
            scroll_acc: Vec2::ZERO,
            held_keys: HashMap::new(),
            held_mods: [false; 3],
            notes,
            last_note: None,
            debug: std::env::var_os("AGENT_DESK_PANE_DEBUG").is_some(),
        }
    }

    pub fn active(&self) -> bool {
        !self.driving.is_empty()
    }

    /// Point input at `want`. Whatever is held is let go in the old sessions first, so no
    /// key stays down behind a closed tab.
    pub fn retarget(&mut self, want: Vec<Target>) {
        if want.len() != self.driving.len() || want.iter().zip(&self.driving).any(|(a, b)| !Arc::ptr_eq(&a.1, &b.1)) {
            self.release();
            self.sent_pos = None;
            self.driving = want;
        }
    }

    /// One history line for a burst of the same thing.
    fn note(&mut self, text: &'static str, every: Duration) {
        if self.last_note.is_some_and(|(last, at)| last == text && at.elapsed() < every) {
            return;
        }
        self.last_note = Some((text, Instant::now()));
        for (root, _) in &self.driving {
            let _ = self.notes.send((root.clone(), text.to_owned()));
        }
    }

    fn key(&self, down: bool, sym: u32) {
        for (_, vnc) in &self.driving {
            vnc.key(down, sym);
        }
    }

    fn pointer(&mut self, mask: u8, at: (u16, u16)) {
        for (_, vnc) in &self.driving {
            vnc.pointer(mask, at.0, at.1);
        }
        self.sent_pos = Some(at);
    }

    pub fn release(&mut self) {
        self.release_keys();
        if std::mem::take(&mut self.sent_mask) != 0 {
            self.pointer(0, self.sent_pos.unwrap_or_default());
        }
        self.captured = false;
    }

    fn release_keys(&mut self) {
        for (_, sym) in std::mem::take(&mut self.held_keys) {
            self.key(false, sym);
        }
        self.sync_mods(Modifiers::NONE);
    }

    fn sync_mods(&mut self, m: Modifiers) {
        for (i, (want, sym)) in [(m.shift, SHIFT_L), (m.ctrl, CONTROL_L), (m.alt, ALT_L)].into_iter().enumerate() {
            if self.held_mods[i] != want {
                self.key(want, sym);
                self.held_mods[i] = want;
            }
        }
    }

    /// This frame's events over `screen`.
    pub fn forward(&mut self, ctx: &egui::Context, layer: egui::LayerId, screen: Screen) {
        let (events, hover, modifiers, focused) =
            ctx.input(|i| (i.events.clone(), i.pointer.latest_pos(), i.modifiers, i.focused));
        if !focused {
            return; // and `raw_input_hook` has let go of everything
        }
        // An open menu over the view takes its own clicks and wheel.
        let uncovered = |p: Pos2| screen.rect.contains(p) && ctx.layer_id_at(p).is_none_or(|l| l == layer);
        let inside = hover.is_some_and(uncovered);
        let mut typed = false;
        let mut unicode = String::new();
        for (i, event) in events.iter().enumerate() {
            if self.debug && !matches!(event, Event::PointerMoved(_) | Event::MouseMoved(_)) {
                eprintln!("{event:?}");
            }
            if !unicode.is_empty() && !matches!(event, Event::Text(_)) {
                self.type_unicode(&std::mem::take(&mut unicode));
            }
            match event {
                Event::PointerMoved(p) if screen.rect.contains(*p) || self.captured => {
                    if Some(screen.pixel(*p)) != self.sent_pos {
                        self.pointer(self.sent_mask, screen.pixel(*p));
                    }
                }
                Event::PointerButton { pos, button, pressed, .. } => self.button(*button, *pressed, screen.pixel(*pos), uncovered(*pos)),
                Event::MouseWheel { unit, delta, .. } if inside => self.scroll(*unit, *delta),
                Event::Text(_) | Event::Key { .. } if !self.keys => {} // typing into the runner field, not the desktop
                // Ctrl/Alt chords arrive as Key events instead (winit still sends Alt text).
                Event::Text(_) if modifiers.ctrl || modifiers.alt => {}
                Event::Text(text) => {
                    for ch in text.chars() {
                        // WayVNC maps keysyms through its US keymap and drops the rest;
                        // anything else goes through wtype's generated keymap instead.
                        if ch.is_ascii_graphic() || ch == ' ' {
                            if !unicode.is_empty() {
                                self.type_unicode(&std::mem::take(&mut unicode));
                            }
                            // Printable ASCII: the keysym is the code point.
                            self.key(true, ch as u32);
                            self.key(false, ch as u32);
                        } else {
                            unicode.push(ch);
                        }
                    }
                    typed = true;
                }
                Event::Key { key, pressed, modifiers: m, .. } => {
                    self.sync_mods(*m);
                    if !pressed {
                        if let Some(sym) = self.held_keys.remove(key) {
                            self.key(false, sym);
                        }
                        continue;
                    }
                    let Some(sym) = key_keysym(*key, *m) else { continue };
                    // egui reports a key it can't name by its physical key (Tab, Enter…)
                    // and still sends its text; a real Tab/Enter/arrow carries no text.
                    if !(m.ctrl || m.alt) && matches!(events.get(i + 1), Some(Event::Text(_))) {
                        continue;
                    }
                    if let Some(old) = self.held_keys.insert(*key, sym) {
                        if old != sym {
                            self.key(false, old); // auto-repeat after a modifier change
                        }
                    }
                    self.key(true, sym);
                    typed = true;
                }
                Event::WindowFocused(false) => self.release(),
                _ => {}
            }
        }
        if !unicode.is_empty() {
            self.type_unicode(&unicode);
        }
        if self.keys {
            self.sync_mods(modifiers);
        } else {
            self.release_keys(); // focus moved to the runner field
        }
        if typed {
            self.note("typed", Duration::from_secs(5));
        }
    }

    /// A press that starts on the view is captured until all buttons are up, so a drag may
    /// leave the view; presses on the toolbar never reach it.
    fn button(&mut self, button: PointerButton, pressed: bool, at: (u16, u16), on_view: bool) {
        let bit = match button {
            PointerButton::Primary => 1,
            PointerButton::Middle => 2,
            PointerButton::Secondary => 4,
            _ => return,
        };
        if pressed && (on_view || self.captured) {
            if !self.captured {
                self.note("clicked", Duration::from_millis(1500));
            }
            self.sent_mask |= bit;
        } else if !pressed && self.sent_mask & bit != 0 {
            self.sent_mask &= !bit;
        } else {
            return;
        }
        self.captured = self.sent_mask != 0;
        self.pointer(self.sent_mask, at);
    }

    /// The wheel as button presses, one per notch. egui: positive y scrolls up, positive x left.
    fn scroll(&mut self, unit: MouseWheelUnit, delta: Vec2) {
        self.scroll_acc += delta / match unit {
            MouseWheelUnit::Point => 50.0,
            MouseWheelUnit::Line => 1.0,
            MouseWheelUnit::Page => 0.1,
        };
        for (axis, back, on) in [(1, 8, 16), (0, 32, 64)] {
            while self.scroll_acc[axis].abs() >= 1.0 {
                let button = if self.scroll_acc[axis] > 0.0 { back } else { on };
                self.scroll_acc[axis] -= self.scroll_acc[axis].signum();
                let at = self.sent_pos.unwrap_or_default();
                self.pointer(self.sent_mask | button, at);
                self.pointer(self.sent_mask, at);
            }
        }
    }

    /// Literal text on the private display through wtype, as `agent-desk type` does.
    fn type_unicode(&self, text: &str) {
        for (root, _) in &self.driving {
            let Ok(env) = read_json(&root.join("environment.json")) else { continue };
            let (Some(display), Some(runtime)) = (env["WAYLAND_DISPLAY"].as_str(), env["XDG_RUNTIME_DIR"].as_str()) else {
                continue;
            };
            // On stdin: any user can read an argument in /proc, and this may be a password.
            let wtype = Command::new("wtype")
                .args(["-d", "2", "-"])
                .env("WAYLAND_DISPLAY", display)
                .env("XDG_RUNTIME_DIR", runtime)
                .stdin(Stdio::piped())
                .spawn();
            if let Ok(mut wtype) = wtype {
                let _ = wtype.stdin.take().map(|mut pipe| pipe.write_all(text.as_bytes())); // closed here
                let _ = wtype.wait();
            }
        }
    }
}

/// Ctrl+C, X and V as egui's own clipboard events, with what the clipboard holds.
pub fn clipboard_events(ctx: &egui::Context, events: &mut [Event]) {
    for e in events {
        let Event::Key { key, pressed: true, modifiers: m, .. } = e else { continue };
        if !m.ctrl || m.alt || m.shift {
            continue;
        }
        *e = match key {
            Key::C => Event::Copy,
            Key::X => Event::Cut,
            Key::V if ctx.memory(|m| m.focused().is_some()) => {
                let paste = run_timeout(Command::new("wl-paste").args(["--no-newline", "--type", "text"]), Duration::from_secs(1));
                Event::Paste(paste.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default())
            }
            _ => continue,
        };
    }
}

pub fn copy(text: &str) {
    let copy = Command::new("wl-copy").args(["--type", "text/plain"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    if let Ok(mut copy) = copy {
        let _ = copy.stdin.take().map(|mut pipe| pipe.write_all(text.as_bytes()));
        let _ = copy.wait(); // it goes on serving the text from a process of its own
    }
}

/// Keys egui does not deliver as text, plus character keys of Ctrl/Alt chords, as
/// `agent-desk key` sends them: the symbol a real keyboard makes with Shift held.
fn key_keysym(key: Key, m: Modifiers) -> Option<u32> {
    let name = match key.symbol_or_name() {
        _ if key == Key::Quote => "'", // the one character egui has only a name for
        symbol if symbol.len() == 1 => symbol,
        _ => key.name(), // of an arrow, or the minus egui calls U+2212
    };
    let name = name.to_lowercase();
    let sym = chord_symbols(&if m.shift { format!("Shift+{name}") } else { name }).ok()?.pop()?;
    let character = (0x20..0x7f).contains(&sym); // without Ctrl or Alt it arrives as Text
    (m.ctrl || m.alt || !character).then_some(sym)
}

#[cfg(test)]
mod tests {
    use super::{key_keysym, Key, Modifiers};

    #[test]
    fn every_key_has_its_keysym() {
        let (none, ctrl) = (Modifiers::NONE, Modifiers::CTRL);
        let shift = |m: Modifiers| Modifiers { shift: true, ..m };
        for (key, m, want) in [
            (Key::Escape, none, 0xff1b), (Key::Tab, none, 0xff09), (Key::Tab, shift(none), 0xfe20), (Key::Backspace, none, 0xff08),
            (Key::Enter, none, 0xff0d), (Key::Insert, none, 0xff63), (Key::Delete, shift(none), 0xffff), (Key::Home, none, 0xff50),
            (Key::End, none, 0xff57), (Key::PageUp, none, 0xff55), (Key::PageDown, none, 0xff56), (Key::ArrowLeft, none, 0xff51),
            (Key::ArrowUp, none, 0xff52), (Key::ArrowRight, shift(ctrl), 0xff53), (Key::ArrowDown, none, 0xff54),
            (Key::F1, none, 0xffbe), (Key::F12, ctrl, 0xffc9), (Key::Space, ctrl, 0x20), (Key::Z, ctrl, 'z' as u32),
            (Key::Z, shift(ctrl), 'Z' as u32), (Key::Num1, shift(ctrl), '!' as u32), (Key::Slash, ctrl, '/' as u32),
            (Key::Minus, ctrl, '-' as u32), (Key::Minus, shift(ctrl), '_' as u32), (Key::Quote, Modifiers::ALT, '\'' as u32),
            (Key::Plus, shift(ctrl), '+' as u32), (Key::Plus, ctrl, '+' as u32), (Key::Backtick, shift(ctrl), '~' as u32),
        ] {
            assert_eq!(key_keysym(key, m), Some(want), "{key:?} {m:?}");
        }
        assert_eq!((key_keysym(Key::A, none), key_keysym(Key::Space, shift(none))), (None, None), "text, not keys");
    }
}
