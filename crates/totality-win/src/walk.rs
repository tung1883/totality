//! Parallel directory walk of a PC drive (or any folder) into a search [`Index`]. Read-only, no admin needed.
//!
//! `std::fs::read_dir` on Windows hands back the find-data of every entry, so name, size, mtime and attributes
//! cost no extra call. Worker threads take folders from a shared queue, list them, add the children to the index
//! in one short lock and queue the sub-folders. A folder's own item is always added before its children, so a
//! parent id stays lower than every child id (the index relies on that).
//!
//! Reparse points (junctions, symlinks) and cloud placeholders (OneDrive "online only") are listed as entries but
//! never entered: no loops, no downloads.
use totality_index::Index;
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
    (if a & ATTR_HIDDEN != 0 { totality_index::ATTR_HIDDEN } else { 0 }) | (if a & ATTR_SYSTEM != 0 { totality_index::ATTR_SYSTEM } else { 0 }) | (if a & ATTR_READONLY != 0 { totality_index::ATTR_READONLY } else { 0 })
}

pub(crate) fn unix_secs(filetime: u64) -> i64 {
    // 100 ns ticks since 1601 -> seconds since 1970
    (filetime / 10_000_000) as i64 - 11_644_473_600
}

/// How many folders were actually read from disk by `list`, this process lifetime (tests only: proves the
/// incremental walk really does skip the folders it claims to, independent of how fast this machine's disk
/// happens to be right now).
#[cfg(test)]
pub(crate) static DIR_READS: AtomicU64 = AtomicU64::new(0);

/// One level of `dir`. `None` when the folder cannot be read (access denied, vanished): it is simply left out.
fn list(dir: &Path, rules: &Rules, at_root: bool) -> Option<Vec<Entry>> {
    #[cfg(test)]
    DIR_READS.fetch_add(1, Ordering::Relaxed);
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

/// A job's 4th field: the id in `old` (the previous scan) that this folder corresponds to, when one is known.
/// `None` once a path has no match there any more (new folder, renamed, or `old` not used at all).
struct Queue {
    jobs: VecDeque<(PathBuf, u32, bool, Option<u32>)>,
    busy: usize,
}

/// Walk `root` into a new index (`uuid`/`xid` are stored in it as given). `cancelled` is polled between folders
/// (an `Interrupted` error comes back once it is true); `progress` gets the item count about every 150 ms.
pub fn walk(root: &Path, uuid: &str, xid: u64, opts: &WalkOptions, cancelled: &(dyn Fn() -> bool + Sync), progress: &(dyn Fn(usize) + Sync)) -> io::Result<Index> {
    walk_impl(root, uuid, xid, opts, None, cancelled, progress)
}

/// Like [`walk`], but a folder whose own modified time still matches `old` (the previous scan) is carried over
/// from there (via [`Index::extract`] + [`Index::graft`]) instead of being read from disk; the same check runs
/// again inside every folder that *did* change, so only what actually changed costs any I/O. A rename is not
/// recognised as "unchanged" (it's matched by name, not by identity), so a renamed folder is read fresh like a
/// new one — correct, just not free. Everything else behaves exactly like `walk`.
pub fn walk_incremental(root: &Path, uuid: &str, xid: u64, opts: &WalkOptions, old: &Index, cancelled: &(dyn Fn() -> bool + Sync), progress: &(dyn Fn(usize) + Sync)) -> io::Result<Index> {
    walk_impl(root, uuid, xid, opts, Some(old), cancelled, progress)
}

fn walk_impl(root: &Path, uuid: &str, xid: u64, opts: &WalkOptions, old: Option<&Index>, cancelled: &(dyn Fn() -> bool + Sync), progress: &(dyn Fn(usize) + Sync)) -> io::Result<Index> {
    let root = extended(root);
    std::fs::read_dir(&root)?; // report an unreadable root as an error instead of an empty index
    let rules = Rules::new(opts);
    let mut idx = Index::new(uuid, xid);
    if let Some(h) = opts.size_hint {
        idx.reserve(h);
    }
    idx.built_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let index = Mutex::new(idx);
    let root_old = old.map(|_| totality_index::ROOT);
    let queue = Mutex::new(Queue { jobs: VecDeque::from([(root, 0u32, true, root_old)]), busy: 0 });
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
                    let Some((dir, id, at_root, old_id)) = job else { return };
                    if cancelled() {
                        stop.store(true, Ordering::Relaxed);
                    }
                    let mut next = Vec::new();
                    if !stop.load(Ordering::Relaxed) {
                        if let Some(entries) = list(&dir, &rules, at_root) {
                            let mut ix = index.lock().unwrap();
                            for e in entries {
                                // a folder `old` still has, unmoved, unrenamed, with the same modified time: its
                                // whole subtree is reused wholesale and never touches the disk again. The lookup
                                // only runs for directories: a file has no children to pass it down to, and it
                                // can be a sizeable fraction of a folder's entries, where it would buy nothing.
                                let old_here = if e.is_dir { old_id.and_then(|p| old.unwrap().child(p, &e.name)).filter(|&o| old.unwrap().is_dir(o)) } else { None };
                                if e.is_dir && e.enter && old_here.is_some_and(|o| old.unwrap().meta(o).1 == e.mtime) {
                                    let cid = ix.add_attrs(id, &e.name, e.is_dir, e.size, e.mtime, e.attrs);
                                    ix.graft(cid, &old.unwrap().extract(old_here.unwrap()));
                                    continue;
                                }
                                let cid = ix.add_attrs(id, &e.name, e.is_dir, e.size, e.mtime, e.attrs);
                                if e.enter {
                                    next.push((dir.join(&e.name), cid, false, old_here));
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
        let p = std::env::temp_dir().join(format!("totality-walk-{tag}-{}", std::process::id()));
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
    fn incremental_reuses_unchanged_subtree_and_catches_real_changes() {
        let root = scratch("incr");
        std::fs::create_dir_all(root.join("untouched/sub")).unwrap();
        std::fs::write(root.join("untouched/a.txt"), b"same").unwrap();
        std::fs::write(root.join("untouched/sub/b.txt"), b"same too").unwrap();
        std::fs::create_dir_all(root.join("changing")).unwrap();
        std::fs::write(root.join("changing/c.txt"), b"before").unwrap();
        std::fs::write(root.join("changing/to-delete.txt"), b"gone soon").unwrap();

        let old = walk(&root, "t", 1, &WalkOptions::default(), &no_cancel, &|_| {}).unwrap();
        let old_sub_file = old.find("untouched/sub/b.txt").unwrap();
        let (old_size, old_mtime) = old.meta(old_sub_file);

        // give "changing"'s own mtime a chance to actually move forward a whole second before touching it
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::remove_file(root.join("changing/to-delete.txt")).unwrap();
        std::fs::write(root.join("changing/d-new.txt"), b"after").unwrap();
        // "untouched" and everything in it is never touched at all

        let incr = walk_incremental(&root, "t", 2, &WalkOptions::default(), &old, &no_cancel, &|_| {}).unwrap();
        let fresh = walk(&root, "t", 2, &WalkOptions::default(), &no_cancel, &|_| {}).unwrap();
        assert_eq!(names(&incr), names(&fresh), "incremental walk disagrees with a fresh one");
        assert!(!names(&incr).iter().any(|p| p.ends_with("to-delete.txt")), "a real deletion was missed");
        assert!(names(&incr).iter().any(|p| p.ends_with("d-new.txt")), "a real addition was missed");

        // the untouched file's metadata came from `old`, unchanged, not reread from disk
        let new_sub_file = incr.find("untouched/sub/b.txt").unwrap();
        assert_eq!(incr.meta(new_sub_file), (old_size, old_mtime));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// What actually costs time on a real drive is each separate folder read (a syscall, slower still under
    /// antivirus), not the handful of in-memory operations behind it — and this machine's disk is fast and
    /// already has every one of these folders in its cache, so a wall-clock race here would mostly measure
    /// that, not the thing being tested. Counting the folders `list` really reads proves the actual mechanism
    /// (unaffected by how fast or cached this particular disk is) instead.
    /// Slow: `cargo test --release -p totality-win -- --ignored incremental_rereads_far_fewer_folders`
    #[test]
    #[ignore]
    fn incremental_rereads_far_fewer_folders() {
        let root = scratch("incr-perf");
        let mut dirs = 0u64;
        for d in 0..50 {
            for e in 0..10 {
                let dir = root.join(format!("d{d}/e{e}"));
                std::fs::create_dir_all(&dir).unwrap();
                dirs += 1;
                for f in 0..20 {
                    std::fs::write(dir.join(format!("file{f}.dat")), b"").unwrap();
                }
            }
            dirs += 1; // d{d} itself
        }
        let old = walk(&root, "t", 1, &WalkOptions::default(), &no_cancel, &|_| {}).unwrap();
        let total_dirs = dirs + 1; // + root

        DIR_READS.store(0, Ordering::Relaxed);
        let t0 = Instant::now();
        let full_again = walk(&root, "t", 2, &WalkOptions::default(), &no_cancel, &|_| {}).unwrap();
        let full_ms = t0.elapsed().as_millis();
        let full_reads = DIR_READS.load(Ordering::Relaxed);

        DIR_READS.store(0, Ordering::Relaxed);
        let t1 = Instant::now();
        let incr = walk_incremental(&root, "t", 3, &WalkOptions::default(), &old, &no_cancel, &|_| {}).unwrap();
        let incr_ms = t1.elapsed().as_millis();
        let incr_reads = DIR_READS.load(Ordering::Relaxed);

        println!("nothing changed, {total_dirs} folders: full rewalk read {full_reads} folders in {full_ms} ms, incremental read {incr_reads} in {incr_ms} ms ({} items)", incr.count());
        assert_eq!(incr.count(), full_again.count());
        assert_eq!(full_reads, total_dirs, "a plain walk should read every folder");
        assert_eq!(incr_reads, 1, "nothing changed below the root, so the incremental walk should read only the root itself");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unreadable_root_is_an_error() {
        assert!(walk(Path::new(r"C:\definitely\not\here-block"), "t", 1, &WalkOptions::default(), &no_cancel, &|_| {}).is_err());
    }

    /// Slow: `cargo test --release -p totality-win -- --ignored walk_100k`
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
