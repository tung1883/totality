//! Parallel directory walk of a PC drive (or any folder) into a search [`Index`]. Read-only, no admin needed.
//!
//! `std::fs::read_dir` on Windows hands back the find-data of every entry, so name, size, mtime and attributes
//! cost no extra call. Worker threads take folders from a shared queue, list them, add the children to the index
//! in one short lock and queue the sub-folders. A folder's own item is always added before its children, so a
//! parent id stays lower than every child id (the index relies on that).
//!
//! Reparse points (junctions, symlinks) and cloud placeholders (OneDrive "online only") are listed as entries but
//! never entered: no loops, no downloads.
use block_index::Index;
use std::collections::VecDeque;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

pub(crate) const ATTR_READONLY: u32 = 0x1;
pub(crate) const ATTR_HIDDEN: u32 = 0x2;
pub(crate) const ATTR_SYSTEM: u32 = 0x4;
pub(crate) const ATTR_DIRECTORY: u32 = 0x10;
pub(crate) const ATTR_REPARSE: u32 = 0x400;
pub(crate) const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
pub(crate) const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// Folders at the drive root that are never indexed (Windows internals nobody searches).
pub const ROOT_EXCLUDES: [&str; 3] = ["$Recycle.Bin", "System Volume Information", "$Extend"];

#[derive(Clone, Debug)]
pub struct WalkOptions {
    /// A folder name (no separator: skipped wherever it appears) or a path (with a separator: skipped with
    /// everything below it). Case-insensitive.
    pub exclude: Vec<String>,
    /// Index hidden and system files too.
    pub include_hidden: bool,
    pub threads: usize,
    /// Skip `$Recycle.Bin`, `System Volume Information`... when they sit directly in the walked folder.
    pub root_excludes: bool,
    /// Read the NTFS `$MFT` instead of walking when running as administrator on an NTFS drive root.
    pub ntfs: bool,
    /// Run the scan threads below normal priority (a background scan must not slow the PC down).
    pub low_priority: bool,
    /// `Index::capacity_hint` of the previous scan of this drive: room is reserved up front, so building the new
    /// index neither wastes a third of its arrays nor copies them while growing.
    pub size_hint: Option<(usize, usize, usize)>,
}

impl Default for WalkOptions {
    fn default() -> Self {
        WalkOptions { exclude: Vec::new(), include_hidden: true, threads: 8, root_excludes: true, ntfs: true, low_priority: true, size_hint: None }
    }
}

/// `\\?\C:\x` for a plain absolute path, so names beyond 260 characters work.
fn extended(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s.starts_with(r"\\?\") || s.starts_with(r"\\") {
        p.to_path_buf()
    } else {
        PathBuf::from(format!(r"\\?\{s}"))
    }
}

fn norm(s: &str) -> String {
    s.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

struct Entry {
    name: String,
    is_dir: bool,
    enter: bool,
    size: u64,
    mtime: i64,
    attrs: u8,
}

pub(crate) struct Rules {
    names: Vec<String>,
    paths: Vec<String>,
    pub(crate) hidden: bool,
    root_excludes: bool,
}

impl Rules {
    pub(crate) fn new(o: &WalkOptions) -> Rules {
        let (mut names, mut paths) = (Vec::new(), Vec::new());
        for e in o.exclude.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
            if e.contains(['\\', '/']) {
                paths.push(norm(e.trim_start_matches(r"\\?\")));
            } else {
                names.push(e.to_lowercase());
            }
        }
        Rules { names, paths, hidden: o.include_hidden, root_excludes: o.root_excludes }
    }

    /// Do any exclusions need the full path of a folder (so callers can skip building it otherwise)?
    pub(crate) fn has_paths(&self) -> bool {
        !self.paths.is_empty()
    }

    pub(crate) fn skipped(&self, name: &str, full: &Path, at_root: bool) -> bool {
        let lname = name.to_lowercase();
        if at_root && self.root_excludes && ROOT_EXCLUDES.iter().any(|x| x.to_lowercase() == lname) {
            return true;
        }
        if self.names.iter().any(|n| *n == lname) {
            return true;
        }
        if self.paths.is_empty() {
            return false;
        }
        let f = norm(full.to_string_lossy().trim_start_matches(r"\\?\"));
        self.paths.iter().any(|p| f == *p || f.starts_with(&format!("{p}\\")))
    }
}

/// The attribute bits the index keeps (hidden, system, read-only) from Windows file attributes.
pub(crate) fn index_attrs(a: u32) -> u8 {
    (if a & ATTR_HIDDEN != 0 { block_index::ATTR_HIDDEN } else { 0 }) | (if a & ATTR_SYSTEM != 0 { block_index::ATTR_SYSTEM } else { 0 }) | (if a & ATTR_READONLY != 0 { block_index::ATTR_READONLY } else { 0 })
}

pub(crate) fn unix_secs(filetime: u64) -> i64 {
    // 100 ns ticks since 1601 -> seconds since 1970
    (filetime / 10_000_000) as i64 - 11_644_473_600
}

/// One level of `dir`. `None` when the folder cannot be read (access denied, vanished): it is simply left out.
fn list(dir: &Path, rules: &Rules, at_root: bool) -> Option<Vec<Entry>> {
    let mut out = Vec::new();
    for ent in std::fs::read_dir(dir).ok()?.flatten() {
        let Ok(md) = ent.metadata() else { continue };
        let a = md.file_attributes();
        if !rules.hidden && a & (ATTR_HIDDEN | ATTR_SYSTEM) != 0 {
            continue;
        }
        let name = ent.file_name().to_string_lossy().into_owned();
        let is_dir = a & ATTR_DIRECTORY != 0;
        if is_dir && rules.skipped(&name, &ent.path(), at_root) {
            continue;
        }
        let enter = is_dir && a & (ATTR_REPARSE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS) == 0;
        out.push(Entry { name, is_dir, enter, size: if is_dir { 0 } else { md.file_size() }, mtime: unix_secs(md.last_write_time()), attrs: index_attrs(a) });
    }
    Some(out)
}

/// What a live update needs to know about one path.
#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    /// hidden / system / read-only bits as the index keeps them
    pub attrs: u8,
    /// a real folder whose contents belong in the index (not a junction, symlink or cloud placeholder)
    pub enter: bool,
}

/// The current state of `path`, or `None` when it does not exist (any more) or hidden files are not indexed.
pub fn stat(path: &Path, include_hidden: bool) -> Option<Stat> {
    let md = std::fs::symlink_metadata(extended(path)).ok()?;
    let a = md.file_attributes();
    if !include_hidden && a & (ATTR_HIDDEN | ATTR_SYSTEM) != 0 {
        return None;
    }
    let is_dir = a & ATTR_DIRECTORY != 0;
    let enter = is_dir && a & (ATTR_REPARSE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS) == 0;
    Some(Stat { is_dir, size: if is_dir { 0 } else { md.file_size() }, mtime: unix_secs(md.last_write_time()), attrs: index_attrs(a), enter })
}

/// The exclusion rules of a walk, for deciding whether a changed path belongs in the index at all.
pub struct Filter {
    rules: Rules,
}

impl Filter {
    pub fn new(opts: &WalkOptions) -> Filter {
        Filter { rules: Rules::new(opts) }
    }

    /// Is `rel` (`/`-separated, below `root`) inside an excluded folder, or itself an excluded folder?
    pub fn excluded(&self, root: &Path, rel: &str, last_is_dir: bool) -> bool {
        let comps: Vec<&str> = rel.split(['/', '\\']).filter(|c| !c.is_empty()).collect();
        let mut full = root.to_path_buf();
        for (n, c) in comps.iter().enumerate() {
            full.push(c);
            if (n + 1 < comps.len() || last_is_dir) && self.rules.skipped(c, &full, n == 0) {
                return true;
            }
        }
        false
    }
}

struct Queue {
    jobs: VecDeque<(PathBuf, u32, bool)>,
    busy: usize,
}

/// Walk `root` into a new index (`uuid`/`xid` are stored in it as given). `cancelled` is polled between folders
/// (an `Interrupted` error comes back once it is true); `progress` gets the item count about every 150 ms.
pub fn walk(root: &Path, uuid: &str, xid: u64, opts: &WalkOptions, cancelled: &(dyn Fn() -> bool + Sync), progress: &(dyn Fn(usize) + Sync)) -> io::Result<Index> {
    let root = extended(root);
    std::fs::read_dir(&root)?; // report an unreadable root as an error instead of an empty index
    let rules = Rules::new(opts);
    let mut idx = Index::new(uuid, xid);
    if let Some(h) = opts.size_hint {
        idx.reserve(h);
    }
    idx.built_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let index = Mutex::new(idx);
    let queue = Mutex::new(Queue { jobs: VecDeque::from([(root, 0u32, true)]), busy: 0 });
    let wake = Condvar::new();
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let last_report = AtomicU64::new(0);

    std::thread::scope(|s| {
        for _ in 0..opts.threads.clamp(1, 32) {
            s.spawn(|| {
                if opts.low_priority {
                    crate::lower_thread_priority();
                }
                loop {
                    let job = {
                        let mut q = queue.lock().unwrap();
                        loop {
                            if stop.load(Ordering::Relaxed) {
                                break None;
                            }
                            if let Some(j) = q.jobs.pop_front() {
                                q.busy += 1;
                                break Some(j);
                            }
                            if q.busy == 0 {
                                wake.notify_all(); // nothing queued, nobody working: the walk is complete
                                break None;
                            }
                            q = wake.wait(q).unwrap();
                        }
                    };
                    let Some((dir, id, at_root)) = job else { return };
                    if cancelled() {
                        stop.store(true, Ordering::Relaxed);
                    }
                    let mut next = Vec::new();
                    if !stop.load(Ordering::Relaxed) {
                        if let Some(entries) = list(&dir, &rules, at_root) {
                            let mut ix = index.lock().unwrap();
                            for e in entries {
                                let cid = ix.add_attrs(id, &e.name, e.is_dir, e.size, e.mtime, e.attrs);
                                if e.enter {
                                    next.push((dir.join(&e.name), cid, false));
                                }
                            }
                            let n = ix.count();
                            drop(ix);
                            let ms = started.elapsed().as_millis() as u64;
                            let prev = last_report.load(Ordering::Relaxed);
                            if ms >= prev + 150 && last_report.compare_exchange(prev, ms, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
                                progress(n);
                            }
                        }
                    }
                    let mut q = queue.lock().unwrap();
                    q.jobs.extend(next);
                    q.busy -= 1;
                    wake.notify_all();
                }
            });
        }
    });

    if stop.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    let idx = index.into_inner().unwrap();
    progress(idx.count());
    Ok(idx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("block-walk-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn names(idx: &Index) -> Vec<String> {
        let mut v: Vec<String> = (1..=idx.count() as u32).map(|i| idx.path(i)).collect();
        v.sort();
        v
    }

    fn no_cancel() -> bool {
        false
    }

    #[test]
    fn walks_tree_skips_junction_and_applies_rules() {
        let root = scratch("tree");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("skipme")).unwrap();
        std::fs::create_dir_all(root.join("$Recycle.Bin/x")).unwrap();
        std::fs::write(root.join("a/one.txt"), b"12345").unwrap();
        std::fs::write(root.join("a/b/Zürich ✓.txt"), b"x").unwrap();
        std::fs::write(root.join("skipme/hidden-by-rule.txt"), b"x").unwrap();
        std::fs::write(root.join("secret.txt"), b"x").unwrap();
        let _ = Command::new("attrib").args(["+h"]).arg(root.join("secret.txt")).status();
        // a junction back to the root: must show up as an entry but never be entered (no loop)
        let ok = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(root.join("loop")).arg(&root).output().map(|o| o.status.success()).unwrap_or(false);

        let opts = WalkOptions { exclude: vec!["SKIPME".into()], ..Default::default() };
        let idx = walk(&root, "t", 1, &opts, &no_cancel, &|_| {}).unwrap();
        let got = names(&idx);
        for want in ["a", "a/b", "a/b/Zürich ✓.txt", "a/one.txt", "secret.txt"] {
            assert!(got.contains(&want.to_string()), "missing {want}: {got:?}");
        }
        assert!(!got.iter().any(|p| p.starts_with("skipme")), "excluded folder leaked: {got:?}");
        assert!(!got.iter().any(|p| p.contains("Recycle")), "root exclude leaked: {got:?}");
        if ok {
            assert!(got.contains(&"loop".to_string()), "junction entry missing");
            assert!(!got.iter().any(|p| p.starts_with("loop/")), "junction was entered: {got:?}");
        }
        let one = idx.find("a/one.txt").unwrap();
        assert!(!idx.is_dir(one));

        // hidden files can be left out
        let opts = WalkOptions { include_hidden: false, ..Default::default() };
        let idx = walk(&root, "t", 1, &opts, &no_cancel, &|_| {}).unwrap();
        assert!(!names(&idx).contains(&"secret.txt".to_string()));
        let _ = Command::new("cmd").args(["/C", "rmdir"]).arg(root.join("loop")).output();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parents_always_precede_children() {
        let root = scratch("order");
        for d in 0..40 {
            for e in 0..10 {
                std::fs::create_dir_all(root.join(format!("d{d}/e{e}"))).unwrap();
                std::fs::write(root.join(format!("d{d}/e{e}/f.txt")), b"x").unwrap();
            }
        }
        let idx = walk(&root, "t", 1, &WalkOptions::default(), &no_cancel, &|_| {}).unwrap();
        assert_eq!(idx.count(), 40 + 400 + 400);
        // Index::load validates parent < child; a save/load round trip proves the order
        let f = root.join("o.bin");
        idx.save(&f).unwrap();
        assert!(Index::load(&f).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_stops_quickly() {
        let root = scratch("cancel");
        for d in 0..200 {
            std::fs::create_dir_all(root.join(format!("d{d}/sub"))).unwrap();
        }
        let t = Instant::now();
        let r = walk(&root, "t", 1, &WalkOptions::default(), &|| true, &|_| {});
        assert!(matches!(r, Err(e) if e.kind() == io::ErrorKind::Interrupted));
        assert!(t.elapsed().as_secs() < 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unreadable_root_is_an_error() {
        assert!(walk(Path::new(r"C:\definitely\not\here-block"), "t", 1, &WalkOptions::default(), &no_cancel, &|_| {}).is_err());
    }

    /// Slow: `cargo test --release -p block-win -- --ignored walk_100k`
    #[test]
    #[ignore]
    fn walk_100k_files() {
        let root = scratch("100k");
        for d in 0..100 {
            let dir = root.join(format!("d{d}"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..1000 {
                std::fs::write(dir.join(format!("file{f}.dat")), b"").unwrap();
            }
        }
        let t = Instant::now();
        let idx = walk(&root, "t", 1, &WalkOptions::default(), &no_cancel, &|_| {}).unwrap();
        let secs = t.elapsed().as_secs_f64();
        println!("walked {} items in {secs:.2}s = {:.0} items/s", idx.count(), idx.count() as f64 / secs);
        assert_eq!(idx.count(), 100 + 100_000);
        let _ = std::fs::remove_dir_all(&root);
    }
}
