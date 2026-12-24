//! The two ways to a browser: Firefox over its Marionette port, Chromium over chromedriver and
//! DevTools. Both take Marionette's command names, so every verb is written once. All of it is
//! TCP on 127.0.0.1.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

pub const ELEM: &str = "element-6066-11e4-a52e-4f735466cecf";

/// An element as scripts and pointer actions take it.
pub fn el(id: &str) -> Value {
    json!({ELEM: id})
}

pub enum Engine {
    Firefox(Marionette),
    Chromium(ChromeDriver),
}

impl Engine {
    pub fn cmd(&mut self, name: &str, params: Value) -> Result<Value> {
        match self {
            Engine::Firefox(m) => m.cmd(name, params),
            Engine::Chromium(c) => c.cmd(name, params),
        }
    }

    /// Scripts may run this long, and so may the answer.
    pub fn script_timeout(&mut self, seconds: f64) -> Result<()> {
        self.cmd("WebDriver:SetTimeouts", json!({"script": (seconds * 1000.0) as u64}))?;
        let wait = Duration::from_secs_f64(seconds + 30.0);
        match self {
            Engine::Firefox(m) => m.sock.get_ref().set_read_timeout(Some(wait))?,
            Engine::Chromium(c) => c.timeout = wait,
        }
        Ok(())
    }

    pub fn close(&mut self) {
        if let Engine::Firefox(m) = self {
            let _ = m.cmd("WebDriver:DeleteSession", json!({}));
        } // chromedriver's session outlives the command; `browser stop` ends it with the driver
    }
}

fn failure(error: &Value) -> anyhow::Error {
    let text = |key: &str| error[key].as_str().unwrap_or_default().to_owned();
    // chromedriver repeats the kind and adds its version on lines of their own.
    let (kind, said) = (text("error"), text("message"));
    let mut said = said.lines().next().unwrap_or_default();
    while let Some(rest) = said.strip_prefix(&kind).and_then(|r| r.strip_prefix(": ")) {
        said = rest;
    }
    anyhow!("{kind}: {}", super::text::cut(said, 300))
}

/// Marionette's wire protocol: JSON with its length in front.
pub struct Marionette {
    sock: BufReader<TcpStream>,
    last: u64,
}

impl Marionette {
    pub fn new(port: u16) -> Result<Self> {
        let sock = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
        sock.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut m = Marionette { sock: BufReader::new(sock), last: 0 };
        if m.read().is_err() {
            bail!("port {port} is taken by something that is no Firefox under automation; name the browser's own with --port N"); // it greets first
        }
        Ok(m)
    }

    fn read(&mut self) -> Result<Value> {
        let mut size = Vec::new();
        self.sock.read_until(b':', &mut size)?;
        if size.pop() != Some(b':') {
            bail!("Firefox closed the connection");
        }
        let mut body = vec![0; String::from_utf8_lossy(&size).parse()?];
        self.sock.read_exact(&mut body)?;
        Ok(serde_json::from_slice(&body)?)
    }

    pub fn cmd(&mut self, name: &str, params: Value) -> Result<Value> {
        self.last += 1;
        self.sock.get_ref().set_read_timeout(Some(Duration::from_secs(if name == "WebDriver:NewSession" { 30 } else { 60 })))?;
        let text = json!([0, self.last, name, params]).to_string();
        self.sock.get_mut().write_all(format!("{}:{text}", text.len()).as_bytes())?;
        loop {
            let mut reply = self.read()?;
            if reply[0] != 1 || reply[1] != self.last {
                continue;
            }
            if !reply[2].is_null() {
                return Err(failure(&reply[2]));
            }
            let result = reply[3].take();
            return Ok(match result {
                Value::Object(mut map) if map.contains_key("value") => map.remove("value").unwrap_or_default(),
                other => other,
            });
        }
    }
}

/// One request to a server on this machine; (status, body as JSON).
pub fn http(port: u16, method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> Result<(u16, Value)> {
    let mut sock = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    sock.set_read_timeout(Some(timeout))?;
    let body = body.map(Value::to_string).unwrap_or_default();
    let head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}", body.len());
    sock.write_all(format!("{head}\r\nConnection: close\r\n\r\n{body}").as_bytes())?;
    let mut sock = BufReader::new(sock);
    let (mut line, mut status, mut size) = (String::new(), None, None);
    loop {
        line.clear();
        if sock.read_line(&mut line)? == 0 {
            bail!("no answer on port {port}");
        }
        let text = line.trim_end();
        if status.is_none() {
            status = Some(text.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| anyhow!("port {port} does not speak HTTP"))?);
        } else if text.is_empty() {
            break;
        } else if let Some((name, value)) = text.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            size = value.trim().parse::<u64>().ok();
        }
    }
    let mut data = Vec::new();
    match size {
        Some(n) => sock.take(n).read_to_end(&mut data)?,
        None => sock.read_to_end(&mut data)?,
    };
    Ok((status.unwrap_or(0), serde_json::from_slice(&data).unwrap_or_default()))
}

/// Everything open in a Chromium, from its DevTools port.
pub fn targets(debug_port: u16) -> Result<Vec<Value>> {
    let (_, list) = http(debug_port, "GET", "/json/list", None, Duration::from_secs(5))?;
    Ok(list.as_array().cloned().unwrap_or_default())
}

/// A chromedriver attached to the Chromium `browser start` launched. One session lives as long
/// as the browser, so a dialog a page opened between two commands is known to the next (a
/// fresh session would hang on it).
pub struct ChromeDriver {
    debug_port: u16,
    port: u16,
    pub session: Option<String>,
    timeout: Duration,
}

impl ChromeDriver {
    pub fn new(debug_port: u16, port: u16, session: Option<String>) -> Result<Self> {
        let c = ChromeDriver { debug_port, port, session, timeout: Duration::from_secs(60) };
        if !c.http("GET", "/status", None).is_ok_and(|v| v["ready"] == true) {
            bail!("chromedriver is not answering; `browser stop` and `browser start --binary chromium`");
        }
        Ok(c)
    }

    fn http(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let (status, mut reply) = http(self.port, method, path, body, self.timeout)?;
        let value = reply["value"].take();
        // By the status: a script may return an object with an `error` of its own.
        if status >= 400 {
            return Err(if value["error"].is_string() { failure(&value) } else { anyhow!("chromedriver HTTP {status}") });
        }
        Ok(value)
    }

    fn session(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        self.http(method, &format!("/session/{}{path}", self.session.as_deref().unwrap_or_default()), body)
    }

    /// A DevTools command through chromedriver (full-page shots, downloads).
    pub fn cdp(&self, method: &str, params: Value) -> Result<Value> {
        self.session("POST", "/goog/cdp/execute", Some(&json!({"cmd": method, "params": params})))
    }

    fn new_session(&mut self, params: &Value) -> Result<Value> {
        if self.session.is_some() && self.session("GET", "/window/handles", None).is_ok() {
            return Ok(Value::Null); // still attached: use it again
        }
        // chromedriver lists no chrome-extension:// tab and can't attach when those are all
        // there is: keep one ordinary tab around.
        let ordinary = |t: &Value| t["type"] == "page" && !t["url"].as_str().unwrap_or_default().starts_with("chrome-extension://");
        if targets(self.debug_port).is_ok_and(|all| !all.iter().any(ordinary)) {
            let _ = http(self.debug_port, "PUT", "/json/new?about:blank", None, Duration::from_secs(5));
        }
        let caps = json!({
            "browserName": "chrome", "goog:chromeOptions": {"debuggerAddress": format!("127.0.0.1:{}", self.debug_port)},
            "pageLoadStrategy": params["pageLoadStrategy"], "unhandledPromptBehavior": params["unhandledPromptBehavior"], "timeouts": params["timeouts"],
        });
        let got = self.http("POST", "/session", Some(&json!({"capabilities": {"alwaysMatch": caps}})))?;
        self.session = got["sessionId"].as_str().map(str::to_owned);
        Ok(got)
    }

    fn cmd(&mut self, name: &str, params: Value) -> Result<Value> {
        let id = params["id"].as_str().unwrap_or_default().to_owned();
        let (method, path) = match name {
            "WebDriver:NewSession" => return self.new_session(&params),
            "Marionette:SetContext" => return Ok(Value::Null), // chromedriver is always in content
            "WebDriver:SwitchToFrame" => {
                let frame = params["element"].as_str().map(el).unwrap_or_default();
                return self.session("POST", "/frame", Some(&json!({"id": frame})));
            }
            "WebDriver:TakeScreenshot" if !id.is_empty() => return self.session("GET", &format!("/element/{id}/screenshot"), None),
            "WebDriver:TakeScreenshot" if params["full"] == true => {
                let size = self.cdp("Page.getLayoutMetrics", json!({}))?["cssContentSize"].take();
                let clip = json!({"x": 0, "y": 0, "width": size["width"], "height": size["height"], "scale": 1});
                return Ok(self.cdp("Page.captureScreenshot", json!({"format": "png", "captureBeyondViewport": true, "clip": clip}))?["data"].take());
            }
            "WebDriver:TakeScreenshot" => ("GET", "/screenshot".to_owned()),
            "WebDriver:Navigate" => ("POST", "/url".into()),
            "WebDriver:GetCurrentURL" => ("GET", "/url".into()),
            "WebDriver:Back" => ("POST", "/back".into()),
            "WebDriver:Forward" => ("POST", "/forward".into()),
            "WebDriver:Refresh" => ("POST", "/refresh".into()),
            "WebDriver:Print" => ("POST", "/print".into()),
            "WebDriver:GetTitle" => ("GET", "/title".into()),
            "WebDriver:ExecuteScript" => ("POST", "/execute/sync".into()),
            "WebDriver:GetWindowHandle" => ("GET", "/window".into()),
            "WebDriver:GetWindowHandles" => ("GET", "/window/handles".into()),
            "WebDriver:SwitchToWindow" => ("POST", "/window".into()),
            "WebDriver:NewWindow" => ("POST", "/window/new".into()),
            "WebDriver:CloseWindow" => ("DELETE", "/window".into()),
            "WebDriver:PerformActions" => ("POST", "/actions".into()),
            "WebDriver:ReleaseActions" => ("DELETE", "/actions".into()),
            "WebDriver:GetCookies" => ("GET", "/cookie".into()),
            "WebDriver:DeleteAllCookies" => ("DELETE", "/cookie".into()),
            "WebDriver:GetAlertText" => ("GET", "/alert/text".into()),
            "WebDriver:SendAlertText" => ("POST", "/alert/text".into()),
            "WebDriver:AcceptAlert" => ("POST", "/alert/accept".into()),
            "WebDriver:DismissAlert" => ("POST", "/alert/dismiss".into()),
            "WebDriver:SetTimeouts" => ("POST", "/timeouts".into()),
            "WebDriver:ElementClick" => ("POST", format!("/element/{id}/click")),
            "WebDriver:ElementClear" => ("POST", format!("/element/{id}/clear")),
            "WebDriver:ElementSendKeys" => ("POST", format!("/element/{id}/value")),
            _ => bail!("Chromium has no {name}"),
        };
        let params = if params.is_object() { params } else { json!({}) };
        self.session(method, &path, Some(&params).filter(|_| method == "POST"))
    }
}

/// Is this one of the Chromium family (else Firefox, Zen, LibreWolf ...)?
pub fn is_chromium(binary: &str) -> bool {
    let name = binary.rsplit('/').next().unwrap_or_default().to_lowercase();
    ["chromium", "chrome", "brave", "vivaldi", "edge"].iter().any(|k| name.contains(k))
}

/// The id Chromium gives an unpacked extension: SHA-256 of its absolute path, the first 32 hex
/// digits spelled with a-p.
pub fn unpacked_id(path: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(path.as_bytes()).iter().take(16).flat_map(|b| [b >> 4, b & 15]).map(|d| (b'a' + d) as char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_and_extension_ids() {
        assert!(is_chromium("chromium") && is_chromium("/usr/bin/google-chrome-stable") && !is_chromium("firefox") && !is_chromium("zen-browser"));
        assert_eq!(unpacked_id("/tmp/adw/ext"), "jjflicelcbkkphldclhlpfipambpedln"); // as Chromium 159 says
    }

    #[test]
    fn http_reads_what_a_server_answers() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            for reply in ["HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\n{\"a\": 12}and more", "HTTP/1.1 404 Not Found\r\n\r\n{\"b\":1}", "nonsense\r\n"] {
                let (mut s, _) = server.accept().unwrap();
                let mut got = [0; 4096];
                let n = s.read(&mut got).unwrap();
                assert!(String::from_utf8_lossy(&got[..n]).starts_with("POST /x HTTP/1.1\r\n"));
                s.write_all(reply.as_bytes()).unwrap();
            }
        });
        let ask = || http(port, "POST", "/x", Some(&json!({})), Duration::from_secs(5));
        assert_eq!(ask().unwrap(), (200, json!({"a": 12})));
        assert_eq!(ask().unwrap(), (404, json!({"b": 1})));
        assert!(ask().is_err());
        t.join().unwrap();
    }
}
