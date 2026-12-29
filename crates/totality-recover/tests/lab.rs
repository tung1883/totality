//! Runs the recovery against the lab disks made by `tools/lab/make-lab.ps1`. Set `LAB_DIR` to the folder that holds
//! them (for example `D:\lab`); without it the tests do nothing, like the other image tests of this repository.
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use totality_recover::source::{gpt_partitions, FileSource, Slice};
use totality_recover::volume::Volume;
use totality_recover::verify::Verdict;
use totality_recover::Rating;

fn lab(name: &str) -> Option<(PathBuf, PathBuf)> {
    let dir = PathBuf::from(std::env::var_os("LAB_DIR")?);
    let vhd = ["vhd", "img"].iter().map(|e| dir.join(format!("{name}.{e}"))).find(|p| p.exists())?;
    let deleted = dir.join(format!("{name}.deleted.tsv"));
    (vhd.exists() && deleted.exists()).then_some((vhd, deleted))
}

fn hash_of(path: &std::path::Path) -> String {
    format!("{:x}", Sha256::digest(std::fs::read(path).unwrap()))
}

fn expected(path: &PathBuf) -> HashMap<String, (u64, String)> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split('\t').collect();
            (p.len() >= 4 && p[0] == "F").then(|| (p[1].to_string(), (p[2].parse().unwrap(), p[3].to_string())))
        })
        .collect()
}

fn open(vhd: &PathBuf) -> Volume<Slice<FileSource>> {
    let mut probe = FileSource::open(vhd).unwrap();
    let parts = gpt_partitions(&mut probe);
    for p in &parts {
        if let Ok(v) = Volume::open(|| FileSource::open(vhd).map(|s| Slice::new(s, p.offset, p.len))) {
            return v;
        }
    }
    // an image of a bare container has no partition table
    Volume::open(|| FileSource::open(vhd).map(|s| {
        let len = totality_recover::source::Source::len(&s);
        Slice::new(s, 0, len)
    }))
    .unwrap_or_else(|e| panic!("no volume found in {vhd:?}: {e}"))
}

struct Outcome {
    wanted: usize,
    found: usize,
    right: usize,
    /// files that came out different, with the rating the tool gave them
    wrong: Vec<(String, Rating)>,
    verified: usize,
    damaged: Vec<String>,
}

fn run(name: &str, deep: bool) -> Option<Outcome> {
    let Some((vhd, deleted)) = lab(name) else {
        eprintln!("skipped: no lab disk '{name}' (set LAB_DIR)");
        return None;
    };
    let want = expected(&deleted);
    let mut vol = open(&vhd);
    let scan = vol.scan(deep, &mut |_, _| true).unwrap();
    let out = std::env::temp_dir().join(format!("totality-recover-test-{name}-{deep}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let (mut right, mut wrong, mut found) = (0, Vec::new(), 0);
    let (mut verified, mut damaged) = (0, Vec::new());
    for f in scan.items.iter().filter(|f| f.deleted && !f.is_dir) {
        let Some((size, hash)) = want.get(&f.path) else { continue };
        found += 1;
        assert_eq!(*size, f.size, "{}", f.path);
        let dest = out.join(&f.path);
        let report = vol.recover(f, &dest).unwrap();
        match &report.verdict {
            Verdict::Good => verified += 1,
            Verdict::Damaged(_) => damaged.push(f.path.clone()),
            Verdict::Suspect(_) | Verdict::Unchecked => {}
        }
        let got = format!("{:x}", Sha256::digest(std::fs::read(&dest).unwrap()));
        if &got == hash {
            right += 1;
        } else {
            wrong.push((f.path.clone(), f.rating));
            assert!(report.verdict != Verdict::Good, "{} came out different but was verified as whole", f.path);
            let flagged = matches!(report.verdict, Verdict::Damaged(_) | Verdict::Suspect(_));
            assert!(f.rating != Rating::Intact || flagged, "{} was rated intact, came out different and nothing inside it looked wrong", f.path);
        }
    }
    let _ = std::fs::remove_dir_all(&out);
    eprintln!("{name}: expected {}, found {found}, right {right}, wrong {:?}", want.len(), wrong);
    // the one rule that matters most: a file may only come out wrong when the rating did not promise it was fine
    // (a wrong file with a clean rating must at least have been flagged by what is inside it: see `run`)
    Some(Outcome { wanted: want.len(), found, right, wrong, verified, damaged })
}

fn everything_back(name: &str, deep: bool) {
    if let Some(o) = run(name, deep) {
        assert_eq!(o.found, o.wanted, "files of the ground truth that the scan did not list");
        assert_eq!(o.right, o.wanted, "files that did not come out with the right data");
    }
}

#[test]
fn ntfs_deleted_files() {
    everything_back("ntfs-delete", false);
}

/// Files that NTFS stored compressed (made with `make-lab.ps1 -Name ntfs-compressed -Fs ntfs -Scenario delete-compressed`, elevated).
#[test]
fn ntfs_compressed_files() {
    everything_back("ntfs-compressed", false);
}

#[test]
fn ntfs_deleted_folder() {
    everything_back("ntfs-folder", false);
}

#[test]
fn ntfs_deleted_files_deep() {
    everything_back("ntfs-delete", true);
}

#[test]
fn fat32_deleted_files() {
    everything_back("fat32-delete", false);
}

#[test]
fn exfat_deleted_files() {
    everything_back("exfat-delete", false);
}

/// NTFS records where every piece of a file lies, so fragmented files come back whole.
#[test]
fn ntfs_fragmented_files() {
    everything_back("ntfs-frag", false);
}

/// FAT forgets all but the first cluster. The files are listed, and the ones that come out wrong are not called intact.
#[test]
fn fat32_fragmented_files_are_not_called_intact() {
    if let Some(o) = run("fat32-frag", false) {
        assert_eq!(o.found, o.wanted);
        eprintln!("fat32-frag: {} of {} came out right, wrong: {}", o.right, o.wanted, o.wrong.len());
    }
}

#[test]
fn exfat_fragmented_files_are_not_called_intact() {
    if let Some(o) = run("exfat-frag", false) {
        assert_eq!(o.found, o.wanted);
        eprintln!("exfat-frag: {} of {} came out right, wrong: {}", o.right, o.wanted, o.wrong.len());
    }
}


/// The checks inside the files must agree with the hashes: whole files verify, nothing whole is called damaged.
#[test]
fn real_formats_verify_when_whole() {
    for name in ["ntfs-real", "fat32-real", "exfat-real"] {
        if let Some(o) = run(name, false) {
            // only the two big files written in turns may be lost (FAT cannot know where their pieces lie)
            assert!(o.wrong.iter().all(|(p, _)| p.starts_with("archive_")), "{name}: wrong files: {:?}", o.wrong);
            assert!(o.damaged.iter().all(|p| p.starts_with("archive_")), "{name}: whole files called damaged: {:?}", o.damaged);
            assert!(o.damaged.is_empty(), "{name}: whole files called damaged: {:?}", o.damaged);
            assert!(o.verified >= 3, "{name}: only {} files could be checked inside", o.verified);
        }
    }
}

/// After a quick format no record is left; the signature search finds the files that start with a known header and
/// the copies verify, even though their names are gone.
fn carve_all(name: &str) {
    let Some((vhd, deleted)) = lab(name) else {
        eprintln!("skipped: no lab disk '{name}' (set LAB_DIR)");
        return;
    };
    let want = expected(&deleted);
    let mut vol = open(&vhd);
    let found = vol.carve(&mut |_, _| true).unwrap();
    let out = std::env::temp_dir().join(format!("totality-recover-carve-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let by_hash: HashMap<&String, &String> = want.iter().map(|(p, (_, h))| (h, p)).collect();
    let mut matched = std::collections::HashSet::new();
    let (mut extra, mut unverified) = (0, 0);
    for f in &found {
        let dest = out.join(&f.path);
        let report = vol.recover(f, &dest).unwrap();
        let hash = format!("{:x}", Sha256::digest(std::fs::read(&dest).unwrap()));
        match by_hash.get(&hash) {
            Some(p) => {
                matched.insert((*p).clone());
            }
            None => extra += 1,
        }
        if report.verdict != Verdict::Good {
            unverified += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&out);
    let carvable: Vec<&String> = want.keys().filter(|p| ["jpg", "png", "zip", "docx", "pdf"].iter().any(|e| p.ends_with(&format!(".{e}")))).collect();
    let missed: Vec<&&String> = carvable.iter().filter(|p| !matched.contains(**p)).collect();
    eprintln!("{name}: {} found by signature, {} of {} carvable files matched, {extra} extra, {unverified} not verified whole, missed {:?}", found.len(), carvable.len() - missed.len(), carvable.len(), missed);
    assert!(missed.is_empty(), "files with a known header that the search did not find: {missed:?}");
    assert_eq!(unverified, 0, "carved files that do not verify as whole");
}

#[test]
fn ntfs_quick_format_carve() {
    carve_all("ntfs-formatreal");
}

/// The same quick format, but looked at through the old file table that the format left behind.
#[test]
fn ntfs_quick_format_old_table() {
    everything_back("ntfs-formatreal", false);
}

#[test]
fn apfs_deleted_folder() {
    everything_back("apfs-delete", false);
}

/// Two big files written one cluster at a time in turns: so many pieces that NTFS needs an attribute list for them.
#[test]
fn ntfs_shattered_files() {
    everything_back("ntfs-shattered", false);
}

/// A file stored between the pieces of a live file: FAT forgot where it lay, but the clusters the live file uses are skipped.
#[test]
fn fat32_file_fragmented_around_a_live_file() {
    everything_back("fat32-fragone", false);
}

/// A scan stops when its progress callback says so, and says it was cancelled rather than failing.
#[test]
fn a_scan_can_be_cancelled() {
    let Some((vhd, _)) = lab("ntfs-delete") else { return };
    let mut vol = open(&vhd);
    let mut calls = 0;
    let err = vol.scan(true, &mut |_, _| {
        calls += 1;
        false
    });
    assert_eq!(err.err().map(|e| e.kind()), Some(std::io::ErrorKind::Interrupted));
    assert_eq!(calls, 1, "the scan went on after being told to stop");
    let err = open(&vhd).carve(&mut |_, _| false);
    assert_eq!(err.err().map(|e| e.kind()), Some(std::io::ErrorKind::Interrupted));
}

/// APFS: the files are found by their first bytes in the blocks no live file uses, whether or not old records name them.
#[test]
fn apfs_signature_search() {
    let Some((vhd, deleted)) = lab("apfs-carve") else { return };
    let want = expected(&deleted);
    let mut vol = open(&vhd);
    let scan = vol.scan(false, &mut |_, _| true).unwrap();
    let _ = scan; // (the records of the deleted files may still be there; the search must find the files by content regardless)
    let found = vol.carve(&mut |_, _| true).unwrap();
    let out = std::env::temp_dir().join(format!("totality-recover-apfscarve-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let by_hash: HashMap<&String, &String> = want.iter().map(|(p, (_, h))| (h, p)).collect();
    let mut matched = std::collections::HashSet::new();
    for f in &found {
        let r = vol.recover(f, &out.join(&f.path)).unwrap();
        if let Some(p) = by_hash.get(&hash_of(&out.join(&f.path))) {
            matched.insert((*p).clone());
            assert_eq!(r.verdict, Verdict::Good, "{} came out right but did not verify", f.path);
        }
    }
    let _ = std::fs::remove_dir_all(&out);
    eprintln!("apfs-carve: {} found by signature, {} of {} files matched", found.len(), matched.len(), want.len());
    assert_eq!(matched.len(), want.len(), "files that the signature search missed: {:?}", want.keys().filter(|p| !matched.contains(*p)).collect::<Vec<_>>());
}

/// A scan that is stopped saves a checkpoint, and the next run goes on from there and ends with the same list as an
/// uninterrupted scan.
#[test]
fn an_apfs_scan_resumes_from_its_checkpoint() {
    use std::time::Duration;
    use totality_recover::apfs::Apfs;
    let Some((img, _)) = lab("apfs-delete") else { return };
    let list = |scan: totality_recover::Scan| {
        let mut v: Vec<String> = scan.items.iter().map(|f| format!("{}|{}|{}|{}", f.path, f.deleted, f.size, f.rating.word())).collect();
        v.sort();
        v
    };
    let whole = || {
        let s = FileSource::open(&img).unwrap();
        let l = totality_recover::source::Source::len(&s);
        Slice::new(s, 0, l)
    };
    let baseline = list(Apfs::open(whole()).unwrap().scan(&mut |_, _| true).unwrap());

    let ckpt = std::env::temp_dir().join(format!("totality-ckpt-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&ckpt);
    let mut first = Apfs::open(whole()).unwrap().with_checkpoint(&ckpt, Duration::ZERO);
    let (mut calls, mut stopped_at) = (0, 0);
    let err = first.scan(&mut |done, _| {
        calls += 1;
        stopped_at = done;
        calls < 40
    });
    assert_eq!(err.err().map(|e| e.kind()), Some(std::io::ErrorKind::Interrupted));
    assert!(ckpt.exists(), "no checkpoint was saved when the scan was stopped");

    let mut second = Apfs::open(whole()).unwrap().with_checkpoint(&ckpt, Duration::from_secs(3600));
    let mut first_seen = None;
    let resumed = second
        .scan(&mut |done, _| {
            first_seen.get_or_insert(done);
            true
        })
        .unwrap();
    assert!(first_seen.unwrap() > stopped_at, "the resumed scan started again from the beginning ({:?} vs {stopped_at})", first_seen);
    assert_eq!(list(resumed), baseline, "the resumed scan found something different");
    assert!(!ckpt.exists(), "the checkpoint was not removed when the scan finished");
}

/// The sector list of a file must hold exactly the bytes that recovering the file writes (and, where the lab knows the original, the original).
/// On volumes Windows and macOS made, for every file system the lab has.
#[test]
fn sector_lists_hold_what_recovery_writes() {
    use std::io::{Read, Seek, SeekFrom};
    for name in ["ntfs-delete", "ntfs-real", "fat32-delete", "fat32-real", "fat32-frag", "exfat-delete", "exfat-real", "apfs-delete"] {
        let Some((img, deleted)) = lab(name) else { continue };
        let want = expected(&deleted);
        let mut probe = FileSource::open(&img).unwrap();
        let parts = gpt_partitions(&mut probe);
        let (mut vol, base) = parts
            .iter()
            .find_map(|p| Volume::open(|| FileSource::open(&img).map(|s| Slice::new(s, p.offset, p.len))).ok().map(|v| (v, p.offset)))
            .unwrap_or_else(|| {
                let len = totality_recover::source::Source::len(&probe);
                (Volume::open(|| FileSource::open(&img).map(|s| Slice::new(s, 0, len))).unwrap_or_else(|e| panic!("{name}: {e}")), 0)
            });
        let scan = vol.scan(false, &mut |_, _| true).unwrap();
        let mut disk = std::fs::File::open(&img).unwrap();
        let out = std::env::temp_dir().join(format!("totality-sectors-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let (mut same_as_recovery, mut same_as_original) = (0, 0);
        for f in scan.items.iter().filter(|f| f.deleted && !f.is_dir && f.size > 0 && matches!(f.data, totality_recover::Data::Runs(_))) {
            let frags = vol.fragments(f).unwrap();
            let mut bytes = Vec::new();
            for fr in &frags {
                disk.seek(SeekFrom::Start(base + fr.offset)).unwrap();
                let mut part = vec![0u8; fr.len as usize];
                disk.read_exact(&mut part).unwrap();
                bytes.extend(part);
            }
            let dest = out.join(&f.path);
            let report = vol.recover(f, &dest).unwrap();
            if report.missing > 0 {
                continue;
            }
            let written = std::fs::read(&dest).unwrap();
            assert!(bytes == written, "{name}: the sectors of {} are not what recovery writes ({} against {} bytes)", f.path, bytes.len(), written.len());
            same_as_recovery += 1;
            if let Some((_, hash)) = want.get(&f.path) {
                if &format!("{:x}", Sha256::digest(&bytes)) == hash {
                    same_as_original += 1;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&out);
        eprintln!("{name}: {same_as_recovery} sector lists equal what recovery writes, {same_as_original} of them are the original file");
        assert!(same_as_recovery > 0, "{name}: nothing was checked");
        assert!(same_as_original > 0 || name == "fat32-frag", "{name}: no sector list held an original file");
    }
}

/// An APFS volume can be looked at as it was after an earlier transaction: before the folder was deleted its files were live.
#[test]
fn apfs_earlier_versions_show_the_deleted_files_as_live() {
    let Some((img, deleted)) = lab("apfs-delete") else { return };
    let want = expected(&deleted);
    let mut vol = Volume::open(|| FileSource::open(&img).map(|s| {
        let len = totality_recover::source::Source::len(&s);
        Slice::new(s, 0, len)
    }))
    .unwrap();
    let now = vol.scan(false, &mut |_, _| true).unwrap();
    let gone_now = now.items.iter().filter(|f| f.deleted && !f.is_dir && want.contains_key(&f.path)).count();
    assert!(gone_now > 0);
    let versions = vol.versions(&mut |_, _| true).unwrap();
    assert!(versions.len() >= 2, "an APFS volume that was written to has several states: {versions:?}");
    // some earlier state has them live: the files that were deleted are listed, not deleted, with the same bytes
    let mut best = 0;
    for &x in &versions {
        let s = vol.scan_at(x, &mut |_, _| true).unwrap();
        best = best.max(s.items.iter().filter(|f| !f.deleted && !f.is_dir && want.contains_key(&f.path)).count());
    }
    eprintln!("apfs-delete: {gone_now} files deleted now; in the best earlier state {best} of them are live; {} states", versions.len());
    assert!(best >= gone_now, "an earlier state must show every deleted file as live ({best} of {gone_now})");
    // and the state before the first of the newest ones is a plain listing too: no state shows more deleted files than exist
    let oldest = vol.scan_at(*versions.last().unwrap(), &mut |_, _| true).unwrap();
    assert!(oldest.items.len() <= now.items.len() + gone_now);
}

/// `ntfs-streams` (make-lab.ps1, scenario streams-and-slack): a real NTFS volume with alternate data streams, deleted files whose records
/// survive, and 200 deleted names of which about 150 lost their file record to new files and are left only in the folder's index pages.
#[test]
fn ntfs_streams_and_names_left_in_folder_indexes() {
    let Some((vhd, deleted)) = lab("ntfs-streams") else {
        eprintln!("skipped: no lab disk 'ntfs-streams' (set LAB_DIR)");
        return;
    };
    let dir = vhd.parent().unwrap();
    let manifest = expected(&dir.join("ntfs-streams.manifest.tsv"));
    let gone = expected(&deleted);
    // S, path, stream, size, sha256, deleted
    let streams: Vec<(String, u64, String, bool)> = std::fs::read_to_string(dir.join("ntfs-streams.streams.tsv"))
        .unwrap()
        .lines()
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .filter(|p| p.len() == 6)
        .map(|p| (format!("{}:{}", p[1], p[2]), p[3].parse().unwrap(), p[4].to_string(), p[5] == "1"))
        .collect();
    assert!(streams.len() >= 10, "{} streams in the manifest", streams.len());

    let mut vol = open(&vhd);
    // without the switch no stream is listed
    let plain = vol.scan(true, &mut |_, _| true).unwrap();
    assert!(plain.items.iter().all(|f| !f.path.contains(':')), "streams are listed although they were not asked for");
    vol.set_streams(true);
    let scan = vol.scan(true, &mut |_, _| true).unwrap();
    let out = std::env::temp_dir().join(format!("totality-lab-streams-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let hash_after = |vol: &mut Volume<Slice<FileSource>>, f: &totality_recover::Found| {
        let dest = out.join(f.path.replace(':', "_"));
        vol.recover(f, &dest).unwrap();
        format!("{:x}", Sha256::digest(std::fs::read(&dest).unwrap()))
    };

    // every stream: found, with the right bytes; those of deleted files are deleted
    for (path, size, hash, was_deleted) in &streams {
        let f = scan.items.iter().find(|f| &f.path == path).unwrap_or_else(|| panic!("the stream {path} was not listed"));
        assert_eq!(f.size, *size, "{path}");
        assert_eq!(f.deleted, *was_deleted, "{path}");
        assert_eq!(&hash_after(&mut vol, f), hash, "{path}: the stream came out different");
    }

    // a name is only listed if some file of this disk had it (nothing invented from bytes that only look like an entry)
    let mut known: std::collections::HashSet<String> = manifest.keys().chain(gone.keys()).map(|p| p.rsplit('/').next().unwrap().to_string()).collect();
    known.extend(streams.iter().map(|s| s.0.rsplit('/').next().unwrap().to_string()));
    for f in scan.items.iter().filter(|f| !f.is_dir && !f.path.starts_with("System Volume Information") && !f.path.starts_with("$RECYCLE.BIN")) {
        assert!(known.contains(&f.name) || f.name.starts_with('$') || f.name.starts_with('.'), "'{}' ({}) never existed on this disk", f.name, f.path);
    }

    // the 200-odd deleted names of the folder `many`: by record (the data comes back whole) or by the name left in the folder's index
    let (mut by_record, mut by_name, mut missing) = (0, 0, 0);
    for (path, (size, hash)) in gone.iter().filter(|(p, _)| p.starts_with("many/")) {
        let name = path.rsplit('/').next().unwrap();
        match scan.items.iter().find(|f| f.deleted && f.name == name) {
            Some(f) if matches!(f.data, totality_recover::Data::Unsupported(_)) => {
                assert_eq!(f.size, *size, "{name}: the size in the folder's index");
                assert!(f.path.starts_with("many/"), "{name} was placed under {}", f.path);
                assert_eq!(f.rating, Rating::Unknown, "{name}");
                by_name += 1;
            }
            Some(f) => {
                assert_eq!(&hash_after(&mut vol, f), hash, "{name}: came out different (rated {:?})", f.rating);
                by_record += 1;
            }
            None => missing += 1,
        }
    }
    let _ = std::fs::remove_dir_all(&out);
    eprintln!("many/: {by_record} by record, {by_name} by the name left in the index, {missing} not found");
    assert!(by_record > 20, "{by_record} deleted files came back with their data");
    assert!(by_name > 80, "{by_name} deleted names found only through the folder's index (the disk leaves about 140)");
    assert!((by_record + by_name) * 100 >= (by_record + by_name + missing) * 80, "too few of the deleted names were found");
}

// ---- the quick volume list and the health check with steps ----

#[test]
fn volumes_are_listed_quickly_and_a_check_reports_its_steps_and_can_be_stopped() {
    use totality_recover::source::Source;
    use totality_recover::volume::{check_in, volumes, CheckStep};
    let Some((vhd, _)) = lab("ntfs-delete") else {
        eprintln!("skipped: no lab disk 'ntfs-delete' (set LAB_DIR)");
        return;
    };
    let path = vhd.to_string_lossy().to_string();
    let list = volumes(&path).unwrap();
    assert!(!list.is_empty());
    assert!(list.windows(2).all(|w| w[0].offset < w[1].offset), "in the order of the disk");
    let v = list.iter().find(|v| v.opened).expect("a volume that opens");
    assert_eq!(v.kind, "NTFS");
    let make = || FileSource::open(&vhd).map(|s| Box::new(s) as Box<dyn Source>);
    let dir = std::env::temp_dir().join(format!("totality-check-{}", std::process::id()));
    // the steps: reading the list first, then files 1..total in order, total at most 16
    let mut steps: Vec<CheckStep> = Vec::new();
    let q = check_in(&make, v.offset, v.len, &dir, &mut |s| {
        steps.push(s);
        true
    })
    .expect("not stopped");
    assert!(q.opened && q.sampled > 0, "{q:?}");
    assert_eq!(steps.first(), Some(&CheckStep::ReadingList));
    let files: Vec<(usize, usize)> = steps.iter().filter_map(|s| if let CheckStep::File { n, total } = s { Some((*n, *total)) } else { None }).collect();
    assert_eq!(files.len() as u32, q.sampled);
    assert!(files.iter().enumerate().all(|(i, (n, total))| *n == i + 1 && *total == files.len() && *total <= 16), "{files:?}");
    // the same answer as the one-shot check
    let mut vol = totality_recover::volume::open_at(&make, v.offset, v.len).unwrap();
    let whole = totality_recover::volume::quality(&mut vol);
    assert_eq!((q.sampled, q.verified, q.bad, q.items), (whole.sampled, whole.verified, whole.bad, whole.items));
    // stopped while the list is read, and in the middle of the files: nothing comes back, and nothing is left in the folder
    assert!(check_in(&make, v.offset, v.len, &dir, &mut |_| false).is_none());
    let mut seen = 0;
    assert!(check_in(&make, v.offset, v.len, &dir, &mut |s| {
        if let CheckStep::File { n, .. } = s {
            seen = n;
        }
        seen < 3
    })
    .is_none());
    assert_eq!(seen, 3);
    assert!(!dir.exists(), "the copies are removed when the check is stopped");
    // a place where no volume is gives "not opened", not an error
    let none = check_in(&make, 1 << 20, 64 << 10, &dir, &mut |_| true).expect("an answer");
    assert!(!none.opened);
}
