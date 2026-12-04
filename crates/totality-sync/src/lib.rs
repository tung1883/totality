//! Two-way sync between a local folder and a folder on an APFS volume (port of totality_sync.py).
//!
//! State = what both sides looked like right after the last successful sync. Per file:
//!   changed on one side only  -> copy it over          deleted on one side, untouched on other -> delete (to trash)
//!   changed on both           -> newer wins, older kept as a "<name>.conflict-<ts>" copy on its side
//!   edited vs deleted         -> the edit wins (file is restored)
//! Deleted files go to a trash folder on each side instead of being erased.
use totality_transfer::common::{self, clean_rel, join, Entry};
use totality_core::device::BlockDevice;
use totality_transfer::session::{CancelToken, Progress, Session};
use totality_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Seconds of mtime slack between filesystems.
pub const TOL: i64 = 2;
pub const TRASH: &str = ".totality-sync-trash";

#[derive(Debug)]
pub struct SyncAborted(pub String);

impl std::fmt::Display for SyncAborted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<SyncAborted> for Error {
    fn from(e: SyncAborted) -> Error {
        Error::apfs(e.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Plan {
    /// keys: local -> remote
    pub push: Vec<String>,
    /// keys: remote -> local
    pub pull: Vec<String>,
    pub del_local: Vec<String>,
    pub del_remote: Vec<String>,
    /// local older: rename local, then pull
    pub conflict_local: Vec<String>,
    /// remote older: rename remote, then push
    pub conflict_remote: Vec<String>,
    pub mkdir_local: Vec<String>,
    pub mkdir_remote: Vec<String>,
    pub rmdir_local: Vec<String>,
    pub rmdir_remote: Vec<String>,
    pub unchanged: usize,
    pub warnings: Vec<String>,
}

impl Plan {
    pub fn counts(&self) -> Vec<(&'static str, usize)> {
        [
            ("push", &self.push),
            ("pull", &self.pull),
            ("del_local", &self.del_local),
            ("del_remote", &self.del_remote),
            ("conflict_local", &self.conflict_local),
            ("conflict_remote", &self.conflict_remote),
            ("mkdir_local", &self.mkdir_local),
            ("mkdir_remote", &self.mkdir_remote),
            ("rmdir_local", &self.rmdir_local),
            ("rmdir_remote", &self.rmdir_remote),
        ]
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (k, v.len()))
        .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.counts().is_empty()
    }
}

/// What the last sync recorded for one path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    pub size: u64,
    pub ml: i64,
    pub mr: i64,
    pub kind: String,
}

pub type BaseMap = BTreeMap<String, Base>;

fn same(a: &Entry, b: &Entry) -> bool {
    a.size == b.size && (a.mtime - b.mtime).abs() <= TOL
}

/// `x` differs from what the last sync recorded for this side.
fn changed(x: &Entry, base: Option<&Base>, side_local: bool) -> bool {
    match base {
        None => true,
        Some(b) => !(x.size == b.size && (x.mtime - if side_local { b.ml } else { b.mr }).abs() <= TOL),
    }
}

/// Which way changes flow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Changes on either side are carried over (the default).
    #[default]
    Both,
    /// The PC folder is the source: the other side is made to match it.
    ToRemote,
    /// The other side is the source: the PC folder is made to match it.
    ToLocal,
}

/// One-way planner: `src` always wins, nothing is ever copied back. A file that exists only on the
/// destination is deleted only if an earlier sync put it there (it is in `base`); files the user
/// created on the destination by themselves are left alone.
fn compute_one_way(local: &BTreeMap<String, Entry>, remote: &BTreeMap<String, Entry>, base: &BaseMap, to_remote: bool, max_delete_frac: f64, force: bool) -> std::result::Result<Plan, SyncAborted> {
    let (src, dst) = if to_remote { (local, remote) } else { (remote, local) };
    let mut p = Plan::default();
    let keys: BTreeSet<&String> = src.keys().chain(dst.keys()).collect();
    for k in keys {
        let (s, d, b) = (src.get(k), dst.get(k), base.get(k));
        let is_dir = s.is_some_and(|e| e.is_dir()) || d.is_some_and(|e| e.is_dir());
        let (copy, del, mkdir, rmdir) = if to_remote {
            (&mut p.push, &mut p.del_remote, &mut p.mkdir_remote, &mut p.rmdir_remote)
        } else {
            (&mut p.pull, &mut p.del_local, &mut p.mkdir_local, &mut p.rmdir_local)
        };
        match (s, d) {
            (Some(s), Some(d)) if s.kind != d.kind => p.warnings.push(format!("type mismatch (file vs folder), skipped: {k}")),
            (Some(_), Some(_)) if is_dir => {}
            (Some(s), Some(d)) => {
                if same(s, d) {
                    p.unchanged += 1;
                } else {
                    copy.push(k.clone());
                }
            }
            (Some(_), None) => if is_dir { mkdir } else { copy }.push(k.clone()),
            (None, Some(_)) if b.is_some() => if is_dir { rmdir } else { del }.push(k.clone()),
            _ => {}
        }
    }
    let ndel = p.del_local.len() + p.del_remote.len();
    if !force && ndel > 20 && ndel as f64 > max_delete_frac * base.len().max(1) as f64 {
        return Err(SyncAborted(format!(
            "refusing: would delete {ndel} of {} tracked files (is a drive missing or a folder empty?). Use force to override.",
            base.len()
        )));
    }
    Ok(p)
}

pub fn compute_plan_mode(local: &BTreeMap<String, Entry>, remote: &BTreeMap<String, Entry>, base: &BaseMap, mode: Mode, max_delete_frac: f64, force: bool) -> std::result::Result<Plan, SyncAborted> {
    match mode {
        Mode::Both => compute_plan(local, remote, base, max_delete_frac, force),
        Mode::ToRemote => compute_one_way(local, remote, base, true, max_delete_frac, force),
        Mode::ToLocal => compute_one_way(local, remote, base, false, max_delete_frac, force),
    }
}

/// Pure planner. `max_delete_frac` guards against a missing drive / emptied folder.
pub fn compute_plan(
    local: &BTreeMap<String, Entry>,
    remote: &BTreeMap<String, Entry>,
    base: &BaseMap,
    max_delete_frac: f64,
    force: bool,
) -> std::result::Result<Plan, SyncAborted> {
    let mut p = Plan::default();
    let keys: BTreeSet<&String> = local.keys().chain(remote.keys()).chain(base.keys()).collect();
    for k in keys {
        let (l, r, b) = (local.get(k), remote.get(k), base.get(k));
        let is_dir = l.is_some_and(|e| e.is_dir()) || r.is_some_and(|e| e.is_dir()) || b.is_some_and(|x| x.kind == "d");
        if is_dir {
            match (l, r) {
                (Some(l), Some(r)) if l.kind != r.kind => {
                    p.warnings.push(format!("type mismatch (file vs folder), skipped: {k}"))
                }
                (Some(l), None) if l.is_dir() => {
                    if b.is_some() { &mut p.rmdir_local } else { &mut p.mkdir_remote }.push(k.clone())
                }
                (None, Some(r)) if r.is_dir() => {
                    if b.is_some() { &mut p.rmdir_remote } else { &mut p.mkdir_local }.push(k.clone())
                }
                _ => {}
            }
            continue;
        }
        match (l, r) {
            (None, None) => {}
            (Some(l), Some(r)) => {
                if same(l, r) {
                    p.unchanged += 1;
                    continue;
                }
                let (lc, rc) = (changed(l, b, true), changed(r, b, false));
                if lc && !rc {
                    p.push.push(k.clone());
                } else if rc && !lc {
                    p.pull.push(k.clone());
                } else if l.mtime >= r.mtime {
                    p.conflict_remote.push(k.clone());
                } else {
                    p.conflict_local.push(k.clone());
                }
            }
            (Some(l), None) => {
                if b.is_none() || changed(l, b, true) {
                    p.push.push(k.clone());
                } else {
                    p.del_local.push(k.clone()); // deleted remotely, untouched locally
                }
            }
            (None, Some(r)) => {
                if b.is_none() || changed(r, b, false) {
                    p.pull.push(k.clone());
                } else {
                    p.del_remote.push(k.clone()); // deleted locally, untouched remotely
                }
            }
        }
    }
    let ndel = p.del_local.len() + p.del_remote.len();
    if !force && ndel > 20 && ndel as f64 > max_delete_frac * base.len().max(1) as f64 {
        return Err(SyncAborted(format!(
            "refusing: would delete {ndel} of {} tracked files (is a drive missing or a folder empty?). Use force to override.",
            base.len()
        )));
    }
    Ok(p)
}

pub struct Pair {
    pub local: PathBuf,
    pub remote: String,
    pub state_path: PathBuf,
    pub mode: Mode,
}

#[derive(Serialize, Deserialize)]
struct StateFile {
    local: String,
    remote: String,
    files: BaseMap,
}

impl Pair {
    pub fn new(local_dir: impl AsRef<Path>, remote_rel: &str, state_path: impl Into<PathBuf>) -> Result<Pair> {
        let local = std::path::absolute(local_dir.as_ref())?;
        Ok(Pair { local, remote: clean_rel(remote_rel)?, state_path: state_path.into(), mode: Mode::Both })
    }

    pub fn load(&self) -> BaseMap {
        std::fs::read_to_string(&self.state_path)
            .ok()
            .and_then(|s| serde_json::from_str::<StateFile>(&s).ok())
            .map(|s| s.files)
            .unwrap_or_default()
    }

    pub fn save(&self, files: &BaseMap) -> Result<()> {
        if let Some(d) = self.state_path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut tmp = self.state_path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let st = StateFile { local: self.local.to_string_lossy().into_owned(), remote: self.remote.clone(), files: files.clone() };
        std::fs::write(&tmp, serde_json::to_vec(&st).map_err(|e| Error::apfs(e.to_string()))?)?;
        std::fs::rename(&tmp, &self.state_path)?;
        Ok(())
    }
}

/// The volume side of a sync (implemented by [`Session`]; abstract so tests can fake it).
pub trait Remote {
    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>>;
    fn mkdir(&mut self, rel: &str) -> Result<()>;
    fn push(&mut self, local_root: &Path, names: &[(String, String)], dest: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()>;
    fn pull(&mut self, names: &[String], local_root: &Path, src_rel: &str, rename: &BTreeMap<String, String>, progress: &dyn Progress, cancel: &CancelToken) -> Result<()>;
    fn delete(&mut self, names: &[String], base: &str) -> Result<()>;
    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()>;
}

impl<D: BlockDevice> Remote for Session<D> {
    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        Session::tree(self, rel)
    }
    fn mkdir(&mut self, rel: &str) -> Result<()> {
        Session::mkdir(self, rel)
    }
    fn push(&mut self, local_root: &Path, names: &[(String, String)], dest: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        Session::push(self, local_root, names, dest, progress, cancel)
    }
    fn pull(&mut self, names: &[String], local_root: &Path, src_rel: &str, rename: &BTreeMap<String, String>, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        Session::pull(self, names, local_root, src_rel, rename, progress, cancel)
    }
    fn delete(&mut self, names: &[String], base: &str) -> Result<()> {
        Session::delete(self, names, base)
    }
    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()> {
        Session::trash(self, names, base, trash_rel)
    }
}

/// A plain folder on this PC as the "other side" of a sync (PC folder <-> PC folder, also other drives).
pub struct LocalRemote {
    pub root: PathBuf,
}

fn copy_keep_time(src: &Path, dst: &Path) -> Result<u64> {
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d)?;
    }
    // write beside the target and rename, so a cancelled copy never leaves a half-written file behind
    let mut tmp = dst.as_os_str().to_owned();
    tmp.push(".block-tmp");
    let tmp = PathBuf::from(tmp);
    let n = std::fs::copy(src, &tmp)?;
    let mtime = std::fs::metadata(src)?.modified()?;
    std::fs::OpenOptions::new().write(true).open(&tmp)?.set_modified(mtime)?;
    std::fs::rename(&tmp, dst).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(n)
}

impl LocalRemote {
    fn copy_all(&self, jobs: &[(PathBuf, PathBuf)], progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        use totality_transfer::session::{Phase, ProgressInfo};
        let total: u64 = jobs.iter().map(|(s, _)| std::fs::metadata(s).map_or(0, |m| m.len())).sum();
        let mut done = 0u64;
        for (i, (src, dst)) in jobs.iter().enumerate() {
            cancel.check()?;
            let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done: done, bytes_total: total, files_done: i as u32, files_total: jobs.len() as u32, current: &name });
            if src.is_dir() {
                std::fs::create_dir_all(dst)?;
            } else {
                done += copy_keep_time(src, dst)?;
            }
        }
        progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done: done, bytes_total: total, files_done: jobs.len() as u32, files_total: jobs.len() as u32, current: "" });
        Ok(())
    }
}

impl Remote for LocalRemote {
    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        common::local_tree(&self.root.join(clean_rel(rel)?))
    }
    fn mkdir(&mut self, rel: &str) -> Result<()> {
        Ok(std::fs::create_dir_all(self.root.join(clean_rel(rel)?))?)
    }
    fn push(&mut self, local_root: &Path, names: &[(String, String)], dest: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let dest = self.root.join(clean_rel(dest)?);
        let jobs: Vec<_> = names.iter().map(|(a, b)| (local_root.join(a), dest.join(b))).collect();
        self.copy_all(&jobs, progress, cancel)
    }
    fn pull(&mut self, names: &[String], local_root: &Path, src_rel: &str, rename: &BTreeMap<String, String>, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let src = self.root.join(clean_rel(src_rel)?);
        let jobs: Vec<_> = names.iter().map(|n| (src.join(n), local_root.join(rename.get(n).unwrap_or(n)))).collect();
        self.copy_all(&jobs, progress, cancel)
    }
    /// The planner only asks for empty folders.
    fn delete(&mut self, names: &[String], base: &str) -> Result<()> {
        let base = self.root.join(clean_rel(base)?);
        for n in names {
            let p = base.join(n);
            if p.is_dir() {
                std::fs::remove_dir(&p)?;
            } else if p.exists() {
                std::fs::remove_file(&p)?;
            }
        }
        Ok(())
    }
    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()> {
        let (base, trash) = (self.root.join(clean_rel(base)?), self.root.join(clean_rel(trash_rel)?));
        for n in names {
            let (src, dst) = (base.join(n), trash.join(n));
            if let Some(d) = dst.parent() {
                std::fs::create_dir_all(d)?;
            }
            if std::fs::rename(&src, &dst).is_err() {
                std::fs::copy(&src, &dst)?;
                std::fs::remove_file(&src)?;
            }
        }
        Ok(())
    }
}

type Tree = BTreeMap<String, Entry>;

fn snapshot(remote: &mut dyn Remote, pair: &Pair) -> Result<(Tree, Tree)> {
    std::fs::create_dir_all(&pair.local)?;
    remote.mkdir(&pair.remote)?;
    Ok((common::local_tree(&pair.local)?, remote.tree(&pair.remote)?))
}

/// Preview: what a sync would do.
pub fn plan(remote: &mut dyn Remote, pair: &Pair, force: bool) -> Result<(Plan, Tree, Tree)> {
    let (local, rem) = snapshot(remote, pair)?;
    let p = compute_plan_mode(&local, &rem, &pair.load(), pair.mode, 0.5, force)?;
    Ok((p, local, rem))
}

/// `YYYYmmdd-HHMMSS` in UTC (only used as a unique label).
pub fn stamp_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// posixpath.splitext
fn splitext(name: &str) -> (&str, &str) {
    let base_start = name.rfind('/').map_or(0, |i| i + 1);
    let base = &name[base_start..];
    match base.rfind('.') {
        Some(i) if base[..i].chars().any(|c| c != '.') => name.split_at(base_start + i),
        _ => (name, ""),
    }
}

pub fn conflict_name(name: &str, stamp: &str) -> String {
    let (stem, ext) = splitext(name);
    format!("{stem}.conflict-{stamp}{ext}")
}

pub struct RunOptions<'a> {
    pub progress: &'a dyn Progress,
    pub cancel: &'a CancelToken,
    pub log: &'a mut dyn FnMut(&str),
}

/// Execute a plan from [`plan`]; returns and saves the post-sync tracked state.
pub fn run(remote: &mut dyn Remote, pair: &Pair, p: &Plan, local: &Tree, rem: &Tree, o: &mut RunOptions) -> Result<BaseMap> {
    let stamp = stamp_now();
    let rn = |k: &String| rem[k].name.clone();
    let ln = |k: &String| local[k].name.clone();
    for k in &p.mkdir_local {
        std::fs::create_dir_all(pair.local.join(rn(k)))?;
    }
    for k in &p.mkdir_remote {
        remote.mkdir(&join(&pair.remote, &ln(k)))?;
    }

    // disk copy is older: keep it on the PC under a conflict name, then overwrite
    for k in &p.conflict_remote {
        let new = conflict_name(&ln(k), &stamp);
        let rename = BTreeMap::from([(rn(k), new.clone())]);
        remote.pull(&[rn(k)], &pair.local, &pair.remote, &rename, o.progress, o.cancel)?;
        (o.log)(&format!("conflict: older disk copy kept on the PC as {new}"));
    }
    // local older: park it, then remote overwrites
    for k in &p.conflict_local {
        let new = conflict_name(&ln(k), &stamp);
        std::fs::rename(pair.local.join(ln(k)), pair.local.join(&new))?;
        (o.log)(&format!("conflict: local copy kept as {new}"));
    }

    if !p.del_remote.is_empty() {
        let names: Vec<String> = p.del_remote.iter().map(rn).collect();
        remote.trash(&names, &pair.remote, &join(&join(&pair.remote, TRASH), &stamp))?;
        (o.log)(&format!("deleted on disk (to trash): {}", p.del_remote.len()));
    }
    for k in &p.del_local {
        let src = pair.local.join(ln(k));
        let dst = pair.local.join(TRASH).join(&stamp).join(ln(k));
        if let Some(d) = dst.parent() {
            std::fs::create_dir_all(d)?;
        }
        if std::fs::rename(&src, &dst).is_err() {
            std::fs::copy(&src, &dst)?;
            std::fs::remove_file(&src)?;
        }
    }
    if !p.del_local.is_empty() {
        (o.log)(&format!("deleted locally (to trash): {}", p.del_local.len()));
    }

    // keep whichever spelling (NFC/NFD) the other side already uses, so accented names don't duplicate
    let pushes: Vec<(String, String)> = p
        .push
        .iter()
        .chain(&p.conflict_remote)
        .map(|k| (ln(k), if rem.contains_key(k) { rn(k) } else { ln(k) }))
        .collect();
    if !pushes.is_empty() {
        remote.push(&pair.local, &pushes, &pair.remote, o.progress, o.cancel)?;
        (o.log)(&format!("pushed {}", pushes.len()));
    }
    let pull_keys: Vec<&String> = p.pull.iter().chain(&p.conflict_local).collect();
    let pulls: Vec<String> = pull_keys.iter().map(|k| rn(k)).collect();
    if !pulls.is_empty() {
        let rename: BTreeMap<String, String> =
            pull_keys.iter().map(|k| (rn(k), if local.contains_key(*k) { ln(k) } else { rn(k) })).collect();
        remote.pull(&pulls, &pair.local, &pair.remote, &rename, o.progress, o.cancel)?;
        (o.log)(&format!("pulled {}", pulls.len()));
    }

    let (post_l, post_r) = snapshot(remote, pair)?;
    for k in &p.rmdir_remote {
        // folder removed locally: remove the remote copy only if now empty
        let prefix = format!("{k}/");
        if !post_r.keys().any(|o| o.starts_with(&prefix)) {
            if let Some(e) = post_r.get(k) {
                remote.delete(&[e.name.clone()], &pair.remote)?;
            }
        }
    }
    for k in &p.rmdir_local {
        if let Some(e) = post_l.get(k) {
            let d = pair.local.join(&e.name);
            if std::fs::read_dir(&d).is_ok_and(|mut it| it.next().is_none()) {
                std::fs::remove_dir(&d)?;
            }
        }
    }
    let (post_l, post_r) = snapshot(remote, pair)?;
    let mut state = BaseMap::new();
    for (k, l) in &post_l {
        if let Some(r) = post_r.get(k) {
            if l.kind == r.kind {
                state.insert(k.clone(), Base { size: l.size, ml: l.mtime, mr: r.mtime, kind: l.kind.to_string() });
            }
        }
    }
    pair.save(&state)?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(size: u64, mt: i64, name: &str) -> Entry {
        Entry { kind: 'f', size, mtime: mt, name: name.into() }
    }
    fn b(size: u64, ml: i64) -> Base {
        Base { size, ml, mr: ml, kind: "f".into() }
    }
    fn tree(v: &[(&str, (u64, i64))]) -> Tree {
        v.iter().map(|(k, (s, m))| (k.to_string(), f(*s, *m, k))).collect()
    }
    fn base(v: &[(&str, Base)]) -> BaseMap {
        v.iter().map(|(k, x)| (k.to_string(), x.clone())).collect()
    }
    fn plan(l: &[(&str, (u64, i64))], r: &[(&str, (u64, i64))], bs: &[(&str, Base)], force: bool) -> std::result::Result<Plan, SyncAborted> {
        compute_plan(&tree(l), &tree(r), &base(bs), 0.5, force)
    }
    fn v(s: &str) -> Vec<String> {
        vec![s.to_string()]
    }

    #[test]
    fn new_files() {
        assert_eq!(plan(&[("a", (1, 100))], &[], &[], false).unwrap().push, v("a"));
        assert_eq!(plan(&[], &[("a", (1, 100))], &[], false).unwrap().pull, v("a"));
    }

    #[test]
    fn unchanged_within_tolerance() {
        let p = plan(&[("a", (1, 100))], &[("a", (1, 101))], &[("a", b(1, 100))], false).unwrap();
        assert!(p.is_empty() && p.unchanged == 1);
    }

    #[test]
    fn edits() {
        let bs = [("a", b(1, 100))];
        assert_eq!(plan(&[("a", (2, 200))], &[("a", (1, 100))], &bs, false).unwrap().push, v("a"));
        assert_eq!(plan(&[("a", (1, 100))], &[("a", (2, 200))], &bs, false).unwrap().pull, v("a"));
    }

    #[test]
    fn conflicts_newer_wins() {
        let bs = [("a", b(1, 100))];
        assert_eq!(plan(&[("a", (2, 300))], &[("a", (3, 200))], &bs, false).unwrap().conflict_remote, v("a"));
        assert_eq!(plan(&[("a", (2, 200))], &[("a", (3, 300))], &bs, false).unwrap().conflict_local, v("a"));
    }

    #[test]
    fn deletions_only_when_other_side_untouched() {
        let bs = [("a", b(1, 100))];
        assert_eq!(plan(&[], &[("a", (1, 100))], &bs, false).unwrap().del_remote, v("a"));
        assert_eq!(plan(&[("a", (1, 100))], &[], &bs, false).unwrap().del_local, v("a"));
    }

    #[test]
    fn edit_beats_delete() {
        let bs = [("a", b(1, 100))];
        assert_eq!(plan(&[], &[("a", (2, 200))], &bs, false).unwrap().pull, v("a"));
        assert_eq!(plan(&[("a", (2, 200))], &[], &bs, false).unwrap().push, v("a"));
    }

    #[test]
    fn both_deleted_is_nothing() {
        assert!(plan(&[], &[], &[("a", b(1, 100))], false).unwrap().is_empty());
    }

    #[test]
    fn mass_delete_guard() {
        let keys: Vec<String> = (0..100).map(|i| format!("k{i}")).collect();
        let bs: Vec<(&str, Base)> = keys.iter().map(|k| (k.as_str(), b(1, 100))).collect();
        let remote: Vec<(&str, (u64, i64))> = keys.iter().map(|k| (k.as_str(), (1, 100))).collect();
        assert!(plan(&[], &remote, &bs, false).is_err());
        assert_eq!(plan(&[], &remote, &bs, true).unwrap().del_remote.len(), 100);
        // small deletes are fine
        assert_eq!(plan(&[], &[("a", (1, 100))], &[("a", b(1, 100))], false).unwrap().del_remote, v("a"));
    }

    #[test]
    fn one_way_to_remote_never_copies_back() {
        let m = |l: &[(&str, (u64, i64))], r: &[(&str, (u64, i64))], bs: &[(&str, Base)]| compute_plan_mode(&tree(l), &tree(r), &base(bs), Mode::ToRemote, 0.5, false).unwrap();
        // remote-only file the user made themselves: left alone, not pulled, not deleted
        let p = m(&[], &[("a", (1, 100))], &[]);
        assert!(p.is_empty());
        // remote-only file that an earlier sync put there: removed
        assert_eq!(m(&[], &[("a", (1, 100))], &[("a", b(1, 100))]).del_remote, v("a"));
        // both changed: local wins, no conflict copy
        let p = m(&[("a", (2, 300))], &[("a", (3, 200))], &[("a", b(1, 100))]);
        assert_eq!(p.push, v("a"));
        assert!(p.conflict_local.is_empty() && p.conflict_remote.is_empty() && p.pull.is_empty());
        // deleted remotely: restored from the PC
        assert_eq!(m(&[("a", (1, 100))], &[], &[("a", b(1, 100))]).push, v("a"));
    }

    #[test]
    fn one_way_to_local_never_pushes() {
        let m = |l: &[(&str, (u64, i64))], r: &[(&str, (u64, i64))], bs: &[(&str, Base)]| compute_plan_mode(&tree(l), &tree(r), &base(bs), Mode::ToLocal, 0.5, false).unwrap();
        assert!(m(&[("a", (1, 100))], &[], &[]).is_empty());
        assert_eq!(m(&[("a", (1, 100))], &[], &[("a", b(1, 100))]).del_local, v("a"));
        let p = m(&[("a", (2, 300))], &[("a", (3, 200))], &[("a", b(1, 100))]);
        assert_eq!(p.pull, v("a"));
        assert!(p.push.is_empty());
    }

    #[test]
    fn two_pc_folders_sync_and_keep_times() {
        let root = std::env::temp_dir().join(format!("totality-sync-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("one.txt"), "hello").unwrap();
        std::fs::write(a.join("sub").join("two.txt"), "world!").unwrap();
        std::fs::write(b.join("only-b.txt"), "mine").unwrap();
        let mut remote = LocalRemote { root: b.clone() };
        let mut pair = Pair::new(&a, "", root.join("state.json")).unwrap();
        pair.mode = Mode::ToRemote;
        let (p, l, r) = super::plan(&mut remote, &pair, false).unwrap();
        assert_eq!(p.push.len(), 2, "{p:?}");
        let mut log = |_: &str| {};
        super::run(&mut remote, &pair, &p, &l, &r, &mut RunOptions { progress: &totality_transfer::session::NoProgress, cancel: &CancelToken::new(), log: &mut log }).unwrap();
        assert_eq!(std::fs::read_to_string(b.join("sub").join("two.txt")).unwrap(), "world!");
        assert!(b.join("only-b.txt").exists(), "a file the user made on the other side is left alone");
        // same size and time afterwards: nothing left to do
        assert!(super::plan(&mut remote, &pair, false).unwrap().0.is_empty());
        // both ways: a change on the B side comes back to A
        pair.mode = Mode::Both;
        let (p, _, _) = super::plan(&mut remote, &pair, false).unwrap();
        assert_eq!(p.pull, v("only-b.txt"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn directories() {
        let d = || BTreeMap::from([("d".to_string(), Entry { kind: 'd', size: 0, mtime: 1, name: "d".into() })]);
        let bd = || BaseMap::from([("d".to_string(), Base { size: 0, ml: 1, mr: 1, kind: "d".into() })]);
        let e = Tree::new();
        let empty = BaseMap::new();
        assert_eq!(compute_plan(&d(), &e, &empty, 0.5, false).unwrap().mkdir_remote, v("d"));
        assert_eq!(compute_plan(&e, &d(), &empty, 0.5, false).unwrap().mkdir_local, v("d"));
        assert_eq!(compute_plan(&d(), &e, &bd(), 0.5, false).unwrap().rmdir_local, v("d"));
        assert_eq!(compute_plan(&e, &d(), &bd(), 0.5, false).unwrap().rmdir_remote, v("d"));
    }

    #[test]
    fn conflict_names() {
        assert_eq!(conflict_name("a/b.txt", "S"), "a/b.conflict-S.txt");
        assert_eq!(conflict_name("noext", "S"), "noext.conflict-S");
        assert_eq!(conflict_name(".hidden", "S"), ".hidden.conflict-S");
        assert_eq!(conflict_name("x.d/file", "S"), "x.d/file.conflict-S");
    }
}
