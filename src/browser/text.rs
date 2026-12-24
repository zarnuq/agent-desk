//! Addresses and small encodings the browser verbs share.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::cli::usage;
use crate::util::home;
pub use crate::words::*;

pub fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or_default()
}

/// (scheme, host with port, path)
fn split_url(url: &str) -> (&str, &str, &str) {
    let url = url.split(['?', '#']).next().unwrap_or_default();
    let (scheme, rest) = url.split_once(':').unwrap_or(("", url));
    match rest.strip_prefix("//") {
        Some(rest) => {
            let at = rest.find('/').unwrap_or(rest.len());
            (scheme, &rest[..at], &rest[at..])
        }
        None => (scheme, "", rest),
    }
}

/// scheme://host/path, as the page recorder names a page (no query, no fragment).
pub fn page_key(url: &str) -> String {
    let (scheme, host, path) = split_url(url);
    format!("{scheme}://{host}{path}")
}

/// host/path of a URL for the history: no scheme, query or fragment (tokens live there).
pub fn page_label(url: &str) -> String {
    let (scheme, host, path) = split_url(url);
    if scheme == "file" {
        return decode(path).rsplit('/').next().unwrap_or_default().to_owned();
    }
    if host.is_empty() && !matches!(scheme, "" | "about") {
        return format!("a {scheme}: page"); // data:, javascript:, blob: are content or script, not an address
    }
    let host = host.rsplit('@').next().unwrap_or_default(); // never user:password
    cut(&format!("{host}{}", path.trim_end_matches('/')), 60).to_owned()
}

fn file_url(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"/_.-~".contains(&b) { out.push(b as char) } else { out.push_str(&format!("%{b:02X}")) }
    }
    out
}

pub fn expand(path: &str) -> PathBuf {
    let path = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => home().join(rest.trim_start_matches('/')),
        _ => PathBuf::from(path),
    };
    std::path::absolute(&path).unwrap_or(path)
}

/// A page's text where our output has it without quotes: one line, nothing in it a terminal would act
/// on, and no more than CHARS of it.
pub fn shown(text: &str, chars: usize) -> String {
    let text = squeeze(text);
    let quoted = quote(cut(&text, chars));
    let end = if text.chars().nth(chars).is_some() { "…" } else { "" };
    quoted[1..quoted.len() - 1].to_owned() + end
}

/// The lines that came into a page's text and those that went. One in which only a clock went on is neither.
pub struct TextChange {
    pub added: Vec<String>,
    pub gone: Vec<String>,
    pub clock: bool,
}

pub fn text_change(before: &[String], now: &[String], elapsed: f64) -> TextChange {
    // Counted: the second of two equal rows is new too.
    let without = |all: &[String], known: &[String]| -> Vec<String> {
        let mut left: HashMap<&String, usize> = HashMap::new();
        known.iter().for_each(|l| *left.entry(l).or_default() += 1);
        all.iter().filter(|l| left.get_mut(l).filter(|n| **n > 0).map(|n| *n -= 1).is_none()).cloned().collect()
    };
    let (new, old) = (without(now, before), without(before, now));
    let added: Vec<String> = new.iter().filter(|l| !ticked(&old, l, elapsed)).cloned().collect();
    TextChange { clock: added.len() < new.len(), added, gone: old.iter().filter(|l| !ticked(&new, l, elapsed)).cloned().collect() }
}

/// Is NOW a line of BEFORE in which only a clock (h:mm:ss) went on, by no more than ELAPSED allows?
fn ticked(before: &[String], now: &str, elapsed: f64) -> bool {
    let clock = |line: &str| -> Option<(String, i64)> {
        let b = line.as_bytes();
        let digits = |at: usize, n: usize| b.get(at..at + n).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
        let colon = (1..b.len()).find(|&i| b[i] == b':' && digits(i - 1, 1) && digits(i + 1, 2) && b.get(i + 3) == Some(&b':') && digits(i + 4, 2))?;
        let start = if colon >= 2 && digits(colon - 2, 1) { colon - 2 } else { colon - 1 };
        let part = |r: std::ops::Range<usize>| line[r].parse::<i64>().unwrap_or(0);
        Some((format!("{}\0{}", &line[..start], &line[colon + 6..]), part(start..colon) * 3600 + part(colon + 1..colon + 3) * 60 + part(colon + 4..colon + 6)))
    };
    let Some((rest, at)) = clock(now) else { return false };
    before.iter().filter_map(|l| clock(l)).any(|(r, was)| r == rest && (at - was).abs() as f64 <= elapsed + 2.0)
}

/// With an @ in it, `x:y@host` is a sign-in unless x is one of these.
const SCHEMES: &[&str] = &[
    "http", "https", "file", "about", "data", "javascript", "mailto", "view-source", "blob", "moz-extension", "chrome-extension", "chrome",
    "resource", "ftp", "ws", "wss", "tel", "sms",
];

/// What a person typing into the address bar means: a scheme is kept, a path is a file, a
/// local, single-label or private host is plain http (dev servers, routers), anything else
/// https. `host:port` is not a scheme.
pub fn normalize_url(raw: &str) -> Result<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return usage("a URL can't be empty");
    }
    if raw.starts_with(['/', '~']) || raw.starts_with("./") || raw.starts_with("../") || raw == "." || raw == ".." {
        let at = if expand(raw).exists() { raw.len() } else { raw.find(['?', '#']).unwrap_or(raw.len()) }; // /a.html#part
        return Ok(file_url(&expand(&raw[..at])) + &raw[at..]);
    }
    let authority = raw.split(['/', '?', '#']).next().unwrap_or_default();
    let after_colon = raw.split_once(':').map(|(_, rest)| rest);
    let has_port = after_colon.is_some_and(|rest| {
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        end > 0 && (end == rest.len() || rest[end..].starts_with(['/', '?', '#']))
    });
    let scheme = raw.split_once(':').map(|(s, _)| s).filter(|s| {
        s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    });
    if let Some(s) = scheme
        && !has_port
        && (!authority.contains('@') || SCHEMES.contains(&s.to_ascii_lowercase().as_str()))
    {
        return Ok(raw.to_owned());
    }
    let host = authority.rsplit('@').next().unwrap_or_default().to_lowercase();
    let host = if host.starts_with('[') { host.split_inclusive(']').next() } else { host.split(':').next() }.unwrap_or_default();
    Ok(format!("{}{raw}", if is_local(host) { "http://" } else { "https://" }))
}

fn is_local(host: &str) -> bool {
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        let [a, b, ..] = ip.octets();
        return ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || (a == 100 && (64..128).contains(&b));
    }
    host == "[::1]"
        || (!host.contains('.') && !host.starts_with('['))
        || [".localhost", ".local", ".lan", ".home.arpa", ".internal"].iter().any(|s| host.ends_with(s))
}

/// WebDriver reads these characters as keys: Ctrl+V or Enter hidden inside "text".
pub fn has_key_codes(text: &str) -> bool {
    text.chars().any(|c| ('\u{e000}'..='\u{f8ff}').contains(&c))
}

pub fn base64_decode(text: &str) -> Vec<u8> {
    let (mut out, mut bits, mut n) = (Vec::with_capacity(text.len() * 3 / 4), 0u32, 0);
    for b in text.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue, // padding, line breaks
        };
        bits = bits << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_is_what_a_person_means() {
        for (raw, want) in [
            ("localhost", "http://localhost"), ("localhost:3000/a?b=1", "http://localhost:3000/a?b=1"), ("LOCALHOST:80", "http://LOCALHOST:80"),
            ("app.localhost:5173", "http://app.localhost:5173"), ("127.0.0.1:8080", "http://127.0.0.1:8080"), ("[::1]:5173/x", "http://[::1]:5173/x"),
            ("192.168.1.5:80", "http://192.168.1.5:80"), ("10.0.0.2", "http://10.0.0.2"), ("172.20.1.1:9000", "http://172.20.1.1:9000"),
            ("172.32.1.1", "https://172.32.1.1"), ("example.com/x", "https://example.com/x"), ("example.com:8443", "https://example.com:8443"),
            ("https://x.org", "https://x.org"), ("http://localhost:3000", "http://localhost:3000"), ("file:///tmp/a.html", "file:///tmp/a.html"),
            ("about:blank", "about:blank"), ("data:text/html,hi", "data:text/html,hi"), ("moz-extension://abc/page.html", "moz-extension://abc/page.html"),
            ("/tmp/a b.html", "file:///tmp/a%20b.html"), ("/tmp/nonexistent-agent-desk.html#sec", "file:///tmp/nonexistent-agent-desk.html#sec"),
            ("user:pass@localhost:3000", "http://user:pass@localhost:3000"), ("user@example.com/x", "https://user@example.com/x"),
            ("router", "http://router"), ("nas:5000/ui", "http://nas:5000/ui"), ("printer.local", "http://printer.local"),
            ("pi.home.arpa:8080", "http://pi.home.arpa:8080"), ("100.100.1.2", "http://100.100.1.2"), ("javascript:void(0)", "javascript:void(0)"),
            ("mailto:a@b.c", "mailto:a@b.c"),
        ] {
            assert_eq!(normalize_url(raw).unwrap(), want, "{raw}");
        }
        assert!(normalize_url("  ").is_err());
        let relative = normalize_url("./a.html").unwrap();
        assert!(relative.starts_with("file:///") && relative.ends_with("/a.html"), "{relative}");
    }

    #[test]
    fn a_page_is_named_without_what_may_be_secret() {
        for (url, want) in [
            ("https://x.org/login?next=1", "x.org/login"), ("http://localhost:3000/a?token=abc#x", "localhost:3000/a"),
            ("file:///tmp/f%20g.html", "f g.html"), ("https://me:pw@x.org/", "x.org"), ("", ""),
            ("data:text/html,<p>secret", "a data: page"), ("javascript:send('pw')", "a javascript: page"), ("about:blank", "blank"),
        ] {
            assert_eq!(page_label(url), want);
        }
        assert_eq!((page_key("http://h/a?b#c").as_str(), page_key("about:blank").as_str()), ("http://h/a", "about://blank"));
    }

    #[test]
    fn page_text_stays_one_line() {
        assert_eq!(shown("a\nnavigated \u{1b}[31m  b", 40), "a navigated \\x1b[31m b");
        assert_eq!((shown("abcdef", 3), shown("it's", 9)), ("abc…".into(), "it's".into()));
    }

    #[test]
    fn a_clock_is_no_change() {
        let before = ["Now 9:59:59 PM".to_owned(), "Total 3".into()];
        assert!(ticked(&before, "Now 10:00:00 PM", 0.7));
        for other in ["Now 12:00:00 PM", "Then 10:00:00 PM", "Total 4", "Now PM"] {
            assert!(!ticked(&before, other, 0.7), "{other}");
        }
        let lines = |text: &str| text.lines().map(str::to_owned).collect::<Vec<_>>();
        let t = text_change(&lines("9:00:00\nTea\nnone"), &lines("9:00:01\nTea\nTea"), 0.7);
        assert_eq!((t.added, t.gone, t.clock), (lines("Tea"), lines("none"), true));
    }

    #[test]
    fn small_encodings() {
        assert_eq!(base64_decode("aGVsbG8gd29ybGQ="), b"hello world");
        assert_eq!(base64_decode("aGk\n="), b"hi");
        assert_eq!(decode("a%20b%zz"), "a b%zz");
    }
}
