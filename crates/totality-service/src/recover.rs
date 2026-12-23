//! "Recover deleted files": scans a drive or disk image with `totality-recover`, lists what it found and copies chosen
//! files to another place. Reads the source only. Progress arrives as `recover:progress`, `recover:done` and
//! `recover:copy` events; the file list is fetched in pages with `recover_items`.
use crate::{SResult, Service, ServiceError};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use totality_recover::fat::FatTable;
use totality_recover::raid::{Layout, Raid};
use totality_recover::source::{FileSource, Source};
use totality_recover::verify::Verdict;
use totality_recover::volume::Volume;
use totality_recover::{Found, Rating, Scan};

fn err(kind: &str, message: impl Into<String>) -> ServiceError {
    ServiceError { kind: kind.into(), message: message.into() }
}

/// Where a volume lies on a disk, as `recover_volumes_start` reports it.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
pub struct VolumeAt {
    pub offset: u64,
    pub len: u64,
}

/// A RAID set: its disks (`null` for one that is gone), and how it was made (see `raid_detect`).
#[derive(Clone, Debug, serde::Deserialize)]
pub struct RaidOptions {
    pub disks: Vec<Option<String>>,
    pub layout: String,
    pub stripe: u64,
    pub order: Option<Vec<usize>>,
    pub delay: Option<u64>,
    pub data_offset: Option<u64>,
}

/// What else decides which volume is read and how. Every field is optional; `{}` is the plain scan of before.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct ScanOptions {
    /// the volume at this place of the disk, instead of the first that opens
    pub volume: Option<VolumeAt>,
    /// APFS: the volume as it was after this transaction
    pub version: Option<u64>,
    /// FAT: "auto", "1" or "2": which copy of the allocation table to follow
    pub fat: Option<String>,
    /// the volume lies on a RAID set (then `source` is only a label)
    pub raid: Option<RaidOptions>,
    /// NTFS: also list alternate data streams (`file:stream`)
    pub streams: Option<bool>,
    /// file types for the signature search, in the text format of `recover make-type` (one per line)
    pub types: Option<String>,
}

impl ScanOptions {
    fn from_value(v: &Value) -> SResult<ScanOptions> {
        if v.is_null() {
            return Ok(ScanOptions::default());
        }
        serde_json::from_value(v.clone()).map_err(|e| err("BadOptions", format!("the options are not understood: {e}")))
    }

    /// The paths that are read, for the check that the destination is on another disk.
    fn sources(&self, source: &str) -> Vec<String> {
        match &self.raid {
            Some(r) => r.disks.iter().flatten().cloned().collect(),
            None => vec![source.to_string()],
        }
    }
}

/// Opens the volume the options name, and says where it starts on the source.
fn open_with(source: &str, partition: Option<usize>, o: &ScanOptions) -> std::io::Result<(Volume<Box<dyn Source>>, u64)> {
    let (mut vol, base) = if let Some(r) = &o.raid {
        let layout = Layout::from_name(&r.layout).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("'{}' is not a RAID layout", r.layout)))?;
        let order = r.order.clone().unwrap_or_else(|| (0..r.disks.len()).collect());
        let cfg = Raid { layout, stripe: r.stripe, order, delay: r.delay.unwrap_or(1), data_offset: r.data_offset.unwrap_or(0) };
        (totality_recover::volume::open_raid(&r.disks, cfg)?, 0)
    } else if let Some(v) = o.volume {
        let path = source.to_string();
        (totality_recover::volume::open_at(&|| FileSource::open(&path).map(|s| Box::new(s) as Box<dyn Source>), v.offset, v.len)?, v.offset)
    } else {
        totality_recover::volume::open_path_based(source, partition)?
    };
    vol.set_streams(o.streams.unwrap_or(false));
    if let Some(f) = &o.fat {
        let which = match f.as_str() {
            "1" => FatTable::First,
            "2" => FatTable::Second,
            _ => FatTable::Auto,
        };
        vol.set_fat_table(which)?;
    }
    Ok((vol, base))
}

fn friendly(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(5) {
        "Windows refused to open it for reading: run Totality as administrator".to_string()
    } else {
        e.to_string()
    }
}

struct Entry {
    source: String,
    partition: Option<usize>,
    options: ScanOptions,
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
        self.recover_scan_start_with(source, partition, deep, carve, Value::Null)
    }

    /// [`Service::recover_scan_start`] with the options of [`ScanOptions`] (as JSON; `null` for none).
    pub fn recover_scan_start_with(&self, source: String, partition: Option<usize>, deep: bool, carve: bool, options: Value) -> SResult<u64> {
        let opts = ScanOptions::from_value(&options)?;
        let types = match &opts.types {
            Some(text) if !text.trim().is_empty() => totality_recover::carve::parse_types(text).map_err(|e| err("BadTypes", e))?,
            _ => Vec::new(),
        };
        let source = if let Some(r) = &opts.raid { format!("RAID: {}", r.disks.iter().map(|d| d.clone().unwrap_or_else(|| "(missing)".into())).collect::<Vec<_>>().join(" + ")) } else { source };
        let id = self.inner.recover.next.fetch_add(1, Ordering::SeqCst) + 1;
        let entry = Arc::new(Mutex::new(Entry { source: source.clone(), partition, options: opts.clone(), scan: None, cancel: Arc::new(AtomicBool::new(false)) }));
        self.inner.recover.scans.lock().unwrap().insert(id, entry.clone());
        let svc = self.clone();
        let cancel = entry.lock().unwrap().cancel.clone();
        // a long APFS scan saves its progress here, so a stopped or crashed scan can go on from where it was
        let checkpoint = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (&source, partition, format!("{:?}", opts)).hash(&mut h);
            let dir = self.inner.dir.join("recover");
            let _ = std::fs::create_dir_all(&dir);
            dir.join(format!("{:016x}.checkpoint", h.finish()))
        };
        std::thread::spawn(move || {
            let report = |stage: &str, done: u64, total: u64| svc.emit("recover:progress", json!({ "id": id, "stage": stage, "pct": done * 100 / total.max(1) }));
            let run = || -> std::io::Result<Scan> {
                let (mut vol, _) = open_with(&source, partition, &opts)?;
                let kind = vol.kind();
                vol.set_checkpoint(&checkpoint, std::time::Duration::from_secs(120));
                report("reading the file records", 0, 1);
                let mut last = 101;
                let mut progress = |d: u64, t: u64| {
                    let pct = d * 100 / t.max(1);
                    if pct != last {
                        last = pct;
                        report("searching the whole volume", d, t);
                    }
                    !cancel.load(Ordering::SeqCst)
                };
                let mut scan = match opts.version {
                    Some(x) => vol.scan_at(x, &mut progress)?,
                    None => vol.scan(deep, &mut progress)?,
                };
                if carve {
                    let mut last = 101;
                    match vol.carve_with(&types, &mut |d, t| {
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
                    svc.emit("recover:done", json!({ "id": id, "ok": false, "error": friendly(&e) }));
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
        let (source, cancel, opts, scan_partition) = {
            let g = entry.lock().unwrap();
            (g.source.clone(), g.cancel.clone(), g.options.clone(), g.partition)
        };
        let partition = partition.or(scan_partition);
        cancel.store(false, Ordering::SeqCst);
        let dest_path = PathBuf::from(&dest);
        for s in opts.sources(&source) {
            if let Some(why) = totality_recover::safety::same_disk(&s, &dest_path) {
                return Err(err("SameDisk", why));
            }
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
            let mut vol = match open_with(&source, partition, &opts) {
                Ok((v, _)) => v,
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

    fn recover_next_id(&self) -> u64 {
        self.inner.recover.next.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Lists the volumes on a disk or image with how good each looks (`deep` searches every 4 KB for volumes, which reads the whole disk). The
    /// answer is one `recover:volumes` event: `volumes` holds `offset`, `len`, `kind`, `opened`, `items`, `sampled` and `verified` of each, best first;
    /// give `{offset, len}` of one as the `volume` option of a scan.
    pub fn recover_volumes_start(&self, source: String, deep: bool) -> SResult<u64> {
        let id = self.recover_next_id();
        let svc = self.clone();
        std::thread::spawn(move || match totality_recover::volume::candidates(&source, deep) {
            Ok(list) => {
                let volumes: Vec<Value> = list.iter().map(|c| json!({ "offset": c.offset, "len": c.len, "kind": c.kind, "opened": c.quality.opened, "items": c.quality.items, "sampled": c.quality.sampled, "verified": c.quality.verified })).collect();
                svc.emit("recover:volumes", json!({ "id": id, "ok": true, "volumes": volumes }));
            }
            Err(e) => svc.emit("recover:volumes", json!({ "id": id, "ok": false, "error": friendly(&e) })),
        });
        Ok(id)
    }

    /// Works out how a RAID set was made from its disks (`null` for a missing one): the best few settings come as one `recover:raid` event
    /// (`settings`: `layout`, `stripe`, `order`, `data_offset`, `score`; the first is the likeliest). It reads the disks many times and takes seconds.
    pub fn recover_raid_detect_start(&self, disks: Vec<Option<String>>) -> SResult<u64> {
        if disks.len() < 2 || disks.iter().filter(|d| d.is_none()).count() > 1 || disks.iter().flatten().any(|d| d.trim().is_empty()) {
            return Err(err("BadRaid", "give two or more disks, and at most one of them missing"));
        }
        let id = self.recover_next_id();
        let svc = self.clone();
        std::thread::spawn(move || match totality_recover::volume::detect_raid(&disks) {
            Ok(ranked) => {
                let settings: Vec<Value> = ranked.iter().take(5).map(|(c, score)| json!({ "layout": c.layout.name(), "stripe": c.stripe, "order": c.order, "delay": c.delay, "data_offset": c.data_offset, "score": score })).collect();
                svc.emit("recover:raid", json!({ "id": id, "ok": true, "settings": settings }));
            }
            Err(e) => svc.emit("recover:raid", json!({ "id": id, "ok": false, "error": friendly(&e) })),
        });
        Ok(id)
    }

    /// APFS: the earlier states of a volume, as one `recover:versions` event (`versions`: `xid`, `files`, `folders` of each, newest first, at most
    /// the newest 30). Give an `xid` as the `version` option of a scan to look at the volume as it was then.
    pub fn recover_versions_start(&self, source: String, partition: Option<usize>, options: Value) -> SResult<u64> {
        let opts = ScanOptions::from_value(&options)?;
        let id = self.recover_next_id();
        let svc = self.clone();
        std::thread::spawn(move || {
            let run = || -> std::io::Result<Value> {
                let (mut vol, _) = open_with(&source, partition, &opts)?;
                if vol.kind() != "APFS" {
                    return Ok(json!({ "id": id, "ok": true, "kind": vol.kind(), "versions": [] }));
                }
                let mut out = Vec::new();
                for x in vol.versions(&mut |_, _| true)?.into_iter().take(30) {
                    let s = vol.scan_at(x, &mut |_, _| true)?;
                    out.push(json!({ "xid": x, "files": s.items.iter().filter(|f| !f.is_dir && !f.deleted).count(), "folders": s.items.iter().filter(|f| f.is_dir && !f.deleted).count() }));
                }
                Ok(json!({ "id": id, "ok": true, "kind": "APFS", "versions": out }))
            };
            match run() {
                Ok(v) => svc.emit("recover:versions", v),
                Err(e) => svc.emit("recover:versions", json!({ "id": id, "ok": false, "error": friendly(&e) })),
            }
        });
        Ok(id)
    }

    /// Where the chosen files of a scan lie on the disk: one `recover:sectors` event with `text` in sectors (or bytes when `unit` is "bytes"), as
    /// plain text or, with `csv`, as CSV (the same lists as `totality-cli recover sectors`). It opens the volume again to read its geometry.
    pub fn recover_sectors_start(&self, id: u64, picks: Vec<usize>, unit: String, sector_size: u64, csv: bool) -> SResult<u64> {
        use totality_recover::fragments::{format_csv, format_text, Row, Unit};
        if sector_size < 512 || !sector_size.is_power_of_two() || !(unit == "sectors" || unit == "bytes") {
            return Err(err("BadOptions", "the unit is sectors or bytes, the sector size a power of two of at least 512"));
        }
        let entry = self.recover_entry(id)?;
        let (source, partition, opts, items) = {
            let g = entry.lock().unwrap();
            let scan = g.scan.as_ref().ok_or_else(|| err("NotReady", "the scan is still running"))?;
            (g.source.clone(), g.partition, g.options.clone(), picks.iter().filter_map(|&n| scan.items.get(n).cloned()).collect::<Vec<Found>>())
        };
        let svc = self.clone();
        std::thread::spawn(move || {
            let run = || -> std::io::Result<Value> {
                let (vol, base) = open_with(&source, partition, &opts)?;
                let (mut rows, mut skipped) = (Vec::new(), 0);
                for f in &items {
                    match vol.fragments(f) {
                        Ok(mut frags) => {
                            frags.iter_mut().for_each(|fr| fr.offset += base);
                            rows.push(Row { path: f.path.clone(), size: f.size, fragments: frags });
                        }
                        Err(_) => skipped += 1,
                    }
                }
                let unit = if unit == "bytes" { Unit::Bytes } else { Unit::Sectors(sector_size) };
                Ok(json!({ "id": id, "ok": true, "files": rows.len(), "skipped": skipped, "text": if csv { format_csv(&rows, unit) } else { format_text(&rows, unit) } }))
            };
            match run() {
                Ok(v) => svc.emit("recover:sectors", v),
                Err(e) => svc.emit("recover:sectors", json!({ "id": id, "ok": false, "error": friendly(&e) })),
            }
        });
        Ok(id)
    }

    /// Makes a file type for the signature search from sample files (a folder of them, at most 64 files and 256 MB): returns `line`, a line of the
    /// types text of the `types` scan option.
    pub fn recover_make_type(&self, ext: &str, dir: &str) -> SResult<Value> {
        let mut samples: Vec<Vec<u8>> = Vec::new();
        let mut total = 0u64;
        let rd = std::fs::read_dir(dir).map_err(|e| err("Io", format!("{dir}: {e}")))?;
        for e in rd.flatten().filter(|e| e.path().is_file()).take(64) {
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            total += len;
            if total > 256 << 20 {
                return Err(err("TooBig", "the samples together are over 256 MB: use smaller or fewer files"));
            }
            samples.push(std::fs::read(e.path()).map_err(|e| err("Io", e.to_string()))?);
        }
        let refs: Vec<&[u8]> = samples.iter().map(|s| s.as_slice()).collect();
        let ext = ext.split(',').next().unwrap_or("").trim().trim_start_matches('.').to_string();
        match totality_recover::carve::signature_from_samples(&refs, &ext) {
            Ok(t) => Ok(json!({ "line": t.to_line(), "samples": samples.len() })),
            Err(e) => Err(err("NotEnough", e)),
        }
    }

    /// Tests the types of a types text on one file (at most 64 MB of it is read): for each, `ext`, whether its start matches and where it would end the file.
    pub fn recover_test_type(&self, types: &str, file: &str) -> SResult<Value> {
        let parsed = totality_recover::carve::parse_types(types).map_err(|e| err("BadTypes", e))?;
        let mut data = Vec::new();
        {
            use std::io::Read;
            std::fs::File::open(file).and_then(|f| f.take(64 << 20).read_to_end(&mut data)).map_err(|e| err("Io", format!("{file}: {e}")))?;
        }
        let rows: Vec<Value> = parsed.iter().map(|t| {
            let r = totality_recover::carve::test_type(t, &data, 512);
            json!({ "ext": t.ext, "matched": r.matched, "length": r.length })
        }).collect();
        Ok(json!({ "results": rows, "size": data.len() }))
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
