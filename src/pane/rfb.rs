//! A minimal RFB 3.8 client for the agent desktop's private WayVNC Unix socket.
//! Security type None only (WayVNC runs with enable_auth=false on a 0700 dir),
//! Raw encoding plus the DesktopSize pseudo-encoding: over a local socket Raw
//! costs nothing worth compressing, and WayVNC only sends damaged regions.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui::Color32;

pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<Color32>,
    /// Box around what changed since the UI last uploaded: x0, y0, x1, y1.
    pub dirty: Option<[usize; 4]>,
    /// The size of the boxes around what changed in each update, added up.
    pub area: usize,
    /// The size changed (or a new connection began): upload the whole image.
    pub resized: bool,
    pub connected: bool,
    /// Whole updates received at this size: 0 is still the blank frame.
    pub updates: u64,
    pub error: Option<String>,
}

/// Which updates to ask WayVNC for: none for a session nobody is looking at.
struct Flow {
    visible: bool,
    /// The request held back while hidden: incremental, width, height.
    owed: Option<(bool, usize, usize)>,
}

pub struct Shared {
    pub frame: Mutex<Frame>,
    flow: Mutex<Flow>,
    /// Off: hang up, and don't connect again until it is on.
    wanted: AtomicBool,
    /// The session is gone from the pane: end the thread.
    quit: AtomicBool,
    writer: Mutex<Option<UnixStream>>,
}

impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            frame: Mutex::new(Frame {
                width: 0,
                height: 0,
                pixels: Vec::new(),
                dirty: None,
                area: 0,
                resized: false,
                connected: false,
                updates: 0,
                error: None,
            }),
            flow: Mutex::new(Flow { visible: true, owed: None }),
            wanted: AtomicBool::new(true),
            quit: AtomicBool::new(false),
            writer: Mutex::new(None),
        })
    }

    pub fn quit(&self) {
        self.quit.store(true, Ordering::SeqCst);
        self.connect(false);
    }

    pub fn connect(&self, wanted: bool) {
        let writer = self.writer.lock().unwrap(); // `session` looks at `wanted` under it
        self.wanted.store(wanted, Ordering::SeqCst);
        if let Some(stream) = writer.as_ref().filter(|_| !wanted) {
            let _ = stream.shutdown(std::net::Shutdown::Both); // wakes the reader thread
        }
    }

    pub fn set_visible(&self, visible: bool) {
        let mut flow = self.flow.lock().unwrap();
        flow.visible = visible;
        if visible {
            if let Some((incremental, w, h)) = flow.owed.take() {
                self.send_request(incremental, w, h);
            }
        }
    }

    fn send_request(&self, incremental: bool, w: usize, h: usize) {
        let mut msg = [3, incremental as u8, 0, 0, 0, 0, 0, 0, 0, 0];
        msg[6..8].copy_from_slice(&(w as u16).to_be_bytes());
        msg[8..10].copy_from_slice(&(h as u16).to_be_bytes());
        self.send(&msg);
    }

    fn send(&self, bytes: &[u8]) {
        // A failed write means the server went away; the reader thread notices
        // the closed socket and reconnects, so there is nothing to report here.
        if let Some(stream) = self.writer.lock().unwrap().as_mut() {
            let _ = stream.write_all(bytes);
        }
    }

    pub fn pointer(&self, mask: u8, x: u16, y: u16) {
        let [xh, xl] = x.to_be_bytes();
        let [yh, yl] = y.to_be_bytes();
        self.send(&[5, mask, xh, xl, yh, yl]);
    }

    pub fn key(&self, down: bool, keysym: u32) {
        let mut msg = [4, down as u8, 0, 0, 0, 0, 0, 0];
        msg[4..].copy_from_slice(&keysym.to_be_bytes());
        self.send(&msg);
    }
}

/// Keep a connection to `socket` for the life of the process: wait for it to
/// appear, reconnect whenever it drops (desktop stopped or restarted). `notify` is
/// called after each update and when the connection changes.
pub fn spawn(socket: PathBuf, shared: Arc<Shared>, notify: impl Fn() + Send + 'static) {
    thread::spawn(move || while !shared.quit.load(Ordering::SeqCst) {
        if shared.wanted.load(Ordering::SeqCst) && socket.exists() {
            let result = session(&socket, &shared, &notify);
            *shared.writer.lock().unwrap() = None;
            shared.flow.lock().unwrap().owed = None;
            let mut frame = shared.frame.lock().unwrap();
            frame.connected = false;
            frame.error = result.err().map(|e| e.to_string());
            drop(frame);
            notify();
        }
        thread::sleep(Duration::from_millis(500));
    });
}

fn read_exact<const N: usize>(s: &mut UnixStream) -> io::Result<[u8; N]> {
    let mut buf = [0u8; N];
    s.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_u16(s: &mut UnixStream) -> io::Result<u16> {
    Ok(u16::from_be_bytes(read_exact::<2>(s)?))
}

fn read_u32(s: &mut UnixStream) -> io::Result<u32> {
    Ok(u32::from_be_bytes(read_exact::<4>(s)?))
}

fn skip(s: &mut UnixStream, len: u64) -> io::Result<()> {
    let copied = io::copy(&mut Read::by_ref(s).take(len), &mut io::sink())?;
    if copied != len {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short message"));
    }
    Ok(())
}

fn fail(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

fn reason(s: &mut UnixStream) -> io::Error {
    match read_u32(s) {
        Ok(len) if len <= 4096 => {
            let mut text = vec![0; len as usize];
            match s.read_exact(&mut text) {
                Ok(()) => fail(String::from_utf8_lossy(&text).into_owned()),
                Err(e) => e,
            }
        }
        Ok(_) => fail("server refused the connection"),
        Err(e) => e,
    }
}

fn request_update(shared: &Shared, incremental: bool, w: usize, h: usize) {
    let mut flow = shared.flow.lock().unwrap();
    if flow.visible {
        shared.send_request(incremental, w, h);
    } else {
        flow.owed = Some((incremental, w, h)); // one is outstanding at a time
    }
}

/// The agent desktop is one output; 8K by 8K is far past any real one. Anything
/// bigger (or empty) is a broken server, and allocating it would abort the pane.
const MAX_PIXELS: usize = 8192 * 8192;

fn check_size(width: usize, height: usize) -> io::Result<()> {
    if width == 0 || height == 0 || width * height > MAX_PIXELS {
        return Err(fail(format!("implausible desktop size {width}x{height}")));
    }
    Ok(())
}

fn session(path: &Path, shared: &Shared, notify: &dyn Fn()) -> io::Result<()> {
    let mut s = UnixStream::connect(path)?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    let version = read_exact::<12>(&mut s)?;
    if &version[..10] != b"RFB 003.00" {
        return Err(fail(format!("unsupported server {:?}", String::from_utf8_lossy(&version))));
    }
    s.write_all(b"RFB 003.008\n")?;
    let count = read_exact::<1>(&mut s)?[0];
    if count == 0 {
        return Err(reason(&mut s));
    }
    let mut types = vec![0; count as usize];
    s.read_exact(&mut types)?;
    if !types.contains(&1) {
        return Err(fail("server requires authentication"));
    }
    s.write_all(&[1])?;
    if read_u32(&mut s)? != 0 {
        return Err(reason(&mut s));
    }
    s.write_all(&[1])?; // shared: the supervisor's input client stays connected
    let init = read_exact::<24>(&mut s)?;
    let mut width = u16::from_be_bytes([init[0], init[1]]) as usize;
    let mut height = u16::from_be_bytes([init[2], init[3]]) as usize;
    check_size(width, height)?;
    let name_len = u32::from_be_bytes([init[20], init[21], init[22], init[23]]);
    skip(&mut s, name_len as u64)?;
    // An idle desktop sends nothing for as long as it stays idle.
    s.set_read_timeout(None)?;

    // 32 bpp true colour, little endian, red at byte 0: bytes arrive as R G B X.
    s.write_all(&[0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0])?;
    let mut encodings = vec![2, 0, 0, 2];
    encodings.extend_from_slice(&0i32.to_be_bytes()); // Raw
    encodings.extend_from_slice(&(-223i32).to_be_bytes()); // DesktopSize
    s.write_all(&encodings)?;
    let writer = s.try_clone()?;
    // Input is written from the UI thread under the writer lock: a wedged server
    // must not freeze the pane.
    writer.set_write_timeout(Some(Duration::from_secs(1)))?;
    {
        let mut slot = shared.writer.lock().unwrap();
        if !shared.wanted.load(Ordering::SeqCst) {
            return Ok(());
        }
        *slot = Some(writer);
    }
    reset(shared, width, height);
    request_update(shared, false, width, height);
    notify();

    let mut buf = Vec::new();
    loop {
        let mut resized = false;
        match read_exact::<1>(&mut s)?[0] {
            0 => {
                read_exact::<1>(&mut s)?;
                let rects = read_u16(&mut s)?;
                for _ in 0..rects {
                    let r = read_exact::<12>(&mut s)?;
                    let x = u16::from_be_bytes([r[0], r[1]]) as usize;
                    let y = u16::from_be_bytes([r[2], r[3]]) as usize;
                    let w = u16::from_be_bytes([r[4], r[5]]) as usize;
                    let h = u16::from_be_bytes([r[6], r[7]]) as usize;
                    match i32::from_be_bytes([r[8], r[9], r[10], r[11]]) {
                        0 => {
                            if x + w > width || y + h > height {
                                return Err(fail("rectangle outside the framebuffer"));
                            }
                            buf.resize(w * h * 4, 0);
                            s.read_exact(&mut buf)?;
                            blit(shared, &buf, x, y, w, h);
                        }
                        -223 => {
                            check_size(w, h)?;
                            width = w;
                            height = h;
                            reset(shared, width, height);
                            resized = true;
                        }
                        other => return Err(fail(format!("unrequested encoding {other}"))),
                    }
                }
                // reset() blanked the frame: ask for all of it, not just what changes next.
                request_update(shared, !resized, width, height);
                if !resized {
                    shared.frame.lock().unwrap().updates += 1;
                }
                notify();
            }
            1 => {
                read_exact::<3>(&mut s)?;
                let n = read_u16(&mut s)?;
                skip(&mut s, n as u64 * 6)?;
            }
            2 => {} // bell
            3 => {
                read_exact::<3>(&mut s)?;
                let len = read_u32(&mut s)?;
                skip(&mut s, len as u64)?;
            }
            other => return Err(fail(format!("unknown server message {other}"))),
        }
    }
}

fn reset(shared: &Shared, width: usize, height: usize) {
    let mut f = shared.frame.lock().unwrap();
    f.width = width;
    f.height = height;
    f.pixels = vec![Color32::BLACK; width * height];
    f.dirty = None;
    f.area = 0;
    f.resized = true;
    f.connected = true;
    f.updates = 0;
    f.error = None;
}

fn blit(shared: &Shared, data: &[u8], x: usize, y: usize, w: usize, h: usize) {
    let mut f = shared.frame.lock().unwrap();
    let stride = f.width;
    let mut changed: Option<[usize; 4]> = None;
    for row in 0..h {
        let src = &data[row * w * 4..(row + 1) * w * 4];
        let dst = &mut f.pixels[(y + row) * stride + x..(y + row) * stride + x + w];
        for (i, (px, c)) in dst.iter_mut().zip(src.chunks_exact(4)).enumerate() {
            let new = Color32::from_rgb(c[0], c[1], c[2]);
            if *px != new {
                *px = new;
                let [a, b, c, _] = changed.unwrap_or([x + i, y + row, 0, 0]);
                changed = Some([a.min(x + i), b, c.max(x + i + 1), y + row + 1]);
            }
        }
    }
    // Much is sent again unchanged: all of it to a new viewer, twice.
    let Some([x, y, x1, y1]) = changed else { return };
    f.area += (x1 - x) * (y1 - y);
    f.dirty = Some(match f.dirty {
        Some([a, b, c, d]) => [a.min(x), b.min(y), c.max(x1), d.max(y1)],
        None => [x, y, x1, y1],
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A server that does the 3.8 handshake with no auth, announces `init` as its
    /// size, then sends a DesktopSize update of `resize`; returns the client's
    /// first FramebufferUpdateRequest after that update, if it sent one.
    fn serve(init: (u16, u16), resize: (u16, u16)) -> (io::Result<()>, Option<[u8; 10]>) {
        let dir = std::env::temp_dir().join(format!("agent-desk-rfb-test-{}-{}-{}", std::process::id(), init.0, resize.0));
        let _ = std::fs::remove_file(&dir);
        let listener = UnixListener::bind(&dir).unwrap();
        let server = thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            c.write_all(b"RFB 003.008\n").unwrap();
            let _ = read_exact::<12>(&mut c);
            c.write_all(&[1, 1]).unwrap();
            let _ = read_exact::<1>(&mut c);
            c.write_all(&0u32.to_be_bytes()).unwrap();
            let _ = read_exact::<1>(&mut c);
            let mut si = [0u8; 24];
            si[0..2].copy_from_slice(&init.0.to_be_bytes());
            si[2..4].copy_from_slice(&init.1.to_be_bytes());
            if c.write_all(&si).is_err() {
                return None;
            }
            // SetPixelFormat (20), SetEncodings (4 + 2*4), first full request (10)
            let mut skip_bytes = [0u8; 42];
            if c.read_exact(&mut skip_bytes).is_err() {
                return None;
            }
            let mut update = vec![0u8, 0, 0, 1, 0, 0, 0, 0];
            update.extend_from_slice(&resize.0.to_be_bytes());
            update.extend_from_slice(&resize.1.to_be_bytes());
            update.extend_from_slice(&(-223i32).to_be_bytes());
            c.write_all(&update).ok()?;
            let request = read_exact::<10>(&mut c).ok();
            drop(c); // ends the client's session with an error
            request
        });
        let shared = Shared::new();
        let result = session(&dir, &shared, &|| {});
        *shared.writer.lock().unwrap() = None; // hangs up, or the server waits out its timeout
        let request = server.join().unwrap();
        let _ = std::fs::remove_file(&dir);
        (result, request)
    }

    #[test]
    fn resize_asks_for_the_whole_frame() {
        let (_, request) = serve((640, 480), (800, 600));
        let r = request.expect("a request after the resize");
        assert_eq!(r[0..2], [3, 0], "non-incremental");
        assert_eq!(r[6..10], [3, 32, 2, 88], "800x600");
    }

    #[test]
    fn only_what_differs_counts_as_changed() {
        let shared = Shared::new();
        reset(&shared, 100, 50);
        let mut data = vec![0; 60 * 40 * 4];
        blit(&shared, &data, 10, 5, 60, 40);
        let seen = || {
            let f = shared.frame.lock().unwrap();
            (f.area, f.dirty)
        };
        assert_eq!(seen(), (0, None), "the same again");
        for (x, y) in [(3, 2), (8, 7), (1, 4)] {
            data[(y * 60 + x) * 4 + 1] = 200;
        }
        blit(&shared, &data, 10, 5, 60, 40);
        assert_eq!(seen(), (8 * 6, Some([11, 7, 19, 13])));
        assert_eq!(shared.frame.lock().unwrap().pixels[7 * 100 + 13], Color32::from_rgb(0, 200, 0));
    }

    #[test]
    fn a_hidden_session_asks_again_when_shown() {
        let (ours, mut server) = UnixStream::pair().unwrap();
        let shared = Shared::new();
        *shared.writer.lock().unwrap() = Some(ours);
        server.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        shared.set_visible(false);
        request_update(&shared, true, 800, 600);
        assert!(read_exact::<10>(&mut server).is_err(), "nothing while hidden");
        shared.set_visible(true);
        assert_eq!(read_exact::<10>(&mut server).unwrap()[..2], [3, 1]);
        shared.set_visible(true);
        assert!(read_exact::<10>(&mut server).is_err(), "asked once");
    }

    #[test]
    fn implausible_sizes_end_the_session() {
        for (init, resize) in [((640, 480), (65535, 65535)), ((640, 480), (0, 600)), ((0, 0), (1, 1))] {
            let (result, request) = serve(init, resize);
            let error = result.expect_err("must refuse").to_string();
            assert!(error.contains("implausible desktop size"), "{init:?} {resize:?}: {error}");
            assert!(request.is_none());
        }
    }
}
