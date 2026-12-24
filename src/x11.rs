//! Is the focused window an X11 one? Xwayland apps read a key's code in the layout they
//! started with, so the characters `wtype` makes up arrive as digits there and real keys
//! are needed. The window manager doesn't say which kind a window is; the X server does.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// DISPLAY is of the form `:N`. Never starts Xwayland, which connecting would.
pub fn focused(display: &str) -> bool {
    running(display) && input_focus(display).is_some_and(|w| w > 1)
}

fn running(display: &str) -> bool {
    fs::read_dir("/proc").into_iter().flatten().flatten().any(|p| {
        fs::read(p.path().join("comm")).is_ok_and(|c| c == b"Xwayland\n")
            && fs::read(p.path().join("cmdline")).is_ok_and(|c| c.split(|b| *b == 0).any(|a| a == display.as_bytes()))
    })
}

/// The X window with the input focus: 0 (none) or 1 (whatever is under the pointer) while
/// a Wayland one has it. `_NET_ACTIVE_WINDOW` won't do: it then names a placeholder.
fn input_focus(display: &str) -> Option<u32> {
    let mut x = UnixStream::connect(format!("/tmp/.X11-unix/X{}", display.strip_prefix(':')?)).ok()?;
    x.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    x.set_write_timeout(Some(Duration::from_secs(1))).ok()?;
    // Little-endian, protocol 11.0, no authorization (Xwayland under wlroots asks for none).
    x.write_all(&[b'l', 0, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0]).ok()?;
    let mut head = [0u8; 8];
    x.read_exact(&mut head).ok()?;
    if head[0] != 1 {
        return None;
    }
    x.read_exact(&mut vec![0u8; u16::from_le_bytes([head[6], head[7]]) as usize * 4]).ok()?;
    x.write_all(&[43, 0, 1, 0]).ok()?; // GetInputFocus
    let mut reply = [0u8; 32];
    x.read_exact(&mut reply).ok()?;
    (reply[0] == 1).then(|| u32::from_le_bytes([reply[8], reply[9], reply[10], reply[11]]))
}
