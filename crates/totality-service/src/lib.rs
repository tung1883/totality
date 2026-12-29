//! Framework-independent application service: locations, connections, browsing, transfers, delete,
//! sync and settings. The Tauri commands (and any other front end) are thin wrappers over this.
//!
//! Contract (JSON in/out): see `PLAN-rust-port.md` section 10. Errors cross the boundary as
//! `{kind, message}`; progress as `job:update` events; USB changes as `locations:changed`.
pub mod api;
pub mod cmdline;
mod content;
mod fsvol;
mod vollock;
mod recover;
mod trash;
use vollock::VolLock;
pub mod launcher;
pub mod veraops;

use totality_transfer::common::{self, clean_rel, join, Entry};
use totality_core::device::{BlockDevice, FileDevice};
use totality_transfer::session::{expand_local, CancelToken, NoProgress, Phase, Progress, ProgressInfo, Session};
use totality_core::Error;
use totality_index::{Child, Index, Query, SortSpec};
pub use content::decode_text;
use totality_sync::{Pair, Remote, RunOptions};
use totality_pngstore::PngStoreRemote;
use totality_swarm::SwarmRemote;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

/// How long to wait before each new try of a failed scan: a drive that was just plugged in is reported by Windows
/// before it can always be read, and no further notification follows.
const SCAN_RETRY_SECS: [u64; 3] = [1, 3, 10];

/// How often a live (watched) drive index is written back to disk while it changes. Each save rewrites the whole
/// file, and drives are rescanned at start, so this is rare on purpose (see `live_loop`).
const INDEX_SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(15 * 60);

pub type EmitFn = Arc<dyn Fn(&str, Value) + Send + Sync>;

// -- boundary types -----------------------------------------------------------------------------------
#[derive(Debug, Serialize, Clone)]
pub struct ServiceError {
    pub kind: String,
    pub message: String,
}

impl From<Error> for ServiceError {
    fn from(e: Error) -> Self {
        ServiceError { kind: e.kind().into(), message: e.to_string() }
    }
}

impl From<std::io::Error> for ServiceError {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e).into()
    }
}

impl ServiceError {
    fn new(kind: &str, message: impl Into<String>) -> Self {
        ServiceError { kind: kind.into(), message: message.into() }
    }
}

pub type SResult<T> = std::result::Result<T, ServiceError>;

#[derive(Debug, Serialize, Clone)]
pub struct Location {
    pub id: String,
    pub label: String,
    /// "pc", "apfs" or "cloud"
    pub kind: String,
    pub free: Option<u64>,
    pub total: Option<u64>,
    pub connected: bool,
    pub writable: bool,
    pub needs_admin: bool,
    /// rclone backend of a cloud account (`mega`, `drive`...)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ListedEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Deserialize, Clone)]
pub struct PathRef {
    pub location: String,
    /// `/`-separated, empty = root of the location
    pub path: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct TransferReq {
    pub src: PathRef,
    pub names: Vec<String>,
    pub dst: PathRef,
    /// "replace" | "skip" | "keep"
    pub policy: Option<String>,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct JobUpdate {
    pub id: u64,
    /// preparing | copying | committing | verifying | done | failed | cancelled
    pub phase: String,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: u32,
    pub files_total: u32,
    pub current: String,
    pub rate: f64,
    pub eta_s: Option<f64>,
    pub message: String,
    pub error_kind: String,
    pub title: String,
    /// location id (empty: `*_path` is a raw PC path, e.g. a sync folder) and folder path
    pub from_loc: String,
    pub from_path: String,
    pub to_loc: String,
    pub to_path: String,
    pub to_apfs: bool,
}

#[derive(Debug, Deserialize, Clone)]
pub struct SyncPair {
    pub local: String,
    pub location: String,
    pub remote: String,
    /// both (default) | to_remote | to_local
    #[serde(default)]
    pub mode: totality_sync::Mode,
}

// -- search index -------------------------------------------------------------------------------------
#[derive(Debug, Serialize, Clone, Default)]
pub struct IndexStatus {
    pub location: String,
    /// off | building | ready | stale | error
    pub state: String,
    pub count: usize,
    pub message: String,
    /// how the last full scan read the drive: `walk` | `ntfs-mft` (empty before the first scan finished)
    pub scan_method: String,
    /// how long the last full scan took (ms)
    pub scan_ms: u64,
}

#[derive(Debug, Serialize, Clone)]
pub struct SearchHit {
    pub location: String,
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    /// character ranges `[from, to)` of `name` the words of the query matched (for highlighting)
    pub ranges: Vec<[u32; 2]>,
}

/// A page of search results: how many items matched in all, and the first `limit` of them in the asked order.
#[derive(Debug, Serialize, Clone)]
pub struct SearchPage {
    pub total: usize,
    pub hits: Vec<SearchHit>,
    /// the query text is wrong (a bad regular expression ...), or a content search would be too big: show this
    pub error: Option<String>,
    /// a `content:` search is running in the background under this job id (cancel it with `cancel`)
    pub content_job: Option<u64>,
}

struct Slot {
    idx: RwLock<Option<Index>>,
    status: Mutex<IndexStatus>,
    cancel: CancelToken,
    /// bumped by every (re)scan of this slot: a live-update worker of an older scan stops when it sees a newer one
    epoch: AtomicU64,
    /// bookkeeping for the diagnostics: duration (ms) and time (unix s) of the last full scan, its last error, and
    /// whether a live-update worker is following changes right now
    scan_ms: AtomicU64,
    scanned_at: AtomicU64,
    last_error: Mutex<String>,
    /// how the last scan read the drive (`walk` | `ntfs-mft`) and, when the fast scan was tried and failed, why
    scan_method: Mutex<String>,
    scan_note: Mutex<String>,
    live: std::sync::atomic::AtomicBool,
    /// failed scans in a row (see `SCAN_RETRY_SECS`)
    retries: AtomicUsize,
}

// -- volumes ------------------------------------------------------------------------------------------
/// An open APFS volume, whatever device is under it.
pub trait Vol: Send {
    fn writable(&self) -> bool;
    fn listdir(&mut self, rel: &str) -> totality_core::Result<Vec<Entry>>;
    fn tree(&mut self, rel: &str) -> totality_core::Result<BTreeMap<String, Entry>>;
    fn free_total(&mut self) -> (u64, u64);
    fn remote(&mut self) -> &mut dyn Remote;
    fn children(&mut self, ino: u64) -> totality_core::Result<Vec<(u64, Entry)>>;
    fn stat(&mut self, rel: &str) -> totality_core::Result<Option<(u64, Entry)>>;
    /// (volume uuid, container xid)
    fn identity(&mut self) -> (String, u64);
    fn read_bytes(&mut self, rel: &str, max: u64) -> totality_core::Result<Vec<u8>>;
    /// The plain filesystem behind this volume, if it is one: its copies share the volume file by file.
    fn as_fs(&mut self) -> Option<&mut fsvol::FsVol> {
        None
    }
    /// Move items to free paths inside the volume, creating the folders on the way. A Mac volume does it all or
    /// nothing; a plain filesystem one item after another.
    fn relocate(&mut self, moves: &[(String, String)]) -> totality_core::Result<()>;
    /// The folder a Mac volume keeps deleted items in (made when missing), for the owner of `item`.
    fn mac_trash(&mut self, _item: &str) -> totality_core::Result<String> {
        Err(Error::unsupported("this volume has no Mac trash"))
    }
    /// Rename or move inside the volume; `None` when this kind of volume cannot.
    fn rename(&mut self, _from: &str, _to: &str) -> Option<totality_core::Result<()>> {
        None
    }
}

impl<D: BlockDevice + Send + 'static> Vol for Session<D> {
    fn writable(&self) -> bool {
        self.writable
    }
    fn listdir(&mut self, rel: &str) -> totality_core::Result<Vec<Entry>> {
        Session::listdir(self, rel)
    }
    fn tree(&mut self, rel: &str) -> totality_core::Result<BTreeMap<String, Entry>> {
        Session::tree(self, rel)
    }
    fn free_total(&mut self) -> (u64, u64) {
        let free = self.free_bytes();
        let fs = self.fs();
        (free, fs.space.block_count * fs.bs as u64)
    }
    fn remote(&mut self) -> &mut dyn Remote {
        self
    }
    fn children(&mut self, ino: u64) -> totality_core::Result<Vec<(u64, Entry)>> {
        Session::children(self, ino)
    }
    fn stat(&mut self, rel: &str) -> totality_core::Result<Option<(u64, Entry)>> {
        Session::stat(self, rel)
    }
    fn identity(&mut self) -> (String, u64) {
        Session::identity(self)
    }
    fn read_bytes(&mut self, rel: &str, max: u64) -> totality_core::Result<Vec<u8>> {
        Session::read_bytes(self, rel, max)
    }
    fn relocate(&mut self, moves: &[(String, String)]) -> totality_core::Result<()> {
        Session::move_many(self, moves)
    }
    fn mac_trash(&mut self, item: &str) -> totality_core::Result<String> {
        Session::trash_folder(self, item)
    }
}

/// The decrypted data of a vault as the block device the APFS reader expects.
struct VeraDev {
    vol: totality_vera::Volume,
    bs: u32,
}

impl BlockDevice for VeraDev {
    fn block_size(&self) -> u32 {
        self.bs
    }
    fn set_block_size(&mut self, bs: u32) {
        self.bs = bs;
    }
    fn len_blocks(&self) -> u64 {
        self.vol.size() / self.bs as u64
    }
    fn writable(&self) -> bool {
        self.vol.writable()
    }
    fn read(&mut self, bno: u64, buf: &mut [u8]) -> totality_core::Result<()> {
        self.vol.read(bno * self.bs as u64, buf).map_err(|e| Error::apfs(e.to_string()))
    }
    fn write(&mut self, bno: u64, buf: &[u8]) -> totality_core::Result<()> {
        self.vol.write(bno * self.bs as u64, buf).map_err(|e| Error::apfs(e.to_string()))
    }
    fn flush(&mut self) -> totality_core::Result<()> {
        self.vol.flush().map_err(|e| Error::apfs(e.to_string()))
    }
}

type SharedVol = Arc<VolLock>;

enum Loc {
    Pc(String),
    Disk(u32, u32),
    Image(String),
    /// a vault, `vera:<path of the container file>`
    Vera,
    /// an rclone account, `cloud:<remote>:`
    Cloud,
    /// a PNG carrier store, `pngstore:<name>`
    PngStore,
    /// a chunked multi-provider swarm store, `swarm:<name>`
    Swarm,
}

/// The name of the top folder of a location's index, as a search may name it: `D:` for `pc:D:` (so `manhwa d:` finds
/// the folder manhwa on D:, and `d:\work\x` is a path from the drive). Other locations have none yet.
pub(crate) fn index_root(location: &str) -> &str {
    location.strip_prefix("pc:").unwrap_or("")
}

fn parse_loc(id: &str) -> SResult<Loc> {
    if let Some(l) = id.strip_prefix("pc:") {
        return Ok(Loc::Pc(l.to_string()));
    }
    if let Some(rest) = id.strip_prefix("disk:") {
        let mut it = rest.split(':');
        if let (Some(Ok(d)), Some(Ok(p))) = (it.next().map(str::parse), it.next().map(str::parse)) {
            return Ok(Loc::Disk(d, p));
        }
    }
    if let Some(p) = id.strip_prefix("img:") {
        return Ok(Loc::Image(p.to_string()));
    }
    if id.starts_with("vera:") {
        return Ok(Loc::Vera);
    }
    if id.starts_with(totality_cloud::PREFIX) && id.len() > totality_cloud::PREFIX.len() {
        return Ok(Loc::Cloud);
    }
    if id.starts_with(totality_pngstore::PREFIX) && id.len() > totality_pngstore::PREFIX.len() {
        return Ok(Loc::PngStore);
    }
    if id.starts_with(totality_swarm::PREFIX) && id.len() > totality_swarm::PREFIX.len() {
        return Ok(Loc::Swarm);
    }
    Err(ServiceError::new("Apfs", format!("unknown location {id}")))
}

fn is_cloud(id: &str) -> bool {
    id.starts_with(totality_cloud::PREFIX)
}

fn is_pngstore(id: &str) -> bool {
    id.starts_with(totality_pngstore::PREFIX)
}

fn is_swarm(id: &str) -> bool {
    id.starts_with(totality_swarm::PREFIX)
}

fn is_remote(id: &str) -> bool {
    is_cloud(id) || is_pngstore(id) || is_swarm(id)
}

/// Sync location "pc:" = a plain folder on this PC (its full path is in `remote`).
fn is_pc_sync(id: &str) -> bool {
    id.starts_with("pc:")
}

/// Two folders that are the same or sit inside each other would copy into themselves.
fn check_pc_pair(a: &str, b: &str) -> SResult<()> {
    if b.trim().is_empty() {
        return Err(ServiceError::new("Apfs", "Choose the second folder"));
    }
    let norm = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| std::path::PathBuf::from(p)).to_string_lossy().to_lowercase().replace('/', "\\").trim_end_matches('\\').to_string();
    let (a, b) = (norm(a), norm(b));
    if a == b || a.starts_with(&format!("{b}\\")) || b.starts_with(&format!("{a}\\")) {
        return Err(ServiceError::new("Apfs", "The two folders are the same, or one is inside the other"));
    }
    Ok(())
}

fn is_apfs(id: &str) -> bool {
    !id.starts_with("pc:") && !is_remote(id)
}

// -- index sources -------------------------------------------------------------------------------------
/// Where an index gets its items from. The lifecycle (saved copy, status events, search) is shared; a source
/// only knows how to identify its volume and how to scan it.
trait IndexSource: Send {
    /// (stable key naming the saved file, freshness stamp). A saved index with a different stamp is served
    /// while the source is rescanned.
    fn identity(&mut self) -> (String, u64);
    /// `old`, when given, is the index being served right now (the saved copy on a stale restart, or whatever a
    /// forced rescan already had): a source that can tell an unchanged part of its volume from a changed one may
    /// reuse it from there instead of reading it again. Ignoring it is always correct, just more work.
    fn full_scan(&mut self, uuid: &str, xid: u64, cancel: &CancelToken, progress: &mut dyn FnMut(usize), old: Option<&Index>) -> Result<Index, Error>;
    /// A fingerprint of what this source leaves out (skipped folders, hidden files). An index built under other rules
    /// must not be the base of an incremental scan: it would carry the now skipped folders over. Empty: no rules.
    fn rules_sig(&self) -> String {
        String::new()
    }
    /// What the previous index of this volume looked like (`Index::capacity_hint`), so the next scan can reserve room.
    fn size_hint(&mut self, _hint: (usize, usize, usize)) {}
    /// How the last `full_scan` read the volume.
    fn scan_method(&self) -> &'static str {
        "walk"
    }
    /// A one-line remark about the last `full_scan` (why a faster method was not used), or empty.
    fn scan_note(&self) -> String {
        String::new()
    }
    /// Start following changes; events go to `sink`. Sources that cannot be watched return `None`.
    #[cfg(windows)]
    fn watch(&mut self, _sink: Box<dyn Fn(totality_win::watch::Change) + Send>) -> Option<LiveWatch> {
        None
    }
}

/// A connected Mac (APFS) volume.
struct ApfsSource {
    vol: SharedVol,
}

impl IndexSource for ApfsSource {
    fn identity(&mut self) -> (String, u64) {
        self.vol.lock().unwrap().identity()
    }

    fn full_scan(&mut self, uuid: &str, xid: u64, cancel: &CancelToken, progress: &mut dyn FnMut(usize), _old: Option<&Index>) -> Result<Index, Error> {
        // APFS already has a real freshness signal (the container xid), so it is only ever rescanned when
        // something genuinely changed; reusing `_old`'s unchanged parts too is a possible future improvement,
        // not done here.
        let vol = &self.vol;
        Index::walk(
            uuid,
            xid,
            totality_core::ROOT_INO,
            |ino| {
                cancel.check()?;
                let kids = vol.lock().unwrap().children(ino)?;
                Ok::<_, Error>(kids.into_iter().map(|(i, e)| Child { ino: i, is_dir: e.is_dir(), size: e.size, mtime: e.mtime, name: e.name }).collect())
            },
            |n| progress(n),
        )
    }
}

/// A PC drive (or folder): read from the NTFS `$MFT` when running as administrator, else by walking it (works
/// without admin rights on any file system).
#[cfg(windows)]
struct WalkSource {
    root: PathBuf,
    key: String,
    opts: totality_win::walk::WalkOptions,
    method: &'static str,
    note: String,
}

/// Run `job` on its own thread and hand the counts it reports to the (single-threaded) `progress` callback.
#[cfg(windows)]
fn with_progress<T: Send>(progress: &mut dyn FnMut(usize), job: impl FnOnce(&(dyn Fn(usize) + Sync)) -> T + Send) -> T {
    let latest = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let w = s.spawn(|| {
            let r = job(&|n| latest.store(n, Ordering::Relaxed));
            done.store(true, Ordering::Relaxed);
            r
        });
        while !done.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(100));
            progress(latest.load(Ordering::Relaxed));
        }
        w.join().expect("scan thread")
    })
}

/// Should `root` be read from the NTFS `$MFT`? `Some("C:")` when the setting is on, the process is elevated and
/// `root` is a drive root; otherwise the walk is used (and nothing is said about it).
#[cfg(windows)]
fn ntfs_drive(opts: &totality_win::walk::WalkOptions, admin: bool, root: &Path) -> Option<String> {
    if opts.ntfs && admin {
        totality_win::ntfs::drive_of_root(root)
    } else {
        None
    }
}

#[cfg(windows)]
impl IndexSource for WalkSource {
    fn identity(&mut self) -> (String, u64) {
        // a walked drive has no change counter: a fresh stamp every time means "rescan, serve the saved copy meanwhile"
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_secs().max(1));
        (self.key.clone(), stamp)
    }

    fn full_scan(&mut self, uuid: &str, xid: u64, cancel: &CancelToken, progress: &mut dyn FnMut(usize), old: Option<&Index>) -> Result<Index, Error> {
        self.method = "walk";
        self.note.clear();
        if let Some(drive) = ntfs_drive(&self.opts, totality_win::is_admin(), &self.root) {
            // reads the $MFT directly: already fast regardless of how much changed, so there is nothing for
            // `old` to usefully shortcut here (unlike the plain walk below)
            let opts = &self.opts;
            let r = with_progress(progress, |p| totality_win::ntfs::scan(&drive, uuid, xid, opts, &|| cancel.is_cancelled(), p));
            match r {
                Ok(i) => {
                    self.method = "ntfs-mft";
                    return Ok(i);
                }
                Err(totality_win::ntfs::NtfsError::Cancelled) => return Err(Error::Cancelled),
                Err(e) => self.note = format!("NTFS fast scan unavailable: {e}, walked instead"),
            }
        }
        let (root, opts) = (&self.root, &self.opts);
        // a plain walk has to open and read every single folder; reusing whatever `old` already has for the
        // ones that did not change (by their own modified time) is the difference between that and a rescan
        // that mostly just confirms nothing moved
        let res = match old {
            Some(old) => with_progress(progress, |p| totality_win::walk::walk_incremental(root, uuid, xid, opts, old, &|| cancel.is_cancelled(), p)),
            None => with_progress(progress, |p| totality_win::walk::walk(root, uuid, xid, opts, &|| cancel.is_cancelled(), p)),
        };
        res.map_err(|e| if e.kind() == std::io::ErrorKind::Interrupted { Error::Cancelled } else { Error::Io(e) })
    }

    fn rules_sig(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut ex: Vec<String> = self.opts.exclude.iter().map(|e| e.trim().to_lowercase()).collect();
        ex.sort();
        ex.dedup();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        ex.hash(&mut h);
        self.opts.include_hidden.hash(&mut h);
        format!("{:016x}", h.finish())
    }

    fn size_hint(&mut self, hint: (usize, usize, usize)) {
        self.opts.size_hint = Some(hint);
    }

    fn scan_method(&self) -> &'static str {
        self.method
    }

    fn scan_note(&self) -> String {
        self.note.clone()
    }

    fn watch(&mut self, sink: Box<dyn Fn(totality_win::watch::Change) + Send>) -> Option<LiveWatch> {
        let w = totality_win::watch::watch(&self.root, sink).ok()?;
        Some(LiveWatch { guard: Box::new(w), root: self.root.clone(), opts: self.opts.clone() })
    }
}

// -- live updates ----------------------------------------------------------------------------------------
/// A running change watch of a walked root, with what is needed to apply its events.
#[cfg(windows)]
struct LiveWatch {
    /// stops the watch when dropped
    #[allow(dead_code)]
    guard: Box<dyn std::any::Any + Send>,
    root: PathBuf,
    opts: totality_win::walk::WalkOptions,
}

/// Names Windows may report in their 8.3 short form (`PROGRA~1`, `LONGFI~1.TXT`).
#[cfg(windows)]
fn looks_short(name: &str) -> bool {
    let b = name.as_bytes();
    name.len() <= 12 && b.iter().enumerate().any(|(i, &c)| c == b'~' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
}

/// `rel` with any 8.3 short names resolved to the real ones (so the index never holds `PROGRA~1`).
#[cfg(windows)]
fn long_rel(root: &Path, rel: &str) -> String {
    if !rel.split('/').any(looks_short) {
        return rel.to_string();
    }
    let full = root.join(rel.replace('/', "\\"));
    match std::fs::canonicalize(&full).ok().and_then(|c| c.strip_prefix(std::fs::canonicalize(root).ok()?).ok().map(|p| p.to_string_lossy().replace('\\', "/"))) {
        Some(r) if !r.is_empty() => r,
        _ => rel.to_string(),
    }
}

/// The folder item for `dir` (relative, `/`-separated), creating the ones the index does not know yet. A folder
/// created this way is queued in `scans` so its contents get read. `None` when it is excluded or gone.
#[cfg(windows)]
fn ensure_dir(idx: &mut Index, live: &LiveWatch, filter: &totality_win::walk::Filter, dir: &str, scans: &mut Vec<String>) -> Option<u32> {
    let mut cur = 0u32;
    let mut rel = String::new();
    for comp in dir.split('/').filter(|c| !c.is_empty()) {
        if !rel.is_empty() {
            rel.push('/');
        }
        rel.push_str(comp);
        cur = match idx.child_cached(cur, comp) {
            Some(c) if idx.is_dir(c) => c,
            _ => {
                let st = totality_win::walk::stat(&live.root.join(rel.replace('/', "\\")), live.opts.include_hidden)?;
                if !st.is_dir || filter.excluded(&live.root, &rel, true) {
                    return None;
                }
                let id = idx.insert(cur, comp, true, 0, st.mtime);
                if st.enter {
                    scans.push(rel.clone());
                }
                id
            }
        };
    }
    Some(cur)
}

#[cfg(windows)]
fn split_rel(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

/// Bring the item at `rel` in line with the disk: add it, refresh it or drop it. Idempotent, so events that were
/// already reflected by a scan do no harm.
#[cfg(windows)]
fn upsert(idx: &mut Index, live: &LiveWatch, filter: &totality_win::walk::Filter, rel: &str, scans: &mut Vec<String>) {
    let drop_it = |idx: &mut Index| {
        if let Some(id) = idx.find_cached(rel) {
            idx.remove(id);
        }
    };
    let Some(st) = totality_win::walk::stat(&live.root.join(rel.replace('/', "\\")), live.opts.include_hidden) else { return drop_it(idx) };
    if filter.excluded(&live.root, rel, st.is_dir) {
        return drop_it(idx);
    }
    let (dir, name) = split_rel(rel);
    let Some(parent) = ensure_dir(idx, live, filter, dir, scans) else { return };
    let existed = idx.child_cached(parent, name).is_some_and(|c| idx.is_dir(c) == st.is_dir);
    idx.insert_attrs(parent, name, st.is_dir, st.size, st.mtime, st.attrs);
    if st.is_dir && st.enter && !existed {
        scans.push(rel.to_string());
    }
}

#[cfg(windows)]
fn apply_change(idx: &mut Index, live: &LiveWatch, filter: &totality_win::walk::Filter, c: &totality_win::watch::Change, scans: &mut Vec<String>) {
    use totality_win::watch::Change;
    match c {
        Change::Created(p) | Change::Modified(p) => upsert(idx, live, filter, &long_rel(&live.root, p), scans),
        Change::Removed(p) => {
            if let Some(id) = idx.find_cached(p) {
                idx.remove(id);
            }
        }
        Change::Renamed(old, new) => {
            let new = long_rel(&live.root, new);
            let target = totality_win::walk::stat(&live.root.join(new.replace('/', "\\")), live.opts.include_hidden).filter(|st| !filter.excluded(&live.root, &new, st.is_dir));
            let (dir, name) = split_rel(&new);
            let moved = match (idx.find_cached(old), target) {
                (Some(id), Some(_)) => ensure_dir(idx, live, filter, dir, scans).and_then(|np| idx.rename_move(id, np, name)).is_some(),
                _ => false,
            };
            if !moved {
                // unknown before, or moved out of the index: the old item goes, the new one is looked at as new
                if let Some(id) = idx.find_cached(old) {
                    idx.remove(id);
                }
                upsert(idx, live, filter, &new, scans);
            }
        }
        Change::Overflow | Change::Lost => {}
    }
}

// -- service ------------------------------------------------------------------------------------------
struct Inner {
    dir: PathBuf,
    vols: Mutex<HashMap<String, SharedVol>>,
    images: Mutex<Vec<String>>,
    /// vaults (container files / partitions) the user added; opened with a password, never remembered open
    veras: Mutex<Vec<String>>,
    jobs: Mutex<HashMap<u64, CancelToken>>,
    /// scans made by "Recover deleted files"
    recover: recover::State,
    indexes: Mutex<HashMap<String, Arc<Slot>>>,
    /// held by `sync_pc_indexes`, so two calls at once do not start the same drive twice
    index_sync: Mutex<()>,
    /// folders registered as extra index locations (`dir:<name>`), used by tests
    dir_roots: Mutex<HashMap<String, PathBuf>>,
    next_job: AtomicU64,
    /// cancel handle of a browser sign-in in progress (`cloud_authorize`)
    cloud_auth: Mutex<Option<CancelToken>>,
    /// `rclone config providers`, read once
    cloud_providers: Mutex<Option<Value>>,
    /// one change of the list of deleted items at a time (see `trash.rs`)
    trash_list: Mutex<()>,
    /// accounts shown as disks: (remote name, label, provider type); cleared whenever accounts change
    cloud_disks: Mutex<Option<Vec<(String, String, String)>>>,
    /// a background `rclone config dump` is running to refresh `cloud_disks`
    cloud_loading: std::sync::atomic::AtomicBool,
    /// background `rclone rcd` that keeps cloud logins open between folder views
    cloud_daemon: Mutex<Option<Arc<totality_cloud::Daemon>>>,
    cloud_daemon_failed: std::sync::atomic::AtomicBool,
    /// accounts were already logged in once in the background since the last change
    cloud_warmed: std::sync::atomic::AtomicBool,
    /// recent folder listings of cloud accounts, keyed `location \0 path`
    cloud_ls: Mutex<HashMap<String, (Instant, Vec<ListedEntry>)>>,
    /// listing keys being re-read in the background right now
    cloud_ls_busy: Mutex<HashSet<String>>,
    /// watch of the PC folder on screen, with the number of the request that set it (see `watch_dir`)
    #[cfg(windows)]
    view_watch: Mutex<(u64, Option<totality_win::watch::Watcher>)>,
    /// pngstore accounts from settings: (name, label, store_path); cleared on change
    pngstore_accounts: Mutex<Option<Vec<(String, String, String)>>>,
    /// recent folder listings of pngstore accounts, keyed `location \0 path`
    pngstore_ls: Mutex<HashMap<String, (Instant, Vec<ListedEntry>)>>,
    /// swarm accounts from settings: (name, label, db_path); cleared on change
    swarm_accounts: Mutex<Option<Vec<(String, String, String)>>>,
    emit: EmitFn,
}

#[derive(Clone)]
pub struct Service {
    inner: Arc<Inner>,
}

impl Service {
    /// `dir` holds settings, sync state, undo journals for disks and the disk-trash folder.
    pub fn new(dir: impl Into<PathBuf>, emit: EmitFn) -> Service {
        let dir = dir.into();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("totality-open")); // temp copies of opened Mac files
        let veras: Vec<String> = std::fs::read_to_string(dir.join("veras.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let images: Vec<String> = std::fs::read_to_string(dir.join("images.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        Service {
            inner: Arc::new(Inner {
                dir,
                vols: Mutex::new(HashMap::new()),
                images: Mutex::new(images.into_iter().filter(|p| Path::new(p).exists()).collect()),
                veras: Mutex::new(veras.into_iter().filter(|p| Path::new(p).exists()).collect()),
                jobs: Mutex::new(HashMap::new()),
                recover: recover::State::default(),
                indexes: Mutex::new(HashMap::new()),
                index_sync: Mutex::new(()),
                dir_roots: Mutex::new(HashMap::new()),
                next_job: AtomicU64::new(1),
                cloud_auth: Mutex::new(None),
                trash_list: Mutex::new(()),
                cloud_providers: Mutex::new(None),
                cloud_disks: Mutex::new(None),
                cloud_loading: std::sync::atomic::AtomicBool::new(false),
                cloud_daemon: Mutex::new(None),
                cloud_daemon_failed: std::sync::atomic::AtomicBool::new(false),
                cloud_warmed: std::sync::atomic::AtomicBool::new(false),
                cloud_ls: Mutex::new(HashMap::new()),
                cloud_ls_busy: Mutex::new(HashSet::new()),
                #[cfg(windows)]
                view_watch: Mutex::new((0, None)),
                pngstore_accounts: Mutex::new(None),
                pngstore_ls: Mutex::new(HashMap::new()),
                swarm_accounts: Mutex::new(None),
                emit,
            }),
        }
    }

    fn emit(&self, ev: &str, v: Value) {
        (self.inner.emit)(ev, v);
    }

    /// Append a line to `debug.log` in the data folder (index lifecycle, why rescans start, live-update load).
    /// Restarted when it grows past 1 MB.
    pub fn dlog(&self, msg: &str) {
        use std::io::Write;
        let path = self.inner.dir.join("debug.log");
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
            let _ = std::fs::remove_file(&path);
        }
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{}.{:03} {msg}", t / 1000, t % 1000);
        }
    }

    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    fn trash_dir(&self) -> PathBuf {
        self.inner.dir.join("disk-trash")
    }

    // -- locations -----------------------------------------------------------------------------------
    pub fn list_locations(&self) -> Vec<Location> {
        let mut out = Vec::new();
        #[cfg(windows)]
        {
            for d in totality_win::list_pc_drives() {
                out.push(Location {
                    id: format!("pc:{}", d.letter),
                    label: if d.label.is_empty() { format!("Local disk ({})", d.letter) } else { format!("{} ({})", d.label, d.letter) },
                    kind: "pc".into(),
                    free: Some(d.free),
                    total: Some(d.total),
                    connected: true,
                    writable: true,
                    needs_admin: false,
                    provider: None,
                });
            }
            let admin = totality_win::is_admin();
            let disks = totality_win::list_disks();
            // a disk that was pulled out leaves a dead handle behind; drop it, or the disk stays "connected" and
            // fails the same way after it is plugged back in
            let present: std::collections::HashSet<String> = disks.iter().flat_map(|d| d.partitions.iter().filter(|p| p.gpt_apfs).map(move |p| format!("disk:{}:{}", d.number, p.number))).collect();
            let gone: Vec<String> = self.inner.vols.lock().unwrap().keys().filter(|k| k.starts_with("disk:") && !present.contains(*k)).cloned().collect();
            for id in gone {
                let _ = self.disconnect(&id);
            }
            for d in disks {
                for p in d.partitions.iter().filter(|p| p.gpt_apfs) {
                    let id = format!("disk:{}:{}", d.number, p.number);
                    out.push(self.apfs_location(id, format!("{} ({} GB, APFS)", if d.name.is_empty() { "Disk" } else { &d.name }, (p.length as f64 / 1e9).round()), !admin));
                }
            }
        }
        for img in self.inner.images.lock().unwrap().iter() {
            let name = Path::new(img).file_name().map_or(img.clone(), |n| n.to_string_lossy().into_owned());
            out.push(self.apfs_location(format!("img:{img}"), format!("{name} (image)"), false));
        }
        for v in self.inner.veras.lock().unwrap().iter() {
            let name = Path::new(v).file_name().map_or(v.clone(), |n| n.to_string_lossy().into_owned());
            let id = format!("vera:{v}");
            let open = self.inner.vols.lock().unwrap().get(&id).cloned();
            let (connected, writable, free, total) = match open {
                Some(vol) => match vol.try_lock() {
                    Ok(mut g) => {
                        let (f, t) = g.free_total();
                        (true, g.writable(), Some(f), Some(t))
                    }
                    Err(_) => (true, true, None, None),
                },
                None => (false, false, None, None),
            };
            out.push(Location { id, label: format!("{name} (Vault)"), kind: "vera".into(), free, total, connected, writable, needs_admin: false, provider: None });
        }
        for (name, label, kind) in self.cloud_disks() {
            out.push(Location { id: format!("{}{name}:", totality_cloud::PREFIX), label, kind: "cloud".into(), provider: Some(kind), free: None, total: None, connected: true, writable: true, needs_admin: false });
        }
        for (name, label, _path) in self.pngstore_accounts_list() {
            out.push(Location { id: format!("{}{name}", totality_pngstore::PREFIX), label, kind: "pngstore".into(), provider: None, free: None, total: None, connected: true, writable: true, needs_admin: false });
        }
        for (name, label, _path) in self.swarm_accounts_list() {
            out.push(Location { id: format!("{}{name}", totality_swarm::PREFIX), label, kind: "swarm".into(), provider: None, free: None, total: None, connected: true, writable: true, needs_admin: false });
        }
        out
    }

    /// Cloud accounts as disks, served from memory. Asking rclone (`rclone config dump`) takes 0.3-0.6 s, and the
    /// sidebar waits for this list, so it never runs here: the last known accounts (saved in `cloud/accounts.json`)
    /// are returned at once and rclone is asked in the background; when its answer differs, `locations:changed`
    /// makes the window list again.
    fn cloud_disks(&self) -> Vec<(String, String, String)> {
        if let Some(v) = self.inner.cloud_disks.lock().unwrap().clone() {
            return v;
        }
        let saved = self.cloud_disks_saved();
        *self.inner.cloud_disks.lock().unwrap() = Some(saved.clone());
        if !self.inner.cloud_loading.swap(true, Ordering::SeqCst) {
            let svc = self.clone();
            let shown = saved.clone();
            std::thread::spawn(move || {
                let fresh = svc.cloud_disks_read();
                svc.inner.cloud_loading.store(false, Ordering::SeqCst);
                let Some(v) = fresh else { return };
                // an account change while rclone was being asked cleared the cache: that newer read wins
                let mut cur = svc.inner.cloud_disks.lock().unwrap();
                if cur.as_ref().is_some_and(|c| *c != shown) {
                    return;
                }
                *cur = Some(v.clone());
                drop(cur);
                svc.cloud_disks_save(&v);
                svc.cloud_warm(&v);
                if v != shown {
                    svc.emit("locations:changed", json!({"reason": "cloud"}));
                }
            });
        }
        saved
    }

    fn cloud_disks_file(&self) -> PathBuf {
        self.inner.dir.join("cloud").join("accounts.json")
    }

    fn cloud_disks_saved(&self) -> Vec<(String, String, String)> {
        std::fs::read(self.cloud_disks_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn cloud_disks_save(&self, v: &[(String, String, String)]) {
        let f = self.cloud_disks_file();
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(b) = serde_json::to_vec(v) {
            let _ = std::fs::write(f, b);
        }
    }

    /// The accounts as rclone knows them right now (slow: starts rclone). None when rclone is missing or fails.
    fn cloud_disks_read(&self) -> Option<Vec<(String, String, String)>> {
        let Ok(rc) = self.rclone() else { return Some(Vec::new()) };
        let Ok(dump) = rc.config_dump() else { return None };
        let cfg = self.get_settings();
        let mut v: Vec<(String, String, String)> = dump
            .iter()
            .map(|(n, o)| {
                let kind = o.get("type").and_then(Value::as_str).unwrap_or("").to_string();
                let label = cfg.pointer(&format!("/cloud/labels/{n}")).and_then(Value::as_str).unwrap_or(n).to_string();
                (n.clone(), label, kind)
            })
            .collect();
        // an encrypted folder wears the logo of the account it sits on
        let types: HashMap<String, String> = v.iter().map(|(n, _, k)| (n.clone(), k.clone())).collect();
        for (n, _, k) in v.iter_mut() {
            if k == "crypt" {
                let parent = dump.get(n.as_str()).and_then(|o| o.get("remote")).and_then(Value::as_str).and_then(|r| r.split(':').next());
                if let Some(t) = parent.and_then(|p| types.get(p)) {
                    *k = t.clone();
                }
            }
        }
        v.sort_by_key(|(n, ..)| n.to_lowercase());
        Some(v)
    }

    /// Logs in to every account once in the background (one after the other, MEGA rate-limits logins), so the first
    /// click on an account finds the session open instead of waiting for the login.
    fn cloud_warm(&self, accounts: &[(String, String, String)]) {
        if accounts.is_empty() || self.inner.cloud_warmed.swap(true, Ordering::SeqCst) {
            return;
        }
        // MEGA limits how fast it accepts logins, so its accounts go one after another; every other provider logs in side by side
        let (slow, fast): (Vec<_>, Vec<_>) = accounts.iter().map(|(n, _, k)| (n.clone(), k.clone())).partition(|(_, k)| k == "mega");
        let warm = |svc: Service, names: Vec<String>| {
            std::thread::spawn(move || {
                for n in names {
                    let t = Instant::now();
                    let r = svc.cloud_list_now(&format!("{}{n}:", totality_cloud::PREFIX), "");
                    svc.dlog(&format!("cloud: warmed {n} in {} ms ({})", t.elapsed().as_millis(), if r.is_ok() { "ok" } else { "failed" }));
                }
            });
        };
        if !slow.is_empty() {
            warm(self.clone(), slow.into_iter().map(|(n, _)| n).collect());
        }
        for (n, _) in fast {
            warm(self.clone(), vec![n]);
        }
    }

    /// Accounts were added, removed or re-signed: forget what was cached and restart the background rclone
    /// (it reads its configuration once).
    fn cloud_changed(&self) {
        // the person just changed an account and expects to see it: ask rclone now (not the saved list)
        let fresh = self.cloud_disks_read();
        if let Some(v) = &fresh {
            self.cloud_disks_save(v);
        }
        *self.inner.cloud_disks.lock().unwrap() = fresh.clone();
        *self.inner.cloud_daemon.lock().unwrap() = None;
        self.inner.cloud_daemon_failed.store(false, Ordering::SeqCst);
        self.inner.cloud_warmed.store(false, Ordering::SeqCst);
        self.inner.cloud_ls.lock().unwrap().clear();
        if let Some(v) = &fresh {
            self.cloud_warm(v);
        }
        self.emit("locations:changed", json!({"reason": "cloud"}));
    }

    // -- pngstore ------------------------------------------------------------------------------------

    /// PNG-store accounts from `/pngstore/accounts` in settings; cached until changed.
    fn pngstore_accounts_list(&self) -> Vec<(String, String, String)> {
        if let Some(v) = self.inner.pngstore_accounts.lock().unwrap().clone() {
            return v;
        }
        let cfg = self.get_settings();
        let accs: Vec<(String, String, String)> = cfg
            .pointer("/pngstore/accounts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter().filter_map(|o| {
                    let name = o.get("name").and_then(Value::as_str)?;
                    let label = o.get("label").and_then(Value::as_str).unwrap_or(name);
                    let path = o.get("path").and_then(Value::as_str)?;
                    Some((name.to_string(), label.to_string(), path.to_string()))
                }).collect()
            })
            .unwrap_or_default();
        *self.inner.pngstore_accounts.lock().unwrap() = Some(accs.clone());
        accs
    }

    fn pngstore_remote(&self, location: &str) -> SResult<PngStoreRemote> {
        let name = location.strip_prefix(totality_pngstore::PREFIX)
            .ok_or_else(|| ServiceError::new("Apfs", format!("bad pngstore location: {location}")))?;
        let accounts = self.pngstore_accounts_list();
        let (_, _, path) = accounts.iter().find(|(n, _, _)| n == name)
            .ok_or_else(|| ServiceError::new("Apfs", format!("pngstore account not found: {name}")))?;
        Ok(PngStoreRemote::new(PathBuf::from(path)))
    }

    fn pngstore_list(&self, location: &str, path: &str) -> SResult<Vec<ListedEntry>> {
        let rel = clean_rel(path)?;
        let cache_key = format!("{location}\0{rel}");
        if let Some((age, v)) = self.inner.pngstore_ls.lock().unwrap().get(&cache_key).map(|(at, v)| (at.elapsed().as_secs(), v.clone())) {
            if age < 30 {
                return Ok(v);
            }
        }
        let name = location.strip_prefix(totality_pngstore::PREFIX)
            .ok_or_else(|| ServiceError::new("Apfs", format!("bad pngstore location: {location}")))?;
        let accounts = self.pngstore_accounts_list();
        let (_, _, store_path) = accounts.iter().find(|(n, _, _)| n == name)
            .ok_or_else(|| ServiceError::new("Apfs", format!("pngstore account not found: {name}")))?;
        let entries: Vec<ListedEntry> = totality_pngstore::listdir(Path::new(store_path), &rel)?
            .into_iter()
            .map(|e| ListedEntry { is_dir: e.is_dir(), name: e.name, size: e.size, mtime: e.mtime })
            .collect();
        let mut g = self.inner.pngstore_ls.lock().unwrap();
        if g.len() > 400 {
            g.clear();
        }
        g.insert(cache_key, (Instant::now(), entries.clone()));
        Ok(entries)
    }

    pub fn pngstore_refresh(&self, location: &str) {
        let prefix = format!("{location}\0");
        self.inner.pngstore_ls.lock().unwrap().retain(|k, _| !k.starts_with(&prefix));
    }

    fn pngstore_changed(&self) {
        *self.inner.pngstore_accounts.lock().unwrap() = None;
        self.inner.pngstore_ls.lock().unwrap().clear();
        self.emit("locations:changed", json!({"reason": "pngstore"}));
    }

    /// Return pngstore accounts as JSON for the UI.
    pub fn pngstore_accounts_json(&self) -> SResult<Value> {
        let accs = self.pngstore_accounts_list();
        let cfg = self.get_settings();
        let arr: Vec<Value> = accs.iter().map(|(name, label, path)| {
            let provider = cfg.pointer(&format!("/pngstore/accounts"))
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find(|o| o.get("name").and_then(Value::as_str) == Some(name)))
                .and_then(|o| o.get("provider_kind"))
                .and_then(Value::as_str)
                .unwrap_or("local");
            json!({"name": name, "label": label, "path": path, "provider": provider})
        }).collect();
        Ok(Value::Array(arr))
    }

    /// Add or replace a pngstore account.
    pub fn pngstore_add(&self, name: &str, label: &str, path: &str, provider_kind: &str) -> SResult<()> {
        let name = name.trim();
        if name.is_empty() { return Err(ServiceError::new("Apfs", "name is required")); }
        let mut cfg = self.get_settings();
        if !cfg.is_object() { cfg = json!({}); }
        if !cfg["pngstore"].is_object() { cfg["pngstore"] = json!({}); }
        if !cfg["pngstore"]["accounts"].is_array() { cfg["pngstore"]["accounts"] = json!([]); }
        let accs = cfg["pngstore"]["accounts"].as_array_mut().unwrap();
        // remove existing with same name
        accs.retain(|o| o.get("name").and_then(Value::as_str) != Some(name));
        accs.push(json!({"name": name, "label": label, "path": path, "provider_kind": provider_kind}));
        self.set_settings(cfg)?;
        self.pngstore_changed();
        Ok(())
    }

    /// Remove a pngstore account by name.
    pub fn pngstore_remove(&self, name: &str) -> SResult<()> {
        let mut cfg = self.get_settings();
        if let Some(accs) = cfg.pointer_mut("/pngstore/accounts").and_then(Value::as_array_mut) {
            accs.retain(|o| o.get("name").and_then(Value::as_str) != Some(name));
        }
        self.set_settings(cfg)?;
        self.pngstore_changed();
        Ok(())
    }

    /// Rename (relabel) a pngstore account.
    pub fn pngstore_set_label(&self, name: &str, label: &str) -> SResult<()> {
        let mut cfg = self.get_settings();
        if let Some(accs) = cfg.pointer_mut("/pngstore/accounts").and_then(Value::as_array_mut) {
            if let Some(o) = accs.iter_mut().find(|o| o.get("name").and_then(Value::as_str) == Some(name)) {
                if let Some(obj) = o.as_object_mut() { obj.insert("label".into(), json!(label)); }
            }
        }
        self.set_settings(cfg)?;
        self.pngstore_changed();
        Ok(())
    }

    // -- swarm ---------------------------------------------------------------------------------------

    fn swarm_accounts_list(&self) -> Vec<(String, String, String)> {
        if let Some(v) = self.inner.swarm_accounts.lock().unwrap().clone() {
            return v;
        }
        let cfg = self.get_settings();
        let accs: Vec<(String, String, String)> = cfg
            .pointer("/swarm/accounts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter().filter_map(|o| {
                    let name = o.get("name").and_then(Value::as_str)?;
                    let label = o.get("label").and_then(Value::as_str).unwrap_or(name);
                    let db_path = o.get("db_path").and_then(Value::as_str).unwrap_or("swarm/default.db");
                    Some((name.to_string(), label.to_string(), db_path.to_string()))
                }).collect()
            })
            .unwrap_or_default();
        *self.inner.swarm_accounts.lock().unwrap() = Some(accs.clone());
        accs
    }

    fn swarm_remote(&self, location: &str) -> SResult<SwarmRemote> {
        let name = location.strip_prefix(totality_swarm::PREFIX)
            .ok_or_else(|| ServiceError::new("Apfs", format!("bad swarm location: {location}")))?;
        let accounts = self.swarm_accounts_list();
        let acc_obj = {
            let cfg = self.get_settings();
            cfg.pointer("/swarm/accounts")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find(|o| o.get("name").and_then(Value::as_str) == Some(name)).cloned())
        };
        let _ = accounts.iter().find(|(n, _, _)| n == name)
            .ok_or_else(|| ServiceError::new("Apfs", format!("swarm account not found: {name}")))?;
        let cfg = swarm_config(name, acc_obj.as_ref().unwrap_or(&Value::Null));
        Ok(totality_swarm::build_remote(&cfg, &self.inner.dir)?)
    }

    fn swarm_list(&self, location: &str, path: &str) -> SResult<Vec<ListedEntry>> {
        let rel = clean_rel(path)?;
        let mut remote = self.swarm_remote(location)?;
        let tree = remote.tree(&rel).map_err(ServiceError::from)?;
        let prefix = if rel.is_empty() { String::new() } else { format!("{rel}/") };
        let mut seen_dirs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut entries: Vec<ListedEntry> = Vec::new();
        for e in tree.values() {
            let rest = if prefix.is_empty() {
                e.name.as_str()
            } else {
                match e.name.strip_prefix(&prefix) {
                    Some(r) => r,
                    None => continue,
                }
            };
            match rest.split_once('/') {
                Some((dir, _)) => {
                    if seen_dirs.insert(dir.to_string()) {
                        entries.push(ListedEntry { name: dir.to_string(), is_dir: true, size: 0, mtime: 0 });
                    }
                }
                None => entries.push(ListedEntry { name: rest.to_string(), is_dir: e.is_dir(), size: e.size, mtime: e.mtime }),
            }
        }
        Ok(entries)
    }

    fn swarm_refresh(&self, _location: &str) {
        // SwarmRemote reads directly from SQLite — no listing cache to invalidate
    }

    fn swarm_changed(&self) {
        *self.inner.swarm_accounts.lock().unwrap() = None;
        self.emit("locations:changed", json!({"reason": "swarm"}));
    }

    /// Return swarm accounts as JSON for the UI.
    pub fn swarm_accounts_json(&self) -> SResult<Value> {
        let accs = self.swarm_accounts_list();
        let saved = self.get_settings();
        let arr: Vec<Value> = accs.iter().map(|(name, label, _db)| {
            let account = saved.pointer("/swarm/accounts").and_then(Value::as_array)
                .and_then(|a| a.iter().find(|o| o.get("name").and_then(Value::as_str) == Some(name)));
            let cfg = swarm_config(name, account.unwrap_or(&Value::Null));
            let services: Vec<&str> = [(!cfg.telegram_tokens.is_empty(), "Telegram"), (!cfg.discord_tokens.is_empty(), "Discord"),
                (!cfg.github_tokens.is_empty(), "GitHub"), (!cfg.archive_access.is_empty(), "Archive.org")]
                .into_iter().filter(|(on, _)| *on).map(|(_, n)| n).collect();
            json!({"name": name, "label": label, "services": services})
        }).collect();
        Ok(Value::Array(arr))
    }

    /// Add or replace a swarm account. `services` holds `telegram`, `discord`, `github` and `archive`
    /// objects, each optional, and `passphrase`.
    pub fn swarm_add(&self, name: &str, label: &str, services: &Value) -> SResult<()> {
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(ServiceError::new("Apfs", "The name must be letters, numbers, hyphens and underscores."));
        }
        let (providers, passphrase) = swarm_services(services).map_err(|m| ServiceError::new("Apfs", m))?;
        let mut cfg = self.get_settings();
        if !cfg.is_object() { cfg = json!({}); }
        if !cfg["swarm"].is_object() { cfg["swarm"] = json!({}); }
        if !cfg["swarm"]["accounts"].is_array() { cfg["swarm"]["accounts"] = json!([]); }
        let db_path = format!("swarm/{name}.db");
        std::fs::create_dir_all(self.inner.dir.join("swarm"))?;
        let accs = cfg["swarm"]["accounts"].as_array_mut().unwrap();
        accs.retain(|o| o.get("name").and_then(Value::as_str) != Some(name));
        accs.push(json!({"name": name, "label": label, "db_path": db_path, "providers": providers, "passphrase": passphrase}));
        self.set_settings(cfg)?;
        self.swarm_changed();
        Ok(())
    }

    /// Takes over the newer entries of the file list that is pinned on the services.
    pub fn swarm_fetch_list(&self, name: &str) -> SResult<String> {
        let remote = self.swarm_remote(&format!("{}{name}", totality_swarm::PREFIX))?;
        let changed = remote.orchestrator.fetch_list()?;
        self.swarm_changed();
        Ok(format!("{changed} entries updated from the services."))
    }

    /// Checks every stored piece and makes lost copies again.
    pub fn swarm_repair(&self, name: &str) -> SResult<String> {
        let remote = self.swarm_remote(&format!("{}{name}", totality_swarm::PREFIX))?;
        let r = remote.orchestrator.repair("", &NoProgress, &CancelToken::new())?;
        if r.lost > 0 || r.restored > 0 {
            remote.orchestrator.publish_list()?;
        }
        self.swarm_changed();
        let mut out = format!("{} files checked. {} copies were lost, {} made again.", r.files, r.lost, r.restored);
        if r.gone > 0 {
            out.push_str(&format!(" {} pieces are on no service any more.", r.gone));
        }
        if let Some(first) = r.problems.first() {
            out.push_str(&format!(" {} problems, the first: {first}", r.problems.len()));
        }
        Ok(out)
    }

    /// Lists the files fileswarm stored, from its `store.db`.
    pub fn swarm_import(&self, name: &str, store: &str) -> SResult<String> {
        let remote = self.swarm_remote(&format!("{}{name}", totality_swarm::PREFIX))?;
        let r = remote.orchestrator.import_fileswarm(Path::new(store.trim().trim_matches('"')))?;
        if r.added > 0 {
            remote.orchestrator.publish_list()?;
        }
        self.swarm_changed();
        Ok(format!("{} files added, {} already listed, {} skipped (not on Telegram or Discord).", r.added, r.known, r.skipped))
    }

    /// Remove a swarm account by name.
    pub fn swarm_remove(&self, name: &str) -> SResult<()> {
        let mut cfg = self.get_settings();
        if let Some(accs) = cfg.pointer_mut("/swarm/accounts").and_then(Value::as_array_mut) {
            accs.retain(|o| o.get("name").and_then(Value::as_str) != Some(name));
        }
        self.set_settings(cfg)?;
        self.swarm_changed();
        Ok(())
    }

    /// Rename (relabel) a swarm account.
    pub fn swarm_set_label(&self, name: &str, label: &str) -> SResult<()> {
        let mut cfg = self.get_settings();
        if let Some(accs) = cfg.pointer_mut("/swarm/accounts").and_then(Value::as_array_mut) {
            if let Some(o) = accs.iter_mut().find(|o| o.get("name").and_then(Value::as_str) == Some(name)) {
                if let Some(obj) = o.as_object_mut() { obj.insert("label".into(), json!(label)); }
            }
        }
        self.set_settings(cfg)?;
        self.swarm_changed();
        Ok(())
    }

    /// The running background rclone, started on first use. None when it cannot start (browsing then runs
    /// rclone per folder, which is slower but works).
    fn cloud_daemon(&self, rc: &totality_cloud::Rclone) -> Option<Arc<totality_cloud::Daemon>> {
        if self.inner.cloud_daemon_failed.load(Ordering::SeqCst) {
            return None;
        }
        let mut g = self.inner.cloud_daemon.lock().unwrap();
        if let Some(d) = g.as_ref().filter(|d| d.alive()) {
            return Some(d.clone());
        }
        *g = None;
        match totality_cloud::Daemon::start(rc, &self.inner.dir.join("cloud").join("rcd.pid")) {
            Ok(d) => {
                let d = Arc::new(d);
                *g = Some(d.clone());
                self.dlog("cloud: background rclone started");
                Some(d)
            }
            Err(e) => {
                self.inner.cloud_daemon_failed.store(true, Ordering::SeqCst);
                self.dlog(&format!("cloud: background rclone failed ({e}); using one process per request"));
                None
            }
        }
    }

    fn cloud_remote(&self, location: &str) -> SResult<totality_cloud::CloudRemote> {
        let rc = self.rclone()?;
        let d = self.cloud_daemon(&rc);
        Ok(totality_cloud::CloudRemote::new(rc.with_daemon(d), location))
    }

    /// Forget the cached listings of one account (after a change, or when the user refreshes).
    pub fn cloud_refresh(&self, location: &str) {
        let prefix = format!("{location}\0");
        self.inner.cloud_ls.lock().unwrap().retain(|k, _| !k.starts_with(&prefix));
    }

    /// A folder of a cloud account. Read in the last half minute: from memory. Read within the last hour: the old
    /// listing is returned at once and re-read in the background (the UI is told if it changed). Otherwise read now.
    fn cloud_list(&self, location: &str, path: &str) -> SResult<Vec<ListedEntry>> {
        let path = clean_rel(path)?;
        let key = format!("{location}\0{path}");
        let hit = self.inner.cloud_ls.lock().unwrap().get(&key).map(|(at, v)| (at.elapsed().as_secs(), v.clone()));
        match hit {
            Some((age, v)) if age < 30 => return Ok(v),
            Some((age, v)) if age < 3600 => {
                if self.inner.cloud_ls_busy.lock().unwrap().insert(key.clone()) {
                    let (svc, loc, p, old) = (self.clone(), location.to_string(), path.clone(), v.clone());
                    std::thread::spawn(move || {
                        if let Ok(fresh) = svc.cloud_list_now(&loc, &p) {
                            let same = |a: &[ListedEntry], b: &[ListedEntry]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.name == y.name && x.size == y.size && x.mtime == y.mtime && x.is_dir == y.is_dir);
                            if !same(&fresh, &old) {
                                svc.emit("cloud:listing", json!({"location": loc, "path": p}));
                            }
                        }
                        svc.inner.cloud_ls_busy.lock().unwrap().remove(&key);
                    });
                }
                return Ok(v);
            }
            _ => {}
        }
        self.cloud_list_now(location, &path)
    }

    /// Reads a folder from the account and remembers it.
    fn cloud_list_now(&self, location: &str, path: &str) -> SResult<Vec<ListedEntry>> {
        let key = format!("{location}\0{path}");
        let v: Vec<ListedEntry> = self.cloud_remote(location)?.list(path)?.into_iter().map(|e| ListedEntry { name: e.name, is_dir: e.is_dir, size: e.size, mtime: e.mtime }).collect();
        let mut g = self.inner.cloud_ls.lock().unwrap();
        if g.len() > 400 {
            g.clear();
        }
        g.insert(key, (Instant::now(), v.clone()));
        Ok(v)
    }

    /// Folders pinned to Totality's sidebar (`sidebar.pins` in settings.json): `{location, path: [..], label, kind: "pin"}`,
    /// in the order they were added.
    pub fn pins(&self) -> Vec<Value> {
        let st = self.get_settings();
        let list = st.pointer("/sidebar/pins").and_then(Value::as_array).cloned().unwrap_or_default();
        list.iter()
            .filter_map(|p| {
                let location = p.get("location")?.as_str()?;
                let path = p.get("path")?.as_str().unwrap_or("");
                let parts: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
                let label = parts.last().map(|s| s.to_string()).unwrap_or_else(|| index_root(location).to_string());
                Some(json!({"label": label, "location": location, "path": parts, "kind": "pin", "icon": null}))
            })
            .collect()
    }

    /// Pin a folder to the sidebar. False when it is pinned already. A folder on this PC must exist.
    pub fn add_pin(&self, location: &str, path: &str) -> SResult<bool> {
        let rel = clean_rel(path)?;
        if let Loc::Pc(d) = parse_loc(location)? {
            if !Self::pc_path(&d, &rel)?.is_dir() {
                return Err(ServiceError::new("NotFound", "that folder is no longer there"));
            }
        }
        let mut st = self.get_settings();
        if !st.is_object() {
            st = json!({});
        }
        if !st["sidebar"].is_object() {
            st["sidebar"] = json!({});
        }
        if !st["sidebar"]["pins"].is_array() {
            st["sidebar"]["pins"] = json!([]);
        }
        let same = |p: &Value| p["location"].as_str() == Some(location) && p["path"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(&rel));
        let pins = st["sidebar"]["pins"].as_array_mut().unwrap();
        if pins.iter().any(same) {
            return Ok(false);
        }
        pins.push(json!({"location": location, "path": rel}));
        self.write_settings(&st)?;
        self.emit("sidebar:changed", json!({}));
        Ok(true)
    }

    /// Take a folder off the sidebar (nothing happens to the folder itself).
    pub fn remove_pin(&self, location: &str, path: &str) -> SResult<()> {
        let rel = clean_rel(path)?;
        let mut st = self.get_settings();
        if let Some(pins) = st.pointer_mut("/sidebar/pins").and_then(Value::as_array_mut) {
            pins.retain(|p| !(p["location"].as_str() == Some(location) && p["path"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(&rel))));
            self.write_settings(&st)?;
            self.emit("sidebar:changed", json!({}));
        }
        Ok(())
    }

    /// Show what a shortcut on this PC points to, in Explorer with it selected (Explorer's "Open file location").
    pub fn show_shortcut_target(&self, location: &str, path: &str, name: &str) -> SResult<()> {
        if !name.to_ascii_lowercase().ends_with(".lnk") {
            return Err(ServiceError::new("Unsupported", "only shortcuts (.lnk) have a target"));
        }
        let lnk = Self::pc_item(location, path, name)?;
        let target = totality_win::actions::shortcut_target(&lnk).ok_or_else(|| ServiceError::new("NotFound", "this shortcut does not point to a file"))?;
        if !target.exists() {
            return Err(ServiceError::new("NotFound", format!("its target is no longer there: {}", target.display())));
        }
        #[cfg(windows)]
        {
            totality_win::actions::show_in_explorer(&target, true).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Standard user folders and cloud sync folders (MEGA, OneDrive...), as a drive location plus folder path, then
    /// the folders pinned in Totality.
    pub fn quick_access(&self) -> Vec<Value> {
        let mut out = self.quick_access_windows();
        out.extend(self.pins());
        out
    }

    fn quick_access_windows(&self) -> Vec<Value> {
        #[cfg(windows)]
        {
            totality_win::places::quick_access()
                .into_iter()
                .filter_map(|p| {
                    let s = p.path.to_string_lossy().into_owned();
                    let (drive, rest) = (s.get(..2)?, s.get(3..).unwrap_or(""));
                    if !drive.ends_with(':') || s.as_bytes().get(2) != Some(&b'\\') {
                        return None; // a network path has no drive letter to browse through
                    }
                    let path: Vec<&str> = rest.split('\\').filter(|c| !c.is_empty()).collect();
                    let icon = p.icon.as_ref().filter(|ic| ic.w <= 128 && ic.h <= 128).map(|ic| json!({"w": ic.w, "h": ic.h, "rgba": b64(&ic.data)}));
                    Some(json!({"label": p.label, "location": format!("pc:{}", drive.to_uppercase()), "path": path, "kind": p.kind, "icon": icon}))
                })
                .collect()
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    }

    fn apfs_location(&self, id: String, label: String, needs_admin: bool) -> Location {
        let vol = self.inner.vols.lock().unwrap().get(&id).cloned();
        let (mut free, mut total, mut writable) = (None, None, false);
        let connected = vol.is_some();
        if let Some(v) = vol {
            if let Ok(mut v) = v.try_lock() {
                let (f, t) = v.free_total();
                free = Some(f);
                total = Some(t);
                writable = v.writable();
            } else {
                writable = true; // busy with a transfer: certainly connected
            }
        }
        Location { id, label, kind: "apfs".into(), free, total, connected, writable, needs_admin, provider: None }
    }

    /// Register a disk image file as a location (remembered between runs, like a plugged-in disk).
    pub fn open_image(&self, path: &str) -> SResult<String> {
        let mut imgs = self.inner.images.lock().unwrap();
        if !imgs.iter().any(|p| p == path) {
            imgs.push(path.to_string());
            self.save_images(&imgs);
        }
        Ok(format!("img:{path}"))
    }

    /// Take an image out of the list of disks (the file itself is not touched).
    pub fn forget_image(&self, path: &str) -> SResult<()> {
        self.disconnect(&format!("img:{path}"))?;
        let mut imgs = self.inner.images.lock().unwrap();
        imgs.retain(|p| p != path);
        self.save_images(&imgs);
        Ok(())
    }

    fn save_images(&self, imgs: &[String]) {
        if let Ok(j) = serde_json::to_vec(imgs) {
            let _ = std::fs::write(self.inner.dir.join("images.json"), j);
        }
    }

    /// Open (or re-open with different write permission) an APFS location. Returns a human message
    /// (e.g. "rolled back an interrupted write").
    pub fn connect(&self, id: &str, writable: bool) -> SResult<String> {
        self.disconnect(id)?;
        let trash = self.trash_dir();
        let (vol, restored): (VolLock, usize) = match parse_loc(id)? {
            Loc::Pc(_) | Loc::Cloud | Loc::PngStore | Loc::Swarm => return Err(ServiceError::new("Apfs", "This location needs no connection")),
            Loc::Vera => return Err(ServiceError::new("NeedsPassword", "This vault needs its password to open.")),
            Loc::Image(p) => {
                let dev = FileDevice::open(&p, writable)?;
                VolLock::apfs(dev, format!("{p}.undo"), writable, trash, false)?
            }
            #[cfg(windows)]
            Loc::Disk(d, p) => {
                let dev = totality_win::RawDevice::open(d, p, writable)?;
                let _ = std::fs::create_dir_all(totality_win::app_dir());
                VolLock::apfs(dev, totality_win::disk_journal(d), writable, trash, false)?
            }
            #[cfg(not(windows))]
            Loc::Disk(..) => return Err(ServiceError::new("Apfs", "disk access is Windows-only")),
        };
        self.inner.vols.lock().unwrap().insert(id.to_string(), Arc::new(vol));
        self.start_index(id, false);
        Ok(if restored > 0 { format!("Rolled back an interrupted write ({restored} blocks restored).") } else { String::new() })
    }

    fn save_veras(&self, v: &[String]) {
        if let Ok(j) = serde_json::to_vec(v) {
            let _ = std::fs::write(self.inner.dir.join("veras.json"), j);
        }
    }

    /// Add a vault to the list of disks (the path is remembered, the password never is).
    pub fn vera_add(&self, path: &str) -> SResult<String> {
        let mut v = self.inner.veras.lock().unwrap();
        if !v.iter().any(|p| p == path) {
            v.push(path.to_string());
            self.save_veras(&v);
        }
        Ok(format!("vera:{path}"))
    }

    pub fn vera_forget(&self, path: &str) -> SResult<()> {
        self.disconnect(&format!("vera:{path}"))?;
        let mut v = self.inner.veras.lock().unwrap();
        v.retain(|p| p != path);
        self.save_veras(&v);
        Ok(())
    }

    /// Unlock a vault and open what is inside: APFS like a Mac disk, FAT / exFAT / NTFS as a plain filesystem.
    /// `keyfiles` are paths on this PC. Returns what was found ("APFS", "FAT32"...).
    pub fn vera_open(&self, path: &str, password: &str, pim: u32, keyfiles: &[String], writable: bool, protect: Option<(String, u32)>, truecrypt: bool) -> SResult<String> {
        let id = format!("vera:{path}");
        self.disconnect(&id)?;
        let mut creds = totality_vera::Credentials::new(password);
        creds.pim = pim;
        creds.truecrypt = truecrypt;
        for k in keyfiles {
            creds.keyfiles.push(std::fs::read(k).map_err(|e| ServiceError::new("Io", format!("cannot read keyfile {k}: {e}")))?);
        }
        let unlock_err = |e: totality_vera::Error| match e {
            totality_vera::Error::Unlock => ServiceError::new("BadPassword", e.to_string()),
            e => ServiceError::new("Io", e.to_string()),
        };
        let mut vol = match protect.filter(|_| writable) {
            // the outer volume is open for writing while the hidden one (its password) is fenced off from it
            Some((hp, hpim)) => {
                let mut hidden = totality_vera::Credentials::new(&hp);
                hidden.pim = hpim;
                hidden.truecrypt = truecrypt;
                totality_vera::Volume::open_protecting(Path::new(path), &creds, &hidden).map_err(unlock_err)?
            }
            None => {
                let io = totality_vera::FileIo::open(path, writable).map_err(|e| ServiceError::new("Io", format!("cannot open {path}: {e}")))?;
                totality_vera::Volume::open(Box::new(io), &creds).map_err(unlock_err)?
            }
        };
        drop(creds);
        let mut first = [0u8; 512];
        vol.read(0, &mut first).map_err(|e| ServiceError::new("Io", e.to_string()))?;
        let ident = {
            use sha2::Digest;
            format!("vera-{}", &common::hex(&sha2::Sha256::digest(path.as_bytes()))[..16])
        };
        let (inner, what): (VolLock, String) = if &first[32..36] == b"NXSB" {
            let dev = VeraDev { vol, bs: 4096 };
            let journal = self.inner.dir.join("vera").join(format!("{ident}.undo"));
            let _ = std::fs::create_dir_all(self.inner.dir.join("vera"));
            let (v, _) = VolLock::apfs(dev, journal, writable, self.trash_dir(), true)?;
            (v, "APFS".into())
        } else {
            let fs = totality_fs::open(Box::new(totality_vera::VolStream::new(vol)), writable).map_err(|e| ServiceError::new("Unsupported", format!("The volume unlocked, but {e}")))?;
            let kind = fs.kind().to_string();
            let writable = writable && fs.writable();
            (VolLock::new(Box::new(fsvol::FsVol::new(fs, writable, ident))), kind)
        };
        self.vera_add(path)?;
        self.inner.vols.lock().unwrap().insert(id.clone(), Arc::new(inner));
        self.start_index(&id, false);
        self.emit("locations:changed", json!({"reason": "vera"}));
        Ok(what)
    }

    pub fn disconnect(&self, id: &str) -> SResult<()> {
        if let Some(slot) = self.inner.indexes.lock().unwrap().remove(id) {
            slot.cancel.cancel();
            self.emit("index:update", json!(IndexStatus { location: id.into(), state: "off".into(), ..Default::default() }));
        }
        let v = self.inner.vols.lock().unwrap().remove(id);
        drop(v); // drops the device and releases the volume lock once no job holds it
        Ok(())
    }

    fn vol(&self, id: &str) -> SResult<SharedVol> {
        self.inner
            .vols
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| ServiceError::new("NotConnected", "This disk is not connected yet."))
    }

    // -- browsing ------------------------------------------------------------------------------------
    fn pc_path(drive: &str, rel: &str) -> SResult<PathBuf> {
        let rel = clean_rel(rel)?;
        let mut p = PathBuf::from(format!("{drive}\\"));
        for c in rel.split('/').filter(|c| !c.is_empty()) {
            p.push(c);
        }
        Ok(p)
    }

    /// One level of a folder, folders first.
    pub fn list_dir(&self, location: &str, path: &str) -> SResult<Vec<ListedEntry>> {
        let mut out: Vec<ListedEntry> = match parse_loc(location)? {
            Loc::Pc(drive) => {
                let dir = Self::pc_path(&drive, path)?;
                let mut v = Vec::new();
                for e in std::fs::read_dir(&dir)? {
                    let Ok(e) = e else { continue };
                    let Ok(md) = e.metadata() else { continue }; // system files we may not stat
                    let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
                    v.push(ListedEntry { name: e.file_name().to_string_lossy().into_owned(), is_dir: md.is_dir(), size: if md.is_dir() { 0 } else { md.len() }, mtime });
                }
                v
            }
            Loc::Cloud => self.cloud_list(location, path)?,
            Loc::PngStore => self.pngstore_list(location, path)?,
            Loc::Swarm => self.swarm_list(location, path)?,
            _ => {
                let vol = self.vol(location)?;
                vol.peek(|v| v.peek_list(path))?.into_iter().map(|e| ListedEntry { is_dir: e.is_dir(), name: e.name, size: e.size, mtime: e.mtime }).collect()
            }
        };
        out.sort_by_key(|e| (!e.is_dir, e.name.to_lowercase()));
        Ok(out)
    }

    /// Follow the folder on screen: `dir:changed` is emitted (at most about once a second) while its items change.
    /// Replaces the previous watch. `seq` grows with every request, so one that arrives late is ignored. Only PC
    /// folders can be watched; for anything else the previous watch just ends.
    pub fn watch_dir(&self, location: &str, path: &str, seq: u64) {
        #[cfg(windows)]
        {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let watcher = match parse_loc(location) {
                Ok(Loc::Pc(drive)) => Self::pc_path(&drive, path).ok().and_then(|dir| {
                    let tx = Mutex::new(tx);
                    totality_win::watch::watch_flat(&dir, Box::new(move |_| {
                        let _ = tx.lock().unwrap().send(());
                    }))
                    .ok()
                }),
                _ => None,
            };
            let old = {
                let mut cur = self.inner.view_watch.lock().unwrap();
                if seq <= cur.0 {
                    return;
                }
                if watcher.is_some() {
                    let (svc, ev) = (self.clone(), json!({"location": location, "path": path}));
                    // ends when the watcher (the only sender) is dropped
                    std::thread::spawn(move || {
                        while rx.recv().is_ok() {
                            std::thread::sleep(std::time::Duration::from_millis(300));
                            while rx.try_recv().is_ok() {}
                            svc.emit("dir:changed", ev.clone());
                            std::thread::sleep(std::time::Duration::from_millis(700));
                        }
                    });
                }
                std::mem::replace(&mut *cur, (seq, watcher))
            };
            drop(old); // joins its thread: outside the lock
        }
        #[cfg(not(windows))]
        let _ = (location, path, seq);
    }

    /// [`list_dir`](Self::list_dir) of the volume as it is once running writes are done, for decisions about
    /// overwriting. (`list_dir` itself answers during a copy, possibly with the state from before it.)
    fn list_settled(&self, location: &str, path: &str) -> SResult<Vec<ListedEntry>> {
        if matches!(parse_loc(location)?, Loc::Disk(..) | Loc::Image(_) | Loc::Vera) {
            let vol = self.vol(location)?;
            let _reading = vol.read_turn();
            let entries = vol.lock().unwrap().listdir(path)?;
            return Ok(entries.into_iter().map(|e| ListedEntry { is_dir: e.is_dir(), name: e.name, size: e.size, mtime: e.mtime }).collect());
        }
        self.list_dir(location, path)
    }

    /// A whole file for thumbnails / previews; refuses files larger than `max` bytes.
    pub fn read_bytes(&self, location: &str, path: &str, max: u64) -> SResult<Vec<u8>> {
        match parse_loc(location)? {
            Loc::Pc(drive) => {
                let p = Self::pc_path(&drive, path)?;
                if std::fs::metadata(&p)?.len() > max {
                    return Err(ServiceError::new("Unsupported", "file is too large for a preview"));
                }
                Ok(std::fs::read(p)?)
            }
            Loc::Cloud => {
                let rel = clean_rel(path)?;
                let (dir, name) = rel.rsplit_once('/').unwrap_or(("", &rel));
                // the folder listing (usually cached) tells the size, so a big file is refused before any download
                let size = self.cloud_list(location, dir)?.into_iter().find(|e| !e.is_dir && common::key(&e.name) == common::key(name)).map(|e| e.size);
                match size {
                    None => Err(ServiceError::new("Io", "file not found")),
                    Some(n) if n > max => Err(ServiceError::new("Unsupported", "file is too large for a preview")),
                    Some(_) => Ok(self.cloud_remote(location)?.read(&rel, max)?),
                }
            }
            Loc::PngStore => {
                let rel = clean_rel(path)?;
                Ok(self.pngstore_remote(location)?.read_file(&rel, max)?)
            }
            Loc::Swarm => {
                let rel = clean_rel(path)?;
                let mut remote = self.swarm_remote(location)?;
                let tree = remote.tree("").map_err(ServiceError::from)?;
                let size = tree.values().find(|e| !e.is_dir() && e.name == rel).map(|e| e.size);
                match size {
                    None => Err(ServiceError::new("Io", "file not found")),
                    Some(n) if n > max => Err(ServiceError::new("Unsupported", "file is too large for a preview")),
                    Some(_) => {
                        let manifest = remote.tree("").map_err(ServiceError::from)?;
                        let _ = manifest;
                        // download via orchestrator to a temp file, then read it
                        let tmp = std::env::temp_dir().join(format!("totality-swarm-{}", self.inner.next_job.fetch_add(1, Ordering::SeqCst)));
                        let cancel = CancelToken::new();
                        self.swarm_remote(location)?.pull(&[rel.clone()], &tmp, "", &BTreeMap::new(), &NoProgress, &cancel)?;
                        let data = std::fs::read(tmp.join(&rel))?;
                        Ok(data)
                    }
                }
            }
            _ => {
                let rel = clean_rel(path)?;
                Ok(self.vol(location)?.peek(|v| v.peek_read(&rel, max))?)
            }
        }
    }

    /// Explorer's own thumbnail (HEIC, PDF, video, Office...) as `[w u32 LE][h u32 LE][RGBA]`. PC files are
    /// asked in place; a file on a Mac disk is copied to a temp file first, because the shell needs a real path.
    pub fn shell_thumb(&self, location: &str, path: &str, max: u64) -> SResult<Vec<u8>> {
        #[cfg(windows)]
        {
            let img = match parse_loc(location)? {
                Loc::Pc(d) => totality_win::shell::shell_thumbnail(&Self::pc_path(&d, path)?, 256),
                _ => {
                    let bytes = self.read_bytes(location, path, max)?;
                    let dir = std::env::temp_dir().join(format!("totality-thumb-{}", std::process::id()));
                    std::fs::create_dir_all(&dir)?;
                    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
                    let tmp = dir.join(format!("{}.{ext}", self.inner.next_job.fetch_add(1, Ordering::SeqCst)));
                    std::fs::write(&tmp, bytes)?;
                    let r = totality_win::shell::shell_thumbnail(&tmp, 256);
                    let _ = std::fs::remove_file(&tmp);
                    r
                }
            };
            img.map(pack_rgba).ok_or_else(|| ServiceError::new("Unsupported", "this file has no thumbnail"))
        }
        #[cfg(not(windows))]
        {
            let _ = (location, path, max);
            Err(ServiceError::new("Unsupported", "shell thumbnails are Windows-only"))
        }
    }

    /// Quick-window launcher: apps, Settings pages, Control Panel items, tools and Totality's own commands that match.
    pub fn launcher_search(&self, query: &str) -> Vec<launcher::Hit> {
        launcher::search(query, &self.get_settings(), 8)
    }

    /// Open a catalog entry (`admin` = "Run as administrator"). Totality's own commands (`totality:...`) are not handled here.
    pub fn launcher_run(&self, id: &str, admin: bool) -> SResult<()> {
        let (target, params) = launcher::resolve(id).ok_or_else(|| ServiceError::new("NotFound", "that item is no longer in the list"))?;
        #[cfg(windows)]
        {
            totality_win::launcher::launch(&target, (!params.is_empty()).then_some(params.as_str()), admin).map_err(|m| ServiceError::new("Io", m))?;
            let mut st = self.get_settings();
            launcher::note_use(&mut st, id);
            let _ = self.set_settings(st);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (target, params, admin);
            Err(ServiceError::new("Unsupported", "launching is Windows-only"))
        }
    }

    /// Run mode: start exactly the text that was typed after `>`, like the Win+R dialog.
    pub fn launcher_run_text(&self, text: &str, admin: bool) -> SResult<()> {
        #[cfg(windows)]
        {
            totality_win::launcher::run_text(text, admin).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = (text, admin);
            Err(ServiceError::new("Unsupported", "running commands is Windows-only"))
        }
    }

    /// The icon Explorer shows for an app (same packing as [`Service::shell_thumb`]); only for apps in the catalog.
    pub fn launcher_icon(&self, id: &str) -> SResult<Vec<u8>> {
        #[cfg(windows)]
        {
            let (target, _) = launcher::resolve(id).ok_or_else(|| ServiceError::new("NotFound", "no such item"))?;
            totality_win::shell::shell_file_icon(std::path::Path::new(&target), 64).map(pack_rgba).ok_or_else(|| ServiceError::new("Unsupported", "no icon"))
        }
        #[cfg(not(windows))]
        {
            let _ = id;
            Err(ServiceError::new("Unsupported", "icons are Windows-only"))
        }
    }

    /// Explorer's file-type icon for an extension, same packing as [`Service::shell_thumb`].
    pub fn file_icon(&self, ext: &str) -> SResult<Vec<u8>> {
        #[cfg(windows)]
        {
            totality_win::shell::shell_icon(ext, 96).map(pack_rgba).ok_or_else(|| ServiceError::new("Unsupported", "no icon"))
        }
        #[cfg(not(windows))]
        {
            let _ = ext;
            Err(ServiceError::new("Unsupported", "file icons are Windows-only"))
        }
    }

    /// Open a file with its default app (or the "Open with" chooser). A file on a Mac disk is first copied to
    /// a read-only temp file; changes made there are not written back.
    pub fn open_item(&self, location: &str, path: &str, name: &str, with: bool) -> SResult<()> {
        #[cfg(windows)]
        {
            let verb = if with { "openas" } else { "open" };
            let (target, _) = self.local_file(location, path, name)?;
            totality_win::shell::execute(verb, &target.to_string_lossy(), None).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = (location, path, name, with);
            Err(ServiceError::new("Unsupported", "opening files is Windows-only"))
        }
    }

    /// The real path of an item on a PC drive, which must exist: the quick window's actions (run as administrator,
    /// Explorer, terminal, clipboard) only make sense for files Windows itself can reach.
    fn pc_item(location: &str, path: &str, name: &str) -> SResult<PathBuf> {
        let Loc::Pc(d) = parse_loc(location)? else {
            return Err(ServiceError::new("Unsupported", "only for files on this PC"));
        };
        let p = Self::pc_path(&d, &join(&clean_rel(path)?, name))?;
        if !p.exists() {
            return Err(ServiceError::new("NotFound", "it is no longer there"));
        }
        Ok(p)
    }

    /// Start a program, script or shortcut on this PC as administrator (Windows asks first).
    pub fn run_item_as_admin(&self, location: &str, path: &str, name: &str) -> SResult<()> {
        #[cfg(windows)]
        {
            use totality_win::actions;
            if !actions::admin_eligible(name) {
                return Err(ServiceError::new("Unsupported", "this kind of file cannot be run as administrator"));
            }
            let (file, params) = actions::admin_command(&Self::pc_item(location, path, name)?);
            totality_win::shell::execute("runas", &file, (!params.is_empty()).then_some(params.as_str())).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = (location, path, name);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Open a file for editing: its type's "edit" action, else Notepad.
    pub fn edit_item(&self, location: &str, path: &str, name: &str) -> SResult<()> {
        #[cfg(windows)]
        {
            let p = Self::pc_item(location, path, name)?.to_string_lossy().into_owned();
            totality_win::shell::execute("edit", &p, None).or_else(|_| totality_win::shell::execute("", "notepad.exe", Some(&format!("\"{p}\"")))).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = (location, path, name);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Show an item in Explorer: with `name`, its folder opens with it selected; without, the folder `path` opens.
    pub fn show_in_explorer(&self, location: &str, path: &str, name: Option<&str>) -> SResult<()> {
        let p = match name {
            Some(n) => Self::pc_item(location, path, n)?,
            None => {
                let (dir, last) = path.rsplit_once('/').unwrap_or(("", path));
                if last.is_empty() {
                    match parse_loc(location)? {
                        Loc::Pc(d) => Self::pc_path(&d, "")?,
                        _ => return Err(ServiceError::new("Unsupported", "only for folders on this PC")),
                    }
                } else {
                    Self::pc_item(location, dir, last)?
                }
            }
        };
        #[cfg(windows)]
        {
            totality_win::actions::show_in_explorer(&p, name.is_some()).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = p;
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Open a terminal in the folder `path`, as administrator if asked: the one the `app.terminal` setting names
    /// (`auto`: Windows Terminal when installed, else PowerShell).
    pub fn open_terminal(&self, location: &str, path: &str, admin: bool) -> SResult<()> {
        let Loc::Pc(d) = parse_loc(location)? else {
            return Err(ServiceError::new("Unsupported", "only for folders on this PC"));
        };
        let dir = Self::pc_path(&d, &clean_rel(path)?)?;
        if !dir.is_dir() {
            return Err(ServiceError::new("NotFound", "that folder is no longer there"));
        }
        #[cfg(windows)]
        {
            use totality_win::actions;
            let choice = self.get_settings().pointer("/app/terminal").and_then(Value::as_str).map_or(actions::Terminal::Auto, actions::Terminal::parse);
            let (file, params) = actions::terminal_command(&dir.to_string_lossy(), choice, actions::has_windows_terminal());
            totality_win::shell::execute(if admin { "runas" } else { "" }, &file, Some(&params)).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = admin;
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Put files of one folder on the Windows clipboard, so Explorer's Paste (or a mail, a chat) copies them.
    pub fn copy_files_to_clipboard(&self, location: &str, path: &str, names: &[String]) -> SResult<()> {
        if names.is_empty() {
            return Err(ServiceError::new("Unsupported", "nothing to copy"));
        }
        let paths = names.iter().map(|n| Self::pc_item(location, path, n)).collect::<SResult<Vec<_>>>()?;
        #[cfg(windows)]
        {
            totality_win::actions::set_clipboard_files(&paths).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = paths;
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// What a launcher entry opens (`ms-settings:network-proxy`, `ncpa.cpl`, with its arguments), for "Copy link".
    pub fn launcher_target(&self, id: &str) -> SResult<String> {
        let (t, p) = launcher::resolve(id).ok_or_else(|| ServiceError::new("NotFound", "that item is no longer in the list"))?;
        Ok(if p.is_empty() { t } else { format!("{t} {p}") })
    }

    /// Show the file of a Start menu app in Explorer ("Open file location").
    pub fn launcher_show_location(&self, id: &str) -> SResult<()> {
        let (target, _) = launcher::resolve(id).ok_or_else(|| ServiceError::new("NotFound", "that item is no longer in the list"))?;
        #[cfg(windows)]
        {
            let file = totality_win::actions::app_file(&target).ok_or_else(|| ServiceError::new("NotFound", "this app has no file to show (a Store app)"))?;
            totality_win::actions::show_in_explorer(&file, true).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = target;
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// A path on this PC for the item: the file itself on a PC drive, else a fresh read-only copy in the temp folder.
    #[cfg(windows)]
    fn local_file(&self, location: &str, path: &str, name: &str) -> SResult<(PathBuf, bool)> {
        if let Loc::Pc(d) = parse_loc(location)? {
            return Ok((Self::pc_path(&d, &join(&clean_rel(path)?, name))?, false));
        }
        let dir = std::env::temp_dir().join("totality-open").join(self.inner.next_job.fetch_add(1, Ordering::SeqCst).to_string());
        std::fs::create_dir_all(&dir)?;
        self.pull_to_pc(location, &clean_rel(path)?, &[(name.to_string(), name.to_string())], &dir, &NoProgress, &CancelToken::new())?;
        let f = dir.join(name);
        if let Ok(md) = std::fs::metadata(&f) {
            let mut perm = md.permissions();
            perm.set_readonly(true);
            let _ = std::fs::set_permissions(&f, perm);
        }
        Ok((f, true))
    }

    /// The apps Windows suggests for this file's type, the default first, with icons; and the default app's name.
    pub fn open_with_apps(&self, name: &str, all: bool) -> SResult<Value> {
        #[cfg(windows)]
        {
            use totality_win::assoc::{self, AppIcon};
            let ext = assoc::ext_of(name);
            let apps: Vec<Value> = assoc::apps_for(&ext, all)
                .into_iter()
                .map(|a| {
                    let icon = match a.icon {
                        Some(AppIcon::Png(d)) if d.len() < 256 << 10 => json!({"png": b64(&d)}),
                        Some(AppIcon::Rgba(ic)) if ic.w <= 256 && ic.h <= 256 => json!({"w": ic.w, "h": ic.h, "rgba": b64(&ic.data)}),
                        _ => Value::Null,
                    };
                    json!({"id": a.id, "name": a.name, "default": a.default, "missing": a.missing, "recommended": a.recommended, "icon": icon})
                })
                .collect();
            Ok(json!({"ext": ext, "apps": apps, "default": assoc::default_app_name(&ext), "protected": totality_win::userchoice::protected(&ext)}))
        }
        #[cfg(not(windows))]
        {
            let _ = (name, all);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Make an app from [`Self::open_with_apps`] (`app` = its id), or a program picked by hand (`program` = path
    /// of an .exe), the default for files of this name's type. Error kind "Protected" when Windows does not let
    /// programs change it (then only Windows' own Open with box can).
    pub fn set_default_app(&self, name: &str, app: Option<&str>, program: Option<&str>) -> SResult<()> {
        #[cfg(windows)]
        {
            use totality_win::{assoc, userchoice};
            let ext = assoc::ext_of(name);
            if ext.is_empty() {
                return Err(ServiceError::new("Unsupported", "Files without an extension have no default app."));
            }
            let progid = match (app, program) {
                (_, Some(exe)) => userchoice::register_program(Path::new(exe)).map_err(|m| ServiceError::new("Io", m))?,
                (Some(id), None) => {
                    let a = assoc::apps_for(&ext, true).into_iter().find(|a| a.id == id).ok_or_else(|| ServiceError::new("Io", "That app is no longer registered for this file type."))?;
                    userchoice::progid_for(&ext, &a.id, &a.name).ok_or_else(|| ServiceError::new("Unsupported", format!("{} cannot be made the default from here.", a.name)))?
                }
                (None, None) => return Err(ServiceError::new("Io", "no app given")),
            };
            match userchoice::set_default(&ext, &progid) {
                Ok(()) => Ok(()),
                Err(Ok(userchoice::Refused)) => Err(ServiceError::new("Protected", format!("Windows does not let other programs change the default app for {ext} files."))),
                Err(Err(m)) => Err(ServiceError::new("Io", m)),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (name, app, program);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Windows Settings, Default apps (the one place Windows lets the default for protected types such as .pdf change).
    pub fn open_default_apps_settings(&self) -> SResult<()> {
        #[cfg(windows)]
        {
            totality_win::shell::execute("open", "ms-settings:defaultapps", None).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Open the item with a program picked by hand (an .exe path).
    pub fn open_with_program(&self, location: &str, path: &str, name: &str, program: &str) -> SResult<()> {
        #[cfg(windows)]
        {
            let (f, _) = self.local_file(location, path, name)?;
            std::process::Command::new(program).arg(&f).spawn().map_err(|e| ServiceError::new("Io", format!("could not start {program}: {e}")))?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (location, path, name, program);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Open the item with one app from [`Self::open_with_apps`].
    pub fn open_with_app(&self, location: &str, path: &str, name: &str, app: &str) -> SResult<()> {
        #[cfg(windows)]
        {
            let (f, _) = self.local_file(location, path, name)?;
            totality_win::assoc::open_with(&f, app).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = (location, path, name, app);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Windows' Open with box over the app window (`owner`). `set_default`: choose the app for this file type
    /// without opening the file (the only way Windows lets a program change the default app). False = cancelled.
    pub fn open_with_dialog(&self, location: &str, path: &str, name: &str, owner: isize, set_default: bool) -> SResult<bool> {
        #[cfg(windows)]
        {
            let (f, _) = self.local_file(location, path, name)?;
            totality_win::assoc::open_with_dialog(&f, owner, set_default).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = (location, path, name, owner, set_default);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Everything the Properties box shows for one item: dates, size on disk, attributes, and for items on this
    /// PC the Details list Explorer shows.
    pub fn item_details(&self, location: &str, path: &str, name: &str) -> SResult<Value> {
        let secs = |t: std::io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
        match parse_loc(location)? {
            Loc::Pc(d) => {
                let p = Self::pc_path(&d, &join(&clean_rel(path)?, name))?;
                let md = std::fs::metadata(&p)?;
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    let a = md.file_attributes();
                    let on_disk = if md.is_dir() { None } else { totality_win::assoc::size_on_disk(&p) };
                    let props: Vec<Value> = totality_win::assoc::details(&p).into_iter().map(|d| json!({"heading": d.heading, "label": d.label, "value": d.value})).collect();
                    Ok(json!({
                        "full": p.to_string_lossy(), "dir": md.is_dir(), "size": md.len(), "on_disk": on_disk,
                        "created": secs(md.created()), "modified": secs(md.modified()), "accessed": secs(md.accessed()),
                        "readonly": a & 0x1 != 0, "hidden": a & 0x2 != 0, "system": a & 0x4 != 0, "archive": a & 0x20 != 0,
                        "compressed": a & 0x800 != 0, "encrypted": a & 0x4000 != 0, "editable": true, "props": props,
                    }))
                }
                #[cfg(not(windows))]
                Ok(json!({"full": p.to_string_lossy(), "dir": md.is_dir(), "size": md.len(), "modified": secs(md.modified()), "editable": false, "props": []}))
            }
            Loc::Cloud | Loc::PngStore | Loc::Swarm => {
                // these only know what their listing says
                let e = self.list_dir(location, path)?.into_iter().find(|e| e.name == name).ok_or_else(|| ServiceError::new("Io", "That item is no longer there."))?;
                Ok(json!({"dir": e.is_dir, "size": e.size, "modified": (e.mtime != 0).then_some(e.mtime), "editable": false, "props": []}))
            }
            _ => {
                // Mac disks and vaults: one lookup for this item (listing its folder costs one read per item in it)
                let vol = self.vol(location)?;
                let full = join(&clean_rel(path)?, name);
                let (_, e) = vol.peek(|v| v.peek_stat(&full))?.ok_or_else(|| ServiceError::new("Io", "That item is no longer there."))?;
                Ok(json!({"dir": e.is_dir(), "size": e.size, "modified": (e.mtime != 0).then_some(e.mtime), "editable": false, "props": []}))
            }
        }
    }

    /// Read-only / Hidden, for items on this PC.
    pub fn set_item_attributes(&self, location: &str, path: &str, name: &str, readonly: bool, hidden: bool) -> SResult<()> {
        let Loc::Pc(d) = parse_loc(location)? else { return Err(ServiceError::new("Unsupported", "Attributes can only be changed for files on this PC.")) };
        let p = Self::pc_path(&d, &join(&clean_rel(path)?, name))?;
        #[cfg(windows)]
        {
            Ok(totality_win::assoc::set_attributes(&p, readonly, hidden)?)
        }
        #[cfg(not(windows))]
        {
            let _ = (p, readonly, hidden);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// MD5, SHA-256 and SHA-512 of a file. Files not on this PC are copied to the temp folder first.
    pub fn item_checksums(&self, location: &str, path: &str, name: &str) -> SResult<Value> {
        use sha2::Digest;
        #[cfg(windows)]
        let (f, temp) = self.local_file(location, path, name)?;
        #[cfg(not(windows))]
        let (f, temp) = match parse_loc(location)? {
            Loc::Pc(d) => (Self::pc_path(&d, &join(&clean_rel(path)?, name))?, false),
            _ => return Err(ServiceError::new("Unsupported", "Windows-only")),
        };
        let r = (|| -> std::io::Result<Value> {
            let mut file = std::fs::File::open(&f)?;
            let (mut m5, mut s256, mut s512) = (md5::Md5::new(), sha2::Sha256::new(), sha2::Sha512::new());
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = std::io::Read::read(&mut file, &mut buf)?;
                if n == 0 {
                    break;
                }
                m5.update(&buf[..n]);
                s256.update(&buf[..n]);
                s512.update(&buf[..n]);
            }
            Ok(json!({"md5": common::hex(&m5.finalize()), "sha256": common::hex(&s256.finalize()), "sha512": common::hex(&s512.finalize())}))
        })();
        if temp {
            if let Some(dir) = f.parent() {
                if let Ok(md) = std::fs::metadata(&f) {
                    let mut perm = md.permissions();
                    #[allow(clippy::permissions_set_readonly_false)]
                    perm.set_readonly(false);
                    let _ = std::fs::set_permissions(&f, perm);
                }
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        Ok(r?)
    }

    /// Items and total size across every drive's Recycle Bin combined (for the sidebar's empty/full icon).
    pub fn recycle_bin_status(&self) -> SResult<Value> {
        #[cfg(windows)]
        {
            let (mut count, mut size) = totality_win::shell::recycle_bin_status().unwrap_or((0, 0));
            for i in self.app_trash() {
                count += 1;
                size += i["size"].as_u64().unwrap_or(0);
            }
            Ok(json!({"count": count, "size": size}))
        }
        #[cfg(not(windows))]
        {
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }


    /// Everything currently in the Recycle Bin, for Totality's own list.
    pub fn list_recycle_bin(&self) -> SResult<Value> {
        #[cfg(windows)]
        {
            let items = totality_win::shell::list_recycle_bin().map_err(|m| ServiceError::new("Io", m))?;
            let mut all: Vec<Value> = items.into_iter().map(|i| json!({"name": i.name, "original": i.original, "deleted": i.deleted, "is_dir": i.is_dir})).collect();
            all.extend(self.app_trash()); // what was deleted from disks, vaults, accounts and stores
            all.sort_by_key(|i| std::cmp::Reverse(i["deleted"].as_i64().unwrap_or(0)));
            Ok(json!(all))
        }
        #[cfg(not(windows))]
        {
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Put a bin item back where it was deleted from.
    pub fn recycle_bin_restore(&self, name: &str, original: &str, deleted: Option<i64>) -> SResult<()> {
        #[cfg(windows)]
        {
            totality_win::shell::recycle_bin_action(name, original, deleted, "undelete").map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Explorer's own thumbnail for a bin item, same packing as [`Service::shell_thumb`].
    pub fn recycle_item_thumbnail(&self, name: &str, original: &str, deleted: Option<i64>) -> SResult<Vec<u8>> {
        #[cfg(windows)]
        {
            totality_win::shell::recycle_item_thumbnail(name, original, deleted, 256).map(pack_rgba).ok_or_else(|| ServiceError::new("Unsupported", "this item has no thumbnail"))
        }
        #[cfg(not(windows))]
        {
            let _ = (name, original, deleted);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Erase a bin item for good (Windows shows its own confirmation).
    pub fn recycle_bin_delete(&self, name: &str, original: &str, deleted: Option<i64>) -> SResult<()> {
        #[cfg(windows)]
        {
            totality_win::shell::recycle_bin_action(name, original, deleted, "delete").map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }


    /// Rename in place. Mac disks are not supported yet (the APFS writer has no rename).
    pub fn rename_item(&self, location: &str, path: &str, old: &str, new: &str) -> SResult<()> {
        if new.is_empty() || new.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || new == "." || new == ".." || new.ends_with(['.', ' ']) {
            return Err(ServiceError::new("Apfs", "That is not a valid name."));
        }
        match parse_loc(location)? {
            Loc::Pc(d) => {
                let dir = Self::pc_path(&d, path)?;
                if dir.join(new).exists() && !old.eq_ignore_ascii_case(new) {
                    return Err(ServiceError::new("Io", "An item with that name already exists."));
                }
                Ok(std::fs::rename(dir.join(old), dir.join(new))?)
            }
            Loc::Cloud => {
                let rc = self.cloud_remote(location)?;
                let base = clean_rel(path)?;
                let key = common::key(new).to_lowercase();
                if !old.eq_ignore_ascii_case(new) && rc.list(&base)?.iter().any(|e| common::key(&e.name).to_lowercase() == key) {
                    return Err(ServiceError::new("Io", "An item with that name already exists."));
                }
                let r = rc.rename(&join(&base, old), &join(&base, new));
                self.cloud_refresh(location);
                Ok(r?)
            }
            Loc::PngStore => {
                let base = clean_rel(path)?;
                let store = self.pngstore_remote(location)?;
                let r = store.rename(&join(&base, old), &join(&base, new));
                self.pngstore_refresh(location);
                Ok(r?)
            }
            Loc::Swarm => {
                let base = clean_rel(path)?;
                self.swarm_move(location, &join(&base, old), &join(&base, new))
            }
            _ => {
                let base = clean_rel(path)?;
                let vol = self.vol(location)?;
                let _writing = vol.write_turn();
                let mut vol = vol.lock().unwrap();
                if !old.eq_ignore_ascii_case(new) && vol.listdir(&base)?.iter().any(|e| e.name.eq_ignore_ascii_case(new)) {
                    return Err(ServiceError::new("Io", "An item with that name already exists."));
                }
                match vol.rename(&join(&base, old), &join(&base, new)) {
                    Some(r) => Ok(r?),
                    None => Err(ServiceError::new("Unsupported", "Renaming on Mac disks is not supported yet.")),
                }
            }
        }
    }

    fn swarm_move(&self, location: &str, from: &str, to: &str) -> SResult<()> {
        Ok(self.swarm_remote(location)?.rename(from, to)?)
    }

    /// File count and total bytes of the given items (folders counted recursively).
    pub fn item_stats(&self, location: &str, path: &str, names: &[String]) -> SResult<Value> {
        let (mut files, mut folders, mut bytes) = (0u64, 0u64, 0u64);
        match parse_loc(location)? {
            Loc::Pc(d) => {
                fn walk(p: &Path, files: &mut u64, folders: &mut u64, bytes: &mut u64) {
                    let Ok(md) = std::fs::symlink_metadata(p) else { return };
                    if md.is_dir() {
                        *folders += 1;
                        if let Ok(rd) = std::fs::read_dir(p) {
                            for e in rd.flatten() {
                                walk(&e.path(), files, folders, bytes);
                            }
                        }
                    } else {
                        *files += 1;
                        *bytes += md.len();
                    }
                }
                let dir = Self::pc_path(&d, path)?;
                for n in names {
                    walk(&dir.join(n), &mut files, &mut folders, &mut bytes);
                }
            }
            Loc::Cloud => {
                let rc = self.cloud_remote(location)?;
                let base = clean_rel(path)?;
                let listing = rc.list(&base)?;
                for n in names {
                    let key = common::key(n);
                    let Some(e) = listing.iter().find(|e| common::key(&e.name) == key) else { continue };
                    if e.is_dir {
                        folders += 1;
                        let (count, b) = rc.size(&join(&base, n))?;
                        files += count;
                        bytes += b;
                    } else {
                        files += 1;
                        bytes += e.size;
                    }
                }
            }
            Loc::PngStore => {
                let base = clean_rel(path)?;
                let mut store = self.pngstore_remote(location)?;
                let tree = store.tree(&base).map_err(ServiceError::from)?;
                for n in names {
                    let nkey = common::key(n);
                    let is_dir = tree.values().any(|e| e.is_dir() && common::key(&e.name) == nkey);
                    if is_dir {
                        folders += 1;
                        let dir_prefix = format!("{n}/");
                        for e in tree.values().filter(|e| !e.is_dir() && e.name.starts_with(&dir_prefix)) {
                            files += 1;
                            bytes += e.size;
                        }
                    } else if let Some(e) = tree.values().find(|e| !e.is_dir() && common::key(&e.name) == nkey) {
                        files += 1;
                        bytes += e.size;
                    }
                }
            }
            Loc::Swarm => {
                let base = clean_rel(path)?;
                let mut remote = self.swarm_remote(location)?;
                let tree = remote.tree(&base).map_err(ServiceError::from)?;
                for n in names {
                    let nkey = common::key(n);
                    let is_dir = tree.values().any(|e| e.is_dir() && common::key(&e.name) == nkey);
                    if is_dir {
                        folders += 1;
                        let dir_prefix = format!("{n}/");
                        for e in tree.values().filter(|e| !e.is_dir() && e.name.starts_with(&dir_prefix)) {
                            files += 1;
                            bytes += e.size;
                        }
                    } else if let Some(e) = tree.values().find(|e| !e.is_dir() && common::key(&e.name) == nkey) {
                        files += 1;
                        bytes += e.size;
                    }
                }
            }
            _ => {
                let vol = self.vol(location)?;
                let base = clean_rel(path)?;
                for n in names {
                    // one lookup per item, not a listing of the whole folder (one read per item in it)
                    let Some((_, e)) = vol.peek(|v| v.peek_stat(&join(&base, n)))? else { continue };
                    if e.is_dir() {
                        folders += 1;
                        for s in vol.peek(|v| v.peek_tree(&join(&base, n)))?.values() {
                            if s.is_dir() {
                                folders += 1;
                            } else {
                                files += 1;
                                bytes += s.size;
                            }
                        }
                    } else {
                        files += 1;
                        bytes += e.size;
                    }
                }
            }
        }
        Ok(json!({"files": files, "folders": folders, "bytes": bytes}))
    }

    /// Explorer's context-menu entries for PC items (Send to, Open with, 7-Zip, Git...), to be drawn in the app's
    /// own menu. `names` empty = the folder background. Entries the app already offers are left out.
    pub fn shell_menu_items(&self, location: &str, path: &str, names: &[String]) -> SResult<Value> {
        #[cfg(windows)]
        {
            let Loc::Pc(d) = parse_loc(location)? else { return Err(ServiceError::new("Unsupported", "Explorer's menu is only available for PC files.")) };
            let dir = Self::pc_path(&d, path)?;
            let (session, items) = totality_win::shell::shell_menu_items(&dir, names).map_err(|m| ServiceError::new("Io", m))?;
            Ok(json!({"session": session, "items": menu_json(&items, true)}))
        }
        #[cfg(not(windows))]
        {
            let _ = (location, path, names);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// The entries of one sub-menu of the last menu (items that came back with `expand` set).
    pub fn shell_menu_expand(&self, session: u64, idx: u32) -> SResult<Value> {
        #[cfg(windows)]
        {
            let items = totality_win::shell::shell_menu_expand(session, idx).map_err(|m| ServiceError::new("Io", m))?;
            Ok(Value::Array(menu_json(&items, false)))
        }
        #[cfg(not(windows))]
        {
            let _ = (session, idx);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Run one entry of the last menu from [`Service::shell_menu_items`].
    pub fn shell_menu_invoke(&self, session: u64, id: u32) -> SResult<()> {
        #[cfg(windows)]
        {
            totality_win::shell::invoke_shell_item(session, id).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = (session, id);
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    /// Programs that have the given PC items open (a folder counts a sample of the files inside it, and programs working in it).
    pub fn file_users(&self, location: &str, path: &str, names: &[String]) -> SResult<Value> {
        #[cfg(windows)]
        {
            let Loc::Pc(d) = parse_loc(location)? else { return Ok(json!([])) };
            let dir = Self::pc_path(&d, path)?;
            let mut files: Vec<PathBuf> = Vec::new();
            let mut stack: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
            // the in-use check costs a few ms per file, so a folder is sampled (first 150 files, 4000 entries seen) rather than swept
            let (mut seen, started) = (0usize, Instant::now());
            while let Some(p) = stack.pop() {
                seen += 1;
                if files.len() >= 150 || seen > 4000 || started.elapsed().as_millis() > 1500 {
                    break;
                }
                match std::fs::symlink_metadata(&p) {
                    Ok(md) if md.is_dir() => {
                        if let Ok(rd) = std::fs::read_dir(&p) {
                            stack.extend(rd.flatten().map(|e| e.path()));
                        }
                    }
                    Ok(_) => files.push(p),
                    Err(_) => {}
                }
            }
            // open files (Restart Manager; a refusal for some protected file is not fatal) + programs working inside a selected folder
            let mut procs = totality_win::locks::processes_using(&files).unwrap_or_default();
            let folders: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).filter(|p| p.is_dir()).collect();
            for p in totality_win::locks::processes_in_folders(&folders) {
                if !procs.iter().any(|q| q.pid == p.pid) {
                    procs.push(p);
                }
            }
            Ok(Value::Array(procs.iter().map(|p| json!({"pid": p.pid, "name": p.name, "service": p.service})).collect()))
        }
        #[cfg(not(windows))]
        {
            let _ = (location, path, names);
            Ok(json!([]))
        }
    }

    /// End a process that has a file open.
    pub fn kill_process(&self, pid: u32) -> SResult<()> {
        #[cfg(windows)]
        {
            totality_win::locks::kill_process(pid).map_err(|m| ServiceError::new("Io", m))
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            Err(ServiceError::new("Unsupported", "Windows-only"))
        }
    }

    pub fn new_folder(&self, location: &str, path: &str, name: &str) -> SResult<()> {
        if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
            return Err(ServiceError::new("Apfs", "That is not a valid folder name."));
        }
        match parse_loc(location)? {
            Loc::Pc(drive) => Ok(std::fs::create_dir(Self::pc_path(&drive, path)?.join(name))?),
            Loc::Cloud => {
                let mut rc = self.cloud_remote(location)?;
                let r = rc.mkdir(&join(&clean_rel(path)?, name));
                self.cloud_refresh(location);
                Ok(r?)
            }
            Loc::PngStore | Loc::Swarm => Ok(()), // virtual dirs — no-op
            _ => {
                let vol = self.vol(location)?;
                let full = join(&clean_rel(path)?, name);
                {
                    let _writing = vol.write_turn();
                    vol.lock().unwrap().remote().mkdir(&full)?;
                }
                self.index_refresh(location, vec![full]);
                Ok(())
            }
        }
    }

    /// Delete: into the trash of the place the items are in (see `trash.rs` for what that is).
    pub fn delete(&self, location: &str, path: &str, names: &[String]) -> SResult<()> {
        match parse_loc(location)? {
            Loc::Pc(drive) => {
                let dir = Self::pc_path(&drive, path)?;
                #[cfg(windows)]
                {
                    let paths: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
                    totality_win::locks::recycle(&paths).map_err(|m| ServiceError::new("Io", m))
                }
                #[cfg(not(windows))]
                {
                    for n in names {
                        let p = dir.join(n);
                        if std::fs::symlink_metadata(&p)?.is_dir() {
                            std::fs::remove_dir_all(&p)?;
                        } else {
                            std::fs::remove_file(&p)?;
                        }
                    }
                    Ok(())
                }
            }
            _ => self.delete_elsewhere(location, path, names),
        }
    }

    /// Names in the destination that a transfer of `names` would overwrite.
    pub fn check_conflicts(&self, dst: &PathRef, names: &[String]) -> SResult<Vec<String>> {
        let existing: HashSet<String> = match self.list_settled(&dst.location, &dst.path) {
            Ok(v) => v.into_iter().map(|e| common::key(&e.name).to_lowercase()).collect(),
            Err(e) if is_apfs(&dst.location) && e.message.starts_with("no such") => HashSet::new(),
            Err(e) if !is_apfs(&dst.location) && !is_cloud(&dst.location) && e.kind == "Io" => HashSet::new(),
            Err(e) if is_cloud(&dst.location) && is_missing_dir(&e.message) => HashSet::new(),
            Err(e) => return Err(e),
        };
        Ok(names.iter().filter(|n| existing.contains(&common::key(n).to_lowercase())).cloned().collect())
    }

    // -- transfers -----------------------------------------------------------------------------------
    /// Is the job with this number still working?
    pub fn is_running(&self, job: u64) -> bool {
        self.inner.jobs.lock().unwrap().contains_key(&job)
    }

    pub fn cancel(&self, job: u64) {
        if let Some(t) = self.inner.jobs.lock().unwrap().get(&job) {
            t.cancel();
        }
    }

    /// The first source item whose own folder the destination lies in (or is): copying it there would copy it into itself.
    fn dest_inside_source(req: &TransferReq) -> Option<&String> {
        if req.src.location != req.dst.location {
            return None;
        }
        let ci = req.dst.location.starts_with("pc:"); // Windows paths ignore case
        let norm = |s: &str| -> Vec<String> { s.split('/').filter(|p| !p.is_empty()).map(|p| if ci { p.to_lowercase() } else { p.to_string() }).collect() };
        let (sp, dp) = (norm(&req.src.path), norm(&req.dst.path));
        req.names.iter().find(|n| {
            let mut whole = sp.clone();
            whole.push(if ci { n.to_lowercase() } else { (*n).clone() });
            dp.starts_with(&whole)
        })
    }

    /// Moving inside one PC drive is a rename, as in Explorer: the data stays where it is and only the folder entry changes,
    /// so it is instant whatever the size. Everything else (another drive, Mac disks, cloud, vaults) is refused here: the
    /// page copies those and removes the originals afterwards. Name clashes follow the same policies as a copy.
    pub fn move_items(&self, req: TransferReq) -> SResult<Value> {
        const ONLY_SAME_DRIVE: &str = "Only a move inside one PC drive is instant; other moves copy first.";
        let (Loc::Pc(sd), Loc::Pc(dd)) = (parse_loc(&req.src.location)?, parse_loc(&req.dst.location)?) else {
            return Err(ServiceError::new("Unsupported", ONLY_SAME_DRIVE));
        };
        if !sd.eq_ignore_ascii_case(&dd) {
            return Err(ServiceError::new("Unsupported", ONLY_SAME_DRIVE));
        }
        if req.names.is_empty() {
            return Err(ServiceError::new("Apfs", "Select something first."));
        }
        if let Some(n) = Self::dest_inside_source(&req) {
            return Err(ServiceError::new("Unsupported", format!("“{n}” cannot be moved into itself.")));
        }
        let (sdir, ddir) = (Self::pc_path(&sd, &req.src.path)?, Self::pc_path(&dd, &req.dst.path)?);
        if sdir.to_string_lossy().eq_ignore_ascii_case(&ddir.to_string_lossy()) {
            return Err(ServiceError::new("Unsupported", "Already in this folder."));
        }
        let mut taken: HashSet<String> = std::fs::read_dir(&ddir)?.filter_map(|e| e.ok()).map(|e| common::key(&e.file_name().to_string_lossy()).to_lowercase()).collect();
        let (mut moved, mut skipped) = (0usize, Vec::new());
        for n in &req.names {
            let mut target = n.clone();
            if taken.contains(&common::key(n).to_lowercase()) {
                match req.policy.as_deref() {
                    Some("skip") => {
                        skipped.push(n.clone());
                        continue;
                    }
                    Some("keep") => target = unique_name(&taken, n),
                    // the item being replaced goes to the Recycle Bin, so it can still be brought back
                    Some("replace") => {
                        #[cfg(windows)]
                        totality_win::locks::recycle(&[ddir.join(n)]).map_err(|m| ServiceError::new("Io", m))?;
                        #[cfg(not(windows))]
                        {
                            let p = ddir.join(n);
                            if std::fs::symlink_metadata(&p)?.is_dir() { std::fs::remove_dir_all(&p)? } else { std::fs::remove_file(&p)? }
                        }
                    }
                    _ => return Err(ServiceError::new("Io", format!("“{n}” already exists there."))),
                }
            }
            std::fs::rename(sdir.join(n), ddir.join(&target)).map_err(|e| ServiceError::new("Io", format!("Could not move “{n}”: {e}")))?;
            taken.insert(common::key(&target).to_lowercase());
            moved += 1;
        }
        Ok(json!({"moved": moved, "skipped": skipped}))
    }

    /// Start a copy on a worker thread; progress arrives as `job:update` events.
    pub fn start_transfer(&self, req: TransferReq) -> SResult<u64> {
        if req.names.is_empty() {
            return Err(ServiceError::new("Apfs", "Select something first."));
        }
        if let Some(n) = Self::dest_inside_source(&req) {
            return Err(ServiceError::new("Unsupported", format!("“{n}” cannot be copied into itself.")));
        }
        let id = self.inner.next_job.fetch_add(1, Ordering::SeqCst);
        let cancel = CancelToken::new();
        self.inner.jobs.lock().unwrap().insert(id, cancel.clone());
        let title = if req.names.len() == 1 { req.names[0].clone() } else { format!("{} items", req.names.len()) };
        let base = JobUpdate {
            id,
            title,
            from_loc: req.src.location.clone(),
            from_path: req.src.path.clone(),
            to_loc: req.dst.location.clone(),
            to_path: req.dst.path.clone(),
            to_apfs: is_apfs(&req.dst.location),
            phase: "preparing".into(),
            ..Default::default()
        };
        self.emit("job:update", json!(base));
        let svc = self.clone();
        std::thread::spawn(move || {
            let mut last = base.clone();
            let res = svc.run_transfer(&req, &base, &cancel, &mut last);
            let mut fin = last.clone();
            match res {
                Ok(()) => {
                    fin.phase = "done".into();
                    fin.bytes_done = fin.bytes_total;
                    fin.files_done = fin.files_total;
                }
                Err(e) if e.kind == "Cancelled" => {
                    fin.phase = "cancelled".into();
                    fin.message = if is_apfs(&req.dst.location) { "Cancelled before the commit: the disk was not modified.".into() } else { "Cancelled.".into() };
                }
                Err(e) => {
                    fin.phase = "failed".into();
                    fin.error_kind = e.kind;
                    fin.message = e.message;
                }
            }
            svc.inner.jobs.lock().unwrap().remove(&id);
            svc.cloud_refresh(&req.dst.location);
            svc.cloud_refresh(&req.src.location);
            svc.pngstore_refresh(&req.dst.location);
            svc.pngstore_refresh(&req.src.location);
            svc.swarm_refresh(&req.dst.location);
            svc.swarm_refresh(&req.src.location);
            svc.emit("job:update", json!(fin));
            svc.emit("locations:changed", json!({"reason": "transfer"}));
        });
        Ok(id)
    }

    fn progress_sink<'a>(&'a self, base: &'a JobUpdate, last: &'a Mutex<JobUpdate>) -> impl Fn(&ProgressInfo) + 'a {
        let t0 = Mutex::new((Instant::now(), Phase::Preparing, Instant::now() - std::time::Duration::from_secs(1)));
        move |p: &ProgressInfo| {
            let mut g = t0.lock().unwrap();
            let phase_changed = g.1 != p.phase;
            if phase_changed {
                g.0 = Instant::now();
                g.1 = p.phase;
            }
            if !phase_changed && g.2.elapsed().as_millis() < 100 {
                return; // ~10 Hz
            }
            g.2 = Instant::now();
            let el = g.0.elapsed().as_secs_f64().max(0.001);
            let rate = if p.phase == Phase::Copying || p.phase == Phase::Verifying { p.bytes_done as f64 / el } else { 0.0 };
            let eta = (rate > 1.0 && p.bytes_total >= p.bytes_done).then(|| (p.bytes_total - p.bytes_done) as f64 / rate);
            let u = JobUpdate {
                phase: p.phase.name().into(),
                bytes_done: p.bytes_done,
                bytes_total: p.bytes_total,
                files_done: p.files_done,
                files_total: p.files_total,
                current: p.current.to_string(),
                rate,
                eta_s: eta,
                ..base.clone()
            };
            *last.lock().unwrap() = u.clone();
            self.emit("job:update", json!(u));
        }
    }

    fn run_transfer(&self, req: &TransferReq, base: &JobUpdate, cancel: &CancelToken, last_out: &mut JobUpdate) -> SResult<()> {
        let last = Mutex::new(base.clone());
        let sink = self.progress_sink(base, &last);
        let r = self.run_transfer_inner(req, cancel, &sink);
        *last_out = last.lock().unwrap().clone();
        r
    }

    fn run_transfer_inner(&self, req: &TransferReq, cancel: &CancelToken, progress: &dyn Progress) -> SResult<()> {
        let policy = req.policy.as_deref().unwrap_or("replace");
        self.cloud_refresh(&req.dst.location);
        self.pngstore_refresh(&req.dst.location);
        self.swarm_refresh(&req.dst.location);
        let dst_existing: HashSet<String> = match self.list_settled(&req.dst.location, &req.dst.path) {
            Ok(v) => v.into_iter().map(|e| common::key(&e.name).to_lowercase()).collect(),
            // a destination folder that does not exist yet is created by the transfer
            Err(e) if is_apfs(&req.dst.location) && e.message.starts_with("no such") => HashSet::new(),
            Err(e) if !is_apfs(&req.dst.location) && !is_cloud(&req.dst.location) && e.kind == "Io" => HashSet::new(),
            Err(e) if is_cloud(&req.dst.location) && is_missing_dir(&e.message) => HashSet::new(),
            Err(e) => return Err(e),
        };
        // top-level plan: (source name, destination name)
        let mut top: Vec<(String, String)> = Vec::new();
        let mut taken = dst_existing.clone();
        for n in &req.names {
            let clash = dst_existing.contains(&common::key(n).to_lowercase());
            match (clash, policy) {
                (true, "skip") => {}
                (true, "keep") => {
                    let u = unique_name(&taken, n);
                    taken.insert(common::key(&u).to_lowercase());
                    top.push((n.clone(), u));
                }
                _ => top.push((n.clone(), n.clone())),
            }
        }
        if top.is_empty() {
            return Ok(());
        }
        let (src, dst) = (parse_loc(&req.src.location)?, parse_loc(&req.dst.location)?);
        let (sp, dp) = (clean_rel(&req.src.path)?, clean_rel(&req.dst.path)?);
        match (src, dst) {
            (Loc::Pc(sd), Loc::Pc(dd)) => {
                let (sroot, droot) = (Self::pc_path(&sd, &sp)?, Self::pc_path(&dd, &dp)?);
                copy_local(&sroot, &droot, &top, progress, cancel)
            }
            (Loc::Pc(sd), _) => {
                let sroot = Self::pc_path(&sd, &sp)?;
                self.push_from_pc(&sroot, &top, &req.dst.location, &dp, progress, cancel)
            }
            (_, Loc::Pc(dd)) => {
                let droot = Self::pc_path(&dd, &dp)?;
                self.pull_to_pc(&req.src.location, &sp, &top, &droot, progress, cancel)
            }
            (_, _) => {
                // disk to disk: stage on the PC
                let stage = self.inner.dir.join(format!("stage-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&stage);
                let r = (|| {
                    self.pull_to_pc(&req.src.location, &sp, &top, &stage, progress, cancel)?;
                    let names: Vec<(String, String)> = top.iter().map(|(_, d)| (d.clone(), d.clone())).collect();
                    self.push_from_pc(&stage, &names, &req.dst.location, &dp, progress, cancel)
                })();
                let _ = std::fs::remove_dir_all(&stage);
                r
            }
        }
    }

    fn push_from_pc(&self, root: &Path, top: &[(String, String)], dst_loc: &str, dst_rel: &str, progress: &dyn Progress, cancel: &CancelToken) -> SResult<()> {
        if is_remote(dst_loc) {
            // Expand to file-only pairs; virtual dirs are created on the way (both cloud and pngstore).
            let mut pairs = Vec::new();
            for (s, d) in top {
                for (local, arc) in expand_local(root, std::slice::from_ref(s))? {
                    if !root.join(&local).is_file() {
                        continue;
                    }
                    let arc = if arc == *s { d.clone() } else { format!("{d}{}", &arc[s.len()..]) };
                    pairs.push((local, arc));
                }
            }
            if is_cloud(dst_loc) {
                return Ok(self.cloud_remote(dst_loc)?.push(root, &pairs, dst_rel, progress, cancel)?);
            }
            if is_pngstore(dst_loc) {
                return Ok(self.pngstore_remote(dst_loc)?.push(root, &pairs, dst_rel, progress, cancel)?);
            }
            return Ok(self.swarm_remote(dst_loc)?.push(root, &pairs, dst_rel, progress, cancel)?);
        }
        let shared = self.vol(dst_loc)?;
        let writing = shared.write_turn();
        let mut vol = shared.lock().unwrap();
        if !vol.writable() {
            return Err(Error::ReadOnly.into());
        }
        // expand folders; rename the top-level component where the destination name differs
        let mut pairs = Vec::new();
        for (s, d) in top {
            for (local, arc) in expand_local(root, std::slice::from_ref(s))? {
                let arc = if arc == *s { d.clone() } else { format!("{d}{}", &arc[s.len()..]) };
                pairs.push((local, arc));
            }
        }
        if vol.as_fs().is_some() {
            drop(vol);
            fsvol::Chunked(&shared).push(root, &pairs, dst_rel, progress, cancel)?;
        } else {
            vol.remote().push(root, &pairs, dst_rel, progress, cancel)?;
            drop(vol);
        }
        drop(writing);
        self.index_refresh(dst_loc, top.iter().map(|(_, d)| join(dst_rel, d)).collect());
        Ok(())
    }

    fn pull_to_pc(&self, src_loc: &str, src_rel: &str, top: &[(String, String)], droot: &Path, progress: &dyn Progress, cancel: &CancelToken) -> SResult<()> {
        if is_swarm(src_loc) {
            let mut remote = self.swarm_remote(src_loc)?;
            let tree = remote.tree(src_rel).map_err(ServiceError::from)?;
            let mut names = Vec::new();
            let mut rename = BTreeMap::new();
            for (s, d) in top {
                let nkey = common::key(s);
                let is_dir = tree.values().any(|e| e.is_dir() && common::key(&e.name) == nkey);
                if !is_dir {
                    names.push(s.clone());
                    if s != d { rename.insert(s.clone(), d.clone()); }
                    continue;
                }
                let dir_prefix = format!("{s}/");
                for e in tree.values().filter(|e| !e.is_dir() && e.name.starts_with(&dir_prefix)) {
                    let full = e.name.clone();
                    if s != d { rename.insert(full.clone(), format!("{d}{}", &full[s.len()..])); }
                    names.push(full);
                }
            }
            return Ok(remote.pull(&names, droot, src_rel, &rename, progress, cancel)?);
        }
        if is_pngstore(src_loc) {
            let mut store = self.pngstore_remote(src_loc)?;
            let tree = store.tree(src_rel).map_err(ServiceError::from)?;
            let mut names = Vec::new();
            let mut rename = BTreeMap::new();
            for (s, d) in top {
                let nkey = common::key(s);
                let is_dir = tree.values().any(|e| e.is_dir() && common::key(&e.name) == nkey);
                if !is_dir {
                    names.push(s.clone());
                    if s != d {
                        rename.insert(s.clone(), d.clone());
                    }
                    continue;
                }
                let dir_prefix = format!("{s}/");
                for e in tree.values().filter(|e| !e.is_dir() && e.name.starts_with(&dir_prefix)) {
                    let full = e.name.clone();
                    if s != d {
                        rename.insert(full.clone(), format!("{d}{}", &full[s.len()..]));
                    }
                    names.push(full);
                }
            }
            return Ok(store.pull(&names, droot, src_rel, &rename, progress, cancel)?);
        }
        if is_cloud(src_loc) {
            let mut rc = self.cloud_remote(src_loc)?;
            let listing = rc.list(src_rel)?;
            let mut names = Vec::new();
            let mut rename = BTreeMap::new();
            for (s, d) in top {
                let key = common::key(s);
                let is_dir = listing.iter().any(|e| common::key(&e.name) == key && e.is_dir);
                if !is_dir {
                    names.push(s.clone());
                    if s != d {
                        rename.insert(s.clone(), d.clone());
                    }
                    continue;
                }
                for e in rc.tree(&join(src_rel, s))?.values().filter(|e| !e.is_dir()) {
                    let full = join(s, &e.name);
                    if s != d {
                        rename.insert(full.clone(), join(d, &e.name));
                    }
                    names.push(full);
                }
            }
            return Ok(rc.pull(&names, droot, src_rel, &rename, progress, cancel)?);
        }
        let shared = self.vol(src_loc)?;
        let _reading = shared.read_turn();
        let mut vol = shared.lock().unwrap();
        let mut names = Vec::new();
        let mut rename = BTreeMap::new();
        for (s, d) in top {
            names.push(s.clone());
            if s != d {
                rename.insert(s.clone(), d.clone());
            }
            let sub = if is_dir_in(vol.as_mut(), src_rel, s)? { vol.tree(&join(src_rel, s))? } else { BTreeMap::new() };
            for e in sub.values() {
                let full = join(s, &e.name);
                if s != d {
                    rename.insert(full.clone(), join(d, &e.name));
                }
                names.push(full);
            }
        }
        // folders first so parents exist; pull creates directories as it meets them
        if vol.as_fs().is_some() {
            drop(vol);
            Ok(fsvol::Chunked(&shared).pull(&names, droot, src_rel, &rename, progress, cancel)?)
        } else {
            Ok(vol.remote().pull(&names, droot, src_rel, &rename, progress, cancel)?)
        }
    }

    // -- sync ----------------------------------------------------------------------------------------
    fn pair_of(&self, p: &SyncPair) -> SResult<Pair> {
        let key = format!("{}|{}|{}", p.local, p.location, p.remote);
        let mut h: u64 = 0xcbf29ce484222325;
        for b in key.bytes() {
            h = (h ^ b as u64).wrapping_mul(0x100000001b3);
        }
        // other side is a PC folder: its full path is the root of the LocalRemote, the pair's own path stays empty
        let remote_rel = if is_pc_sync(&p.location) { "" } else { p.remote.as_str() };
        let mut pair = Pair::new(&p.local, remote_rel, self.inner.dir.join("sync").join(format!("{h:016x}.json")))?;
        pair.mode = p.mode;
        if is_pc_sync(&p.location) {
            check_pc_pair(&p.local, &p.remote)?;
        }
        Ok(pair)
    }

    // -- cloud (rclone) ------------------------------------------------------------------------------
    fn rclone(&self) -> SResult<totality_cloud::Rclone> {
        let cfg = self.get_settings();
        let managed = self.inner.dir.join("cloud").join("rclone.exe");
        let path = cfg.pointer("/cloud/rclone").and_then(Value::as_str).map(String::from).or_else(|| managed.is_file().then(|| managed.to_string_lossy().into_owned()));
        totality_cloud::Rclone::find(path.as_deref()).ok_or_else(|| ServiceError::new("Apfs", "rclone.exe not found. Install it (winget install Rclone.Rclone), put it next to Totality.exe, or set its path in Settings."))
    }

    /// rclone state for the UI: whether it was found and which accounts are configured.
    pub fn cloud_info(&self) -> Value {
        let Ok(rc) = self.rclone() else { return json!({"found": false, "remotes": []}) };
        let types = rc.remote_types();
        match rc.remotes() {
            Ok(r) => {
                let remotes: Vec<Value> = r.iter().map(|n| json!({"id": format!("{}{n}", totality_cloud::PREFIX), "name": n, "type": types.get(n).cloned().unwrap_or_default()})).collect();
                json!({"found": true, "path": rc.exe().to_string_lossy(), "version": rc.version().unwrap_or_default(), "remotes": remotes})
            }
            Err(e) => json!({"found": true, "path": rc.exe().to_string_lossy(), "remotes": [], "error": e.to_string()}),
        }
    }

    /// Downloads rclone into the data folder (the user asked for it in the Sync dialog).
    pub fn cloud_install(&self) -> SResult<()> {
        totality_cloud::install(&self.inner.dir.join("cloud"))?;
        self.cloud_changed();
        Ok(())
    }

    /// Every backend rclone supports with its options, for the add-account form.
    pub fn cloud_providers(&self) -> SResult<Value> {
        if let Some(v) = self.inner.cloud_providers.lock().unwrap().clone() {
            return Ok(v);
        }
        let v = self.rclone()?.providers()?;
        *self.inner.cloud_providers.lock().unwrap() = Some(v.clone());
        Ok(v)
    }

    /// Configured accounts: `{name, label, type, parent, folder}`; encrypted folders carry their parent account.
    pub fn cloud_accounts(&self) -> SResult<Value> {
        let rc = self.rclone()?;
        let cfg = self.get_settings();
        let list: Vec<Value> = rc
            .config_dump()?
            .iter()
            .map(|(name, o)| {
                let kind = o.get("type").and_then(Value::as_str).unwrap_or("");
                let (parent, folder) = match (kind, o.get("remote").and_then(Value::as_str)) {
                    ("crypt", Some(r)) => r.split_once(':').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or_default(),
                    _ => Default::default(),
                };
                let label = cfg.pointer(&format!("/cloud/labels/{name}")).and_then(Value::as_str).unwrap_or(name);
                json!({"name": name, "label": label, "type": kind, "parent": parent, "folder": folder})
            })
            .collect();
        Ok(Value::Array(list))
    }

    /// Logs in and reads the storage usage. Failures come back as `{ok: false, error}` so the UI can show them inline.
    pub fn cloud_test(&self, name: &str, fresh: bool) -> SResult<Value> {
        let rc = self.rclone()?;
        // `fresh` logs in from scratch (the Test button); the status check on the tiles reuses the open session
        let r = if fresh { rc.about_fresh(name) } else { rc.with_daemon(self.cloud_daemon(&self.rclone()?)).about(name) };
        Ok(match r {
            Ok(q) => json!({"ok": true, "used": q.used, "total": q.total}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        })
    }

    /// Adds an account and checks the login. A failed login removes it again, so a wrong password is never kept.
    /// `token` comes from `cloud_authorize` for browser sign-in providers; `enc` (`{folder, password, salt}`) adds an
    /// encrypted folder on top, which is then the account to sync with.
    pub fn cloud_add(&self, kind: &str, name: Option<&str>, params: &Value, token: Option<&str>, enc: Option<&Value>, replace: bool) -> SResult<Value> {
        let rc = self.rclone()?;
        let existing = rc.config_dump()?;
        let uniq = |base: &str| {
            let mut n = base.to_string();
            let mut i = 2;
            while existing.contains_key(&n) {
                n = format!("{base}-{i}");
                i += 1;
            }
            n
        };
        let wanted = name.filter(|n| !n.trim().is_empty()).unwrap_or(kind);
        // `replace` signs in again to an account that already exists (its old login did not work)
        let name = if replace && existing.contains_key(wanted) { wanted.to_string() } else { uniq(wanted) };
        let mut p: Vec<(String, String)> = params.as_object().map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default();
        if let Some(t) = token {
            p.push(("token".into(), t.into()));
        }
        if replace && existing.contains_key(&name) {
            rc.config_delete(&name)?;
        }
        rc.config_create(&name, kind, &p)?;
        self.cloud_changed();
        let q = match rc.about(&name) {
            Ok(q) => q,
            Err(e) => {
                if !replace {
                    let _ = rc.config_delete(&name);
                }
                return Err(e.into());
            }
        };
        let mut crypt = Value::Null;
        if let Some(e) = enc {
            let s = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("");
            let cname = uniq(&format!("{name}-private"));
            let folder = if s("folder").is_empty() { "Encrypted" } else { s("folder") };
            if let Err(e) = rc.create_crypt(&cname, &name, folder, s("password"), s("salt")) {
                if !replace {
                    let _ = rc.config_delete(&name);
                }
                return Err(e.into());
            }
            crypt = json!(cname);
        }
        self.cloud_changed();
        Ok(json!({"name": name, "used": q.used, "total": q.total, "crypt": crypt}))
    }

    /// Adds an encrypted folder to an account that already exists.
    pub fn cloud_encrypt(&self, parent: &str, folder: &str, password: &str, salt: &str) -> SResult<String> {
        let rc = self.rclone()?;
        let existing = rc.config_dump()?;
        if !existing.contains_key(parent) {
            return Err(ServiceError::new("Apfs", format!("no cloud account named {parent}")));
        }
        let (mut n, mut i) = (format!("{parent}-private"), 2);
        while existing.contains_key(&n) {
            n = format!("{parent}-private-{i}");
            i += 1;
        }
        rc.create_crypt(&n, parent, folder, password, salt)?;
        self.cloud_changed();
        Ok(n)
    }

    /// Browser sign-in for OAuth providers. Blocks until the user finishes in the browser; `cloud_authorize_cancel` aborts it.
    pub fn cloud_authorize(&self, kind: &str) -> SResult<String> {
        let rc = self.rclone()?;
        let cancel = CancelToken::new();
        *self.inner.cloud_auth.lock().unwrap() = Some(cancel.clone());
        let r = rc.authorize(kind, &cancel);
        *self.inner.cloud_auth.lock().unwrap() = None;
        Ok(r?)
    }

    pub fn cloud_authorize_cancel(&self) {
        if let Some(c) = self.inner.cloud_auth.lock().unwrap().as_ref() {
            c.cancel();
        }
    }

    /// Removes an account and the encrypted folders that sit on it. Cloud files stay untouched.
    pub fn cloud_remove(&self, name: &str) -> SResult<Vec<String>> {
        let rc = self.rclone()?;
        let dump = rc.config_dump()?;
        let prefix = format!("{name}:");
        let is_child = |o: &Value| o.get("type").and_then(Value::as_str) == Some("crypt") && o.get("remote").and_then(Value::as_str).is_some_and(|r| r.starts_with(&prefix));
        let mut gone: Vec<String> = dump.iter().filter(|(_, o)| is_child(o)).map(|(n, _)| n.clone()).collect();
        gone.push(name.to_string());
        for n in &gone {
            rc.config_delete(n)?;
        }
        let mut cfg = self.get_settings();
        if let Some(l) = cfg.pointer_mut("/cloud/labels").and_then(Value::as_object_mut) {
            gone.iter().for_each(|n| {
                l.remove(n);
            });
            self.set_settings(cfg)?;
        }
        self.cloud_changed();
        Ok(gone)
    }

    /// Display name only; the rclone remote keeps its name because encrypted folders refer to it.
    pub fn cloud_set_label(&self, name: &str, label: &str) -> SResult<()> {
        let mut cfg = self.get_settings();
        if !cfg.is_object() {
            cfg = json!({});
        }
        if !cfg["cloud"].is_object() {
            cfg["cloud"] = json!({});
        }
        if !cfg["cloud"]["labels"].is_object() {
            cfg["cloud"]["labels"] = json!({});
        }
        let label = label.trim();
        if label.is_empty() || label == name {
            cfg["cloud"]["labels"].as_object_mut().map(|m| m.remove(name));
        } else {
            cfg["cloud"]["labels"][name] = json!(label);
        }
        self.set_settings(cfg)?;
        self.cloud_changed();
        Ok(())
    }

    /// What a sync would do, as grouped lists of relative paths.
    pub fn sync_preview(&self, p: &SyncPair, force: bool) -> SResult<Value> {
        let pair = self.pair_of(p)?;
        let (plan, _, _) = if is_pc_sync(&p.location) {
            let mut lr = totality_sync::LocalRemote { root: std::path::PathBuf::from(&p.remote) };
            totality_sync::plan(&mut lr, &pair, force)?
        } else if is_cloud(&p.location) {
            let mut cloud = self.cloud_remote(&p.location)?;
            totality_sync::plan(&mut cloud, &pair, force)?
        } else if is_pngstore(&p.location) {
            let mut store = self.pngstore_remote(&p.location)?;
            totality_sync::plan(&mut store, &pair, force)?
        } else if is_swarm(&p.location) {
            let mut remote = self.swarm_remote(&p.location)?;
            totality_sync::plan(&mut remote, &pair, force)?
        } else {
            let vol = self.vol(&p.location)?;
            let _reading = vol.read_turn();
            let mut vol = vol.lock().unwrap();
            totality_sync::plan(vol.remote(), &pair, force)?
        };
        Ok(json!({"plan": plan, "counts": plan.counts(), "empty": plan.is_empty()}))
    }

    pub fn sync_run(&self, p: &SyncPair, force: bool) -> SResult<u64> {
        let pair = self.pair_of(p)?;
        let pc_loc = is_pc_sync(&p.location);
        let remote_loc = is_remote(&p.location) || pc_loc;
        let vol = if remote_loc { None } else { Some(self.vol(&p.location)?) };
        let mut pc_remote: Option<totality_sync::LocalRemote> = pc_loc.then(|| totality_sync::LocalRemote { root: std::path::PathBuf::from(&p.remote) });
        let mut cloud_remote: Option<totality_cloud::CloudRemote> = if is_cloud(&p.location) { Some(self.cloud_remote(&p.location)?) } else { None };
        let mut png_remote: Option<PngStoreRemote> = if is_pngstore(&p.location) { Some(self.pngstore_remote(&p.location)?) } else { None };
        let mut swarm_remote: Option<SwarmRemote> = if is_swarm(&p.location) { Some(self.swarm_remote(&p.location)?) } else { None };
        let id = self.inner.next_job.fetch_add(1, Ordering::SeqCst);
        let cancel = CancelToken::new();
        self.inner.jobs.lock().unwrap().insert(id, cancel.clone());
        let (to_loc, to_path) = if pc_loc {
            (String::new(), p.remote.clone())
        } else if is_cloud(&p.location) {
            (String::new(), join(p.location.trim_start_matches(totality_cloud::PREFIX), &p.remote))
        } else if is_pngstore(&p.location) {
            (String::new(), join(p.location.trim_start_matches(totality_pngstore::PREFIX), &p.remote))
        } else if is_swarm(&p.location) {
            (String::new(), join(p.location.trim_start_matches(totality_swarm::PREFIX), &p.remote))
        } else {
            (p.location.clone(), p.remote.clone())
        };
        let base = JobUpdate { id, title: "Sync".into(), from_loc: String::new(), from_path: p.local.clone(), to_loc, to_path, to_apfs: !remote_loc, phase: "preparing".into(), ..Default::default() };
        self.emit("job:update", json!(base));
        let svc = self.clone();
        let (p_location, p_remote) = (p.location.clone(), p.remote.clone());
        std::thread::spawn(move || {
            let last = Mutex::new(base.clone());
            let res: SResult<()> = (|| {
                let sink = svc.progress_sink(&base, &last);
                let mut log = |_: &str| {};
                if let Some(lr) = pc_remote.as_mut() {
                    let (plan, l, r) = totality_sync::plan(lr, &pair, force)?;
                    totality_sync::run(lr, &pair, &plan, &l, &r, &mut RunOptions { progress: &sink, cancel: &cancel, log: &mut log })?;
                    return Ok(());
                }
                if let Some(cloud) = cloud_remote.as_mut() {
                    let (plan, l, r) = totality_sync::plan(cloud, &pair, force)?;
                    totality_sync::run(cloud, &pair, &plan, &l, &r, &mut RunOptions { progress: &sink, cancel: &cancel, log: &mut log })?;
                    return Ok(());
                }
                if let Some(store) = png_remote.as_mut() {
                    let (plan, l, r) = totality_sync::plan(store, &pair, force)?;
                    totality_sync::run(store, &pair, &plan, &l, &r, &mut RunOptions { progress: &sink, cancel: &cancel, log: &mut log })?;
                    return Ok(());
                }
                if let Some(sw) = swarm_remote.as_mut() {
                    let (plan, l, r) = totality_sync::plan(sw, &pair, force)?;
                    totality_sync::run(sw, &pair, &plan, &l, &r, &mut RunOptions { progress: &sink, cancel: &cancel, log: &mut log })?;
                    return Ok(());
                }
                let shared = vol.as_ref().unwrap();
                let writing = shared.write_turn();
                let mut vol = shared.lock().unwrap();
                if !vol.writable() {
                    return Err(Error::ReadOnly.into());
                }
                if vol.as_fs().is_some() {
                    drop(vol);
                    let mut chunked = fsvol::Chunked(shared);
                    let (plan, l, r) = totality_sync::plan(&mut chunked, &pair, force)?;
                    totality_sync::run(&mut chunked, &pair, &plan, &l, &r, &mut RunOptions { progress: &sink, cancel: &cancel, log: &mut log })?;
                } else {
                    let (plan, l, r) = totality_sync::plan(vol.remote(), &pair, force)?;
                    totality_sync::run(vol.remote(), &pair, &plan, &l, &r, &mut RunOptions { progress: &sink, cancel: &cancel, log: &mut log })?;
                    drop(vol);
                }
                drop(writing);
                svc.index_refresh(&p_location, vec![p_remote.clone()]);
                Ok(())
            })();
            let mut fin = last.lock().unwrap().clone();
            match res {
                Ok(()) => fin.phase = "done".into(),
                Err(e) if e.kind == "Cancelled" => fin.phase = "cancelled".into(),
                Err(e) => {
                    fin.phase = "failed".into();
                    fin.error_kind = e.kind;
                    fin.message = e.message;
                }
            }
            svc.inner.jobs.lock().unwrap().remove(&id);
            svc.cloud_refresh(&p_location);
            svc.pngstore_refresh(&p_location);
            svc.swarm_refresh(&p_location);
            svc.emit("job:update", json!(fin));
            svc.emit("locations:changed", json!({"reason": "sync"}));
        });
        Ok(id)
    }

    // -- search index --------------------------------------------------------------------------------
    fn index_enabled(&self) -> bool {
        self.get_settings().get("index_enabled").and_then(Value::as_bool).unwrap_or(true)
    }

    /// Live updates are on unless the drive is listed in `index.live_off`.
    fn live_enabled(&self, loc: &str) -> bool {
        let st = self.get_settings();
        !st.pointer("/index/live_off").and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| v.as_str() == Some(loc)))
    }

    /// Switch live updates of one index on or off. Off stops the watcher at once; on rescans the drive,
    /// because changes made while it was off are unknown.
    pub fn set_index_live(&self, loc: &str, on: bool) -> SResult<()> {
        if !self.inner.indexes.lock().unwrap().contains_key(loc) {
            return Err(ServiceError::new("Apfs", format!("no search index for {loc}")));
        }
        let mut st = self.get_settings();
        let mut off: Vec<String> = st.pointer("/index/live_off").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
        off.retain(|l| l != loc);
        if !on {
            off.push(loc.to_string());
        }
        if !st.is_object() {
            st = json!({});
        }
        let idx = st.as_object_mut().unwrap().entry("index").or_insert_with(|| json!({}));
        if let Some(o) = idx.as_object_mut() {
            o.insert("live_off".into(), json!(off));
        }
        self.set_settings(st)?;
        if on {
            self.rescan(loc);
        } else if let Some(slot) = self.inner.indexes.lock().unwrap().get(loc) {
            slot.epoch.fetch_add(1, Ordering::SeqCst); // the live worker sees a newer epoch and exits
        }
        Ok(())
    }

    fn index_file(&self, uuid: &str) -> PathBuf {
        self.inner.dir.join("index").join(format!("{uuid}.bin"))
    }

    fn set_index_status(&self, slot: &Slot, state: &str, count: usize, message: &str, location: &str) {
        let st = IndexStatus { location: location.into(), state: state.into(), count, message: message.into(), scan_method: slot.scan_method.lock().unwrap().clone(), scan_ms: slot.scan_ms.load(Ordering::Relaxed) };
        *slot.status.lock().unwrap() = st.clone();
        self.emit("index:update", json!(st));
    }

    /// Load the saved index of this volume (or walk it) on a worker thread. `force` ignores the saved copy.
    pub fn start_index(&self, loc: &str, force: bool) {
        if !self.index_enabled() {
            return;
        }
        self.dlog(&format!("start_index {loc} force={force}"));
        let first = IndexStatus { location: loc.into(), state: "building".into(), ..Default::default() };
        let slot = Arc::new(Slot { idx: RwLock::new(None), status: Mutex::new(first), cancel: CancelToken::new(), epoch: AtomicU64::new(0), scan_ms: AtomicU64::new(0), scanned_at: AtomicU64::new(0), last_error: Mutex::new(String::new()), scan_method: Mutex::new(String::new()), scan_note: Mutex::new(String::new()), live: std::sync::atomic::AtomicBool::new(false), retries: AtomicUsize::new(0) });
        if let Some(old) = self.inner.indexes.lock().unwrap().insert(loc.to_string(), slot.clone()) {
            old.cancel.cancel();
        }
        let (svc, loc) = (self.clone(), loc.to_string());
        std::thread::spawn(move || svc.run_index(&loc, &slot, force));
    }

    /// Scan `loc` again. The index being served stays searchable until the new one is ready (unlike
    /// [`start_index`](Self::start_index) with `force`, which starts from an empty slot).
    pub fn rescan(&self, loc: &str) {
        self.dlog(&format!("rescan {loc}"));
        let slot = self.inner.indexes.lock().unwrap().get(loc).cloned();
        match slot {
            Some(slot) if self.index_enabled() => {
                let (svc, loc) = (self.clone(), loc.to_string());
                std::thread::spawn(move || svc.run_index(&loc, &slot, true));
            }
            _ => self.start_index(loc, true),
        }
    }

    /// [`rescan`](Self::rescan) every index that exists.
    pub fn rescan_all(&self) {
        let locs: Vec<String> = self.inner.indexes.lock().unwrap().keys().cloned().collect();
        for l in locs {
            self.rescan(&l);
        }
    }

    fn run_index(&self, loc: &str, slot: &Arc<Slot>, force: bool) {
        let epoch = slot.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        self.dlog(&format!("run_index {loc} force={force} epoch={epoch}"));
        let Some(mut src) = self.index_source(loc) else {
            // a PC drive with no source is one that cannot be read (yet)
            if loc.starts_with("pc:") && !slot.cancel.is_cancelled() {
                self.scan_failed(loc, slot, epoch, force, "The drive cannot be read.");
            }
            return;
        };
        let (uuid, xid) = src.identity();
        let file = self.index_file(&uuid);
        // follow changes from now on: those that arrive during the scan are applied once its index is installed
        #[cfg(windows)]
        let live = if !self.live_enabled(loc) {
            None
        } else {
            let (tx, rx) = std::sync::mpsc::channel();
            let tx = Mutex::new(tx);
            src.watch(Box::new(move |c| {
                let _ = tx.lock().unwrap().send(c);
            }))
            .map(|w| (w, rx))
        };
        let mut stale = false;
        if let Some(cur) = slot.idx.read().unwrap().as_ref() {
            src.size_hint(cur.capacity_hint()); // a rescan of a drive we already hold: same size, give or take
        }
        if !force {
            if let Ok(c) = Index::load(&file) {
                if c.uuid == uuid {
                    src.size_hint(c.capacity_hint());
                    let fresh = c.xid == xid;
                    let n = c.count();
                    *slot.idx.write().unwrap() = Some(c);
                    if fresh {
                        slot.retries.store(0, Ordering::SeqCst);
                        self.set_index_status(slot, "ready", n, "", loc);
                        return;
                    }
                    stale = true;
                    self.set_index_status(slot, "stale", n, "The disk changed since the last scan; updating.", loc);
                }
            }
        }
        if !stale {
            self.set_index_status(slot, "building", 0, "", loc);
        }
        let mut last = Instant::now();
        let scan_started = Instant::now();
        // whatever the slot is already serving (the stale saved copy just loaded above, or an older scan still
        // live during a forced rescan) is `full_scan`'s chance to skip the parts that did not actually change;
        // held only for the scan itself, well clear of the write lock taken once it is done, below
        // ...but only when it was built under the same skip rules, else a folder that is skipped now would be carried over
        let sig = src.rules_sig();
        let reuse = sig.is_empty() || self.scan_sig(loc).as_deref() == Some(sig.as_str());
        let g = slot.idx.read().unwrap();
        let built = src.full_scan(
            &uuid,
            xid,
            &slot.cancel,
            &mut |n| {
                if last.elapsed().as_millis() > 250 {
                    last = Instant::now();
                    let st = IndexStatus { location: loc.into(), state: if stale { "stale" } else { "building" }.into(), count: n, message: String::new(), ..Default::default() };
                    self.emit("index:update", json!(st));
                }
            },
            if reuse { g.as_ref() } else { None },
        );
        drop(g);
        match built {
            Ok(mut i) => {
                i.compute_folder_sizes(); // folders carry the size of what is in them (size: and sorting see it)
                i.shrink(); // a scan leaves a third of every array unused; give it back
                // a scan that was replaced or switched off meanwhile must not touch the slot or the file
                if slot.cancel.is_cancelled() {
                    return;
                }
                let n = i.count();
                let _ = i.save(&file);
                *slot.idx.write().unwrap() = Some(i);
                if !sig.is_empty() {
                    self.set_scan_sig(loc, &sig);
                }
                slot.scan_ms.store(scan_started.elapsed().as_millis() as u64, Ordering::Relaxed);
                slot.scanned_at.store(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()), Ordering::Relaxed);
                slot.last_error.lock().unwrap().clear();
                slot.retries.store(0, Ordering::SeqCst);
                #[cfg(windows)]
                self.dlog(&format!("scan done {loc}: {} items, {} ms, {}, index {} MB, process working set {} MB", n, slot.scan_ms.load(Ordering::Relaxed), src.scan_method(), slot.idx.read().unwrap().as_ref().map_or(0, |i| i.memory_bytes()) >> 20, totality_win::working_set_bytes() >> 20));
                #[cfg(not(windows))]
                self.dlog(&format!("scan done {loc}: {} items, {} ms, {}", n, slot.scan_ms.load(Ordering::Relaxed), src.scan_method()));
                *slot.scan_method.lock().unwrap() = src.scan_method().to_string();
                *slot.scan_note.lock().unwrap() = src.scan_note();
                self.set_index_status(slot, "ready", n, "", loc);
                #[cfg(windows)]
                if let Some((w, rx)) = live {
                    let (svc, loc, slot) = (self.clone(), loc.to_string(), slot.clone());
                    std::thread::spawn(move || svc.live_loop(loc, slot, epoch, rx, w, file));
                }
            }
            Err(Error::Cancelled) => {}
            Err(e) => {
                if !slot.cancel.is_cancelled() {
                    self.scan_failed(loc, slot, epoch, force, &e.to_string());
                }
            }
        }
    }

    /// Show and log a failed scan, then try it again after a while, unless the slot was replaced, dropped or
    /// rescanned meanwhile.
    fn scan_failed(&self, loc: &str, slot: &Arc<Slot>, epoch: u64, force: bool, message: &str) {
        let n = slot.idx.read().unwrap().as_ref().map_or(0, Index::count);
        let tried = slot.retries.fetch_add(1, Ordering::SeqCst);
        let wait = SCAN_RETRY_SECS.get(tried).copied();
        let next = wait.map_or_else(|| "giving up".to_string(), |s| format!("retrying in {s} s"));
        self.dlog(&format!("scan failed {loc} epoch={epoch}: {message} ({next})"));
        *slot.last_error.lock().unwrap() = message.to_string();
        self.set_index_status(slot, "error", n, message, loc);
        let Some(wait) = wait else {
            slot.retries.store(0, Ordering::SeqCst); // a later rescan gets its own tries
            return;
        };
        let (svc, loc, slot) = (self.clone(), loc.to_string(), slot.clone());
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(wait));
            if !slot.cancel.is_cancelled() && slot.epoch.load(Ordering::SeqCst) == epoch {
                svc.run_index(&loc, &slot, force);
            }
        });
    }

    /// Keep a walked index current: apply file-system changes as they arrive (batched about every 150 ms), compact
    /// it when many items died, save it every `INDEX_SAVE_EVERY` while it changes, and rescan when events were lost.
    ///
    /// A save rewrites the whole index (76 MB for a 2.4 M-item C:), and on the system drive something always
    /// changes, so saving once a minute kept the disk writing about 1.3 MB/s for ever. Every drive is rescanned at
    /// start anyway, so the saved copy only has to be roughly current: it is written far less often, and changes
    /// inside the app's own folders (its data folder and WebView storage) are ignored, because writing the index or
    /// its log there counted as a change and kept asking for the next save.
    /// Runs until the slot is cancelled (replaced, switched off, unplugged).
    #[cfg(windows)]
    fn live_loop(&self, loc: String, slot: Arc<Slot>, epoch: u64, rx: std::sync::mpsc::Receiver<totality_win::watch::Change>, live: LiveWatch, file: PathBuf) {
        use totality_win::watch::Change;
        use std::sync::mpsc::RecvTimeoutError;
        let filter = totality_win::walk::Filter::new(&live.opts);
        // `live` shows in the diagnostics for as long as this worker runs
        struct LiveFlag(Arc<Slot>);
        impl Drop for LiveFlag {
            fn drop(&mut self) {
                self.0.live.store(false, Ordering::Relaxed);
            }
        }
        slot.live.store(true, Ordering::Relaxed);
        let _flag = LiveFlag(slot.clone());
        let (mut dirty, mut last_save, mut last_status) = (false, Instant::now(), Instant::now());
        let mut shown = 0usize;
        // the app's own folders on this drive, as index paths ("users/x/appdata/roaming/totality")
        let own: Vec<String> = [Some(self.inner.dir.clone()), std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("local.totality"))]
            .into_iter()
            .flatten()
            .filter_map(|d| d.strip_prefix(&live.root).ok().map(|r| r.to_string_lossy().replace('\\', "/").to_lowercase()))
            .filter(|r| !r.is_empty())
            .collect();
        let is_own = |p: &str| {
            let p = p.to_lowercase();
            own.iter().any(|o| p == *o || p.starts_with(&format!("{o}/")))
        };
        // load of the last 10 s: batches, events, time spent applying them
        let (mut win_start, mut win_batches, mut win_events, mut win_busy) = (Instant::now(), 0u32, 0usize, std::time::Duration::ZERO);
        loop {
            if win_start.elapsed().as_secs() >= 10 {
                if win_events > 0 {
                    self.dlog(&format!("live {loc}: {win_events} events in {win_batches} batches, {} ms busy of {} ms", win_busy.as_millis(), win_start.elapsed().as_millis()));
                }
                (win_start, win_batches, win_events, win_busy) = (Instant::now(), 0, 0, std::time::Duration::ZERO);
            }
            if slot.cancel.is_cancelled() || slot.epoch.load(Ordering::SeqCst) != epoch {
                return;
            }
            let first = match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if let Some(c) = first {
                // collect the rest of the burst, so a thousand events cost one pass
                let mut batch = vec![c];
                let deadline = Instant::now() + std::time::Duration::from_millis(150);
                while batch.len() < 50_000 {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match rx.recv_timeout(left) {
                        Ok(c) => batch.push(c),
                        Err(_) => break,
                    }
                }
                batch.dedup();
                batch.retain(|c| match c {
                    Change::Created(p) | Change::Removed(p) | Change::Modified(p) => !is_own(p),
                    Change::Renamed(a, b) => !(is_own(a) && is_own(b)),
                    Change::Overflow | Change::Lost => true,
                });
                if batch.is_empty() {
                    continue; // only the app's own files changed
                }
                let busy_from = Instant::now();
                win_batches += 1;
                win_events += batch.len();
                let (mut lost, mut scans) = (false, Vec::<String>::new());
                for chunk in batch.chunks(1000) {
                    // the write lock is held for at most 1000 changes, so searches are never blocked for long
                    let mut g = slot.idx.write().unwrap();
                    let Some(idx) = g.as_mut() else { continue };
                    for c in chunk {
                        match c {
                            Change::Overflow | Change::Lost => {
                                lost = true;
                                self.dlog(&format!("live {loc}: got {c:?}, watcher problem code {:#x} (0x1... re-issue failed, 0x2... wait failed, 0x3... empty answer; low bits = Win32 error)", totality_win::watch::LAST_PROBLEM.load(Ordering::Relaxed)));
                            }
                            other => apply_change(idx, &live, &filter, other, &mut scans),
                        }
                    }
                    dirty = true;
                }
                // folders that appeared are read outside the lock, then merged in (items the events already added stay)
                for rel in scans {
                    if slot.cancel.is_cancelled() {
                        return;
                    }
                    let opts = totality_win::walk::WalkOptions { root_excludes: false, ..live.opts.clone() };
                    let full = live.root.join(rel.replace('/', "\\"));
                    if let Ok(frag) = totality_win::walk::walk(&full, "", 0, &opts, &|| slot.cancel.is_cancelled(), &|_| {}) {
                        if let Some(idx) = slot.idx.write().unwrap().as_mut() {
                            if let Some(id) = idx.find_cached(&rel) {
                                idx.merge(id, &frag);
                            }
                        }
                    }
                }
                {
                    let mut g = slot.idx.write().unwrap();
                    if let Some(idx) = g.as_mut() {
                        idx.drop_child_cache();
                        if idx.dead_count() > 5000 && idx.dead_count() * 5 > idx.count() {
                            idx.compact();
                        }
                    }
                }
                win_busy += busy_from.elapsed();
                if lost {
                    self.dlog(&format!("live {loc}: events lost or watch ended, rescanning"));
                    // some events were lost (or the watch ended): rescan in the background; this index keeps serving
                    // until the new one is ready, and the rescan starts a new watch of its own
                    let (svc, slot2, loc2) = (self.clone(), slot.clone(), loc.clone());
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        svc.run_index(&loc2, &slot2, true);
                    });
                    return;
                }
                let n = slot.idx.read().unwrap().as_ref().map_or(0, Index::count);
                if n != shown && last_status.elapsed().as_millis() > 1000 {
                    shown = n;
                    last_status = Instant::now();
                    self.set_index_status(&slot, "ready", n, "", &loc);
                }
            }
            if dirty && last_save.elapsed() >= INDEX_SAVE_EVERY {
                if let Some(idx) = slot.idx.read().unwrap().as_ref() {
                    let _ = idx.save(&file);
                }
                dirty = false;
                last_save = Instant::now();
            }
        }
    }

    /// Where the index of `loc` comes from: a registered folder, a PC drive walk, or a connected Mac volume.
    fn index_source(&self, loc: &str) -> Option<Box<dyn IndexSource>> {
        #[cfg(windows)]
        {
            if let Some(root) = self.inner.dir_roots.lock().unwrap().get(loc).cloned() {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                root.hash(&mut h);
                return Some(Box::new(WalkSource { root, key: format!("dir-{:016x}", h.finish()), opts: self.walk_options(), method: "walk", note: String::new() }));
            }
            if let Some(d) = loc.strip_prefix("pc:") {
                let root = format!("{d}\\");
                let serial = totality_win::volume_serial(&root)?;
                return Some(Box::new(WalkSource { root: PathBuf::from(root), key: format!("pc-{serial:08x}"), opts: self.walk_options(), method: "walk", note: String::new() }));
            }
        }
        self.vol(loc).ok().map(|vol| Box::new(ApfsSource { vol }) as Box<dyn IndexSource>)
    }

    /// Register a folder as an index location `loc` (an id such as `dir:test`). For tests.
    #[doc(hidden)]
    pub fn register_dir_index(&self, loc: &str, root: PathBuf) {
        self.inner.dir_roots.lock().unwrap().insert(loc.to_string(), root);
    }

    /// `index` settings: `{pc_drives: ["C:"], exclude: ["node_modules"], skip_junk: true, include_hidden: true, ntfs: true}`.
    #[cfg(windows)]
    fn walk_options(&self) -> totality_win::walk::WalkOptions {
        let st = self.get_settings();
        let ix = st.get("index");
        let mut exclude: Vec<String> = ix.and_then(|i| i.get("exclude")).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
        if ix.and_then(|i| i.get("skip_junk")).and_then(Value::as_bool).unwrap_or(true) {
            exclude.extend(junk_excludes());
        }
        totality_win::walk::WalkOptions {
            exclude,
            include_hidden: ix.and_then(|i| i.get("include_hidden")).and_then(Value::as_bool).unwrap_or(true),
            ntfs: ix.and_then(|i| i.get("ntfs")).and_then(Value::as_bool).unwrap_or(true),
            ..Default::default()
        }
    }

    /// Once after an update that changed what is skipped by default, scan the existing indexes again so the change shows
    /// (an index built before it still holds the skipped folders and their memory).
    pub fn apply_default_skips_once(&self) {
        const VERSION: u64 = 1;
        let mut st = self.get_settings();
        if st.get("index").and_then(|i| i.get("junk_v")).and_then(Value::as_u64).unwrap_or(0) >= VERSION {
            return;
        }
        if !st.get("index").is_some_and(Value::is_object) {
            st["index"] = json!({});
        }
        st["index"]["junk_v"] = json!(VERSION);
        if self.set_settings(st).is_ok() {
            self.rescan_all();
        }
    }

    /// PC drives that are to be indexed: the `index.pc_drives` setting, else every fixed drive.
    pub fn index_drives(&self) -> Vec<String> {
        #[cfg(windows)]
        {
            let all = totality_win::list_pc_drives();
            let chosen: Option<Vec<String>> = self.get_settings().get("index").and_then(|i| i.get("pc_drives")).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_uppercase())).collect());
            match chosen {
                Some(c) => all.into_iter().map(|d| d.letter).filter(|l| c.contains(l)).collect(),
                None => all.into_iter().filter(|d| !d.removable).map(|d| d.letter).collect(),
            }
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    }

    /// Make the running PC indexes match the settings: start the wanted drives that have none yet, drop the
    /// ones that are switched off or unplugged. Safe to call often (startup, plug/unplug, settings change).
    pub fn sync_pc_indexes(&self) {
        let _one_at_a_time = self.inner.index_sync.lock().unwrap();
        let want: Vec<String> = if self.index_enabled() { self.index_drives().into_iter().map(|l| format!("pc:{l}")).collect() } else { Vec::new() };
        let running: Vec<String> = self.inner.indexes.lock().unwrap().keys().filter(|k| k.starts_with("pc:")).cloned().collect();
        for loc in &running {
            if !want.contains(loc) {
                self.dlog(&format!("sync_pc_indexes: {loc} not wanted any more (wanted: {want:?}), dropping it"));
                if let Some(slot) = self.inner.indexes.lock().unwrap().remove(loc) {
                    slot.cancel.cancel();
                }
                self.emit("index:update", json!(IndexStatus { location: loc.clone(), state: "off".into(), ..Default::default() }));
            }
        }
        for loc in want {
            if !running.contains(&loc) {
                self.start_index(&loc, false);
            }
        }
    }

    /// After a write below `paths` on an APFS disk: re-read just those subtrees into the index.
    fn index_refresh(&self, loc: &str, paths: Vec<String>) {
        let Some(slot) = self.inner.indexes.lock().unwrap().get(loc).cloned() else { return };
        let (svc, loc) = (self.clone(), loc.to_string());
        std::thread::spawn(move || {
            let Ok(vol) = svc.vol(&loc) else { return };
            let uuid = match slot.idx.read().unwrap().as_ref() {
                Some(i) => i.uuid.clone(),
                None => return, // still building: the scan will see the new state
            };
            for p in paths {
                let Ok(p) = clean_rel(&p) else { continue };
                if p.is_empty() {
                    continue;
                }
                let stat = vol.lock().unwrap().stat(&p);
                let Ok(stat) = stat else { continue };
                let frag = match &stat {
                    Some((ino, e)) if e.is_dir() => Index::walk(
                        &uuid,
                        0,
                        *ino,
                        |i| {
                            slot.cancel.check()?;
                            let kids = vol.lock().unwrap().children(i)?;
                            Ok::<_, Error>(kids.into_iter().map(|(i, e)| Child { ino: i, is_dir: e.is_dir(), size: e.size, mtime: e.mtime, name: e.name }).collect())
                        },
                        |_| {},
                    )
                    .ok(),
                    _ => None,
                };
                // folders the write created on the way (e.g. a new destination folder) are not indexed yet
                let mut missing: Vec<(String, u64, i64)> = Vec::new();
                let mut prefix = String::new();
                for comp in common::dirname(&p).split('/').filter(|c| !c.is_empty()) {
                    prefix = join(&prefix, comp);
                    let known = slot.idx.read().unwrap().as_ref().is_some_and(|i| i.find(&prefix).is_some());
                    if !known {
                        let mtime = vol.lock().unwrap().stat(&prefix).ok().flatten().map_or(0, |(_, e)| e.mtime);
                        missing.push((prefix.clone(), 0, mtime));
                    }
                }
                let mut g = slot.idx.write().unwrap();
                let Some(idx) = g.as_mut() else { return };
                for (m, _, mtime) in &missing {
                    if idx.find(m).is_none() {
                        if let Some(par) = idx.find(common::dirname(m)) {
                            idx.add(par, common::basename(m), true, 0, *mtime);
                        }
                    }
                }
                let Some(parent) = idx.find(common::dirname(&p)) else { continue };
                if let Some(old) = idx.find(&p) {
                    idx.remove(old);
                }
                if let Some((_, e)) = &stat {
                    let id = idx.add(parent, common::basename(&p), e.is_dir(), e.size, e.mtime);
                    if let Some(f) = &frag {
                        idx.graft(id, f);
                    }
                }
            }
            let (_, xid) = vol.lock().unwrap().identity();
            let mut g = slot.idx.write().unwrap();
            if let Some(idx) = g.as_mut() {
                idx.xid = xid;
                let _ = idx.save(&svc.index_file(&uuid));
                let n = idx.count();
                drop(g);
                svc.set_index_status(&slot, "ready", n, "", &loc);
            }
        });
    }

    /// Is there an item at `path` in the index of `location`? (what the query endpoint checks before it opens anything)
    pub fn index_has(&self, location: &str, path: &str) -> bool {
        let slot = self.inner.indexes.lock().unwrap().get(location).cloned();
        slot.is_some_and(|s| s.idx.read().unwrap().as_ref().is_some_and(|i| i.find(path).is_some_and(|id| id != 0)))
    }

    /// Everything worth pasting into a bug report: versions, memory, and per index the item count, size in memory,
    /// last scan (how long, when), last error and whether live updates are running.
    pub fn diagnostics(&self) -> Value {
        let labels: HashMap<String, String> = self.list_locations().into_iter().map(|l| (l.id, l.label)).collect();
        let mut keys: Vec<(String, Arc<Slot>)> = self.inner.indexes.lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        let indexes: Vec<Value> = keys
            .into_iter()
            .map(|(loc, slot)| {
                let st = slot.status.lock().unwrap().clone();
                let (items, mem, dead, uuid) = slot.idx.read().unwrap().as_ref().map_or((0, 0, 0, String::new()), |i| (i.count(), i.memory_bytes(), i.dead_count(), i.uuid.clone()));
                let file = self.index_file(&uuid);
                let md = std::fs::metadata(&file).ok();
                json!({
                    "location": loc,
                    "label": labels.get(&loc).cloned().unwrap_or_else(|| loc.clone()),
                    "state": st.state,
                    "items": items,
                    "memory_bytes": mem,
                    "dead_items": dead,
                    "scan_ms": slot.scan_ms.load(Ordering::Relaxed),
                    "scanned_at": slot.scanned_at.load(Ordering::Relaxed),
                    "last_error": slot.last_error.lock().unwrap().clone(),
                    "scan_method": slot.scan_method.lock().unwrap().clone(),
                    "scan_note": slot.scan_note.lock().unwrap().clone(),
                    "live_updates": slot.live.load(Ordering::Relaxed),
                    "live_wanted": self.live_enabled(&loc),
                    "file_bytes": md.as_ref().map_or(0, |m| m.len()),
                })
            })
            .collect();
        #[cfg(windows)]
        let (admin, working_set) = (totality_win::is_admin(), totality_win::working_set_bytes());
        #[cfg(not(windows))]
        let (admin, working_set) = (false, 0u64);
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "admin": admin,
            "data_dir": self.inner.dir.to_string_lossy(),
            "working_set_bytes": working_set,
            "index_enabled": self.index_enabled(),
            "indexes": indexes,
        })
    }

    pub fn index_status(&self) -> Vec<IndexStatus> {
        let mut v: Vec<IndexStatus> = self.inner.indexes.lock().unwrap().values().map(|s| s.status.lock().unwrap().clone()).collect();
        v.sort_by(|a, b| a.location.cmp(&b.location));
        v
    }

    /// Search the index of one location, of all PC drives (`@pc`), of all Mac disks (`@mac`) or of everything
    /// (`None`). Best matches first.
    pub fn search(&self, location: Option<&str>, query: &str, limit: usize) -> Vec<SearchHit> {
        self.search_page(location, query, "rank", false, limit).hits
    }

    /// Like [`search`](Self::search), ordered by `sort` (`rank` | `name` | `path` | `size` | `date` | `ext`), with the
    /// number of all matches and the character ranges of each name that the words matched. `limit` is capped at
    /// 10 000. A `content:` query returns the candidate count and a `content_job`; its matches follow as
    /// `search:content` events (see `content.rs`).
    pub fn search_page(&self, location: Option<&str>, query: &str, sort: &str, desc: bool, limit: usize) -> SearchPage {
        let q = Query::parse(query);
        if let Some(e) = q.error() {
            return SearchPage { total: 0, hits: Vec::new(), error: Some(e.to_string()), content_job: None };
        }
        let spec = SortSpec::parse(sort, desc);
        let limit = limit.min(10_000);
        let slots: Vec<(String, Arc<Slot>)> = self
            .inner
            .indexes
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| match location {
                None => true,
                Some("@pc") => k.starts_with("pc:"),
                Some("@mac") => !k.starts_with("pc:"),
                Some(l) => l == k.as_str(),
            })
            .filter(|(k, _)| q.accepts_drive(k)) // `parent:C:\x` only applies to C:
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Some(text) = q.content().map(String::from) {
            return self.content_page(&q, &text, slots, spec);
        }
        let mut total = 0;
        let mut all: Vec<(totality_index::Hit, String)> = Vec::new();
        for (loc, slot) in slots {
            if let Some(idx) = slot.idx.read().unwrap().as_ref() {
                let r = idx.search_sorted_in(&q, spec, limit, index_root(&loc));
                total += r.total;
                all.extend(r.hits.into_iter().map(|h| (h, loc.clone())));
            }
        }
        all.sort_by(|a, b| spec.cmp_hits(&a.0, &b.0).then_with(|| a.1.cmp(&b.1)));
        all.truncate(limit);
        let hits = all.into_iter().map(|(h, location)| SearchHit { location, ranges: q.highlight(&h.name).into_iter().map(|(a, b)| [a, b]).collect(), path: h.path, name: h.name, is_dir: h.is_dir, size: h.size, mtime: h.mtime }).collect();
        SearchPage { total, hits, error: None, content_job: None }
    }

    // -- settings ------------------------------------------------------------------------------------
    pub fn get_settings(&self) -> Value {
        std::fs::read_to_string(self.inner.dir.join("settings.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!({}))
    }

    /// The skip rules the saved index of `loc` was built under (`index.scan_sigs`), see [`IndexSource::rules_sig`].
    fn scan_sig(&self, loc: &str) -> Option<String> {
        self.get_settings().get("index")?.get("scan_sigs")?.get(loc)?.as_str().map(String::from)
    }

    fn set_scan_sig(&self, loc: &str, sig: &str) {
        let mut st = self.get_settings();
        if !st.get("index").is_some_and(Value::is_object) {
            st["index"] = json!({});
        }
        if !st["index"].get("scan_sigs").is_some_and(Value::is_object) {
            st["index"]["scan_sigs"] = json!({});
        }
        st["index"]["scan_sigs"][loc] = json!(sig);
        let _ = self.set_settings(st);
    }

    pub fn set_settings(&self, mut v: Value) -> SResult<()> {
        // what the app keeps in the index settings by itself survives the page saving its own, older copy of them
        let old = self.get_settings();
        for key in ["junk_v", "scan_sigs"] {
            if let Some(val) = old.get("index").and_then(|i| i.get(key)).cloned() {
                if v.get("index").is_some_and(Value::is_object) && v["index"].get(key).is_none() {
                    v["index"][key] = val;
                }
            }
        }
        // the sidebar's pins are changed only through add_pin / remove_pin: a page's copy of them may be older (the
        // quick window pinned something since), so the one on disk always wins
        if v.is_object() {
            match old.get("sidebar") {
                Some(s) => v["sidebar"] = s.clone(),
                None => {
                    v.as_object_mut().unwrap().remove("sidebar");
                }
            }
        }
        self.write_settings(&v)
    }

    /// Save the settings as they are (the service's own changes, which need no protecting from older copies).
    fn write_settings(&self, v: &Value) -> SResult<()> {
        let tmp = self.inner.dir.join("settings.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&v).map_err(|e| ServiceError::new("Apfs", e.to_string()))?)?;
        std::fs::rename(tmp, self.inner.dir.join("settings.json"))?;
        Ok(())
    }

    /// Whether WinFsp is installed (Mount as drive is enabled only then).
    pub fn winfsp_installed(&self) -> bool {
        #[cfg(windows)]
        {
            totality_win::winfsp_install_dir().is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

#[cfg(windows)]
fn pack_rgba(i: totality_win::shell::Rgba) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + i.data.len());
    v.extend_from_slice(&i.w.to_le_bytes());
    v.extend_from_slice(&i.h.to_le_bytes());
    v.extend_from_slice(&i.data);
    v
}

#[cfg(windows)]
fn b64(d: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::with_capacity(d.len().div_ceil(3) * 4);
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        o.push(T[(n >> 18) as usize & 63] as char);
        o.push(T[(n >> 12) as usize & 63] as char);
        o.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        o.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    o
}

/// Menu entries as JSON. At the top level the verbs the app already has itself are dropped, and separators are
/// tidied so there are none at the ends or doubled.
#[cfg(windows)]
fn menu_json(items: &[totality_win::shell::MenuItem], top: bool) -> Vec<Value> {
    const OWN: [&str; 6] = ["open", "copy", "delete", "rename", "properties", "paste"];
    let mut out: Vec<Value> = Vec::new();
    for i in items {
        if top && (OWN.contains(&i.verb.as_str()) || i.label.eq_ignore_ascii_case("open with")) {
            continue;
        }
        if i.separator {
            if out.last().is_some_and(|l| l["sep"] != true) {
                out.push(json!({"sep": true}));
            }
            continue;
        }
        let icon = i.icon.as_ref().filter(|ic| ic.w <= 64 && ic.h <= 64).map(|ic| json!({"w": ic.w, "h": ic.h, "rgba": b64(&ic.data)}));
        out.push(json!({"id": i.id, "label": i.label, "disabled": i.disabled, "verb": i.verb, "icon": icon, "sub": menu_json(&i.sub, false), "expand": i.expand}));
    }
    while out.last().is_some_and(|l| l["sep"] == true) {
        out.pop();
    }
    out
}

/// rclone's wording for a folder that does not exist (yet).
fn is_missing_dir(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("directory not found") || m.contains("not found") || m.contains("doesn't exist") || m.contains("does not exist")
}

fn is_dir_in(vol: &mut dyn Vol, base: &str, name: &str) -> totality_core::Result<bool> {
    let key = common::key(name);
    Ok(vol.listdir(base)?.iter().any(|e| common::key(&e.name) == key && e.is_dir()))
}

/// "name (2).ext" style unique name against lower-cased NFC names in `taken`.
pub fn unique_name(taken: &HashSet<String>, n: &str) -> String {
    let dot = n.rfind('.').filter(|&i| i > 0);
    let (stem, ext) = dot.map_or((n, ""), |i| n.split_at(i));
    (2..).map(|i| format!("{stem} ({i}){ext}")).find(|c| !taken.contains(&common::key(c).to_lowercase())).unwrap()
}

/// Recursive PC-to-PC copy with byte progress and cancel between chunks.
fn copy_local(sroot: &Path, droot: &Path, top: &[(String, String)], progress: &dyn Progress, cancel: &CancelToken) -> SResult<()> {
    fn walk(p: &Path, rel: &str, out: &mut Vec<(PathBuf, String, bool, u64)>) -> std::io::Result<()> {
        let md = std::fs::metadata(p)?;
        out.push((p.to_path_buf(), rel.to_string(), md.is_dir(), md.len()));
        if md.is_dir() {
            let mut kids: Vec<_> = std::fs::read_dir(p)?.collect::<std::io::Result<_>>()?;
            kids.sort_by_key(|e| e.file_name());
            for k in kids {
                walk(&k.path(), &format!("{rel}/{}", k.file_name().to_string_lossy()), out)?;
            }
        }
        Ok(())
    }
    let mut items = Vec::new();
    for (s, d) in top {
        let mut v = Vec::new();
        walk(&sroot.join(s), d, &mut v)?;
        items.extend(v);
    }
    let bytes_total: u64 = items.iter().filter(|i| !i.2).map(|i| i.3).sum();
    let files_total = items.iter().filter(|i| !i.2).count() as u32;
    let (mut done, mut files_done) = (0u64, 0u32);
    progress.update(&ProgressInfo { phase: Phase::Preparing, bytes_done: 0, bytes_total, files_done: 0, files_total, current: "" });
    std::fs::create_dir_all(droot)?;
    let mut buf = vec![0u8; 1 << 20];
    for (src, rel, is_dir, _) in &items {
        cancel.check()?;
        let target = droot.join(rel.replace('/', "\\"));
        if *is_dir {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        let mut r = std::fs::File::open(src)?;
        let mut w = std::fs::File::create(&target)?;
        loop {
            use std::io::{Read, Write};
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
            done += n as u64;
            if cancel.is_cancelled() {
                drop(w);
                let _ = std::fs::remove_file(&target);
                return Err(Error::Cancelled.into());
            }
            progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done: done, bytes_total, files_done, files_total, current: rel });
        }
        if let Ok(m) = std::fs::metadata(src).and_then(|m| m.modified()) {
            let _ = w.set_modified(m);
        }
        files_done += 1;
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod ntfs_choice_tests {
    use super::*;
    use totality_win::walk::WalkOptions;

    #[test]
    fn fast_scan_only_for_elevated_drive_roots_with_the_setting_on() {
        let on = WalkOptions::default();
        let off = WalkOptions { ntfs: false, ..Default::default() };
        assert_eq!(ntfs_drive(&on, true, Path::new(r"C:\")).as_deref(), Some("C:"));
        assert_eq!(ntfs_drive(&on, false, Path::new(r"C:\")), None, "not elevated: walk");
        assert_eq!(ntfs_drive(&off, true, Path::new(r"C:\")), None, "index.ntfs=false: walk");
        assert_eq!(ntfs_drive(&on, true, Path::new(r"C:\Users")), None, "folder: walk");
        assert_eq!(ntfs_drive(&on, true, &std::env::temp_dir()), None, "dir: test roots walk");
    }
}

/// Folders nobody searches that hold huge numbers of files: dependency and build caches, version control data, browser
/// caches and Windows internals. Skipped by default (`index.skip_junk`), on top of the person's own list.
#[cfg(windows)]
fn junk_excludes() -> Vec<String> {
    let mut v: Vec<String> = ["node_modules", ".git", ".svn", ".hg", "__pycache__", ".pytest_cache", ".mypy_cache", ".gradle", ".cache", ".next", ".venv", "site-packages", "Code Cache", "GPUCache", "CacheStorage", "Service Worker", "INetCache"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for (var, sub) in [("SystemRoot", "WinSxS"), ("SystemRoot", "Installer"), ("SystemRoot", "SoftwareDistribution"), ("SystemRoot", "Temp"), ("ProgramData", "Package Cache"), ("USERPROFILE", ".cargo\\registry"), ("USERPROFILE", ".rustup")] {
        if let Some(base) = std::env::var_os(var) {
            v.push(format!("{}\\{}", base.to_string_lossy().trim_end_matches('\\'), sub));
        }
    }
    v
}

/// Bot tokens typed one after another, separated by commas, spaces or new lines.
fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace()).filter(|t| !t.is_empty()).map(String::from).collect()
}

/// What the Swarm screen sends, checked: the services to save and the passphrase.
fn swarm_services(input: &Value) -> Result<(Value, String), &'static str> {
    let text = |path: &str| input.pointer(path).and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
    let passphrase = text("/passphrase");
    if passphrase.chars().count() < 12 {
        return Err("Give an encryption passphrase of at least 12 characters. Without it nobody can read the files again.");
    }
    let mut out = serde_json::Map::new();
    let (bots, chat) = (tokens(&text("/telegram/bot_tokens")), text("/telegram/chat_id"));
    if !(bots.is_empty() && chat.is_empty()) {
        let (Ok(chat), false) = (chat.parse::<i64>(), bots.is_empty()) else { return Err("Telegram needs a bot token and the chat ID, which is a number.") };
        out.insert("telegram".into(), json!({"bot_tokens": bots, "chat_id": chat}));
    }
    let (bots, channel) = (tokens(&text("/discord/bot_tokens")), text("/discord/channel_id"));
    if !(bots.is_empty() && channel.is_empty()) {
        if bots.is_empty() || channel.is_empty() || !channel.chars().all(|c| c.is_ascii_digit()) {
            return Err("Discord needs a bot token and the channel ID, which is a number.");
        }
        out.insert("discord".into(), json!({"bot_tokens": bots, "channel_id": channel}));
    }
    let (keys, repo) = (tokens(&text("/github/tokens")), text("/github/repo"));
    if !(keys.is_empty() && repo.is_empty()) {
        let repo = repo.trim_start_matches("https://github.com/").trim_end_matches('/').trim_end_matches(".git").to_string();
        let plain = |s: &str| !s.is_empty() && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        if keys.is_empty() || repo.split_once('/').is_none_or(|(owner, name)| !plain(owner) || !plain(name)) {
            return Err("GitHub needs an access token and the repository as owner/name.");
        }
        out.insert("github".into(), json!({"tokens": keys, "repo": repo}));
    }
    let (access, secret, item) = (text("/archive/access_key"), text("/archive/secret_key"), text("/archive/item"));
    if !(access.is_empty() && secret.is_empty() && item.is_empty()) {
        if access.is_empty() || secret.is_empty() || item.is_empty() || !item.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
            return Err("Archive.org needs the access key, the secret key and an item name (letters, numbers, - _ .).");
        }
        out.insert("archive".into(), json!({"access_key": access, "secret_key": secret, "item": item}));
    }
    if out.is_empty() {
        return Err("Fill in at least one service.");
    }
    Ok((Value::Object(out), passphrase))
}

/// A saved account as the swarm library wants it.
fn swarm_config(name: &str, saved: &Value) -> totality_swarm::SwarmAccountConfig {
    let list = |path: &str| -> Vec<String> {
        saved.pointer(path).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default()
    };
    let text = |path: &str| saved.pointer(path).and_then(Value::as_str).unwrap_or("").to_string();
    totality_swarm::SwarmAccountConfig {
        name: name.to_string(),
        label: saved.get("label").and_then(Value::as_str).unwrap_or(name).to_string(),
        db_path: saved.get("db_path").and_then(Value::as_str).unwrap_or("swarm/default.db").to_string(),
        telegram_tokens: list("/providers/telegram/bot_tokens"),
        telegram_chat: saved.pointer("/providers/telegram/chat_id").and_then(Value::as_i64).unwrap_or(0),
        discord_tokens: list("/providers/discord/bot_tokens"),
        discord_channel: text("/providers/discord/channel_id"),
        github_tokens: list("/providers/github/tokens"),
        github_repo: text("/providers/github/repo"),
        archive_access: text("/providers/archive/access_key"),
        archive_secret: text("/providers/archive/secret_key"),
        archive_item: text("/providers/archive/item"),
        passphrase: text("/passphrase"),
    }
}

#[cfg(test)]
mod swarm_tests {
    use super::*;

    #[test]
    fn what_is_saved_is_what_is_read() {
        let input = json!({"passphrase": "correct horse battery",
            "telegram": {"bot_tokens": "1:abc, 2:def\n3:ghi", "chat_id": "-100123"}, "discord": {"bot_tokens": "xyz", "channel_id": "42"}});
        let (providers, passphrase) = swarm_services(&input).unwrap();
        let cfg = swarm_config("n", &json!({"name": "n", "providers": providers, "passphrase": passphrase}));
        assert_eq!((cfg.telegram_tokens, cfg.telegram_chat), (vec!["1:abc".to_string(), "2:def".into(), "3:ghi".into()], -100123));
        assert_eq!((cfg.discord_tokens, cfg.discord_channel.as_str()), (vec!["xyz".to_string()], "42"));
        assert_eq!(cfg.passphrase, "correct horse battery");
    }

    #[test]
    fn github_and_archive_are_saved_and_read() {
        let input = json!({"passphrase": "correct horse battery", "github": {"tokens": "a b", "repo": "https://github.com/me/store.git"},
            "archive": {"access_key": "k", "secret_key": "s", "item": "my-store"}});
        let (providers, passphrase) = swarm_services(&input).unwrap();
        let cfg = swarm_config("n", &json!({"providers": providers, "passphrase": passphrase}));
        assert_eq!((cfg.github_tokens.len(), cfg.github_repo.as_str()), (2, "me/store"));
        assert_eq!((cfg.archive_access.as_str(), cfg.archive_item.as_str()), ("k", "my-store"));
        for repo in ["me", "me/a/b", "me/..", "/x"] {
            assert!(swarm_services(&json!({"passphrase": "correct horse battery", "github": {"tokens": "a", "repo": repo}})).is_err(), "{repo}");
        }
    }

    #[test]
    fn half_filled_services_are_refused() {
        let good = "correct horse battery";
        for input in [json!({"passphrase": "short", "telegram": {"bot_tokens": "t", "chat_id": "1"}}), json!({"passphrase": good}),
            json!({"passphrase": good, "telegram": {"bot_tokens": "t", "chat_id": "me"}}), json!({"passphrase": good, "telegram": {"chat_id": "5"}}),
            json!({"passphrase": good, "discord": {"channel_id": "1"}}), json!({"passphrase": good, "discord": {"bot_tokens": "t", "channel_id": "x"}})] {
            assert!(swarm_services(&input).is_err(), "{input}");
        }
    }
}

#[cfg(test)]
mod copy_into_itself_tests {
    use super::*;

    fn req(loc: &str, src: &str, names: &[&str], dst_loc: &str, dst: &str) -> TransferReq {
        TransferReq {
            src: PathRef { location: loc.into(), path: src.into() },
            names: names.iter().map(|s| s.to_string()).collect(),
            dst: PathRef { location: dst_loc.into(), path: dst.into() },
            policy: None,
        }
    }

    #[test]
    fn a_folder_cannot_go_into_itself_or_below_itself() {
        for dst in ["a/proj", "a/proj/sub", "a/proj/sub/deeper", "A/PROJ/Sub"] {
            let r = req("pc:C:", "a", &["proj"], "pc:C:", dst);
            assert_eq!(Service::dest_inside_source(&r).map(String::as_str), Some("proj"), "{dst} is inside a/proj");
        }
        // the root of a drive is not "inside" a folder, and neither are siblings or look-alike names
        for dst in ["", "a", "a/proj2", "a/other", "a/proj-copy/x", "b/proj"] {
            let r = req("pc:C:", "a", &["proj"], "pc:C:", dst);
            assert_eq!(Service::dest_inside_source(&r), None, "{dst} is not inside a/proj");
        }
        // another drive (same path) is a different folder; Mac disks are case-sensitive
        assert_eq!(Service::dest_inside_source(&req("pc:C:", "a", &["proj"], "pc:D:", "a/proj")), None);
        assert_eq!(Service::dest_inside_source(&req("img:x", "a", &["proj"], "img:x", "A/proj")), None);
        // with several items, the one that contains the destination is the one reported
        assert_eq!(Service::dest_inside_source(&req("pc:C:", "", &["x", "proj"], "pc:C:", "proj/in")).map(String::as_str), Some("proj"));
    }

    #[test]
    fn moving_inside_a_drive_is_a_rename() {
        let tmp = std::env::temp_dir().join(format!("totality-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("a/dir")).unwrap();
        std::fs::create_dir_all(tmp.join("b")).unwrap();
        std::fs::write(tmp.join("a/x.txt"), b"x").unwrap();
        std::fs::write(tmp.join("a/dir/y.txt"), b"y").unwrap();
        std::fs::write(tmp.join("a/c.txt"), b"new").unwrap();
        std::fs::write(tmp.join("b/c.txt"), b"old").unwrap();
        let svc = Service::new(tmp.join("app"), std::sync::Arc::new(|_, _| {}));
        // the temp dir sits on a lettered drive: split it into location + path
        let full = tmp.to_string_lossy().replace('\\', "/");
        let (drive, rest) = full.split_at(2);
        let loc = format!("pc:{drive}");
        let rel = |sub: &str| format!("{}/{sub}", rest.trim_start_matches('/'));
        let req = |src: &str, names: &[&str], dst: &str, policy: Option<&str>| TransferReq {
            src: PathRef { location: loc.clone(), path: rel(src) },
            names: names.iter().map(|s| s.to_string()).collect(),
            dst: PathRef { location: loc.clone(), path: rel(dst) },
            policy: policy.map(String::from),
        };
        // a file and a folder move; the originals are gone and the contents arrived
        let r = svc.move_items(req("a", &["x.txt", "dir"], "b", None)).unwrap();
        assert_eq!(r["moved"], 2);
        assert!(!tmp.join("a/x.txt").exists() && !tmp.join("a/dir").exists());
        assert_eq!(std::fs::read(tmp.join("b/x.txt")).unwrap(), b"x");
        assert_eq!(std::fs::read(tmp.join("b/dir/y.txt")).unwrap(), b"y");
        // a clash with no policy is refused and nothing is lost
        assert!(svc.move_items(req("a", &["c.txt"], "b", None)).unwrap_err().message.contains("already exists"));
        assert_eq!(std::fs::read(tmp.join("a/c.txt")).unwrap(), b"new");
        // skip leaves the original; keep both renames the newcomer
        let r = svc.move_items(req("a", &["c.txt"], "b", Some("skip"))).unwrap();
        assert_eq!((r["moved"].clone(), r["skipped"].clone()), (json!(0), json!(["c.txt"])));
        assert!(tmp.join("a/c.txt").exists());
        svc.move_items(req("a", &["c.txt"], "b", Some("keep"))).unwrap();
        assert_eq!(std::fs::read(tmp.join("b/c (2).txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(tmp.join("b/c.txt")).unwrap(), b"old");
        // same folder, into itself and across drives are refused
        assert!(svc.move_items(req("b", &["x.txt"], "b", None)).is_err());
        assert!(svc.move_items(req("b", &["dir"], "b/dir", None)).unwrap_err().message.contains("into itself"));
        let mut other = req("b", &["x.txt"], "a", None);
        other.dst.location = "pc:Z:".into();
        assert_eq!(svc.move_items(other).unwrap_err().kind, "Unsupported");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(all(test, windows))]
mod junk_tests {
    #[test]
    fn well_known_junk_is_skipped_by_default() {
        let j = super::junk_excludes();
        assert!(j.iter().any(|x| x == "node_modules") && j.iter().any(|x| x == ".git"));
        assert!(j.iter().any(|x| x.to_lowercase().ends_with("\\winsxs")));
        // the user's temp folder is where tests and tools put their files: it must stay indexed
        assert!(!j.iter().any(|x| x.to_lowercase().contains("appdata") && x.to_lowercase().ends_with("\\temp")));
    }
}
