//! "Recover deleted files": scans a drive or disk image with `totality-recover`, lists what it found and copies chosen
//! files to another place. Reads the source only. Progress arrives as `recover:progress`, `recover:done` and
//! `recover:copy` events; the file list is fetched in pages with `recover_items`.
use crate::{SResult, Service, ServiceError};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use totality_recover::verify::Verdict;
use totality_recover::{Found, Rating, Scan};

fn err(kind: &str, message: impl Into<String>) -> ServiceError {
    ServiceError { kind: kind.into(), message: message.into() }
}

struct Entry {
    source: String,
    scan: Option<Scan>,
    /// set by `recover_cancel`; the scan and the copy look at it between steps
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub(crate) struct State {
    next: AtomicU64,
    scans: Mutex<HashMap<u64, Arc<Mutex<Entry>>>>,
}

fn rating_of(word: &str) -> Option<Rating> {
    Some(match word {
        "intact" => Rating::Intact,
        "likely" => Rating::Likely,
        "partly" => Rating::Partly,
        "overwritten" => Rating::Overwritten,
        "unknown" => Rating::Unknown,
        _ => return None,
    })
}

impl Service {
    fn recover_entry(&self, id: u64) -> SResult<Arc<Mutex<Entry>>> {
        self.inner.recover.scans.lock().unwrap().get(&id).cloned().ok_or_else(|| err("NotFound", "that scan is no longer there"))
    }

    /// Starts a scan on a worker thread and returns its number. `source` is a volume (`\\.\D:`), a disk
    /// (`\\.\PhysicalDrive1`) or an image file. Raw volumes and disks need an administrator.
    pub fn recover_scan_start(&self, source: String, partition: Option<usize>, deep: bool, carve: bool) -> SResult<u64> {
        let id = self.inner.recover.next.fetch_add(1, Ordering::SeqCst) + 1;
        let entry = Arc::new(Mutex::new(Entry { source: source.clone(), scan: None, cancel: Arc::new(AtomicBool::new(false)) }));
        self.inner.recover.scans.lock().unwrap().insert(id, entry.clone());
        let svc = self.clone();
        let cancel = entry.lock().unwrap().cancel.clone();
        // a long APFS scan saves its progress here, so a stopped or crashed scan can go on from where it was
        let checkpoint = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (&source, partition).hash(&mut h);
            let dir = self.inner.dir.join("recover");
            let _ = std::fs::create_dir_all(&dir);
            dir.join(format!("{:016x}.checkpoint", h.finish()))
        };
        std::thread::spawn(move || {
            let report = |stage: &str, done: u64, total: u64| svc.emit("recover:progress", json!({ "id": id, "stage": stage, "pct": done * 100 / total.max(1) }));
            let run = || -> std::io::Result<Scan> {
                let mut vol = totality_recover::volume::open_path(&source, partition)?;
                let kind = vol.kind();
                vol.set_checkpoint(&checkpoint, std::time::Duration::from_secs(120));
                report("reading the file records", 0, 1);
                let mut last = 101;
                let mut scan = vol.scan(deep, &mut |d, t| {
                    let pct = d * 100 / t.max(1);
                    if pct != last {
                        last = pct;
                        report("searching the whole volume", d, t);
                    }
                    !cancel.load(Ordering::SeqCst)
                })?;
                if carve {
                    let mut last = 101;
                    match vol.carve(&mut |d, t| {
                        let pct = d * 100 / t.max(1);
                        if pct != last {
                            last = pct;
                            report("searching free space by file signature", d, t);
                        }
                        !cancel.load(Ordering::SeqCst)
                    }) {
                        Ok(found) => scan.items.extend(found),
                        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {}
                        Err(e) => return Err(e),
                    }
                }
                let _ = kind;
                Ok(scan)
            };
            match run() {
                Ok(scan) => {
                    let (count, deleted) = (scan.items.len(), scan.items.iter().filter(|f| f.deleted && !f.is_dir).count());
                    let damaged = scan.damaged_records;
                    entry.lock().unwrap().scan = Some(scan);
                    svc.emit("recover:done", json!({ "id": id, "ok": true, "count": count, "deleted": deleted, "damaged": damaged }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    svc.emit("recover:done", json!({ "id": id, "ok": false, "cancelled": true, "resumable": checkpoint.exists(), "error": "Scan cancelled." }));
                }
                Err(e) => {
                    let msg = if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(5) { "Windows refused to open it for reading: run Totality as administrator".to_string() } else { e.to_string() };
                    svc.emit("recover:done", json!({ "id": id, "ok": false, "error": msg }));
                }
            }
        });
        Ok(id)
    }

    /// One page of the files a scan found. `ratings` are words ("intact", "likely", ...); empty means all.
    pub fn recover_items(&self, id: u64, text: &str, ratings: &[String], deleted_only: bool, offset: usize, limit: usize) -> SResult<Value> {
        let entry = self.recover_entry(id)?;
        let guard = entry.lock().unwrap();
        let scan = guard.scan.as_ref().ok_or_else(|| err("NotReady", "the scan is still running"))?;
        let want: Vec<Rating> = ratings.iter().filter_map(|w| rating_of(w)).collect();
        let text = text.to_lowercase();
        let mut total = 0usize;
        let mut page = Vec::new();
        for (n, f) in scan.items.iter().enumerate() {
            if f.is_dir || (deleted_only && !f.deleted) || (!want.is_empty() && !want.contains(&f.rating)) || (!text.is_empty() && !f.path.to_lowercase().contains(&text)) {
                continue;
            }
            if total >= offset && page.len() < limit {
                page.push(json!({ "n": n, "path": f.path, "size": f.size, "mtime": f.mtime, "rating": f.rating.word(), "deleted": f.deleted, "note": f.note }));
            }
            total += 1;
        }
        Ok(json!({ "total": total, "items": page, "source": guard.source }))
    }

    /// Copies the files with these item numbers into `dest` (a folder on another drive). Progress as `recover:copy`.
    pub fn recover_copy_start(&self, id: u64, picks: Vec<usize>, dest: String, partition: Option<usize>) -> SResult<u64> {
        let entry = self.recover_entry(id)?;
        let (source, cancel) = {
            let g = entry.lock().unwrap();
            (g.source.clone(), g.cancel.clone())
        };
        cancel.store(false, Ordering::SeqCst);
        let dest_path = PathBuf::from(&dest);
        if let Some(why) = totality_recover::safety::same_disk(&source, &dest_path) {
            return Err(err("SameDisk", why));
        }
        let svc = self.clone();
        std::thread::spawn(move || {
            let items: Vec<Found> = {
                let g = entry.lock().unwrap();
                match g.scan.as_ref() {
                    Some(s) => picks.iter().filter_map(|&n| s.items.get(n).cloned()).collect(),
                    None => Vec::new(),
                }
            };
            let total = items.len();
            let mut vol = match totality_recover::volume::open_path(&source, partition) {
                Ok(v) => v,
                Err(e) => {
                    svc.emit("recover:copied", json!({ "id": id, "ok": false, "error": e.to_string() }));
                    return;
                }
            };
            let (mut whole, mut damaged, mut failed) = (0usize, 0usize, 0usize);
            let mut problems: Vec<Value> = Vec::new();
            let mut stopped = false;
            for (i, f) in items.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    stopped = true;
                    break;
                }
                let rel: PathBuf = f.path.split('/').filter(|p| !p.is_empty() && *p != "." && *p != "..").map(|p| p.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\') || (c as u32) < 32 { '_' } else { c }).collect::<String>()).collect();
                match vol.recover(f, &dest_path.join(rel)) {
                    Ok(r) if r.missing == 0 && !matches!(r.verdict, Verdict::Damaged(_) | Verdict::Suspect(_)) => whole += 1,
                    Ok(r) => {
                        damaged += 1;
                        let why = match &r.verdict {
                            Verdict::Damaged(w) | Verdict::Suspect(w) => w.clone(),
                            _ => format!("{} bytes could not be read", r.missing),
                        };
                        problems.push(json!({ "path": f.path, "why": why }));
                    }
                    Err(e) => {
                        failed += 1;
                        problems.push(json!({ "path": f.path, "why": e.to_string() }));
                    }
                }
                svc.emit("recover:copy", json!({ "id": id, "done": i + 1, "total": total, "current": f.path }));
            }
            svc.emit("recover:copied", json!({ "id": id, "ok": true, "total": total, "whole": whole, "damaged": damaged, "failed": failed, "cancelled": stopped, "problems": problems }));
        });
        Ok(id)
    }

    /// Asks a running scan or copy to stop at its next step. Files already copied stay.
    pub fn recover_cancel(&self, id: u64) {
        if let Ok(e) = self.recover_entry(id) {
            e.lock().unwrap().cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn recover_forget(&self, id: u64) {
        self.inner.recover.scans.lock().unwrap().remove(&id);
    }
}
