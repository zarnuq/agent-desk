//! A small D-Bus client: method calls over a bus's Unix socket, many under way at once. That
//! is all AT-SPI needs, and asking a hundred things in one go is what makes reading an app's
//! controls quick.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

const BATCH: usize = 100; // a bus may allow only 128 unanswered calls
const LARGEST: usize = 8 << 20;
/// How long the other side may take to greet us, and to take the connection at all.
const GREETING: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 3000 });
const ACCEPT: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1000 });
/// For everything asked over one connection. An app that keeps answering, but slowly, would
/// otherwise hold the supervisor for minutes.
const TOTAL: f64 = 25.0;

#[derive(Clone)]
pub enum Arg {
    S(String),
    I(i32),
    U(u32),
    /// A double in a variant, as a property is set.
    Double(f64),
}

#[derive(Clone)]
pub struct Call {
    pub to: String,
    pub path: String,
    pub interface: &'static str,
    pub member: &'static str,
    pub args: Vec<Arg>,
}

/// What came back: one value, or an array of them when the reply holds several.
#[derive(Debug, PartialEq)]
pub enum Reply {
    Ok(Value),
    /// The other side said no: the error's name.
    Error(String),
    /// It said nothing in time. What was asked may still happen.
    Silence,
}

impl Reply {
    pub fn value(self) -> Option<Value> {
        match self {
            Reply::Ok(v) => Some(v),
            _ => None,
        }
    }
}

pub struct Bus {
    sock: UnixStream,
    serial: u32,
    buf: Vec<u8>,
    until: Instant,
}

/// Connect to a Unix socket, or give up. std's connect waits for ever when the other side
/// accepts nobody.
fn dial(name: &[u8], abstract_: bool) -> Result<UnixStream> {
    let mut to: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    to.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let skip = abstract_ as usize; // its name starts with a zero
    if name.is_empty() || name.contains(&0) || name.len() + 1 > to.sun_path.len() {
        bail!("a bad socket name in the bus address");
    }
    for (at, b) in to.sun_path[skip..].iter_mut().zip(name) {
        *at = *b as libc::c_char;
    }
    let size = std::mem::offset_of!(libc::sockaddr_un, sun_path) + skip + name.len();
    let sock = unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        UnixStream::from_raw_fd(fd)
    };
    sock.set_write_timeout(Some(ACCEPT))?; // connect() heeds this one
    let done = unsafe { libc::connect(std::os::fd::AsRawFd::as_raw_fd(&sock), (&raw const to).cast(), size as libc::socklen_t) };
    if done < 0 { Err(std::io::Error::last_os_error().into()) } else { Ok(sock) }
}

impl Bus {
    /// Connect to the bus at `unix:path=...` or `unix:abstract=...`, whichever of ADDRESS answers first.
    pub fn connect(address: &str) -> Result<Bus> {
        let mut bus = Bus::peer(address)?;
        let hello = Call { to: "org.freedesktop.DBus".into(), path: "/org/freedesktop/DBus".into(), interface: "org.freedesktop.DBus", member: "Hello", args: vec![] };
        match bus.call(hello, 3.0)? {
            Reply::Ok(_) => Ok(bus),
            other => bail!("the bus gave no name: {other:?}"),
        }
    }

    /// Connect to a program that serves D-Bus itself, with no bus in between.
    pub fn peer(address: &str) -> Result<Bus> {
        let mut last = anyhow!("no unix socket in the bus address {address:?}");
        for one in address.split(';') {
            let Some(parts) = one.strip_prefix("unix:") else { continue };
            let part = |key: &str| parts.split(',').find_map(|p| p.strip_prefix(key)).map(crate::words::decode);
            let sock = match (part("path="), part("abstract=")) {
                (Some(path), _) => dial(path.as_bytes(), false),
                (_, Some(name)) => dial(name.as_bytes(), true),
                _ => continue,
            };
            match sock {
                Ok(sock) => return Bus::greet(sock),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn greet(mut sock: UnixStream) -> Result<Bus> {
        sock.set_read_timeout(Some(Duration::from_secs(3)))?;
        sock.set_write_timeout(Some(Duration::from_secs(3)))?;
        let uid: String = unsafe { libc::getuid() }.to_string().bytes().map(|b| format!("{b:02x}")).collect();
        sock.write_all(format!("\0AUTH EXTERNAL {uid}\r\n").as_bytes())?;
        let (mut line, until) = (Vec::new(), Instant::now() + GREETING);
        while !line.ends_with(b"\r\n") {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("the bus did not finish its greeting");
            }
            sock.set_read_timeout(Some(left))?;
            let mut byte = [0];
            sock.read_exact(&mut byte)?;
            line.push(byte[0]);
            if line.len() > 1000 {
                bail!("the bus does not speak D-Bus");
            }
        }
        if !line.starts_with(b"OK ") {
            bail!("the bus refused us: {}", String::from_utf8_lossy(&line).trim());
        }
        sock.write_all(b"BEGIN\r\n")?;
        Ok(Bus::over(sock))
    }

    fn over(sock: UnixStream) -> Bus {
        Bus { sock, serial: 0, buf: Vec::new(), until: Instant::now() + Duration::from_secs_f64(TOTAL) }
    }

    /// A bus on which nobody ever answers.
    #[cfg(test)]
    pub fn deaf() -> Bus {
        let (sock, other) = UnixStream::pair().unwrap();
        std::mem::forget(other);
        Bus::over(sock)
    }

    pub fn call(&mut self, call: Call, timeout: f64) -> Result<Reply> {
        Ok(self.call_all(&[call], timeout)?.remove(0))
    }

    /// The replies in the order of CALLS. TIMEOUT is how long nothing at all may arrive.
    pub fn call_all(&mut self, calls: &[Call], timeout: f64) -> Result<Vec<Reply>> {
        let mut out: Vec<Reply> = Vec::with_capacity(calls.len());
        for batch in calls.chunks(BATCH) {
            if Instant::now() > self.until {
                out.resize_with(calls.len(), || Reply::Silence);
                break;
            }
            let (start, mut bytes) = (out.len(), Vec::new());
            let mut waiting = HashMap::new();
            for (i, call) in batch.iter().enumerate() {
                self.serial += 1;
                waiting.insert(self.serial, start + i);
                bytes.extend(message(self.serial, call));
                out.push(Reply::Silence);
            }
            self.sock.write_all(&bytes)?;
            let mut until = Instant::now() + Duration::from_secs_f64(timeout);
            while !waiting.is_empty() {
                let Some((serial, reply)) = self.next(until.min(self.until))? else { break };
                if let Some(i) = waiting.remove(&serial) {
                    out[i] = reply;
                    until = Instant::now() + Duration::from_secs_f64(timeout);
                } // else the answer to a call that was given up
            }
        }
        Ok(out)
    }

    /// The next reply, None when none comes in time. Signals are of no interest.
    fn next(&mut self, until: Instant) -> Result<Option<(u32, Reply)>> {
        loop {
            if let Some(size) = size_of(&self.buf)?
                && self.buf.len() >= size
            {
                let message: Vec<u8> = self.buf.drain(..size).collect();
                match read_message(&message)? {
                    Some(got) => return Ok(Some(got)),
                    None => continue,
                }
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.sock.set_read_timeout(Some(left))?;
            let mut block = [0; 65536];
            match self.sock.read(&mut block) {
                Ok(0) => bail!("the accessibility bus closed the connection"),
                Ok(n) => self.buf.extend_from_slice(&block[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

fn pad(out: &mut Vec<u8>, to: usize) {
    out.resize(out.len().next_multiple_of(to), 0);
}

fn put_string(out: &mut Vec<u8>, s: &str) {
    pad(out, 4);
    out.extend((s.len() as u32).to_le_bytes());
    out.extend(s.as_bytes());
    out.push(0);
}

fn put_signature(out: &mut Vec<u8>, s: &str) {
    out.push(s.len() as u8);
    out.extend(s.as_bytes());
    out.push(0);
}

/// One method call in D-Bus's wire format, little-endian.
fn message(serial: u32, call: &Call) -> Vec<u8> {
    let (mut body, mut signature) = (Vec::new(), String::new());
    for arg in &call.args {
        match arg {
            Arg::S(s) => {
                signature.push('s');
                put_string(&mut body, s);
            }
            Arg::I(n) => {
                signature.push('i');
                pad(&mut body, 4);
                body.extend(n.to_le_bytes());
            }
            Arg::U(n) => {
                signature.push('u');
                pad(&mut body, 4);
                body.extend(n.to_le_bytes());
            }
            Arg::Double(n) => {
                signature.push('v');
                put_signature(&mut body, "d");
                pad(&mut body, 8);
                body.extend(n.to_le_bytes());
            }
        }
    }
    let mut fields = Vec::new(); // starts at offset 16, so its padding is the message's
    for (code, kind, text) in [(1, "o", call.path.as_str()), (2, "s", call.interface), (3, "s", call.member), (6, "s", &call.to)] {
        pad(&mut fields, 8);
        fields.push(code);
        put_signature(&mut fields, kind);
        put_string(&mut fields, text);
    }
    if !signature.is_empty() {
        pad(&mut fields, 8);
        fields.push(8);
        put_signature(&mut fields, "g");
        put_signature(&mut fields, &signature);
    }
    let mut out = vec![b'l', 1, 0, 1];
    for n in [body.len() as u32, serial, fields.len() as u32] {
        out.extend(n.to_le_bytes());
    }
    out.extend(fields);
    pad(&mut out, 8);
    out.extend(body);
    out
}

/// How long the message at the start of BUF is, once enough of it is there to say.
fn size_of(buf: &[u8]) -> Result<Option<usize>> {
    if buf.len() < 16 {
        return Ok(None);
    }
    if buf[0] != b'l' {
        bail!("a big-endian message on the accessibility bus");
    }
    let n = |at: usize| u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]) as usize;
    let size = (16 + n(12)).next_multiple_of(8).saturating_add(n(4));
    if size > LARGEST {
        bail!("a message of {size} bytes on the accessibility bus");
    }
    Ok(Some(size))
}

/// (the call it answers, the answer), or None for anything but a reply.
fn read_message(m: &[u8]) -> Result<Option<(u32, Reply)>> {
    let mut r = Reader { data: m, at: 4 };
    let body = r.u32()? as usize;
    r.at = 12;
    let end = 16 + r.u32()? as usize;
    let (mut serial, mut error, mut signature) = (0, String::new(), String::new());
    while r.at < end {
        r.align(8)?;
        let code = r.bytes(1)?[0];
        let value = r.variant(0)?;
        match code {
            4 => error = value.as_str().unwrap_or_default().into(),
            5 => serial = value.as_u64().unwrap_or(0) as u32,
            8 => signature = value.as_str().unwrap_or_default().into(),
            _ => {}
        }
    }
    match m[1] {
        2 => {}
        3 => return Ok(Some((serial, Reply::Error(error)))),
        _ => return Ok(None),
    }
    r.at = m.len() - body;
    r = Reader { data: &m[r.at..], at: 0 };
    let (mut rest, mut values) = (signature.as_bytes(), Vec::new());
    while !rest.is_empty() {
        values.push(r.value(&mut rest, 0)?);
    }
    Ok(Some((serial, Reply::Ok(if values.len() == 1 { values.remove(0) } else { json!(values) }))))
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn align(&mut self, to: usize) -> Result<()> {
        self.at = self.at.next_multiple_of(to);
        Ok(())
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let got = self.data.get(self.at..self.at.saturating_add(n)).ok_or_else(|| anyhow!("a cut-off D-Bus message"))?;
        self.at += n;
        Ok(got)
    }

    fn number<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.align(N)?;
        Ok(self.bytes(N)?.try_into()?)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.number()?))
    }

    fn text(&mut self, n: usize) -> Result<String> {
        let text = String::from_utf8_lossy(self.bytes(n)?).into_owned();
        self.bytes(1)?; // the closing NUL
        Ok(text)
    }

    fn variant(&mut self, depth: usize) -> Result<Value> {
        let n = self.bytes(1)?[0] as usize;
        let signature = self.text(n)?;
        self.value(&mut signature.as_bytes(), depth + 1)
    }

    /// The value the next type of SIGNATURE says is here; that type is taken off its front.
    fn value(&mut self, signature: &mut &[u8], depth: usize) -> Result<Value> {
        let Some((&kind, rest)) = signature.split_first() else { bail!("a D-Bus value without a type") };
        if depth > 32 {
            bail!("a D-Bus value nested too deep");
        }
        *signature = rest;
        Ok(match kind {
            b'y' => json!(self.bytes(1)?[0]),
            b'b' => json!(self.u32()? != 0),
            b'n' => json!(i16::from_le_bytes(self.number()?)),
            b'q' => json!(u16::from_le_bytes(self.number()?)),
            b'i' => json!(i32::from_le_bytes(self.number()?)),
            b'u' | b'h' => json!(self.u32()?),
            b'x' => json!(i64::from_le_bytes(self.number()?)),
            b't' => json!(u64::from_le_bytes(self.number()?)),
            b'd' => json!(f64::from_le_bytes(self.number()?)),
            b's' | b'o' => {
                let n = self.u32()? as usize;
                json!(self.text(n)?)
            }
            b'g' => {
                let n = self.bytes(1)?[0] as usize;
                json!(self.text(n)?)
            }
            b'v' => self.variant(depth)?,
            b'(' | b'{' => {
                self.align(8)?;
                let mut fields = Vec::new();
                while !matches!(signature.first(), Some(b')' | b'}')) {
                    fields.push(self.value(signature, depth + 1)?);
                }
                *signature = &signature[1..];
                json!(fields)
            }
            b'a' => {
                let size = self.u32()? as usize;
                let element = *signature;
                *signature = &element[type_length(element)?..];
                if matches!(element[0], b'x' | b't' | b'd' | b'(' | b'{') {
                    self.align(8)?;
                }
                let (end, mut items) = (self.at.saturating_add(size), Vec::new());
                while self.at < end {
                    let at = self.at;
                    items.push(self.value(&mut &element[..], depth + 1)?);
                    if self.at == at {
                        bail!("a D-Bus array of nothing"); // it would never end
                    }
                }
                json!(items)
            }
            other => bail!("unknown D-Bus type {:?}", other as char),
        })
    }
}

/// How many characters the first type of SIGNATURE takes.
fn type_length(signature: &[u8]) -> Result<usize> {
    let (mut at, mut open) = (0, 0);
    loop {
        match signature.get(at) {
            None => bail!("an unfinished D-Bus type"),
            Some(b'(' | b'{') => open += 1,
            Some(b')' | b'}') => open -= 1,
            Some(b'a') => {
                at += 1;
                continue; // what it is an array of
            }
            Some(_) => {}
        }
        at += 1;
        if open == 0 {
            return Ok(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply with this body, as a bus would send it.
    fn reply(signature: &str, body: &[u8]) -> Vec<u8> {
        let mut fields = vec![5];
        put_signature(&mut fields, "u");
        pad(&mut fields, 4);
        fields.extend(7u32.to_le_bytes());
        pad(&mut fields, 8);
        fields.push(8);
        put_signature(&mut fields, "g");
        put_signature(&mut fields, signature);
        let mut m = vec![b'l', 2, 0, 1];
        for n in [body.len() as u32, 1, fields.len() as u32] {
            m.extend(n.to_le_bytes());
        }
        m.extend(fields);
        pad(&mut m, 8);
        m.extend(body);
        m
    }

    #[test]
    fn replies_are_read_by_their_types() {
        let mut body = Vec::new();
        // a(so) with one entry, then au, then a variant with a double
        let mut entry = Vec::new();
        put_string(&mut entry, ":1.5");
        put_string(&mut entry, "/a");
        body.extend((entry.len() as u32).to_le_bytes());
        pad(&mut body, 8);
        body.extend(entry);
        pad(&mut body, 4);
        body.extend(8u32.to_le_bytes());
        body.extend([1u32, 2].iter().flat_map(|n| n.to_le_bytes()));
        put_signature(&mut body, "d");
        pad(&mut body, 8);
        body.extend(2.5f64.to_le_bytes());
        let m = reply("a(so)auv", &body);
        assert_eq!(size_of(&m).unwrap(), Some(m.len()));
        assert_eq!(read_message(&m).unwrap(), Some((7, Reply::Ok(json!([[[":1.5", "/a"]], [1, 2], 2.5])))));
        assert_eq!(read_message(&reply("as", &[0; 4])).unwrap(), Some((7, Reply::Ok(json!([])))));
        assert!(read_message(&reply("s", &[200, 0, 0, 0, b'x', 0])).is_err(), "a length past the end");
        assert!(read_message(&reply("a(", &[0; 8])).is_err());
        assert!(read_message(&reply("a()", &[8, 0, 0, 0, 0, 0, 0, 0])).is_err(), "elements that take no room");
    }

    #[test]
    fn a_call_reads_back() {
        let call = Call { to: ":1.2".into(), path: "/x".into(), interface: "a.b", member: "Set", args: vec![Arg::S("æ".into()), Arg::I(-3), Arg::Double(1.5), Arg::U(9)] };
        let mut m = message(7, &call);
        assert_eq!(size_of(&m).unwrap(), Some(m.len()));
        m[1] = 2; // read it as if it were a reply
        assert_eq!(read_message(&m).unwrap(), Some((0, Reply::Ok(json!(["æ", -3, 1.5, 9])))));
    }

    #[test]
    fn a_bus_that_answers_and_one_that_does_not() {
        let dir = std::env::temp_dir().join(format!("agent-desk-bus-{}", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        let server = std::os::unix::net::UnixListener::bind(&dir).unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut got = [0; 4096];
            let n = s.read(&mut got).unwrap();
            assert!(got[..n].starts_with(b"\0AUTH EXTERNAL "));
            s.write_all(b"OK abc\r\n").unwrap();
            let mut seen = 0;
            while seen < 7 + 100 {
                seen += s.read(&mut got).unwrap(); // BEGIN and Hello
            }
            let mut name = Vec::new();
            put_string(&mut name, ":1.9");
            let mut hello = reply("s", &name);
            let at = hello.windows(4).position(|w| w == 7u32.to_le_bytes()).unwrap();
            hello[at] = 1; // answers call 1
            s.write_all(&hello).unwrap();
            let _ = s.read(&mut got); // the call that is never answered
            std::thread::sleep(Duration::from_millis(400));
        });
        let mut bus = Bus::connect(&format!("unix:path={},guid=1", dir.display())).unwrap();
        let call = Call { to: ":1.2".into(), path: "/x".into(), interface: "a.b", member: "C", args: vec![] };
        assert_eq!(bus.call(call, 0.1).unwrap(), Reply::Silence);
        t.join().unwrap();
        std::fs::remove_file(dir).unwrap();
        assert!(Bus::connect("tcp:host=x").is_err());
    }

    #[test]
    fn a_program_that_stalls_holds_nobody() {
        let path = std::env::temp_dir().join(format!("agent-desk-stall-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let server = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let address = format!("unix:path={}", path.display());
        let t = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(60));
                if s.write_all(b"O").is_err() {
                    break;
                }
            }
            server
        });
        let at = Instant::now();
        assert!(Bus::peer(&address).is_err(), "a greeting a byte at a time");
        assert!(at.elapsed() < Duration::from_millis(550), "{:?}", at.elapsed());
        let server = t.join().unwrap();
        // Nobody accepts, and the queue is full.
        unsafe { libc::listen(std::os::fd::AsRawFd::as_raw_fd(&server), 0) };
        let at = Instant::now();
        let queue: Vec<_> = (0..3).map(|_| dial(path.to_str().unwrap().as_bytes(), false)).collect();
        assert!(queue.last().unwrap().is_err() && at.elapsed() < Duration::from_secs(1));
        std::fs::remove_file(path).unwrap();
    }
}
