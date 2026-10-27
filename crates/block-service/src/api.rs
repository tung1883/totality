//! The query endpoint other programs talk to (through the named pipe `block-search-v1`, see `block-win/src/pipe.rs`).
//!
//! One JSON object per request, one JSON object back, `{"ok":true,...}` or `{"ok":false,"error":"..."}`.
//! Read-only: nothing here changes a file. `open` and `reveal` only accept paths that are in the index.
//!
//! ```text
//! {"v":1,"op":"search","q":"report ext:pdf","scope":"everywhere","sort":"rank","desc":false,"limit":50}
//!     -> {"ok":true,"total":123,"hits":[{"location","path","fullpath","name","is_dir","size","mtime"}]}
//! {"v":1,"op":"status"}                                    -> {"ok":true,"version","admin","windows","indexes":[{"location","state","count","message"}]}
//! {"v":1,"op":"open","location":"pc:C:","path":"Users/x/a.txt"}    open with the default program (no window of ours)
//! {"v":1,"op":"reveal","location":"pc:C:","path":"Users/x/a.txt"}  show it in Explorer
//! {"v":1,"op":"show","query":"report"}                     open the quick search window with this text
//! {"v":1,"op":"showmain"}                                  bring Block's main window forward
//! {"v":1,"op":"showitem","location":"pc:C:","path":"Users/x/a.txt"} show it in Block's main window
//! ```
//! `scope` is `everywhere` (default), `pc`, `mac` or one location id. `limit` defaults to 50, at most 1000.
use crate::Service;
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::Instant;

/// The endpoint listens on the named pipe `\\.\pipe\block-search-v1`.
pub const PIPE_NAME: &str = "block-search-v1";
pub const MAX_REQUEST: usize = 64 * 1024;
pub const MAX_RESPONSE: usize = 2 * 1024 * 1024;
/// requests per second one client program may make before it is told to slow down
pub const RATE_PER_SEC: f64 = 50.0;

/// What the app does for the two window operations (the service itself has no windows).
pub struct Hooks {
    pub show_quick: Box<dyn Fn(Option<String>) + Send + Sync>,
    pub show_item: Box<dyn Fn(Value) + Send + Sync>,
    /// bring Block's main window forward (a second launch without arguments)
    pub show_main: Box<dyn Fn() + Send + Sync>,
    /// `{"main_visible":bool,"quick_visible":bool,"quick_focused":bool}`: reported by `status` (diagnostics, tests)
    pub windows: Box<dyn Fn() -> Value + Send + Sync>,
}

pub struct Api {
    svc: Service,
    hooks: Hooks,
    /// token bucket: (tokens, last refill)
    bucket: Mutex<(f64, Instant)>,
}

fn err(msg: impl Into<String>) -> Value {
    json!({"ok": false, "error": msg.into()})
}

impl Api {
    pub fn new(svc: Service, hooks: Hooks) -> Api {
        Api { svc, hooks, bucket: Mutex::new((RATE_PER_SEC, Instant::now())) }
    }

    fn allow(&self) -> bool {
        let mut b = self.bucket.lock().unwrap();
        let now = Instant::now();
        b.0 = (b.0 + now.duration_since(b.1).as_secs_f64() * RATE_PER_SEC).min(RATE_PER_SEC);
        b.1 = now;
        if b.0 >= 1.0 {
            b.0 -= 1.0;
            true
        } else {
            false
        }
    }

    /// Answer one request (the bytes of one line). Never panics on bad input.
    pub fn handle(&self, req: &[u8]) -> Vec<u8> {
        let v = if req.len() > MAX_REQUEST {
            err("request too large (limit 64 KB)")
        } else if !self.allow() {
            err("too many requests: slow down (limit 50 per second)")
        } else {
            match serde_json::from_slice::<Value>(req) {
                Ok(r) if r.is_object() => self.dispatch(&r),
                Ok(_) => err("the request must be a JSON object"),
                Err(_) => err("the request is not valid JSON"),
            }
        };
        let mut out = serde_json::to_vec(&v).unwrap_or_else(|_| br#"{"ok":false,"error":"internal error"}"#.to_vec());
        if out.len() > MAX_RESPONSE {
            out = br#"{"ok":false,"error":"answer too large: lower the limit"}"#.to_vec();
        }
        out
    }

    fn dispatch(&self, r: &Value) -> Value {
        if r.get("v").and_then(Value::as_u64).is_some_and(|v| v != 1) {
            return err("unsupported protocol version (this is version 1)");
        }
        let s = |k: &str| r.get(k).and_then(Value::as_str);
        match s("op") {
            Some("search") => self.search(r),
            Some("status") => {
                #[cfg(windows)]
                let admin = block_win::is_admin();
                #[cfg(not(windows))]
                let admin = false;
                json!({"ok": true, "version": env!("CARGO_PKG_VERSION"), "admin": admin, "windows": (self.hooks.windows)(), "indexes": self.svc.index_status()})
            }
            Some(op @ ("open" | "reveal" | "showitem")) => {
                let (Some(location), Some(path)) = (s("location"), s("path")) else { return err("location and path are required") };
                let path = path.trim_matches('/').replace('\\', "/");
                if path.is_empty() || !self.svc.index_has(location, &path) {
                    return err("that path is not in the search index");
                }
                let (dir, name) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
                match op {
                    "open" => self.svc.open_item(location, dir, name, false).map(|_| json!({"ok": true})).unwrap_or_else(|e| err(e.message)),
                    "reveal" => self.svc.reveal_item(location, dir, name).map(|_| json!({"ok": true})).unwrap_or_else(|e| err(e.message)),
                    _ => {
                        let hit = json!({"location": location, "path": path, "name": name, "is_dir": false, "size": 0, "mtime": 0});
                        (self.hooks.show_item)(hit);
                        json!({"ok": true})
                    }
                }
            }
            Some("showmain") => {
                (self.hooks.show_main)();
                json!({"ok": true})
            }
            Some("show") => {
                (self.hooks.show_quick)(s("query").map(String::from));
                json!({"ok": true})
            }
            Some(_) => err("unknown op"),
            None => err("op is required"),
        }
    }

    fn search(&self, r: &Value) -> Value {
        let q = r.get("q").and_then(Value::as_str).unwrap_or("");
        if block_index::Query::parse(q).content().is_some() {
            return err("content: searches run in Block's window (they read files in the background and stream results); use the name, ext:, size: ... parts here");
        }
        let scope = match r.get("scope").and_then(Value::as_str).unwrap_or("everywhere") {
            "everywhere" | "all" | "" => None,
            "pc" => Some("@pc".to_string()),
            "mac" => Some("@mac".to_string()),
            other => Some(other.to_string()),
        };
        let sort = r.get("sort").and_then(Value::as_str).unwrap_or("rank");
        let desc = r.get("desc").and_then(Value::as_bool).unwrap_or(false);
        let limit = r.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 1000) as usize;
        let page = self.svc.search_page(scope.as_deref(), q, sort, desc, limit);
        if let Some(e) = page.error {
            return err(e);
        }
        let labels: std::collections::HashMap<String, String> = self.svc.list_locations().into_iter().map(|l| (l.id, l.label)).collect();
        let hits: Vec<Value> = page
            .hits
            .into_iter()
            .map(|h| {
                let fullpath = match h.location.strip_prefix("pc:") {
                    Some(drive) => format!("{}\\{}", drive, h.path.replace('/', "\\")),
                    None => format!("{}:/{}", labels.get(&h.location).cloned().unwrap_or_else(|| h.location.clone()), h.path),
                };
                json!({"location": h.location, "path": h.path, "fullpath": fullpath, "name": h.name, "is_dir": h.is_dir, "size": h.size, "mtime": h.mtime})
            })
            .collect();
        json!({"ok": true, "total": page.total, "hits": hits})
    }
}
