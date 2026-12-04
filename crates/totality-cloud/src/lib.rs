//! Cloud storage (MEGA, Google Drive, Dropbox, ... anything rclone knows) as the remote side of a sync.
//!
//! Totality does not speak the providers' protocols: it drives `rclone.exe`, which owns login, encryption,
//! retries and rate limits. A cloud folder is addressed as an rclone path (`mega:`, `gdrive:backup`).
mod daemon;
pub use daemon::{Daemon, RcError};

use totality_transfer::common::{clean_rel, ignored, join, key, Entry};
use totality_transfer::session::{CancelToken, NoProgress, Phase, Progress, ProgressInfo};
use totality_core::{Error, Result};
use totality_sync::Remote;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Prefix of a cloud location id: `cloud:<rclone remote>`, e.g. `cloud:mega:`.
pub const PREFIX: &str = "cloud:";

#[derive(Clone, Debug)]
pub struct Rclone {
    exe: PathBuf,
    /// a running `rclone rcd` that answers browsing calls without a new login; none = use the command line
    daemon: Option<Arc<Daemon>>,
}

pub(crate) fn command(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// Drops rclone's `2026/10/27 23:03:45 NOTICE: ` prefix from a log line.
fn tidy(line: &str) -> &str {
    let l = line.trim();
    let l = l.split_once(' ').filter(|(d, _)| d.len() == 10 && d.as_bytes()[4] == b'/').map_or(l, |(_, r)| r);
    let l = l.split_once(' ').filter(|(t, _)| t.len() == 8 && t.as_bytes()[2] == b':').map_or(l, |(_, r)| r);
    for lvl in ["NOTICE: ", "CRITICAL: ", "ERROR : ", "ERROR: ", "Failed to create file system for "] {
        if let Some(r) = l.strip_prefix(lvl) {
            return r.trim();
        }
    }
    l
}

fn fail(what: &str, stderr: &str) -> Error {
    let msg = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no output");
    Error::apfs(format!("rclone {what} failed: {}", tidy(msg)))
}

/// Storage used and total of an account, when the provider reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Quota {
    pub used: Option<u64>,
    pub total: Option<u64>,
}

fn parse_about(out: &[u8]) -> Quota {
    let v: Value = serde_json::from_slice(out).unwrap_or(Value::Null);
    Quota { used: v.get("used").and_then(Value::as_u64), total: v.get("total").and_then(Value::as_u64) }
}

/// The token JSON between rclone authorize's `--->` and `<---End paste` markers.
fn parse_token(out: &str) -> Option<String> {
    let mut lines = out.lines().skip_while(|l| !l.contains("--->"));
    lines.next()?;
    let tok: Vec<&str> = lines.take_while(|l| !l.contains("<---")).collect();
    let tok = tok.join("").trim().to_string();
    (tok.starts_with('{') && serde_json::from_str::<Value>(&tok).is_ok()).then_some(tok)
}

/// A path as rclone's remote-control API wants it: forward slashes.
fn norm(p: &str) -> String {
    p.replace('\\', "/")
}

/// `mega:a/b/c.txt` -> (`mega:a/b`, `c.txt`); `C:/x/y.txt` -> (`C:/x`, `y.txt`); `mega:c.txt` -> (`mega:`, `c.txt`).
fn split_path(p: &str) -> (String, String) {
    let p = norm(p);
    match p.rsplit_once('/') {
        Some((dir, name)) => (if dir.ends_with(':') && dir.len() == 2 { format!("{dir}/") } else { dir.to_string() }, name.to_string()),
        None => match p.split_once(':') {
            Some((r, name)) => (format!("{r}:"), name.to_string()),
            None => (String::new(), p),
        },
    }
}

/// Remote names go on the command line and into `name:` paths: keep them plain.
fn check_name(n: &str) -> Result<()> {
    let ok = !n.is_empty()
        && n.len() <= 64
        && n.starts_with(|c: char| c.is_ascii_alphanumeric())
        && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if ok { Ok(()) } else { Err(Error::apfs("account names use letters, digits, '-', '_' and '.' only")) }
}

fn clean_folder(f: &str) -> Result<String> {
    let parts: Vec<&str> = f.split(['/', '\\']).map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|p| *p == "." || *p == "..") {
        return Err(Error::apfs("enter a folder name inside the account"));
    }
    Ok(parts.join("/"))
}

impl Rclone {
    /// `configured` (settings), then next to Totality.exe (also `rclone\`), then PATH.
    pub fn find(configured: Option<&str>) -> Option<Rclone> {
        let mut cands: Vec<PathBuf> = Vec::new();
        if let Some(p) = configured.filter(|p| !p.trim().is_empty()) {
            cands.push(p.trim().into());
        }
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
            cands.push(dir.join("rclone.exe"));
            cands.push(dir.join("rclone").join("rclone.exe"));
        }
        if let Some(path) = std::env::var_os("PATH") {
            cands.extend(std::env::split_paths(&path).map(|d| d.join("rclone.exe")));
        }
        cands.into_iter().find(|p| p.is_file()).map(|exe| Rclone { exe, daemon: None })
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// The same rclone, answering browsing calls through `daemon` (when it is running).
    pub fn with_daemon(mut self, daemon: Option<Arc<Daemon>>) -> Rclone {
        self.daemon = daemon;
        self
    }

    /// Asks the daemon. `Ok(None)` = no daemon or it did not answer (use the command line instead);
    /// an error from rclone itself (login failed, folder not found) is returned as an error.
    fn rc(&self, what: &str, method: &str, body: Value) -> Result<Option<Value>> {
        let Some(d) = &self.daemon else { return Ok(None) };
        match d.call(method, &body) {
            Ok(v) => Ok(Some(v)),
            Err(RcError::Transport(_)) => Ok(None),
            Err(RcError::Api(m)) => Err(fail(what, &m)),
        }
    }

    fn capture(&self, what: &str, args: &[OsString]) -> Result<Vec<u8>> {
        let out = command(&self.exe).args(args).stdin(Stdio::null()).output()?;
        if !out.status.success() {
            return Err(fail(what, &String::from_utf8_lossy(&out.stderr)));
        }
        Ok(out.stdout)
    }

    pub fn version(&self) -> Result<String> {
        let out = self.capture("version", &["version".into()])?;
        Ok(String::from_utf8_lossy(&out).lines().next().unwrap_or("").trim().to_string())
    }

    /// Configured remotes as `name:`.
    pub fn remotes(&self) -> Result<Vec<String>> {
        let out = self.capture("listremotes", &["listremotes".into()])?;
        Ok(String::from_utf8_lossy(&out).lines().map(str::trim).filter(|l| l.ends_with(':')).map(String::from).collect())
    }

    /// Provider type of each remote (`mega`, `drive`, `dropbox`...), from `rclone config dump`.
    pub fn remote_types(&self) -> BTreeMap<String, String> {
        let Ok(out) = self.capture("config dump", &["config".into(), "dump".into()]) else { return BTreeMap::new() };
        let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&out) else { return BTreeMap::new() };
        m.into_iter().filter_map(|(k, v)| Some((format!("{k}:"), v.get("type")?.as_str()?.to_string()))).collect()
    }

    /// Does deleting on `remote` (`name:`) put things in the provider's own trash? False when unsure.
    pub fn deletes_to_trash(&self, remote: &str) -> bool {
        let Ok(out) = self.capture("config dump", &["config".into(), "dump".into()]) else { return false };
        let Ok(Value::Object(all)) = serde_json::from_slice::<Value>(&out) else { return false };
        let Some(Value::Object(settings)) = all.get(remote.trim_end_matches(':')) else { return false };
        native_trash(settings, |name| std::env::var(name).ok())
    }

    /// Every backend rclone knows with its options (`rclone config providers`), as rclone prints it.
    pub fn providers(&self) -> Result<Value> {
        let out = self.capture("config providers", &["config".into(), "providers".into()])?;
        serde_json::from_slice(&out).map_err(|e| Error::apfs(format!("rclone config providers: {e}")))
    }

    /// All configured remotes with their options (`rclone config dump`): `{name: {type, ...}}`.
    pub fn config_dump(&self) -> Result<serde_json::Map<String, Value>> {
        let out = self.capture("config dump", &["config".into(), "dump".into()])?;
        match serde_json::from_slice::<Value>(&out) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err(Error::apfs("rclone config dump gave no remotes")),
        }
    }

    /// Creates (or replaces) a remote without asking anything. Password options are obscured by rclone.
    /// Values travel on the command line, so they show in the process list while rclone runs.
    pub fn config_create(&self, name: &str, kind: &str, params: &[(String, String)]) -> Result<()> {
        check_name(name)?;
        let mut args: Vec<OsString> = ["config", "create", "--non-interactive", "--obscure", "--", name, kind].map(Into::into).into();
        for (k, v) in params.iter().filter(|(_, v)| !v.is_empty()) {
            args.push(k.into());
            args.push(v.into());
        }
        self.capture("config create", &args)?;
        Ok(())
    }

    pub fn config_delete(&self, name: &str) -> Result<()> {
        check_name(name)?;
        self.capture("config delete", &["config".into(), "delete".into(), "--".into(), name.into()])?;
        Ok(())
    }

    /// Adds an encrypted view of `parent:folder` (file names and contents).
    pub fn create_crypt(&self, name: &str, parent: &str, folder: &str, password: &str, salt: &str) -> Result<()> {
        let folder = clean_folder(folder)?;
        if password.is_empty() {
            return Err(Error::apfs("an encryption password is required"));
        }
        let mut p = vec![
            ("remote".to_string(), format!("{}:{folder}", parent.trim_end_matches(':'))),
            ("filename_encryption".into(), "standard".into()),
            ("directory_name_encryption".into(), "true".into()),
            ("password".into(), password.into()),
        ];
        if !salt.is_empty() {
            p.push(("password2".into(), salt.into()));
        }
        self.config_create(name, "crypt", &p)?;
        // the folder has to exist before the first sync lists it
        if let Err(e) = self.capture("mkdir", &["mkdir".into(), "--".into(), format!("{name}:").into()]) {
            let _ = self.config_delete(name);
            return Err(e);
        }
        Ok(())
    }

    /// Used and total bytes of an account (`rclone about`). Also the login test: when the backend cannot
    /// report usage, a one-level listing is tried so a bad password still shows up.
    pub fn about(&self, remote: &str) -> Result<Quota> {
        let name = format!("{}:", remote.trim_end_matches(':'));
        if let Some(v) = self.rc("about", "operations/about", serde_json::json!({"fs": name}))? {
            return Ok(Quota { used: v.get("used").and_then(Value::as_u64), total: v.get("total").and_then(Value::as_u64) });
        }
        self.about_fresh(remote)
    }

    /// Like [`Rclone::about`] but always a new process with a new login: for testing credentials.
    pub fn about_fresh(&self, remote: &str) -> Result<Quota> {
        let name = format!("{}:", remote.trim_end_matches(':'));
        match self.capture("about", &["about".into(), "--json".into(), "--retries".into(), "1".into(), "--low-level-retries".into(), "1".into(), "--contimeout".into(), "20s".into(), "--timeout".into(), "60s".into(), "--".into(), (&name).into()]) {
            Ok(out) => Ok(parse_about(&out)),
            Err(_) => {
                self.capture("lsd", &["lsd".into(), "--max-depth".into(), "1".into(), "--retries".into(), "1".into(), "--low-level-retries".into(), "1".into(), "--contimeout".into(), "20s".into(), "--timeout".into(), "60s".into(), "--".into(), (&name).into()])?;
                Ok(Quota::default())
            }
        }
    }

    /// Browser sign-in for OAuth providers (`rclone authorize`): rclone opens the browser, waits for the
    /// redirect on localhost and prints the token, which this returns. Gives up after five minutes or on cancel.
    pub fn authorize(&self, kind: &str, cancel: &CancelToken) -> Result<String> {
        cancel.check()?;
        check_name(kind)?;
        let mut child = command(&self.exe)
            .args(["authorize", "--", kind])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().ok_or_else(|| Error::apfs("rclone gave no output"))?;
        let stderr = child.stderr.take().ok_or_else(|| Error::apfs("rclone gave no output"))?;
        let child = Arc::new(Mutex::new(child));
        let done = AtomicBool::new(false);
        let (mut out, mut err) = (String::new(), String::new());
        std::thread::scope(|s| {
            s.spawn(|| {
                let t0 = std::time::Instant::now();
                while !done.load(Ordering::SeqCst) {
                    if cancel.is_cancelled() || t0.elapsed() > std::time::Duration::from_secs(300) {
                        let _ = child.lock().unwrap().kill();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            });
            let e = s.spawn(|| {
                let mut s = String::new();
                for l in BufReader::new(stderr).lines().map_while(std::result::Result::ok) {
                    s.push_str(&l);
                    s.push('\n');
                }
                s
            });
            for l in BufReader::new(stdout).lines().map_while(std::result::Result::ok) {
                out.push_str(&l);
                out.push('\n');
            }
            err = e.join().unwrap_or_default();
            done.store(true, Ordering::SeqCst);
        });
        let status = child.lock().unwrap().wait()?;
        cancel.check()?;
        match parse_token(&out) {
            Some(t) if status.success() => Ok(t),
            _ => Err(fail("authorize", &err)),
        }
    }

    /// Runs one asynchronous job in the background rclone and follows it: progress from its stats group, `job/stop` on
    /// cancel. `Ok(None)` = no daemon (or it is gone before the job started): the caller runs the command line instead.
    fn job(&self, what: &str, method: &str, mut params: Value, progress: &dyn Progress, cancel: &CancelToken) -> Result<Option<()>> {
        let Some(d) = &self.daemon else { return Ok(None) };
        cancel.check()?;
        static N: AtomicU64 = AtomicU64::new(0);
        let group = format!("totality-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst));
        params["_async"] = Value::Bool(true);
        params["_group"] = Value::String(group.clone());
        params["_config"] = serde_json::json!({"IgnoreTimes": true});
        let id = match d.call(method, &params) {
            Ok(v) => v["jobid"].as_i64().ok_or_else(|| Error::apfs("rclone did not start the job"))?,
            Err(RcError::Transport(_)) => return Ok(None),
            Err(RcError::Api(m)) => return Err(fail(what, &m)),
        };
        progress.update(&ProgressInfo { phase: Phase::Preparing, bytes_done: 0, bytes_total: 0, files_done: 0, files_total: 0, current: "" });
        let finish = |d: &Daemon| {
            let _ = d.call("core/stats-delete", &serde_json::json!({"group": group}));
        };
        loop {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if cancel.is_cancelled() {
                let _ = d.call("job/stop", &serde_json::json!({"jobid": id}));
                finish(d);
                cancel.check()?;
            }
            let st = match d.call("job/status", &serde_json::json!({"jobid": id})) {
                Ok(v) => v,
                Err(RcError::Transport(m)) => return Err(Error::apfs(format!("lost the connection to rclone: {m}"))),
                Err(RcError::Api(m)) => return Err(fail(what, &m)),
            };
            if let Ok(stats) = d.call("core/stats", &serde_json::json!({"group": group})) {
                let n = |k: &str| stats.get(k).and_then(Value::as_u64).unwrap_or(0);
                let cur = stats.pointer("/transferring/0/name").and_then(Value::as_str).unwrap_or("");
                progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done: n("bytes"), bytes_total: n("totalBytes"), files_done: n("transfers") as u32, files_total: n("totalTransfers") as u32, current: cur });
            }
            if st["finished"].as_bool().unwrap_or(false) {
                finish(d);
                return if st["success"].as_bool().unwrap_or(false) { Ok(Some(())) } else { Err(fail(what, st["error"].as_str().unwrap_or("failed"))) };
            }
        }
    }

    /// Copies (or moves) the listed relative paths from folder `src` to folder `dst`. Folders are local paths or `remote:path`.
    fn batch(&self, op: &str, src: &str, dst: &str, names: &[&str], progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        let method = if op == "move" { "sync/move" } else { "sync/copy" };
        // rclone reads the names from a list file (the daemon runs on this PC, so it can open it)
        let list = ListFile::new(names)?;
        let params = serde_json::json!({"srcFs": norm(src), "dstFs": norm(dst), "_filter": {"FilesFromRaw": [norm(&list.0.to_string_lossy())]}});
        if self.job(op, method, params, progress, cancel)?.is_some() {
            return Ok(());
        }
        self.transfer(op, vec![os(op), os("--ignore-times"), os("--files-from-raw"), list.0.clone().into(), os(src), os(dst)], progress, cancel)
    }

    /// Copies one file to a new full path (`copyto`).
    fn single(&self, src: &str, dst: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let ((sf, sr), (df, dr)) = (split_path(src), split_path(dst));
        let params = serde_json::json!({"srcFs": sf, "srcRemote": sr, "dstFs": df, "dstRemote": dr});
        if self.job("copyto", "operations/copyfile", params, progress, cancel)?.is_some() {
            return Ok(());
        }
        self.transfer("copyto", vec![os("copyto"), os("--ignore-times"), os(src), os(dst)], progress, cancel)
    }

    /// Runs a transfer command, turning rclone's JSON stats into progress. Kills it on cancel.
    fn transfer(&self, what: &str, args: Vec<OsString>, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        cancel.check()?;
        progress.update(&ProgressInfo { phase: Phase::Preparing, bytes_done: 0, bytes_total: 0, files_done: 0, files_total: 0, current: "" });
        let mut child = command(&self.exe)
            .args(["--use-json-log", "--stats", "500ms", "--stats-log-level", "NOTICE"])
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let stderr = child.stderr.take().ok_or_else(|| Error::apfs("rclone gave no output"))?;
        let child = Arc::new(Mutex::new(child));
        let done = AtomicBool::new(false);
        let errors = Mutex::new(Vec::<String>::new());
        std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    if cancel.is_cancelled() {
                        let _ = child.lock().unwrap().kill();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            });
            for line in BufReader::new(stderr).lines().map_while(std::result::Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    if !line.trim().is_empty() {
                        errors.lock().unwrap().push(line);
                    }
                    continue;
                };
                if let Some(st) = v.get("stats") {
                    let n = |k: &str| st.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let cur = st.pointer("/transferring/0/name").and_then(Value::as_str).unwrap_or("");
                    progress.update(&ProgressInfo {
                        phase: Phase::Copying,
                        bytes_done: n("bytes"),
                        bytes_total: n("totalBytes"),
                        files_done: n("transfers") as u32,
                        files_total: n("totalTransfers") as u32,
                        current: cur,
                    });
                } else if matches!(v.get("level").and_then(Value::as_str), Some("error" | "critical" | "fatal")) {
                    if let Some(m) = v.get("msg").and_then(Value::as_str) {
                        errors.lock().unwrap().push(m.to_string());
                    }
                }
            }
            done.store(true, Ordering::SeqCst);
        });
        let status = child.lock().unwrap().wait()?;
        cancel.check()?;
        if !status.success() {
            return Err(fail(what, &errors.lock().unwrap().join("\n")));
        }
        Ok(())
    }
}

const INSTALL_PS: &str = r#"
$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$dir = $env:BLOCK_RCLONE_DIR
$ver = ((Invoke-WebRequest 'https://downloads.rclone.org/version.txt' -UseBasicParsing).Content -split '\s+')[1].Trim()
if ($ver -notmatch '^v\d+\.\d+\.\d+$') { throw "unexpected rclone version: $ver" }
$name = "rclone-$ver-windows-amd64.zip"
$base = "https://downloads.rclone.org/$ver"
New-Item -ItemType Directory -Force $dir | Out-Null
$tmp = Join-Path $dir 'download'
if (Test-Path $tmp) { Remove-Item $tmp -Recurse -Force }
New-Item -ItemType Directory $tmp | Out-Null
$zip = Join-Path $tmp $name
Invoke-WebRequest "$base/$name" -OutFile $zip -UseBasicParsing
$sumsFile = Join-Path $tmp 'SHA256SUMS'
Invoke-WebRequest "$base/SHA256SUMS" -OutFile $sumsFile -UseBasicParsing
$line = Get-Content $sumsFile | Where-Object { $_ -match ('\s' + [regex]::Escape($name) + '$') } | Select-Object -First 1
$want = if ($line) { ($line -split '\s+')[0] } else { $null }
if (-not $want) { throw "no checksum listed for $name" }
$sha = [System.Security.Cryptography.SHA256]::Create()
$fs = [System.IO.File]::OpenRead($zip)
try { $got = [BitConverter]::ToString($sha.ComputeHash($fs)).Replace('-', '') } finally { $fs.Dispose() }
if ($got -ne $want.ToUpper()) { throw "checksum mismatch for $name" }
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::ExtractToDirectory($zip, (Join-Path $tmp 'x'))
$exe = Get-ChildItem (Join-Path $tmp 'x') -Recurse -Filter rclone.exe | Select-Object -First 1
Copy-Item $exe.FullName (Join-Path $dir 'rclone.exe') -Force
Remove-Item $tmp -Recurse -Force
"#;

/// Downloads rclone from downloads.rclone.org into `dir` (version from `version.txt`, zip checked against the
/// SHA256SUMS published next to it) and returns it. Uses Windows PowerShell, so no extra dependencies.
pub fn install(dir: &Path) -> Result<Rclone> {
    std::fs::create_dir_all(dir)?;
    // a script file avoids the quoting rules of `-Command` (embedded quotes and newlines)
    let script = dir.join("install.ps1");
    std::fs::write(&script, INSTALL_PS)?;
    let out = command(Path::new("powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .env("BLOCK_RCLONE_DIR", dir)
        .env_remove("PSModulePath") // a PowerShell 7 parent leaves paths that break Windows PowerShell's modules
        .stdin(Stdio::null())
        .output()?;
    let _ = std::fs::remove_file(&script);
    if !out.status.success() {
        let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        let text: String = text.lines().filter(|l| !l.trim().is_empty()).take(4).collect::<Vec<_>>().join(" | ");
        return Err(Error::apfs(format!("rclone download failed: {text}")));
    }
    let rc = Rclone { exe: dir.join("rclone.exe"), daemon: None };
    rc.version()?;
    Ok(rc)
}

/// Whether the backend described by `settings` (an entry of `rclone config dump`) keeps deleted items in a trash of
/// its own, with these settings and rclone environment variables. Only providers whose documentation says so count.
/// Box is not one: its trash depends on the company's settings. Neither are Dropbox (rclone's documentation does not
/// say), S3-like stores, SFTP, FTP, WebDAV, or wrappers such as `crypt`.
pub fn native_trash(settings: &serde_json::Map<String, Value>, env: impl Fn(&str) -> Option<String>) -> bool {
    let kind = settings.get("type").and_then(Value::as_str).unwrap_or("");
    let set = |key: &str| {
        let from_env = env(&format!("RCLONE_{}_{}", kind.to_uppercase(), key.to_uppercase()));
        from_env.or_else(|| settings.get(key).and_then(|v| v.as_str().map(String::from).or_else(|| v.as_bool().map(|b| b.to_string())))).map(|v| v.trim().to_lowercase())
    };
    match kind {
        "drive" => set("use_trash").is_none_or(|v| v == "true" || v.is_empty()),
        "onedrive" | "mega" | "yandex" | "jottacloud" => set("hard_delete").is_none_or(|v| v == "false" || v.is_empty()),
        "pcloud" => true,
        _ => false,
    }
}

/// A direct child of a cloud folder.
#[derive(Clone, Debug, PartialEq)]
pub struct CloudEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
}

/// One rclone remote (plus optional base folder) acting as the other side of a sync.
pub struct CloudRemote {
    rc: Rclone,
    /// `name:` or `name:folder`
    remote: String,
}

fn os(s: impl Into<OsString>) -> OsString {
    s.into()
}

/// Temp list file for `--files-from-raw`; removed on drop.
struct ListFile(PathBuf);

impl ListFile {
    fn new(names: &[&str]) -> Result<ListFile> {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!("totality-cloud-{}-{}.txt", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::write(&p, names.join("\n"))?;
        Ok(ListFile(p))
    }
}

impl Drop for ListFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl CloudRemote {
    /// `location` is a location id (`cloud:mega:`) or a bare rclone path.
    pub fn new(rc: Rclone, location: &str) -> CloudRemote {
        CloudRemote { rc, remote: location.strip_prefix(PREFIX).unwrap_or(location).to_string() }
    }

    fn path(&self, rel: &str) -> String {
        match (self.remote.ends_with(':') || self.remote.ends_with('/'), rel.is_empty()) {
            (_, true) => self.remote.clone(),
            (true, false) => format!("{}{rel}", self.remote),
            (false, false) => format!("{}/{rel}", self.remote),
        }
    }

    fn clone_ref(&self) -> CloudRemote {
        CloudRemote { rc: self.rc.clone(), remote: self.remote.clone() }
    }

    /// One folder's direct children (`rclone lsjson`, not recursive), folders first, for the file browser.
    pub fn list(&self, rel: &str) -> Result<Vec<CloudEntry>> {
        let rel = clean_rel(rel)?;
        let v = match self.rc.rc("list", "operations/list", serde_json::json!({"fs": self.remote, "remote": rel, "opt": {"noMimeType": true}}))? {
            Some(mut v) => v["list"].take(),
            None => {
                let out = self.rc.capture("lsjson", &[os("lsjson"), os("--no-mimetype"), os("--"), os(self.path(&rel))])?;
                serde_json::from_slice(&out).map_err(|e| Error::apfs(format!("rclone lsjson: {e}")))?
            }
        };
        let mut res: Vec<CloudEntry> = v
            .as_array()
            .ok_or_else(|| Error::apfs("rclone lsjson: unexpected output"))?
            .iter()
            .filter_map(|e| {
                let name = e["Name"].as_str()?.to_string();
                let is_dir = e["IsDir"].as_bool().unwrap_or(false);
                Some(CloudEntry { is_dir, size: if is_dir { 0 } else { e["Size"].as_i64().unwrap_or(0).max(0) as u64 }, mtime: e["ModTime"].as_str().and_then(parse_time).unwrap_or(0), name })
            })
            .collect();
        res.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(res)
    }

    /// Renames or moves a file or folder inside the account (`rclone moveto`; a folder move is a server-side rename).
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (clean_rel(from)?, clean_rel(to)?);
        if from.is_empty() || to.is_empty() {
            return Err(Error::apfs("choose a file or folder inside the account"));
        }
        self.move_item(&from, &to)
    }

    /// Moves a file or folder inside the account. Through the background rclone this is a server-side move on
    /// the providers that have one (no download), without a new login.
    fn move_item(&self, from: &str, to: &str) -> Result<()> {
        let fs = &self.remote;
        if let Some(st) = self.rc.rc("move", "operations/stat", serde_json::json!({"fs": fs, "remote": from}))? {
            match st.get("item").filter(|i| !i.is_null()) {
                None => return Err(Error::apfs(format!("rclone move failed: {from} was not found"))),
                Some(item) if item["IsDir"].as_bool().unwrap_or(false) => {
                    let (a, b) = (self.path(from), self.path(to));
                    self.rc.rc("move", "sync/move", serde_json::json!({"srcFs": a, "dstFs": b, "createEmptySrcDirs": true, "deleteEmptySrcDirs": true}))?;
                    // a provider without a folder move copies the files and leaves the emptied folders behind
                    let _ = self.rc.rc("move", "operations/purge", serde_json::json!({"fs": fs, "remote": from}));
                    return Ok(());
                }
                Some(_) => {
                    self.rc.rc("move", "operations/movefile", serde_json::json!({"srcFs": fs, "srcRemote": from, "dstFs": fs, "dstRemote": to}))?;
                    return Ok(());
                }
            }
        }
        self.rc.capture("moveto", &[os("moveto"), os("--"), os(self.path(from)), os(self.path(to))]).map(|_| ())
    }

    /// Moves the items into `trash_rel` (kept, not deleted), so a mistaken delete can be undone from the cloud.
    pub fn move_to_trash(&self, base: &str, names: &[String], trash_rel: &str) -> Result<()> {
        let base = clean_rel(base)?;
        let trash = clean_rel(trash_rel)?;
        let mut mk = self.clone_ref();
        let _ = mk.mkdir(&trash);
        for n in names {
            self.move_item(&join(&base, n), &join(&trash, n))?;
        }
        Ok(())
    }

    /// Delete files and whole folders. Where [`Rclone::deletes_to_trash`] is true the provider keeps them in its
    /// trash; elsewhere this cannot be undone.
    pub fn delete_items(&self, base: &str, names: &[String]) -> Result<()> {
        let base = clean_rel(base)?;
        // every name is checked first: an empty one would stand for the whole folder (or account)
        if names.iter().any(|n| n.is_empty() || n == "." || n == ".." || n.contains('/') || n.contains('\\')) {
            return Err(Error::apfs("choose a file or folder inside the account"));
        }
        for n in names {
            let rel = join(&base, n);
            let Some(dir) = self.is_dir(&rel)? else { return Err(Error::apfs(format!("{n} was not found"))) };
            let (method, cmd) = if dir { ("operations/purge", "purge") } else { ("operations/deletefile", "deletefile") };
            if self.rc.rc(cmd, method, serde_json::json!({"fs": self.remote, "remote": rel}))?.is_none() {
                self.rc.capture(cmd, &[os(cmd), os(self.path(&rel))])?;
            }
        }
        Ok(())
    }

    /// File count, folder count and bytes under `rel` (`rclone size`), for the Properties dialog.
    pub fn size(&self, rel: &str) -> Result<(u64, u64)> {
        let rel = clean_rel(rel)?;
        let v = match self.rc.rc("size", "operations/size", serde_json::json!({"fs": self.remote, "remote": rel}))? {
            Some(v) => v,
            None => {
                let out = self.rc.capture("size", &[os("size"), os("--json"), os("--"), os(self.path(&rel))])?;
                serde_json::from_slice(&out).unwrap_or(Value::Null)
            }
        };
        Ok((v["count"].as_u64().unwrap_or(0), v["bytes"].as_u64().unwrap_or(0)))
    }

    /// The bytes of a file for a preview. Streamed from the background rclone when it runs, otherwise downloaded to a
    /// temporary file first. Refuses files larger than `max`.
    pub fn read(&self, rel: &str, max: u64) -> Result<Vec<u8>> {
        let rel = clean_rel(rel)?;
        if let Some(d) = &self.rc.daemon {
            match d.get(&self.remote, &rel, max) {
                Ok(v) => return Ok(v),
                Err(RcError::Api(m)) => return Err(fail("download", &m)),
                Err(RcError::Transport(_)) => {}
            }
        }
        static N: AtomicU64 = AtomicU64::new(0);
        let tmp = std::env::temp_dir().join(format!("totality-cloud-read-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let r = self.download(&rel, &tmp, &NoProgress, &CancelToken::new()).and_then(|()| {
            if std::fs::metadata(&tmp)?.len() > max {
                return Err(Error::apfs("file is too large for a preview"));
            }
            Ok(std::fs::read(&tmp)?)
        });
        let _ = std::fs::remove_file(&tmp);
        r
    }

    /// Downloads one file to `dest` (used for Open and previews).
    pub fn download(&self, rel: &str, dest: &Path, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let rel = clean_rel(rel)?;
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d)?;
        }
        self.rc.single(&self.path(&rel), &dest.to_string_lossy(), progress, cancel)
    }

    fn is_dir(&self, rel: &str) -> Result<Option<bool>> {
        if let Some(st) = self.rc.rc("stat", "operations/stat", serde_json::json!({"fs": self.remote, "remote": rel}))? {
            return Ok(st.get("item").filter(|i| !i.is_null()).map(|i| i["IsDir"].as_bool().unwrap_or(false)));
        }
        let (parent, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let out = self.rc.capture("lsjson", &[os("lsjson"), os("--no-mimetype"), os(self.path(parent))])?;
        let v: Value = serde_json::from_slice(&out).map_err(|e| Error::apfs(format!("rclone lsjson: {e}")))?;
        Ok(v.as_array().and_then(|a| a.iter().find(|e| e["Name"] == name)).map(|e| e["IsDir"].as_bool().unwrap_or(false)))
    }
}

/// `2024-05-01T10:11:12.123456789+07:00` -> unix seconds.
pub fn parse_time(s: &str) -> Option<i64> {
    let (date, rest) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let tpos = rest.find(['Z', '+', '-']).unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(tpos);
    let mut t = clock.splitn(3, ':');
    let h = t.next()?.parse::<i64>().ok()?;
    let mi = t.next()?.parse::<i64>().ok()?;
    let sec = t.next()?.split('.').next()?.parse::<i64>().ok()?;
    let off = match zone.as_bytes().first() {
        Some(b'+' | b'-') => {
            let sign = if zone.starts_with('-') { -1 } else { 1 };
            let (oh, om) = zone[1..].split_once(':')?;
            sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60)
        }
        _ => 0,
    };
    // days-from-civil (Howard Hinnant)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86400 + h * 3600 + mi * 60 + sec - off)
}

/// Splits `names` into those that keep their name (batchable) and those renamed on the way.
fn rename_split(names: &[(String, String)]) -> (Vec<&str>, Vec<&(String, String)>) {
    let same = names.iter().filter(|(a, b)| a == b).map(|(a, _)| a.as_str()).collect();
    let diff = names.iter().filter(|(a, b)| a != b).collect();
    (same, diff)
}

impl Remote for CloudRemote {
    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        let base = clean_rel(rel)?;
        // `lsjson` paths start below the listed folder; the daemon's start at the account root, so its prefix is cut off
        let mut cut = String::new();
        let v = match self.rc.rc("list", "operations/list", serde_json::json!({"fs": self.remote, "remote": base, "opt": {"recurse": true, "noMimeType": true}}))? {
            Some(mut v) => {
                if !base.is_empty() {
                    cut = format!("{base}/");
                }
                v["list"].take()
            }
            None => {
                let out = self.rc.capture("lsjson", &[os("lsjson"), os("-R"), os("--fast-list"), os("--no-mimetype"), os(self.path(&base))])?;
                serde_json::from_slice(&out).map_err(|e| Error::apfs(format!("rclone lsjson: {e}")))?
            }
        };
        let mut res = BTreeMap::new();
        for e in v.as_array().ok_or_else(|| Error::apfs("rclone lsjson: unexpected output"))? {
            let Some(path) = e["Path"].as_str() else { continue };
            let path = path.strip_prefix(cut.as_str()).unwrap_or(path);
            if ignored(path) {
                continue;
            }
            let is_dir = e["IsDir"].as_bool().unwrap_or(false);
            let size = if is_dir { 0 } else { e["Size"].as_i64().unwrap_or(0).max(0) as u64 };
            let mtime = e["ModTime"].as_str().and_then(parse_time).unwrap_or(0);
            res.insert(key(path), Entry { kind: if is_dir { 'd' } else { 'f' }, size, mtime, name: path.to_string() });
        }
        Ok(res)
    }

    fn mkdir(&mut self, rel: &str) -> Result<()> {
        let rel = clean_rel(rel)?;
        if rel.is_empty() {
            return Ok(());
        }
        if self.rc.rc("mkdir", "operations/mkdir", serde_json::json!({"fs": self.remote, "remote": rel}))?.is_some() {
            return Ok(());
        }
        self.rc.capture("mkdir", &[os("mkdir"), os(self.path(&rel))]).map(|_| ())
    }

    fn push(&mut self, local_root: &Path, names: &[(String, String)], dest: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let dest = clean_rel(dest)?;
        let (same, diff) = rename_split(names);
        self.rc.batch("copy", &local_root.to_string_lossy(), &self.path(&dest), &same, progress, cancel)?;
        for (local, remote) in diff {
            self.rc.single(&local_root.join(local).to_string_lossy(), &self.path(&join(&dest, remote)), progress, cancel)?;
        }
        Ok(())
    }

    fn pull(&mut self, names: &[String], local_root: &Path, src_rel: &str, rename: &BTreeMap<String, String>, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let src = clean_rel(src_rel)?;
        std::fs::create_dir_all(local_root)?;
        let to: Vec<(String, String)> = names.iter().map(|n| (n.clone(), rename.get(n).unwrap_or(n).clone())).collect();
        let (same, diff) = rename_split(&to);
        self.rc.batch("copy", &self.path(&src), &local_root.to_string_lossy(), &same, progress, cancel)?;
        for (remote, local) in diff {
            if let Some(p) = local_root.join(local).parent() {
                std::fs::create_dir_all(p)?;
            }
            self.rc.single(&self.path(&join(&src, remote)), &local_root.join(local).to_string_lossy(), progress, cancel)?;
        }
        Ok(())
    }

    /// The planner only asks for empty folders; `rmdir` refuses a non-empty one.
    fn delete(&mut self, names: &[String], base: &str) -> Result<()> {
        let base = clean_rel(base)?;
        for n in names {
            let rel = join(&base, n);
            let dir = match self.is_dir(&rel)? {
                Some(d) => d,
                None => continue,
            };
            let (method, cmd) = if dir { ("operations/rmdir", "rmdir") } else { ("operations/deletefile", "deletefile") };
            if self.rc.rc(cmd, method, serde_json::json!({"fs": self.remote, "remote": rel}))?.is_none() {
                self.rc.capture(cmd, &[os(cmd), os(self.path(&rel))])?;
            }
        }
        Ok(())
    }

    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()> {
        let (base, trash) = (clean_rel(base)?, clean_rel(trash_rel)?);
        self.rc.batch("move", &self.path(&base), &self.path(&trash), &names.iter().map(String::as_str).collect::<Vec<_>>(), &NoProgress, &CancelToken::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc_paths() {
        assert_eq!(split_path("mega:a/b/c.txt"), ("mega:a/b".into(), "c.txt".into()));
        assert_eq!(split_path("mega:c.txt"), ("mega:".into(), "c.txt".into()));
        assert_eq!(split_path("C:\\x\\y.txt"), ("C:/x".into(), "y.txt".into()));
        assert_eq!(split_path("C:/y.txt"), ("C:/".into(), "y.txt".into()));
        assert_eq!(norm("C:\\a\\b"), "C:/a/b");
    }

    #[test]
    fn tidy_log_lines() {
        assert_eq!(tidy("2026/10/27 23:03:45 NOTICE: Failed to lsd with 2 errors"), "Failed to lsd with 2 errors");
        assert_eq!(tidy("2026/10/27 22:09:06 CRITICAL: Failed to create file system for \"mega:x\": couldn't login"), "Failed to create file system for \"mega:x\": couldn't login");
        assert_eq!(tidy("plain message"), "plain message");
    }

    #[test]
    fn token_between_markers() {
        let out = "2026/10/27 NOTICE: Make sure your Redirect URL is set\nPaste the following into your remote machine --->\n{\"access_token\":\"a\",\"expiry\":\"2026\"}\n<---End paste\n";
        assert_eq!(parse_token(out).as_deref(), Some("{\"access_token\":\"a\",\"expiry\":\"2026\"}"));
        assert_eq!(parse_token("Paste ---> \nnot json\n<---End paste"), None);
        assert_eq!(parse_token("nothing here"), None);
    }

    #[test]
    fn about_output() {
        assert_eq!(parse_about(br#"{"total":100,"used":40,"free":60}"#), Quota { used: Some(40), total: Some(100) });
        assert_eq!(parse_about(br#"{"used":7}"#), Quota { used: Some(7), total: None });
        assert_eq!(parse_about(b"garbage"), Quota::default());
    }

    #[test]
    fn account_names_and_folders() {
        assert!(check_name("work-drive").is_ok() && check_name("mega2").is_ok());
        for bad in ["", "-x", ".x", "a b", "a:b", "a/b", "é"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert_eq!(clean_folder(" /Backup\\private/ ").unwrap(), "Backup/private");
        assert!(clean_folder("").is_err() && clean_folder("a/../b").is_err());
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2024-05-01T10:11:12.123456789Z"), Some(1_714_558_272));
        assert_eq!(parse_time("2024-05-01T17:11:12+07:00"), Some(1_714_558_272));
        assert_eq!(parse_time("2024-05-01T03:11:12-07:00"), Some(1_714_558_272));
        assert_eq!(parse_time("2000-02-29T00:00:00Z"), Some(951_782_400));
        assert_eq!(parse_time("garbage"), None);
    }

    #[test]
    fn paths() {
        let rc = Rclone { exe: "rclone.exe".into(), daemon: None };
        let c = CloudRemote::new(rc.clone(), "cloud:mega:");
        assert_eq!((c.path(""), c.path("a/b")), ("mega:".into(), "mega:a/b".into()));
        let c = CloudRemote::new(rc, "gd:backup");
        assert_eq!((c.path(""), c.path("a")), ("gd:backup".into(), "gd:backup/a".into()));
    }

    #[test]
    fn split() {
        let n = vec![("a".to_string(), "a".to_string()), ("b".to_string(), "c".to_string())];
        let (same, diff) = rename_split(&n);
        assert_eq!(same, vec!["a"]);
        assert_eq!(diff.len(), 1);
    }
}
