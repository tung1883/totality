//! "Recover deleted files": scans a drive or disk image with `totality-recover`, lists what it found and copies chosen
//! files to another place. Reads the source only. Progress arrives as `recover:progress`, `recover:done` and
//! `recover:copy` events; the file list is fetched in pages with `recover_items`.
use crate::{SResult, Service, ServiceError};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use totality_recover::fat::FatTable;
use totality_recover::raid::{Layout, Raid};
use totality_recover::source::{gpt_partitions, FileSource, Slice, Source};
use totality_recover::verify::Verdict;
use totality_recover::volume::Volume;
use totality_recover::{Found, Group, Rating, Scan};

fn err(kind: &str, message: impl Into<String>) -> ServiceError {
    ServiceError { kind: kind.into(), message: message.into() }
}

/// Where a volume lies on a disk, as `recover_volumes_start` reports it.
#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
pub struct VolumeAt {
    pub offset: u64,
    pub len: u64,
}

/// A RAID set: its disks (`null` for one that is gone), and how it was made (see `raid_detect`).
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct RaidOptions {
    pub disks: Vec<Option<String>>,
    pub layout: String,
    pub stripe: u64,
    pub order: Option<Vec<usize>>,
    pub delay: Option<u64>,
    pub data_offset: Option<u64>,
}

/// What else decides which volume is read and how. Every field is optional; `{}` is the plain scan of before.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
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
        serde_json::from_value(v.clone()).map_err(|e| err("BadOptions", format!("The options are not understood: {e}")))
    }

    /// The paths that are read, for the check that the destination is on another disk.
    fn sources(&self, source: &str) -> Vec<String> {
        match &self.raid {
            Some(r) => r.disks.iter().flatten().cloned().collect(),
            None => vec![source.to_string()],
        }
    }
}

/// The RAID settings of the options as the library takes them.
fn raid_config(r: &RaidOptions) -> std::io::Result<Raid> {
    let layout = Layout::from_name(&r.layout).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("'{}' is not a RAID layout", r.layout)))?;
    let order = r.order.clone().unwrap_or_else(|| (0..r.disks.len()).collect());
    Ok(Raid { layout, stripe: r.stripe, order, delay: r.delay.unwrap_or(1), data_offset: r.data_offset.unwrap_or(0) })
}

/// The bytes the volume lies on, for reading raw: the drive or image itself, or the RAID set put together. Offsets are those of
/// `open_with`'s `base` plus a volume offset.
fn raw_source(source: &str, o: &ScanOptions) -> std::io::Result<Box<dyn Source>> {
    match &o.raid {
        Some(r) => {
            let disks = r.disks.iter().map(|p| p.as_ref().map(FileSource::open).transpose()).collect::<std::io::Result<Vec<_>>>()?;
            Ok(Box::new(totality_recover::raid::RaidSource::new(disks, raid_config(r)?)?))
        }
        None => Ok(Box::new(FileSource::open(source)?)),
    }
}

/// Opens the volume the options name, and says where it starts on the source.
fn open_with(source: &str, partition: Option<usize>, o: &ScanOptions) -> std::io::Result<(Volume<Box<dyn Source>>, u64)> {
    let (mut vol, base) = if let Some(r) = &o.raid {
        totality_recover::volume::open_raid_based(&r.disks, raid_config(r)?)?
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

/// What the screen asks of a list. Every field is optional; `{}` is every file in the order the scan found them.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListFilter {
    /// part of the path (any case)
    pub text: String,
    /// the groups to keep (`Group::word`); none = all
    pub groups: Vec<String>,
    pub deleted_only: bool,
    /// the extensions to keep, without the dot, any case; none = all
    pub exts: Vec<String>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// modified at or after / before this time (seconds since 1970); a file with no known time is left out when either is set
    pub after: Option<i64>,
    pub before: Option<i64>,
    /// only files with a place inside this range of volume bytes (needs the map of the disk)
    pub range: Option<(u64, u64)>,
    /// `name`, `folder`, `size`, `modified` or `chance`; none = the order of the scan
    pub sort: Option<String>,
    pub desc: bool,
}

impl ListFilter {
    fn from_value(v: &Value) -> SResult<ListFilter> {
        serde_json::from_value(v.clone()).map_err(|e| err("BadOptions", format!("The filter is not understood: {e}")))
    }
}

/// The extension of a file name in lower case, without the dot; a stream (`a.txt:blob`) has the one of its file.
fn ext_of(name: &str) -> String {
    let n = name.split(':').next().unwrap_or(name);
    match n.rfind('.') {
        Some(i) if i + 1 < n.len() => n[i + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// The item numbers a filter keeps, in the order it asks for, and how many files each group has under every limit but the groups.
fn matching(g: &Entry, f: &ListFilter) -> SResult<(Vec<usize>, [u64; 5])> {
    let scan = g.scan.as_ref().ok_or_else(|| err("NotReady", "The scan is still running"))?;
    let want: Vec<Group> = f.groups.iter().filter_map(|w| Group::from_word(w)).collect();
    let text = f.text.to_lowercase();
    let exts: std::collections::HashSet<String> = f.exts.iter().map(|e| e.trim().trim_start_matches('.').to_lowercase()).filter(|e| !e.is_empty()).collect();
    let inside = place_filter(g.spans.as_deref(), f.range)?;
    let dated = f.after.is_some() || f.before.is_some();
    let mut counts = [0u64; 5];
    let mut order = Vec::new();
    for (n, it) in scan.items.iter().enumerate() {
        if it.is_dir || (f.deleted_only && !it.deleted) || (!text.is_empty() && !it.path.to_lowercase().contains(&text)) || !inside(n) {
            continue;
        }
        if (!exts.is_empty() && !exts.contains(&ext_of(&it.name))) || f.min_size.is_some_and(|m| it.size < m) || f.max_size.is_some_and(|m| it.size > m) {
            continue;
        }
        if dated && (it.mtime == 0 || f.after.is_some_and(|a| it.mtime < a) || f.before.is_some_and(|b| it.mtime >= b)) {
            continue;
        }
        let grp = it.group();
        counts[Group::ALL.iter().position(|x| *x == grp).unwrap()] += 1;
        if want.is_empty() || want.contains(&grp) {
            order.push(n);
        }
    }
    if let Some(key) = f.sort.as_deref() {
        let folder = |i: usize| {
            let it = &scan.items[i];
            it.path.get(..it.path.len().saturating_sub(it.name.len() + 1)).unwrap_or("").to_lowercase()
        };
        let by: Box<dyn Fn(&usize, &usize) -> std::cmp::Ordering + '_> = match key {
            "name" => Box::new(|a, b| scan.items[*a].name.to_lowercase().cmp(&scan.items[*b].name.to_lowercase())),
            "folder" => Box::new(|a, b| folder(*a).cmp(&folder(*b))),
            "size" => Box::new(|a, b| scan.items[*a].size.cmp(&scan.items[*b].size)),
            "modified" => Box::new(|a, b| scan.items[*a].mtime.cmp(&scan.items[*b].mtime)),
            "chance" => Box::new(|a, b| {
                let pos = |i: &usize| Group::ALL.iter().position(|x| *x == scan.items[*i].group()).unwrap();
                pos(a).cmp(&pos(b))
            }),
            other => return Err(err("BadOptions", format!("'{other}' is not something the list can be sorted by"))),
        };
        // a stable sort: files that compare equal stay in the order of the scan, ascending or descending
        if f.desc {
            order.sort_by(|a, b| by(b, a));
        } else {
            order.sort_by(|a, b| by(a, b));
        }
    }
    Ok((order, counts))
}

/// The test "does item n lie (even in part) inside `range`": always true without a range; with one it needs the places to be known.
fn place_filter(spans: Option<&[Option<(u64, u64)>]>, range: Option<(u64, u64)>) -> SResult<impl Fn(usize) -> bool + '_> {
    let known = match (range, spans) {
        (Some(_), None) => return Err(err("NotReady", "The map of the disk is still being made")),
        (r, s) => (r, s),
    };
    Ok(move |n: usize| match known {
        (Some((from, to)), Some(s)) => s.get(n).copied().flatten().is_some_and(|(a, b)| a < to && b > from),
        _ => true,
    })
}

/// Free and total bytes of the drive a path is on (by its letter), 0 and 0 when it is not a lettered drive.
fn free_of(path: &str) -> (u64, u64) {
    let letter: String = path.chars().take(2).collect::<String>().to_uppercase();
    totality_win::list_pc_drives().into_iter().find(|d| d.letter.to_uppercase() == letter).map(|d| (d.free, d.total)).unwrap_or((0, 0))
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
    /// where each item lies on the volume: its first and last byte + 1, by item number (made by `recover_map_start`; `None` for an item without a place)
    spans: Option<Vec<Option<(u64, u64)>>>,
    /// set by `recover_cancel`; the scan and the copy look at it between steps
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub(crate) struct State {
    next: AtomicU64,
    /// the number of the latest `recover_probe_start`: an older probe that is still going gives up between its steps
    probe: AtomicU64,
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
        self.inner.recover.scans.lock().unwrap().get(&id).cloned().ok_or_else(|| err("NotFound", "That scan is no longer there"))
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
        let entry = Arc::new(Mutex::new(Entry { source: source.clone(), partition, options: opts.clone(), scan: None, spans: None, cancel: Arc::new(AtomicBool::new(false)) }));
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
                report("Reading the file records", 0, 1);
                let mut last = 101;
                let mut progress = |d: u64, t: u64| {
                    let pct = d * 100 / t.max(1);
                    if pct != last {
                        last = pct;
                        report("Searching the whole volume", d, t);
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
                            report("Searching free space by file signature", d, t);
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
                    {
                        let mut g = entry.lock().unwrap();
                        g.scan = Some(scan);
                        g.spans = None;
                    }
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
        let scan = guard.scan.as_ref().ok_or_else(|| err("NotReady", "The scan is still running"))?;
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

    /// The files of a scan the screen shows: those whose path contains `text`, that are deleted when `deleted_only`, and that belong to one of
    /// `groups` (all when empty). `counts` holds, for the text and deleted filters only, how many files each group has, so the tags of the screen
    pub fn recover_list(&self, id: u64, text: &str, groups: &[String], deleted_only: bool, offset: usize, limit: usize) -> SResult<Value> {
        self.recover_list_in(id, text, groups, deleted_only, None, offset, limit)
    }

    /// [`Self::recover_list`] for the files with a place inside `range` (volume bytes, from the usage strip); needs the map to have been made.
    #[allow(clippy::too_many_arguments)]
    pub fn recover_list_in(&self, id: u64, text: &str, groups: &[String], deleted_only: bool, range: Option<(u64, u64)>, offset: usize, limit: usize) -> SResult<Value> {
        let f = ListFilter { text: text.to_string(), groups: groups.to_vec(), deleted_only, range, ..ListFilter::default() };
        self.recover_query(id, &serde_json::to_value(&f).unwrap(), offset, limit)
    }

    /// The files of a scan the screen shows, with every limit it can put on them (see [`ListFilter`]), in the order asked for: a page of `limit`
    /// files from `offset`. `counts` holds, for every limit except the groups, how many files each group has, so the tags of the screen stay the
    /// same whichever groups are switched on. `total` is what all pages together hold.
    pub fn recover_query(&self, id: u64, filter: &Value, offset: usize, limit: usize) -> SResult<Value> {
        let f = ListFilter::from_value(filter)?;
        let entry = self.recover_entry(id)?;
        let guard = entry.lock().unwrap();
        let (order, counts) = matching(&guard, &f)?;
        let scan = guard.scan.as_ref().unwrap();
        let page: Vec<Value> = order.iter().skip(offset).take(limit).map(|&n| {
            let it = &scan.items[n];
            json!({ "n": n, "path": it.path, "name": it.name, "size": it.size, "mtime": it.mtime, "rating": it.rating.word(), "group": it.group().word(), "deleted": it.deleted, "note": it.note })
        }).collect();
        let counts: serde_json::Map<String, Value> = Group::ALL.iter().zip(counts).map(|(g, c)| (g.word().to_string(), json!(c))).collect();
        Ok(json!({ "total": order.len(), "items": page, "counts": counts, "source": guard.source }))
    }

    /// The item numbers `recover_list` would list over all its pages: what "select all" means when the list is longer than one page.
    pub fn recover_pick(&self, id: u64, text: &str, groups: &[String], deleted_only: bool) -> SResult<Vec<usize>> {
        self.recover_pick_in(id, text, groups, deleted_only, None)
    }

    /// [`Self::recover_pick`] for the files with a place inside `range`.
    pub fn recover_pick_in(&self, id: u64, text: &str, groups: &[String], deleted_only: bool, range: Option<(u64, u64)>) -> SResult<Vec<usize>> {
        let f = ListFilter { text: text.to_string(), groups: groups.to_vec(), deleted_only, range, ..ListFilter::default() };
        self.recover_pick_q(id, &serde_json::to_value(&f).unwrap())
    }

    /// The item numbers of every page `recover_query` gives for this filter, in its order.
    pub fn recover_pick_q(&self, id: u64, filter: &Value) -> SResult<Vec<usize>> {
        let f = ListFilter::from_value(filter)?;
        let entry = self.recover_entry(id)?;
        let guard = entry.lock().unwrap();
        Ok(matching(&guard, &f)?.0)
    }

    /// Looks at one found file for the inspector: where it lies on the disk, what looking inside a copy of it shows, and a small picture of it.
    /// One `recover:probe` event answers: `{id, n, ok, sectors: [[byte offset on the disk, length]], verdict, verdictSkipped, preview: {w, h, data}}`
    /// (`data` is RGBA, base64; `verdict` and `preview` are null when not made). The copy goes to this PC's temp folder and is deleted at once;
    /// when that folder is on the disk being read, nothing is copied and the verdict says so (a source is never written to). A newer probe
    /// makes an older one that is still going stop early and say nothing.
    pub fn recover_probe_start(&self, id: u64, n: usize) -> SResult<u64> {
        const MAX_COPY: u64 = 64 << 20;
        let entry = self.recover_entry(id)?;
        let (source, partition, opts, f) = {
            let g = entry.lock().unwrap();
            let scan = g.scan.as_ref().ok_or_else(|| err("NotReady", "The scan is still running"))?;
            let f = scan.items.get(n).cloned().ok_or_else(|| err("NotFound", "There is no such file in this scan"))?;
            if f.is_dir {
                return Err(err("NotAFile", "That is a folder"));
            }
            (g.source.clone(), g.partition, g.options.clone(), f)
        };
        let seq = self.inner.recover.probe.fetch_add(1, Ordering::SeqCst) + 1;
        let svc = self.clone();
        std::thread::spawn(move || {
            let current = || svc.inner.recover.probe.load(Ordering::SeqCst) == seq;
            let say = |v: Value| {
                if current() {
                    svc.emit("recover:probe", v);
                }
            };
            if matches!(f.data, totality_recover::Data::Unsupported(_)) {
                return say(json!({ "id": id, "n": n, "ok": true, "sectors": [], "verdict": null, "verdictSkipped": false, "preview": null, "nameOnly": true }));
            }
            let (mut vol, base) = match open_with(&source, partition, &opts) {
                Ok(v) => v,
                Err(e) => return say(json!({ "id": id, "n": n, "ok": false, "error": friendly(&e) })),
            };
            let sectors: Vec<Value> = vol.fragments(&f).map(|fr| fr.iter().map(|x| json!([x.offset + base, x.len])).collect()).unwrap_or_default();
            if !current() {
                return;
            }
            let (mut verdict, mut skipped, mut preview) = (Value::Null, false, Value::Null);
            let dir = std::env::temp_dir().join(format!("totality-probe-{}", std::process::id()));
            let same = opts.sources(&source).iter().find_map(|s| totality_recover::safety::same_disk(s, &dir));
            if f.size > MAX_COPY || same.is_some() {
                skipped = true;
            } else {
                let ext = Path::new(&f.name).extension().map(|e| e.to_string_lossy().chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>()).unwrap_or_default();
                let tmp = dir.join(format!("{seq}.{ext}"));
                match vol.recover(&f, &tmp) {
                    Ok(r) => {
                        let lost = if r.missing > 0 { format!("{} bytes could not be read. ", r.missing) } else { String::new() };
                        verdict = json!(match &r.verdict {
                            Verdict::Good => format!("{lost}Checked: the file's own structure and check values hold"),
                            Verdict::Damaged(w) => format!("{lost}Damaged inside: {w}"),
                            Verdict::Suspect(w) => format!("{lost}Suspect: {w}"),
                            Verdict::Unchecked => format!("{lost}No check is known for this kind of file"),
                        });
                        #[cfg(windows)]
                        if current() {
                            if let Some(img) = totality_win::shell::shell_thumbnail(&tmp, 256) {
                                preview = json!({ "w": img.w, "h": img.h, "data": crate::b64(&img.data) });
                            }
                        }
                    }
                    Err(e) => verdict = json!(format!("could not be copied: {e}")),
                }
                let _ = std::fs::remove_file(&tmp);
            }
            say(json!({ "id": id, "n": n, "ok": true, "sectors": sectors, "verdict": verdict, "verdictSkipped": skipped, "preview": preview, "nameOnly": false }));
        });
        Ok(id)
    }

    /// Bytes of the disk where a file's data begins (`offset` further on, at most 4 KB, from a multiple of 16), as a hex dump: one `recover:hex`
    /// event `{id, n, ok, offset, at, text}` (`at` is the place on the disk, `more` says whether the file goes on past this). Reads the source only.
    pub fn recover_hex_start(&self, id: u64, n: usize, offset: u64, len: u64) -> SResult<u64> {
        let entry = self.recover_entry(id)?;
        let (source, partition, opts, f) = {
            let g = entry.lock().unwrap();
            let scan = g.scan.as_ref().ok_or_else(|| err("NotReady", "The scan is still running"))?;
            let f = scan.items.get(n).cloned().ok_or_else(|| err("NotFound", "There is no such file in this scan"))?;
            if f.is_dir || matches!(f.data, totality_recover::Data::Unsupported(_)) {
                return Err(err("NoData", "This file has no data on the disk to show"));
            }
            (g.source.clone(), g.partition, g.options.clone(), f)
        };
        let len = len.clamp(16, 4096);
        let svc = self.clone();
        std::thread::spawn(move || {
            let run = || -> std::io::Result<Value> {
                let (vol, base) = open_with(&source, partition, &opts)?;
                let frags = vol.fragments(&f)?;
                if frags.is_empty() {
                    return Err(std::io::Error::other("This file's data is inside its record: there are no clusters of its own to show"));
                }
                // the file's own bytes in order: the first piece, then the next ones, so paging goes on across fragments
                let mut want = offset;
                let mut at = None;
                for fr in &frags {
                    if want < fr.len {
                        at = Some(base + fr.offset + want);
                        break;
                    }
                    want -= fr.len;
                }
                let at = at.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "That is past the end of the file"))?;
                let mut src = raw_source(&source, &opts)?;
                let text = totality_recover::view::hexdump(&mut *src, at, len.min(f.size.saturating_sub(offset)).max(16))?;
                Ok(json!({ "id": id, "n": n, "ok": true, "offset": offset, "at": at, "text": text, "more": offset + len < f.size }))
            };
            match run() {
                Ok(v) => svc.emit("recover:hex", v),
                Err(e) => svc.emit("recover:hex", json!({ "id": id, "n": n, "ok": false, "error": friendly(&e) })),
            }
        });
        Ok(id)
    }

    /// The strip that shows the volume: `cells` stretches of it, each with how much is in use and how much is taken by found files of each
    /// group. One `recover:map` event `{id, ok, from, per, cells: [[used, whole, likely, partly, overwritten]]}` (shares 0..1 of the stretch; `from` is the
    /// volume byte where the first stretch starts, `per` the bytes a stretch covers). Also notes where each file lies, so that `recover_list_in`
    /// can keep the files inside one stretch. Files without a place of their own (name only, in their record) are not in the strip.
    pub fn recover_map_start(&self, id: u64, cells: usize) -> SResult<u64> {
        let cells = cells.clamp(8, 1000);
        let entry = self.recover_entry(id)?;
        let (source, partition, opts, items, cancel) = {
            let g = entry.lock().unwrap();
            let scan = g.scan.as_ref().ok_or_else(|| err("NotReady", "The scan is still running"))?;
            (g.source.clone(), g.partition, g.options.clone(), scan.items.clone(), g.cancel.clone())
        };
        cancel.store(false, Ordering::SeqCst);
        let svc = self.clone();
        std::thread::spawn(move || {
            let run = || -> std::io::Result<Value> {
                let (mut vol, _base) = open_with(&source, partition, &opts)?;
                let map = vol.usage()?;
                let used = totality_recover::view::usage_cells(&map, cells);
                let n = used.len() as u64;
                let span = map.count * map.cluster;
                let per = span.div_ceil(n.max(1)).max(1);
                let mut found = vec![[0u64; 4]; used.len()];
                let mut spans: Vec<Option<(u64, u64)>> = vec![None; items.len()];
                for (i, f) in items.iter().enumerate().take(20_000) {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
                    }
                    if f.is_dir || matches!(f.data, totality_recover::Data::Unsupported(_)) {
                        continue;
                    }
                    let Ok(frags) = vol.fragments(f) else { continue };
                    let slot = match f.group() {
                        Group::Whole => 0,
                        Group::Likely => 1,
                        Group::Partly => 2,
                        _ => 3,
                    };
                    let (mut lo, mut hi) = (u64::MAX, 0u64);
                    for fr in frags.iter().filter(|x| x.len > 0) {
                        lo = lo.min(fr.offset);
                        hi = hi.max(fr.offset + fr.len);
                        // the share of each stretch this piece covers
                        let (a, b) = (fr.offset.saturating_sub(map.start), (fr.offset + fr.len).saturating_sub(map.start));
                        for c in (a / per) as usize..=((b.saturating_sub(1)) / per) as usize {
                            if c >= found.len() {
                                break;
                            }
                            let (cs, ce) = (c as u64 * per, (c as u64 + 1) * per);
                            found[c][slot] += b.min(ce).saturating_sub(a.max(cs));
                        }
                    }
                    if hi > lo {
                        spans[i] = Some((lo, hi));
                    }
                }
                let rows: Vec<Value> = used.iter().zip(&found).map(|(u, f)| {
                    let share = |x: u64| ((x as f64 / per as f64).min(1.0) * 100.0).round() / 100.0;
                    json!([(*u as f64 * 100.0).round() / 100.0, share(f[0]), share(f[1]), share(f[2]), share(f[3])])
                }).collect();
                if let Some(e) = svc.inner.recover.scans.lock().unwrap().get(&id).cloned() {
                    e.lock().unwrap().spans = Some(spans);
                }
                Ok(json!({ "id": id, "ok": true, "from": map.start, "per": per, "cells": rows }))
            };
            match run() {
                Ok(v) => svc.emit("recover:map", v),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => svc.emit("recover:map", json!({ "id": id, "ok": false, "error": friendly(&e) })),
            }
        });
        Ok(id)
    }

    /// Every physical disk of this PC, lettered or not, for the list of sources: `[{number, name, size, usb, partitions, source, system, volumes}]`
    /// (`source` is the path to read it by; `system` says Windows runs from it; `volumes` are its drive letters as `{letter, label, offset}`, where `offset`
    /// is the partition's place when it is known). A disk Windows cannot mount (a Mac disk, a damaged or unformatted one) has no letter and is only here.
    pub fn recover_disks(&self) -> Vec<Value> {
        #[cfg(windows)]
        {
            let drives = totality_win::list_pc_drives();
            let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();
            totality_win::list_disks()
                .into_iter()
                .map(|d| {
                    // letters of the partitions Windows tells about, then any lettered drive that lies on this disk
                    let mut vols: Vec<(String, Option<u64>)> = Vec::new();
                    for p in &d.partitions {
                        for path in totality_win::volume_paths(d.number, p.offset) {
                            let b = path.as_bytes();
                            if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
                                vols.push((format!("{}:", (b[0] as char).to_ascii_uppercase()), Some(p.offset)));
                            }
                        }
                    }
                    for dr in &drives {
                        if !vols.iter().any(|v| v.0.eq_ignore_ascii_case(&dr.letter)) && totality_recover::safety::disk_of_path(Path::new(&format!("{}\\", dr.letter))) == Some(d.number) {
                            vols.push((dr.letter.to_uppercase(), None));
                        }
                    }
                    let volumes: Vec<Value> = vols.iter().map(|(l, off)| json!({ "letter": l, "label": drives.iter().find(|x| x.letter.eq_ignore_ascii_case(l)).map(|x| x.label.clone()).unwrap_or_default(), "offset": off })).collect();
                    json!({ "number": d.number, "name": d.name, "size": d.size, "usb": d.usb, "partitions": d.partitions.len(), "source": format!("\\\\.\\PhysicalDrive{}", d.number), "system": vols.iter().any(|v| v.0 == system), "volumes": volumes })
                })
                .collect()
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    }

    /// Copies a whole drive, partition or image into an image file, reading around damage (`image::copy_image_with`): events `recover:image`
    /// `{id, stage, pct}` and, at the end, `recover:imaged` `{id, ok, written, badBytes, bad: [[start, len]], log, cancelled, error}`. Unreadable stretches
    /// are zeros in the image and are listed in `<out>.bad.txt` (what `recover sectors --bad-log` reads). The image goes somewhere other than
    /// the disk being copied, and must not exist yet. `recover_cancel(id)` stops it.
    pub fn recover_image_start(&self, source: String, partition: Option<usize>, out: String, passes: u32, reverse: bool) -> SResult<u64> {
        use totality_recover::image::{bad_log, copy_image_with, ImageOptions};
        if !(1..=20).contains(&passes) {
            return Err(err("BadOptions", "The number of passes is 1 to 20"));
        }
        let out_path = PathBuf::from(&out);
        let dir = out_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
        if let Some(why) = totality_recover::safety::same_disk(&source, &dir) {
            return Err(err("SameDisk", why));
        }
        if out_path.exists() {
            return Err(err("Exists", "That file exists already: an image is never written over something"));
        }
        let id = self.recover_next_id();
        let cancel = Arc::new(AtomicBool::new(false));
        let entry = Entry { source: source.clone(), partition, options: ScanOptions::default(), scan: None, spans: None, cancel: cancel.clone() };
        self.inner.recover.scans.lock().unwrap().insert(id, Arc::new(Mutex::new(entry)));
        let svc = self.clone();
        std::thread::spawn(move || {
            let run = || -> std::io::Result<totality_recover::image::ImageReport> {
                let mut whole: Box<dyn Source> = Box::new(FileSource::open(&source)?);
                if let Some(n) = partition {
                    let mut probe = FileSource::open(&source)?;
                    let p = gpt_partitions(&mut probe).into_iter().find(|p| p.index == n).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("the disk has no partition {n}")))?;
                    whole = Box::new(Slice::new(FileSource::open(&source)?, p.offset, p.len));
                }
                let mut last = 101;
                copy_image_with(&mut *whole, &out_path, false, ImageOptions { passes, reverse }, &mut |done, total| {
                    let pct = done * 100 / total.max(1);
                    if pct != last {
                        last = pct;
                        svc.emit("recover:image", json!({ "id": id, "stage": if passes > 1 { format!("Copying (pass 1 to {passes})") } else { "Copying".to_string() }, "pct": pct }));
                    }
                    !cancel.load(Ordering::SeqCst)
                })
            };
            match run() {
                Ok(r) => {
                    let log = out_path.with_extension("bad.txt");
                    let logged = !r.bad.is_empty() && std::fs::write(&log, bad_log(&r)).is_ok();
                    svc.emit("recover:imaged", json!({ "id": id, "ok": true, "written": r.written, "badBytes": r.bad_bytes(), "bad": r.bad, "log": if logged { json!(log.to_string_lossy()) } else { Value::Null } }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => svc.emit("recover:imaged", json!({ "id": id, "ok": false, "cancelled": true, "error": "Stopped. What was copied so far is in the file." })),
                Err(e) => svc.emit("recover:imaged", json!({ "id": id, "ok": false, "error": friendly(&e) })),
            }
            svc.inner.recover.scans.lock().unwrap().remove(&id);
        });
        Ok(id)
    }

    /// Saves the scan to `path`, with `<path>.source.json` beside it holding what is needed to read the same source again (drive or image,
    /// partition, options). Neither goes on the disk being recovered from.
    pub fn recover_save_scan(&self, id: u64, path: &str) -> SResult<()> {
        let entry = self.recover_entry(id)?;
        let g = entry.lock().unwrap();
        let scan = g.scan.as_ref().ok_or_else(|| err("NotReady", "The scan is still running"))?;
        let file = PathBuf::from(path);
        let dir = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
        for s in g.options.sources(&g.source) {
            if let Some(why) = totality_recover::safety::same_disk(&s, &dir) {
                return Err(err("SameDisk", why));
            }
        }
        let mut w = std::io::BufWriter::new(std::fs::File::create(&file)?);
        totality_recover::save::save(scan, &mut w)?;
        std::io::Write::flush(&mut w)?;
        let side = json!({ "source": g.source, "partition": g.partition, "options": g.options });
        std::fs::write(format!("{path}.source.json"), serde_json::to_vec_pretty(&side).unwrap())?;
        Ok(())
    }

    /// Opens a saved scan as if it had just been made: `{id, total, deleted, source}`. The source comes from the file beside it, or from `source`
    /// when there is none; with neither, the list can be looked at but nothing can be read from the disk.
    pub fn recover_load_scan(&self, path: &str, source: Option<String>) -> SResult<Value> {
        let scan = totality_recover::save::load(std::io::BufReader::new(std::fs::File::open(path)?))?;
        let side: Option<Value> = std::fs::read(format!("{path}.source.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let (src, partition, options) = match &side {
            Some(v) => (v["source"].as_str().unwrap_or_default().to_string(), v["partition"].as_u64().map(|n| n as usize), serde_json::from_value(v["options"].clone()).unwrap_or_default()),
            None => (source.unwrap_or_default(), None, ScanOptions::default()),
        };
        let (total, deleted) = (scan.items.iter().filter(|f| !f.is_dir).count(), scan.items.iter().filter(|f| f.deleted && !f.is_dir).count());
        let id = self.recover_next_id();
        let entry = Entry { source: src.clone(), partition, options, scan: Some(scan), spans: None, cancel: Arc::new(AtomicBool::new(false)) };
        self.inner.recover.scans.lock().unwrap().insert(id, Arc::new(Mutex::new(entry)));
        Ok(json!({ "id": id, "total": total, "deleted": deleted, "source": src }))
    }

    /// The bytes the chosen files add up to (what the "Save to" block compares with the room on the destination).
    pub fn recover_size(&self, id: u64, picks: &[usize]) -> SResult<u64> {
        let entry = self.recover_entry(id)?;
        let guard = entry.lock().unwrap();
        let scan = guard.scan.as_ref().ok_or_else(|| err("NotReady", "The scan is still running"))?;
        Ok(picks.iter().filter_map(|&n| scan.items.get(n)).map(|f| f.size).sum())
    }

    /// Whether `dest` may receive the files of this scan, and how much room it has: `ok`, `why` (when not ok), `free` and `total` in bytes
    /// (0 when the drive is not one Windows lists, such as a network folder). The same refusal as `recover_copy_start` gives, so the screen can
    /// say it before anything is chosen.
    pub fn recover_dest_check(&self, id: u64, dest: &str) -> SResult<Value> {
        let entry = self.recover_entry(id)?;
        let (source, opts) = {
            let g = entry.lock().unwrap();
            (g.source.clone(), g.options.clone())
        };
        let path = PathBuf::from(dest);
        for s in opts.sources(&source) {
            if let Some(why) = totality_recover::safety::same_disk(&s, &path) {
                return Ok(json!({ "ok": false, "why": why, "free": 0, "total": 0 }));
            }
        }
        let (free, total) = free_of(dest);
        Ok(json!({ "ok": true, "why": "", "free": free, "total": total }))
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

    /// The volumes of a drive, disk or image, quickly: one `recover:volumes` event `{id, ok, volumes: [{offset, len, kind, opened}]}` in the order of the
    /// disk (`kind` is `unknown` and `opened` false for a volume no file system opens). Nothing about the files is looked at: that is
    /// [`Self::recover_health_start`], which takes longer. `deep` is kept for old callers and has no effect.
    pub fn recover_volumes_start(&self, source: String, _deep: bool) -> SResult<u64> {
        let id = self.recover_next_id();
        let svc = self.clone();
        std::thread::spawn(move || match totality_recover::volume::volumes(&source) {
            Ok(list) => {
                let volumes: Vec<Value> = list.iter().map(|c| json!({ "offset": c.offset, "len": c.len, "kind": c.kind, "opened": c.opened })).collect();
                svc.emit("recover:volumes", json!({ "id": id, "ok": true, "volumes": volumes }));
            }
            Err(e) => svc.emit("recover:volumes", json!({ "id": id, "ok": false, "error": friendly(&e) })),
        });
        Ok(id)
    }

    /// The health check of the volumes at these `(offset, len)` places of the source, one after the other: it reads each one's list of files and looks
    /// inside up to 16 of them (copies go to this PC's temp folder, deleted at once; never onto the disk being read: when the temp folder is on it
    /// the volumes are reported as not checked). Events `recover:health` `{id, index, stage: "list" | "file" | "done", n, total, result}`
    /// (`index` counts the places given; `result` comes with `done`: `{opened, items, sampled, verified, badFiles, skipped}`), and at the end
    /// `recover:healthdone` `{id, ok, cancelled}`. `recover_cancel(id)` stops it: volumes already done keep their result.
    pub fn recover_health_start(&self, source: String, volumes: Vec<(u64, u64)>) -> SResult<u64> {
        use totality_recover::volume::{check_in, CheckStep};
        let id = self.recover_next_id();
        let cancel = Arc::new(AtomicBool::new(false));
        let entry = Entry { source: source.clone(), partition: None, options: ScanOptions::default(), scan: None, spans: None, cancel: cancel.clone() };
        self.inner.recover.scans.lock().unwrap().insert(id, Arc::new(Mutex::new(entry)));
        let svc = self.clone();
        std::thread::spawn(move || {
            let make = || FileSource::open(&source).map(|s| Box::new(s) as Box<dyn Source>);
            let base = std::env::temp_dir().join(format!("totality-health-{}-{id}", std::process::id()));
            let on_source = totality_recover::safety::same_disk(&source, &base).is_some();
            let mut stopped = false;
            for (index, (offset, len)) in volumes.iter().copied().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    stopped = true;
                    break;
                }
                if on_source {
                    svc.emit("recover:health", json!({ "id": id, "index": index, "stage": "done", "result": { "opened": true, "items": 0, "sampled": 0, "verified": 0, "badFiles": 0, "skipped": "tempOnSource" } }));
                    continue;
                }
                svc.emit("recover:health", json!({ "id": id, "index": index, "stage": "list" }));
                let mut said_list = true;
                let q = check_in(&make, offset, len, &base.join(index.to_string()), &mut |s| {
                    if cancel.load(Ordering::SeqCst) {
                        return false;
                    }
                    match s {
                        CheckStep::ReadingList => {
                            if !said_list {
                                said_list = true;
                                svc.emit("recover:health", json!({ "id": id, "index": index, "stage": "list" }));
                            }
                        }
                        CheckStep::File { n, total } => svc.emit("recover:health", json!({ "id": id, "index": index, "stage": "file", "n": n, "total": total })),
                    }
                    true
                });
                match q {
                    Some(q) => svc.emit("recover:health", json!({ "id": id, "index": index, "stage": "done", "result": { "opened": q.opened, "items": q.items, "sampled": q.sampled, "verified": q.verified, "badFiles": q.bad, "skipped": null } })),
                    None => {
                        stopped = true;
                        break;
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&base);
            svc.emit("recover:healthdone", json!({ "id": id, "ok": true, "cancelled": stopped }));
            svc.inner.recover.scans.lock().unwrap().remove(&id);
        });
        Ok(id)
    }

    /// Works out how a RAID set was made from its disks (`null` for a missing one): the best few settings come as one `recover:raid` event
    /// (`settings`: `layout`, `stripe`, `order`, `data_offset`, `score`; the first is the likeliest). It reads the disks many times and takes seconds.
    pub fn recover_raid_detect_start(&self, disks: Vec<Option<String>>) -> SResult<u64> {
        if disks.len() < 2 || disks.iter().filter(|d| d.is_none()).count() > 1 || disks.iter().flatten().any(|d| d.trim().is_empty()) {
            return Err(err("BadRaid", "Give two or more disks, and at most one of them missing"));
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
            return Err(err("BadOptions", "The unit is sectors or bytes, the sector size a power of two of at least 512"));
        }
        let entry = self.recover_entry(id)?;
        let (source, partition, opts, items) = {
            let g = entry.lock().unwrap();
            let scan = g.scan.as_ref().ok_or_else(|| err("NotReady", "The scan is still running"))?;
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
                return Err(err("TooBig", "The samples together are over 256 MB: use smaller or fewer files"));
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
