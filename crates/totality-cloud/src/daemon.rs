//! A long-running `rclone rcd`, so browsing a cloud account does not start rclone (and log in) for every folder.
//!
//! The daemon listens on 127.0.0.1 only, behind a random user and password that exist only in this process, and
//! is asked for work over its HTTP API (`operations/list`, `operations/mkdir`...). It keeps its session and
//! directory cache between calls. Transfers still run as their own rclone processes, because they report progress.
use crate::{command, Rclone};
use totality_core::{Error, Result};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Why a call to the daemon failed.
#[derive(Debug)]
pub enum RcError {
    /// the daemon did not answer (not running, crashed): the caller should fall back to the command line
    Transport(String),
    /// rclone answered with an error (login failed, folder not found...)
    Api(String),
}

pub struct Daemon {
    child: Mutex<Child>,
    port: u16,
    auth: String,
    pidfile: PathBuf,
}

impl std::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Daemon(127.0.0.1:{})", self.port)
    }
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// 128 bits from the OS-seeded hasher and the clock; only has to be unguessable by other local programs.
fn secret() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut out = String::new();
    for i in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(nanos);
        h.write_u64(i ^ u64::from(std::process::id()));
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// Ends a daemon left behind by a Totality that was killed, using the pid it recorded.
fn kill_stale(pidfile: &Path) {
    if let Ok(pid) = std::fs::read_to_string(pidfile).map(|s| s.trim().to_string()) {
        if pid.chars().all(|c| c.is_ascii_digit()) && !pid.is_empty() {
            #[cfg(windows)]
            {
                // the image filter keeps a reused pid from ending some other program
                let _ = command(Path::new("taskkill")).args(["/PID", &pid, "/F", "/FI", "IMAGENAME eq rclone.exe"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            }
        }
    }
    let _ = std::fs::remove_file(pidfile);
}

impl Daemon {
    /// Starts `rclone rcd` on a free local port and waits until it answers.
    pub fn start(rc: &Rclone, pidfile: &Path) -> Result<Daemon> {
        kill_stale(pidfile);
        let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
        let (user, pass) = ("block".to_string(), secret());
        let child = command(rc.exe())
            .args(["rcd", "--rc-serve", "--fs-cache-expire-duration", "12h", "--fs-cache-expire-interval", "10m", "--rc-addr", &format!("127.0.0.1:{port}"), "--rc-user", &user, "--rc-pass", &pass])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(dir) = pidfile.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(pidfile, child.id().to_string());
        let d = Daemon { child: Mutex::new(child), port, auth: b64(format!("{user}:{pass}").as_bytes()), pidfile: pidfile.to_path_buf() };
        let t0 = Instant::now();
        loop {
            if d.call("rc/noop", &Value::Null).is_ok() {
                return Ok(d);
            }
            if !d.alive() || t0.elapsed() > Duration::from_secs(10) {
                return Err(Error::apfs("rclone did not start its background service"));
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    pub fn alive(&self) -> bool {
        matches!(self.child.lock().unwrap().try_wait(), Ok(None))
    }

    /// One call of rclone's remote-control API, e.g. `call("operations/list", &json!({"fs": "mega:", "remote": ""}))`.
    pub fn call(&self, method: &str, body: &Value) -> std::result::Result<Value, RcError> {
        let body = if body.is_null() { "{}".to_string() } else { body.to_string() };
        let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], self.port).into(), Duration::from_secs(3)).map_err(|e| RcError::Transport(e.to_string()))?;
        let _ = s.set_read_timeout(Some(Duration::from_secs(300)));
        let req = format!("POST /{method} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Basic {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", self.auth, body.len());
        s.write_all(req.as_bytes()).map_err(|e| RcError::Transport(e.to_string()))?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).map_err(|e| RcError::Transport(e.to_string()))?;
        let (status, payload) = parse_response(&raw).ok_or_else(|| RcError::Transport("malformed answer".into()))?;
        let v: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
        if status == 200 {
            return Ok(v);
        }
        let msg = v.get("error").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("HTTP {status}"));
        Err(RcError::Api(msg))
    }
}

impl Daemon {
    /// The bytes of one file (`GET /[remote:]/path`, which rclone streams from the account). Refuses a file
    /// larger than `max` without reading it.
    pub fn get(&self, fs: &str, path: &str, max: u64) -> std::result::Result<Vec<u8>, RcError> {
        let url = format!("/[{}]/{}", pct(fs), path.split('/').map(pct).collect::<Vec<_>>().join("/"));
        let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], self.port).into(), Duration::from_secs(3)).map_err(|e| RcError::Transport(e.to_string()))?;
        let _ = s.set_read_timeout(Some(Duration::from_secs(300)));
        let req = format!("GET {url} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Basic {}\r\nConnection: close\r\n\r\n", self.auth);
        s.write_all(req.as_bytes()).map_err(|e| RcError::Transport(e.to_string()))?;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 16 * 1024 || s.read(&mut byte).map_err(|e| RcError::Transport(e.to_string()))? == 0 {
                return Err(RcError::Transport("malformed answer".into()));
            }
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).to_string();
        let status: u16 = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|c| c.parse().ok()).unwrap_or(0);
        let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<u64>().ok()));
        if len.is_some_and(|n| n > max) {
            return Err(RcError::Api("file is too large for a preview".into()));
        }
        let chunked = head.lines().any(|l| l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked"));
        let mut body = Vec::new();
        s.take(max + 1).read_to_end(&mut body).map_err(|e| RcError::Transport(e.to_string()))?;
        if chunked {
            body = dechunk(&body).ok_or_else(|| RcError::Transport("malformed answer".into()))?;
        }
        if body.len() as u64 > max {
            return Err(RcError::Api("file is too large for a preview".into()));
        }
        if status != 200 {
            return Err(RcError::Api(String::from_utf8_lossy(&body).lines().next().unwrap_or("not found").to_string()));
        }
        Ok(body)
    }
}

/// Percent-encodes one URL path piece.
fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~:".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.lock().unwrap().kill();
        let _ = self.child.lock().unwrap().wait();
        let _ = std::fs::remove_file(&self.pidfile);
    }
}

/// (status, body) of a full HTTP/1.1 response read to the end of the connection; understands chunked bodies.
fn parse_response(raw: &[u8]) -> Option<(u16, Vec<u8>)> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body = &raw[split + 4..];
    let status = head.lines().next()?.split_whitespace().nth(1)?.parse().ok()?;
    let chunked = head.lines().any(|l| l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked"));
    Some((status, if chunked { dechunk(body)? } else { body.to_vec() }))
}

fn dechunk(mut b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = b.windows(2).position(|w| w == b"\r\n")?;
        let size = usize::from_str_radix(String::from_utf8_lossy(&b[..eol]).split(';').next()?.trim(), 16).ok()?;
        b = &b[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(b.get(..size)?);
        b = b.get(size + 2..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(b64(b"totality:secret"), "dG90YWxpdHk6c2VjcmV0");
        assert_eq!(b64(b"a"), "YQ==");
        assert_eq!(b64(b"ab"), "YWI=");
    }

    #[test]
    fn plain_and_chunked_responses() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(parse_response(plain), Some((200, b"{}".to_vec())));
        let chunked = b"HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"err\r\n4\r\nor\"}\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked), Some((500, b"{\"error\"}".to_vec())));
        assert_eq!(parse_response(b"garbage"), None);
    }

    #[test]
    fn url_pieces_are_encoded() {
        assert_eq!(pct("my photo (1).jpg"), "my%20photo%20%281%29.jpg");
        assert_eq!(pct("mega:"), "mega:");
        assert_eq!(pct("é"), "%C3%A9");
    }

    #[test]
    fn secrets_differ() {
        assert_ne!(secret(), secret());
        assert_eq!(secret().len(), 32);
    }
}
