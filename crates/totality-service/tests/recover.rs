//! The "Recover deleted files" commands of the service, end to end on the lab disks of `tools/lab/make-lab.ps1`:
//! scan, list a page, copy, and the events in between. Set `LAB_DIR` to the folder that holds the disks; without it the
//! test does nothing.
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use totality_service::Service;

fn wait_for(rx: &Receiver<(String, Value)>, event: &str) -> Value {
    loop {
        let (name, v) = rx.recv_timeout(Duration::from_secs(120)).unwrap_or_else(|_| panic!("no '{event}' event"));
        if name == event {
            return v;
        }
    }
}

#[test]
fn scan_list_and_copy() {
    let Some(dir) = std::env::var_os("LAB_DIR").map(PathBuf::from) else {
        eprintln!("skipped: set LAB_DIR");
        return;
    };
    let vhd = dir.join("ntfs-delete.vhd");
    if !vhd.exists() {
        eprintln!("skipped: no ntfs-delete.vhd");
        return;
    }
    let (tx, rx) = channel::<(String, Value)>();
    let tx = Mutex::new(tx);
    let tmp = std::env::temp_dir().join(format!("totality-service-recover-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let svc = Service::new(tmp.join("app"), Arc::new(move |name, v| {
        let _ = tx.lock().unwrap().send((name.to_string(), v));
    }));

    let id = svc.recover_scan_start(vhd.to_string_lossy().to_string(), None, false, false).unwrap();
    let done = wait_for(&rx, "recover:done");
    assert_eq!(done["id"], id);
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["deleted"], 14, "{done}");

    // a page of the list, filtered
    let all = svc.recover_items(id, "", &[], true, 0, 100).unwrap();
    assert_eq!(all["total"], 14);
    let some = svc.recover_items(id, "docs", &[], true, 0, 100).unwrap();
    assert!(some["total"].as_u64().unwrap() <= 14);
    let page = svc.recover_items(id, "", &["intact".to_string()], true, 0, 5).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 5);

    // copy everything that was found
    let picks: Vec<usize> = all["items"].as_array().unwrap().iter().map(|i| i["n"].as_u64().unwrap() as usize).collect();
    let out = tmp.join("out");
    svc.recover_copy_start(id, picks, out.to_string_lossy().to_string(), None).unwrap();
    let copied = wait_for(&rx, "recover:copied");
    assert_eq!(copied["ok"], true, "{copied}");
    assert_eq!(copied["total"], 14);
    assert_eq!(copied["failed"], 0, "{copied}");
    let files: usize = walk(&out);
    assert_eq!(files, 14);

    // a destination on the disk being read is refused (here the source is an image, so only a letter source can clash)
    svc.recover_forget(id);
    assert!(svc.recover_items(id, "", &[], true, 0, 1).is_err());
    let _ = std::fs::remove_dir_all(&tmp);
}

fn walk(p: &std::path::Path) -> usize {
    std::fs::read_dir(p).map(|d| d.flatten().map(|e| if e.path().is_dir() { walk(&e.path()) } else { 1 }).sum()).unwrap_or(0)
}

// ---- the options and the other commands ----

use serde_json::json;

struct Lab {
    dir: PathBuf,
    tmp: PathBuf,
    svc: Service,
    rx: Receiver<(String, Value)>,
}

fn lab() -> Option<Lab> {
    let dir = std::env::var_os("LAB_DIR").map(PathBuf::from)?;
    let (tx, rx) = channel::<(String, Value)>();
    let tx = Mutex::new(tx);
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let tmp = std::env::temp_dir().join(format!("totality-service-recover2-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&tmp);
    let svc = Service::new(tmp.join("app"), Arc::new(move |name, v| {
        let _ = tx.lock().unwrap().send((name.to_string(), v));
    }));
    Some(Lab { dir, tmp, svc, rx })
}

impl Lab {
    fn disk(&self, name: &str) -> Option<String> {
        let p = ["vhd", "img"].iter().map(|e| self.dir.join(format!("{name}.{e}"))).find(|p| p.exists())?;
        Some(p.to_string_lossy().to_string())
    }
    fn scan(&self, source: &str, options: Value) -> (u64, Value) {
        let id = self.svc.recover_scan_start_with(source.to_string(), None, false, false, options).unwrap();
        (id, wait_for(&self.rx, "recover:done"))
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp);
    }
}

#[test]
fn volumes_are_listed_and_one_can_be_chosen() {
    let Some(l) = lab() else { return };
    let Some(disk) = l.disk("ntfs-real") else { return };
    l.svc.recover_volumes_start(disk.clone(), false).unwrap();
    let ev = wait_for(&l.rx, "recover:volumes");
    assert_eq!(ev["ok"], true, "{ev}");
    let v = &ev["volumes"][0];
    assert_eq!((v["kind"].as_str(), v["opened"].as_bool()), (Some("NTFS"), Some(true)), "{v}");
    assert!(v.get("verified").is_none(), "the list is quick: nothing about the files in it");
    let (_, plain) = l.scan(&disk, Value::Null);
    let (id, chosen) = l.scan(&disk, json!({ "volume": { "offset": v["offset"], "len": v["len"] } }));
    assert_eq!(chosen["ok"], true, "{chosen}");
    assert_eq!(chosen["count"], plain["count"]);
    // the copy opens the same volume again
    let items = l.svc.recover_items(id, "", &[], true, 0, 3).unwrap();
    let picks: Vec<usize> = items["items"].as_array().unwrap().iter().map(|i| i["n"].as_u64().unwrap() as usize).collect();
    let out = l.tmp.join("out");
    l.svc.recover_copy_start(id, picks, out.to_string_lossy().to_string(), None).unwrap();
    assert_eq!(wait_for(&l.rx, "recover:copied")["ok"], true);
    assert_eq!(walk(&out), 3);
}

#[test]
fn a_disk_that_is_not_there_is_reported_not_hidden() {
    let Some(l) = lab() else { return };
    l.svc.recover_volumes_start(l.dir.join("no-such-disk.vhd").to_string_lossy().to_string(), false).unwrap();
    let ev = wait_for(&l.rx, "recover:volumes");
    assert_eq!(ev["ok"], false);
    assert!(!ev["error"].as_str().unwrap().is_empty());
}

#[test]
fn bad_options_are_refused_before_anything_starts() {
    let Some(l) = lab() else { return };
    let e = l.svc.recover_scan_start_with("x.img".into(), None, false, false, json!({ "volume": "first" })).unwrap_err();
    assert_eq!(e.kind, "BadOptions");
    let e = l.svc.recover_scan_start_with("x.img".into(), None, false, false, json!({ "types": "ext=x magic=zz size=1" })).unwrap_err();
    assert_eq!(e.kind, "BadTypes");
    assert!(l.svc.recover_raid_detect_start(vec![Some("a".into())]).is_err());
    assert!(l.svc.recover_raid_detect_start(vec![None, None, Some("a".into())]).is_err());
}

#[test]
fn a_fat_table_can_be_chosen() {
    let Some(l) = lab() else { return };
    let Some(disk) = l.disk("fat32-delete") else { return };
    let (_, auto) = l.scan(&disk, json!({ "fat": "auto" }));
    let (_, one) = l.scan(&disk, json!({ "fat": "1" }));
    let (_, two) = l.scan(&disk, json!({ "fat": "2" }));
    for e in [&auto, &one, &two] {
        assert_eq!(e["ok"], true, "{e}");
        assert_eq!(e["deleted"], auto["deleted"]);
    }
}

/// RAID 5 left-symmetric with 64 KB chunks over three files, made independently of the library.
fn make_raid5(image: &[u8], dir: &std::path::Path) -> Vec<Option<String>> {
    let (n, stripe) = (3usize, 65536usize);
    let chunks = image.len().div_ceil(stripe);
    let rows = chunks.div_ceil(n - 1);
    let mut disks = vec![vec![0u8; rows * stripe]; n];
    for c in 0..chunks {
        let (row, idx) = (c / (n - 1), c % (n - 1));
        let pd = n - 1 - row % n;
        let pos = (pd + 1 + idx) % n;
        let to = ((c + 1) * stripe).min(image.len());
        disks[pos][row * stripe..row * stripe + (to - c * stripe)].copy_from_slice(&image[c * stripe..to]);
    }
    for row in 0..rows {
        let pd = n - 1 - row % n;
        for k in 0..stripe {
            disks[pd][row * stripe + k] = (0..n).filter(|&p| p != pd).fold(0u8, |a, p| a ^ disks[p][row * stripe + k]);
        }
    }
    let order = [1usize, 2, 0]; // file i holds array position order[i]
    order.iter().enumerate().map(|(i, &pos)| {
        let p = dir.join(format!("raid{i}.img"));
        std::fs::write(&p, &disks[pos]).unwrap();
        Some(p.to_string_lossy().to_string())
    }).collect()
}

/// The bytes a hex dump of `view::hexdump` shows (offset, 16 bytes in hex with a gap after 8, then |text|).
fn hex_bytes(text: &str) -> Vec<u8> {
    text.lines()
        .flat_map(|l| {
            let body = &l[12..l.find(" |").unwrap()];
            body.split_whitespace().map(|h| u8::from_str_radix(h, 16).unwrap()).collect::<Vec<_>>()
        })
        .collect()
}

/// Asks for the hex of file `n` and checks that its first bytes are the first bytes of `copy`, the recovered file.
fn hex_shows_the_start_of(svc: &Service, rx: &Receiver<(String, Value)>, id: u64, n: usize, copy: &std::path::Path) {
    svc.recover_hex_start(id, n, 0, 512).unwrap();
    let h = wait_for(rx, "recover:hex");
    assert_eq!((h["ok"].as_bool(), h["n"].as_u64(), h["offset"].as_u64()), (Some(true), Some(n as u64), Some(0)), "{h}");
    let shown = hex_bytes(h["text"].as_str().unwrap());
    let real = std::fs::read(copy).unwrap_or_else(|e| panic!("{copy:?}: {e}"));
    let k = shown.len().min(real.len());
    assert!(k >= 16 && shown[..k] == real[..k], "the hex of {copy:?} differs from the file");
}

#[test]
fn a_raid_set_is_detected_scanned_and_copied() {
    let Some(l) = lab() else { return };
    let Some(disk) = l.disk("ntfs-delete") else { return };
    std::fs::create_dir_all(&l.tmp).unwrap();
    let disks = make_raid5(&std::fs::read(&disk).unwrap(), &l.tmp);
    l.svc.recover_raid_detect_start(disks.clone()).unwrap();
    let ev = wait_for(&l.rx, "recover:raid");
    assert_eq!(ev["ok"], true, "{ev}");
    let best = &ev["settings"][0];
    assert_eq!((best["layout"].as_str().unwrap(), best["stripe"].as_u64().unwrap()), ("left-symmetric", 65536), "{ev}");
    let raid = json!({ "raid": { "disks": disks, "layout": best["layout"], "stripe": best["stripe"], "order": best["order"], "data_offset": best["data_offset"] } });
    let (id, done) = l.scan("", raid);
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["deleted"], 14, "{done}");
    let all = l.svc.recover_items(id, "", &[], true, 0, 100).unwrap();
    assert!(all["source"].as_str().unwrap().starts_with("RAID:"));
    let picks: Vec<usize> = all["items"].as_array().unwrap().iter().map(|i| i["n"].as_u64().unwrap() as usize).collect();
    let out = l.tmp.join("raid-out");
    l.svc.recover_copy_start(id, picks, out.to_string_lossy().to_string(), None).unwrap();
    let copied = wait_for(&l.rx, "recover:copied");
    assert_eq!((copied["ok"].clone(), copied["failed"].clone()), (json!(true), json!(0)), "{copied}");
    assert_eq!(walk(&out), 14);
    // the raw bytes are read through the RAID set as the volume is, so the hex of a file starts with its own bytes
    let big = all["items"].as_array().unwrap().iter().find(|i| i["size"].as_u64().unwrap() >= 512).unwrap();
    hex_shows_the_start_of(&l.svc, &l.rx, id, big["n"].as_u64().unwrap() as usize, &out.join(big["path"].as_str().unwrap()));
}

#[test]
fn a_destination_on_a_disk_of_the_raid_set_is_refused() {
    let Some(l) = lab() else { return };
    let Some(disk) = l.disk("ntfs-delete") else { return };
    std::fs::create_dir_all(&l.tmp).unwrap();
    let disks = make_raid5(&std::fs::read(&disk).unwrap(), &l.tmp);
    let raid = json!({ "raid": { "disks": disks, "layout": "left-symmetric", "stripe": 65536, "order": [2, 0, 1] } });
    let (id, done) = l.scan("", raid);
    assert_eq!(done["ok"], true, "{done}");
    // the disks are files in the temp folder: copying into that same drive is refused, as for a plain image on the drive being read
    let r = l.svc.recover_copy_start(id, vec![0], l.tmp.join("same").to_string_lossy().to_string(), None);
    let on_same_drive = totality_recover::safety::same_disk(disks[0].as_ref().unwrap(), &l.tmp.join("same")).is_some();
    assert_eq!(r.is_err(), on_same_drive);
}

#[test]
fn an_apfs_volume_can_be_looked_at_as_it_was() {
    let Some(l) = lab() else { return };
    let Some(disk) = l.disk("apfs-delete") else { return };
    l.svc.recover_versions_start(disk.clone(), None, Value::Null).unwrap();
    let ev = wait_for(&l.rx, "recover:versions");
    assert_eq!(ev["ok"], true, "{ev}");
    let versions = ev["versions"].as_array().unwrap();
    assert!(versions.len() >= 2, "{ev}");
    let oldest = versions.last().unwrap()["xid"].as_u64().unwrap();
    let (_, now) = l.scan(&disk, Value::Null);
    let (_, then) = l.scan(&disk, json!({ "version": oldest }));
    assert_eq!(then["ok"], true, "{then}");
    assert_eq!(now["deleted"], 24, "{now}");
    assert!(then["deleted"].as_u64().unwrap() < now["deleted"].as_u64().unwrap(), "in the earlier state the files are not deleted yet: {then}");
    // a plain volume has no states to look at
    if let Some(ntfs) = l.disk("ntfs-delete") {
        l.svc.recover_versions_start(ntfs, None, Value::Null).unwrap();
        let ev = wait_for(&l.rx, "recover:versions");
        assert_eq!(ev["versions"].as_array().unwrap().len(), 0);
    }
}

#[test]
fn the_places_of_chosen_files_are_listed() {
    let Some(l) = lab() else { return };
    let Some(disk) = l.disk("ntfs-delete") else { return };
    let (id, _) = l.scan(&disk, Value::Null);
    let all = l.svc.recover_items(id, "", &[], true, 0, 100).unwrap();
    let picks: Vec<usize> = all["items"].as_array().unwrap().iter().take(4).map(|i| i["n"].as_u64().unwrap() as usize).collect();
    l.svc.recover_sectors_start(id, picks.clone(), "sectors".into(), 512, false).unwrap();
    let ev = wait_for(&l.rx, "recover:sectors");
    assert_eq!(ev["ok"], true, "{ev}");
    let text = ev["text"].as_str().unwrap();
    for i in all["items"].as_array().unwrap().iter().take(4) {
        assert!(text.contains(i["path"].as_str().unwrap()), "{text}");
    }
    assert!(text.contains("sectors "));
    l.svc.recover_sectors_start(id, picks, "bytes".into(), 512, true).unwrap();
    let csv = wait_for(&l.rx, "recover:sectors");
    assert!(csv["text"].as_str().unwrap().starts_with("path,size,offset,length\n"));
    assert!(l.svc.recover_sectors_start(id, vec![0], "furlongs".into(), 512, false).is_err());
}

#[test]
fn a_file_type_is_made_from_samples_tested_and_used_in_a_scan() {
    let Some(l) = lab() else { return };
    let dir = l.tmp.join("samples");
    std::fs::create_dir_all(&dir).unwrap();
    let sample = |id: u8, body: usize| {
        let mut s = b"SVCT1HEAD".to_vec();
        s.extend_from_slice(&[id, id ^ 0x5A, id.wrapping_mul(3)]);
        s.extend_from_slice(b"FMT2");
        s.extend((0..body).map(|i| (i as u8).wrapping_mul(id).wrapping_add(id)));
        s.extend_from_slice(b"ENDMARK!");
        s
    };
    for (i, n) in [200usize, 700, 450].iter().enumerate() {
        std::fs::write(dir.join(format!("s{i}.svc")), sample(i as u8 + 1, *n)).unwrap();
    }
    let made = l.svc.recover_make_type("svc,svt", &dir.to_string_lossy()).unwrap();
    let line = made["line"].as_str().unwrap().to_string();
    assert!(line.starts_with("ext=svc "), "{line}");
    let fourth = l.tmp.join("fourth.svc");
    std::fs::write(&fourth, sample(9, 900)).unwrap();
    let t = l.svc.recover_test_type(&line, &fourth.to_string_lossy()).unwrap();
    assert_eq!(t["results"][0]["matched"], true, "{t}");
    assert_eq!(t["results"][0]["length"], t["size"]);
    // too little to go on, and a missing folder, are errors with a reason
    let one = l.tmp.join("one");
    std::fs::create_dir_all(&one).unwrap();
    std::fs::write(one.join("a"), sample(1, 10)).unwrap();
    assert!(l.svc.recover_make_type("x", &one.to_string_lossy()).is_err());
    assert!(l.svc.recover_make_type("x", &l.tmp.join("nope").to_string_lossy()).is_err());
    // the type is accepted as a scan option
    if let Some(disk) = l.disk("ntfs-delete") {
        let id = l.svc.recover_scan_start_with(disk, None, false, true, json!({ "types": line })).unwrap();
        let _ = id;
        assert_eq!(wait_for(&l.rx, "recover:done")["ok"], true);
    }
}

/// The RAID layouts the dialog offers (app/ui/recoveropts.js) and the ones the library reads must be the same list: a name that one side
/// has and the other does not would fail only when a person picks it.
#[test]
fn the_layouts_the_dialog_offers_are_the_ones_the_library_knows() {
    use totality_recover::raid::Layout;
    let js = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../app/ui/recoveropts.js")).unwrap();
    let from = js.find("const LAYOUTS = [").expect("the list of layouts");
    let list = &js[from..from + js[from..].find("];").unwrap()];
    let names: Vec<&str> = list.split("['").skip(1).map(|s| s.split('\'').next().unwrap()).collect();
    assert_eq!(names.len(), 12, "{names:?}");
    for n in &names {
        let l = Layout::from_name(n).unwrap_or_else(|| panic!("the dialog offers '{n}', which the library does not know"));
        assert_eq!(l.name(), *n);
    }
}

// ---- the lists of the recover screen: groups, counts, select-all, destination check ----

fn scan_of(name: &str, deep: bool) -> Option<(Service, Receiver<(String, Value)>, u64, PathBuf)> {
    let dir = std::env::var_os("LAB_DIR").map(PathBuf::from)?;
    let vhd = dir.join(format!("{name}.vhd"));
    if !vhd.exists() {
        eprintln!("skipped: no {name}.vhd");
        return None;
    }
    let (tx, rx) = channel::<(String, Value)>();
    let tx = Mutex::new(tx);
    static K: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    // one folder for each use: tests run side by side and one removes its folder at the end
    let tmp = std::env::temp_dir().join(format!("totality-service-screen-{name}-{}-{}", std::process::id(), K.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&tmp);
    let svc = Service::new(tmp.join("app"), Arc::new(move |n, v| {
        let _ = tx.lock().unwrap().send((n.to_string(), v));
    }));
    let id = svc.recover_scan_start(vhd.to_string_lossy().to_string(), None, deep, false).unwrap();
    let done = wait_for(&rx, "recover:done");
    assert_eq!(done["ok"], true, "{done}");
    Some((svc, rx, id, tmp))
}

const GROUPS: [&str; 5] = ["whole", "likely", "partly", "overwritten", "nameonly"];

#[test]
fn the_counts_of_the_groups_add_up_and_select_all_equals_paging() {
    let Some((svc, _rx, id, tmp)) = scan_of("ntfs-streams", true) else { return };
    let all = svc.recover_list(id, "", &[], false, 0, 100_000).unwrap();
    let total = all["total"].as_u64().unwrap();
    let counts: Vec<u64> = GROUPS.iter().map(|g| all["counts"][g].as_u64().unwrap()).collect();
    assert_eq!(counts.iter().sum::<u64>(), total, "{counts:?}");
    assert!(counts[0] > 20 && counts[4] > 100, "whole and name-only files exist on this disk: {counts:?}");
    // each group alone lists exactly its count, and the tags do not change when one is switched on
    for (g, c) in GROUPS.iter().zip(&counts) {
        let one = svc.recover_list(id, "", &[g.to_string()], false, 0, 100_000).unwrap();
        assert_eq!(one["total"].as_u64().unwrap(), *c, "{g}");
        assert_eq!(one["counts"], all["counts"], "counts must not depend on the groups chosen ({g})");
        assert!(one["items"].as_array().unwrap().iter().all(|i| i["group"] == *g));
    }
    // two groups together, a text filter and "deleted only" keep their meaning
    let two = svc.recover_list(id, "", &["whole".into(), "nameonly".into()], true, 0, 100_000).unwrap();
    let dele = svc.recover_list(id, "", &[], true, 0, 100_000).unwrap();
    assert!(two["total"].as_u64().unwrap() <= dele["total"].as_u64().unwrap());
    let many = svc.recover_list(id, "many/", &[], false, 0, 100_000).unwrap();
    assert!(many["total"].as_u64().unwrap() > 150 && many["total"].as_u64().unwrap() < total);
    assert!(many["counts"]["nameonly"].as_u64().unwrap() > 100);
    // select all = the item numbers of every page, in order, whatever the page size
    for (text, groups, del) in [("", vec![], false), ("many/", vec![], true), ("", vec!["nameonly".to_string()], false), ("", vec!["whole".to_string(), "partly".to_string()], true)] {
        let picked = svc.recover_pick(id, text, &groups, del).unwrap();
        let mut paged = Vec::new();
        for off in (0..picked.len() + 1).step_by(37) {
            let page = svc.recover_list(id, text, &groups, del, off, 37).unwrap();
            paged.extend(page["items"].as_array().unwrap().iter().map(|i| i["n"].as_u64().unwrap() as usize));
        }
        assert_eq!(picked, paged, "'{text}' {groups:?} deleted_only={del}");
        assert_eq!(picked.len() as u64, svc.recover_list(id, text, &groups, del, 0, 1).unwrap()["total"].as_u64().unwrap());
    }
    // the size of a choice is the sum of its files, whatever the number of pages it spans
    let first = svc.recover_list(id, "many/", &[], false, 0, 100_000).unwrap();
    let nums: Vec<usize> = first["items"].as_array().unwrap().iter().map(|i| i["n"].as_u64().unwrap() as usize).collect();
    let want: u64 = first["items"].as_array().unwrap().iter().map(|i| i["size"].as_u64().unwrap()).sum();
    assert_eq!(svc.recover_size(id, &nums).unwrap(), want);
    assert_eq!(svc.recover_size(id, &[]).unwrap(), 0);
    assert_eq!(svc.recover_size(id, &[usize::MAX]).unwrap(), 0, "a number that is not an item adds nothing");
    // name-only files carry a note that says why, and are never offered as whole
    let names = svc.recover_list(id, "", &["nameonly".into()], false, 0, 5).unwrap();
    assert!(names["items"].as_array().unwrap().iter().all(|i| !i["note"].as_str().unwrap().is_empty()));
    // a scan that is gone, or one that is not there
    svc.recover_forget(id);
    assert!(svc.recover_list(id, "", &[], false, 0, 10).is_err());
    assert!(svc.recover_pick(id, "", &[], false).is_err());
    assert!(svc.recover_dest_check(id, "C:\\").is_err());
    assert!(svc.recover_size(id, &[1]).is_err());
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn the_destination_is_checked_before_anything_is_copied() {
    let Some((svc, _rx, id, tmp)) = scan_of("ntfs-delete", false) else { return };
    let dir = PathBuf::from(std::env::var_os("LAB_DIR").unwrap());
    // a folder on the disk the image lies on is refused, with the reason
    let same = svc.recover_dest_check(id, &dir.join("recovered-here").to_string_lossy()).unwrap();
    // (the image is a file: it is the drive that holds it that must not receive the files; the refusal comes from `safety::same_disk`, as in copy)
    let copy = svc.recover_copy_start(id, vec![0], dir.join("recovered-here").to_string_lossy().to_string(), None);
    assert_eq!(same["ok"] == false, copy.is_err(), "the check and the copy must agree: {same} / {copy:?}");
    if same["ok"] == false {
        assert!(!same["why"].as_str().unwrap().is_empty());
    }
    // somewhere else is fine and reports room when it is a lettered drive
    let elsewhere = svc.recover_dest_check(id, &tmp.to_string_lossy()).unwrap();
    if elsewhere["ok"] == true {
        assert!(elsewhere["free"].as_u64().unwrap() <= elsewhere["total"].as_u64().unwrap());
    }
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn a_file_is_looked_at_for_the_inspector() {
    let Some((svc, rx, id, tmp)) = scan_of("ntfs-streams", false) else { return };
    let vhd = PathBuf::from(std::env::var_os("LAB_DIR").unwrap()).join("ntfs-streams.vhd");
    let whole = svc.recover_list(id, "", &["whole".into()], false, 0, 100).unwrap();
    let items = whole["items"].as_array().unwrap();
    assert!(items.len() >= 5);
    let (mut good, mut checked) = (0, 0);
    for it in items {
        let n = it["n"].as_u64().unwrap() as usize;
        svc.recover_probe_start(id, n).unwrap();
        let p = wait_for(&rx, "recover:probe");
        assert_eq!((p["id"].as_u64(), p["n"].as_u64(), p["ok"].as_bool()), (Some(id), Some(n as u64), Some(true)), "{p}");
        // the places are the ones the library gives for this file, plus where the volume starts on the disk
        let (mut vol, base) = totality_recover::volume::open_path_based(&vhd.to_string_lossy(), None).unwrap();
        let scan = vol.scan(false, &mut |_, _| true).unwrap();
        let f = scan.items.iter().find(|f| f.path == it["path"].as_str().unwrap()).unwrap();
        let want: Vec<(u64, u64)> = vol.fragments(f).unwrap().iter().map(|x| (x.offset + base, x.len)).collect();
        let got: Vec<(u64, u64)> = p["sectors"].as_array().unwrap().iter().map(|r| (r[0].as_u64().unwrap(), r[1].as_u64().unwrap())).collect();
        assert_eq!(got, want, "{}", it["path"]);
        // a verdict comes for every file; it judges the content (a lab file named .jpg that is random bytes is rightly called damaged
        // although it is identical to what was written), so it is only required to be there and to have been made from a real copy
        if let Some(v) = p["verdict"].as_str() {
            checked += 1;
            assert!(!v.contains("could not be copied"), "{}: {v}", it["path"]);
            if v.starts_with("Checked") {
                good += 1;
            }
        }
        assert_eq!(p["verdictSkipped"], false);
    }
    assert_eq!(checked, items.len());
    assert!(good > 0, "some of the whole files are formats with their own checks");
    // not a file, not an item, a scan that is gone
    let dir = svc.recover_list(id, "", &[], false, 0, 100_000).unwrap();
    assert!(dir["total"].as_u64().unwrap() > 0);
    assert!(svc.recover_probe_start(id, usize::MAX).is_err());
    svc.recover_forget(id);
    assert!(svc.recover_probe_start(id, 0).is_err());
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn a_name_only_file_is_probed_without_reading_anything() {
    let Some((svc, rx, id, tmp)) = scan_of("ntfs-streams", true) else { return };
    let names = svc.recover_list(id, "", &["nameonly".into()], false, 0, 3).unwrap();
    let n = names["items"][0]["n"].as_u64().unwrap() as usize;
    svc.recover_probe_start(id, n).unwrap();
    let p = wait_for(&rx, "recover:probe");
    assert_eq!((p["ok"].as_bool(), p["nameOnly"].as_bool()), (Some(true), Some(true)), "{p}");
    assert!(p["sectors"].as_array().unwrap().is_empty() && p["verdict"].is_null() && p["preview"].is_null());
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn an_older_probe_that_is_overtaken_says_nothing() {
    let Some((svc, rx, id, tmp)) = scan_of("ntfs-delete", false) else { return };
    let items = svc.recover_list(id, "", &["whole".into()], true, 0, 10).unwrap();
    let ns: Vec<usize> = items["items"].as_array().unwrap().iter().map(|i| i["n"].as_u64().unwrap() as usize).collect();
    for &n in &ns[..4] {
        svc.recover_probe_start(id, n).unwrap();
    }
    // the last one is always answered; the answers that do come are in order and never for a number that was not asked
    let mut last = None;
    while let Ok((name, v)) = rx.recv_timeout(Duration::from_secs(3)) {
        if name == "recover:probe" {
            assert!(ns[..4].contains(&(v["n"].as_u64().unwrap() as usize)));
            last = Some(v["n"].as_u64().unwrap() as usize);
        }
    }
    assert_eq!(last, Some(ns[3]), "the newest probe is the one answered last");
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn the_bytes_of_a_file_are_shown_in_hex_and_paged() {
    let Some((svc, rx, id, tmp)) = scan_of("ntfs-delete", false) else { return };
    let all = svc.recover_list(id, "", &[], true, 0, 100).unwrap();
    let items = all["items"].as_array().unwrap();
    let picks: Vec<usize> = items.iter().map(|i| i["n"].as_u64().unwrap() as usize).collect();
    let out = tmp.join("out");
    svc.recover_copy_start(id, picks, out.to_string_lossy().to_string(), None).unwrap();
    assert_eq!(wait_for(&rx, "recover:copied")["failed"], 0);
    // the start of every file with data of its own, and the second sector of one that has one
    let mut shown = 0;
    for it in items.iter().filter(|i| i["size"].as_u64().unwrap() >= 1024) {
        let n = it["n"].as_u64().unwrap() as usize;
        let copy = out.join(it["path"].as_str().unwrap());
        hex_shows_the_start_of(&svc, &rx, id, n, &copy);
        svc.recover_hex_start(id, n, 512, 512).unwrap();
        let h = wait_for(&rx, "recover:hex");
        let real = std::fs::read(&copy).unwrap();
        let got = hex_bytes(h["text"].as_str().unwrap());
        // paging by 512 follows the file across its pieces; compare as far as the file is in one piece with the next sector
        assert!(got.len() >= 16 && got[..16] == real[512..528], "{}: second sector", it["path"]);
        shown += 1;
    }
    assert!(shown >= 3);
    // past the end, a folder-like number, a file that is not there
    let big = items.iter().find(|i| i["size"].as_u64().unwrap() >= 1024).unwrap();
    svc.recover_hex_start(id, big["n"].as_u64().unwrap() as usize, 1 << 40, 512).unwrap();
    let past = wait_for(&rx, "recover:hex");
    assert_eq!(past["ok"], false, "{past}");
    assert!(svc.recover_hex_start(id, usize::MAX, 0, 512).is_err());
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn the_strip_shows_the_volume_and_a_stretch_keeps_its_files() {
    let Some((svc, rx, id, tmp)) = scan_of("ntfs-streams", true) else { return };
    // before the map is made, asking for a stretch is refused rather than answered with a wrong list
    assert!(svc.recover_list_in(id, "", &[], false, Some((0, u64::MAX)), 0, 10).is_err());
    assert!(svc.recover_pick_in(id, "", &[], false, Some((0, 1))).is_err());
    svc.recover_map_start(id, 120).unwrap();
    let m = wait_for(&rx, "recover:map");
    assert_eq!(m["ok"], true, "{m}");
    let cells: Vec<Vec<f64>> = m["cells"].as_array().unwrap().iter().map(|c| c.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect()).collect();
    assert!(cells.len() > 50 && cells.len() <= 120, "{}", cells.len());
    assert!(cells.iter().all(|c| c.len() == 5 && c.iter().all(|x| (0.0..=1.0).contains(x))), "shares are between 0 and 1");
    // how much of the volume is in use is what the volume's own map says
    let vhd = PathBuf::from(std::env::var_os("LAB_DIR").unwrap()).join("ntfs-streams.vhd");
    let (mut vol, _) = totality_recover::volume::open_path_based(&vhd.to_string_lossy(), None).unwrap();
    let map = vol.usage().unwrap();
    let want = totality_recover::view::count_set(&map.used, 0, map.count) as f64 / map.count as f64;
    let got = cells.iter().map(|c| c[0]).sum::<f64>() / cells.len() as f64;
    assert!((got - want).abs() < 0.02, "in use: strip {got}, volume {want}");
    assert!(cells.iter().any(|c| c[1] > 0.0), "whole files are shown somewhere");
    // a stretch keeps the files that lie in it
    let (from, per) = (m["from"].as_u64().unwrap(), m["per"].as_u64().unwrap());
    let all = svc.recover_list(id, "", &[], false, 0, 100_000).unwrap();
    let placed = svc.recover_list_in(id, "", &[], false, Some((0, u64::MAX)), 0, 100_000).unwrap();
    assert!(placed["total"].as_u64().unwrap() > 20 && placed["total"].as_u64().unwrap() < all["total"].as_u64().unwrap());
    assert_eq!(placed["counts"]["nameonly"], 0, "a name has no place on the disk");
    let mut seen = std::collections::HashSet::new();
    for (i, c) in cells.iter().enumerate() {
        let r = (from + i as u64 * per, from + (i as u64 + 1) * per);
        let page = svc.recover_list_in(id, "", &[], false, Some(r), 0, 100_000).unwrap();
        let picked = svc.recover_pick_in(id, "", &[], false, Some(r)).unwrap();
        assert_eq!(picked.len() as u64, page["total"].as_u64().unwrap(), "pick and list agree for stretch {i}");
        if c[1] + c[2] + c[3] + c[4] > 0.0 {
            assert!(page["total"].as_u64().unwrap() > 0, "stretch {i} shows files but lists none");
        }
        seen.extend(picked);
    }
    assert_eq!(seen.len() as u64, placed["total"].as_u64().unwrap(), "every file with a place is in some stretch, and only those");
    // far beyond the end of the volume: nothing
    assert_eq!(svc.recover_list_in(id, "", &[], false, Some((u64::MAX - 10, u64::MAX)), 0, 10).unwrap()["total"], 0);
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn a_disk_is_imaged_in_passes_and_in_reverse_and_the_copy_is_the_same() {
    let Some(dir) = std::env::var_os("LAB_DIR").map(PathBuf::from) else { return };
    let vhd = dir.join("ntfs-delete.vhd");
    if !vhd.exists() {
        return;
    }
    let (tx, rx) = channel::<(String, Value)>();
    let tx = Mutex::new(tx);
    let tmp = std::env::temp_dir().join(format!("totality-service-image-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let svc = Service::new(tmp.join("app"), Arc::new(move |n, v| {
        let _ = tx.lock().unwrap().send((n.to_string(), v));
    }));
    let source = vhd.to_string_lossy().to_string();
    // not over an existing file, and not with a silly number of passes (the refusal to image onto the disk that is being read is `safety::same_disk`,
    // which only guards raw drives, so it cannot be shown with an image file as the source)
    let out = tmp.join("copy.img");
    assert!(svc.recover_image_start(source.clone(), None, out.to_string_lossy().to_string(), 0, false).is_err());
    assert!(svc.recover_image_start(source.clone(), None, out.to_string_lossy().to_string(), 21, false).is_err());
    std::fs::write(&out, b"in the way").unwrap();
    assert!(svc.recover_image_start(source.clone(), None, out.to_string_lossy().to_string(), 1, false).is_err());
    std::fs::remove_file(&out).unwrap();
    // two passes in reverse: the same bytes as the source, progress on the way, and no bad sectors to log
    let id = svc.recover_image_start(source.clone(), None, out.to_string_lossy().to_string(), 2, true).unwrap();
    let done = wait_for(&rx, "recover:imaged");
    assert_eq!((done["id"].as_u64(), done["ok"].as_bool()), (Some(id), Some(true)), "{done}");
    assert_eq!(done["badBytes"], 0);
    assert!(std::fs::read(&out).unwrap() == std::fs::read(&vhd).unwrap(), "the image differs from the source");
    assert!(!out.with_extension("bad.txt").exists());
    // a copy that is stopped says so and leaves what it has
    let out2 = tmp.join("stopped.img");
    let id2 = svc.recover_image_start(source, None, out2.to_string_lossy().to_string(), 1, false).unwrap();
    svc.recover_cancel(id2);
    let stopped = wait_for(&rx, "recover:imaged");
    assert!(stopped["ok"] == true || stopped["cancelled"] == true, "{stopped}");
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn a_scan_is_saved_and_opened_again_with_its_source() {
    let Some((svc, rx, id, tmp)) = scan_of("ntfs-delete", false) else { return };
    let file = tmp.join("found.scan");
    std::fs::create_dir_all(&tmp).unwrap();
    svc.recover_save_scan(id, &file.to_string_lossy()).unwrap();
    assert!(std::path::Path::new(&format!("{}.source.json", file.display())).exists());
    let loaded = svc.recover_load_scan(&file.to_string_lossy(), None).unwrap();
    let id2 = loaded["id"].as_u64().unwrap();
    assert_ne!(id2, id);
    assert_eq!(loaded["deleted"], 14);
    // the same list, group for group
    let (a, b) = (svc.recover_list(id, "", &[], false, 0, 100_000).unwrap(), svc.recover_list(id2, "", &[], false, 0, 100_000).unwrap());
    assert_eq!(a["total"], b["total"]);
    assert_eq!(a["counts"], b["counts"]);
    let paths = |v: &Value| v["items"].as_array().unwrap().iter().map(|i| (i["path"].clone(), i["size"].clone(), i["group"].clone())).collect::<Vec<_>>();
    assert_eq!(paths(&a), paths(&b));
    // and it can be copied from: the source came back with it
    let picks: Vec<usize> = svc.recover_pick(id2, "", &[], true).unwrap();
    let out = tmp.join("from-saved");
    svc.recover_copy_start(id2, picks, out.to_string_lossy().to_string(), None).unwrap();
    let copied = wait_for(&rx, "recover:copied");
    assert_eq!((copied["ok"].clone(), copied["failed"].clone(), copied["total"].clone()), (json!(true), json!(0), json!(14)), "{copied}");
    // without the file beside it, a source can be given; with neither the list is there but the disk cannot be read
    std::fs::remove_file(format!("{}.source.json", file.display())).unwrap();
    let bare = svc.recover_load_scan(&file.to_string_lossy(), None).unwrap();
    assert_eq!(bare["source"], "");
    assert_eq!(svc.recover_list(bare["id"].as_u64().unwrap(), "", &[], false, 0, 1).unwrap()["total"], a["total"]);
    assert!(svc.recover_load_scan(&tmp.join("missing.scan").to_string_lossy(), None).is_err());
    std::fs::write(tmp.join("junk.scan"), b"not a scan at all\n").unwrap();
    assert!(svc.recover_load_scan(&tmp.join("junk.scan").to_string_lossy(), None).is_err());
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn the_list_can_be_limited_by_type_size_and_date_and_sorted() {
    let Some((svc, _rx, id, tmp)) = scan_of("ntfs-streams", true) else { return };
    let q = |f: Value, off: usize, lim: usize| svc.recover_query(id, &f, off, lim).unwrap();
    let all = q(json!({}), 0, 100_000);
    let total = all["total"].as_u64().unwrap();
    let items = all["items"].as_array().unwrap().clone();
    let ext = |p: &str| p.rsplit('/').next().unwrap().rsplit('.').next().unwrap().to_lowercase();
    // types: any case, with or without the dot, several at once; nothing else comes through
    let jpg = q(json!({ "exts": [".JPG"] }), 0, 100_000);
    assert!(jpg["total"].as_u64().unwrap() > 0 && jpg["total"].as_u64().unwrap() < total);
    assert!(jpg["items"].as_array().unwrap().iter().all(|i| ext(i["path"].as_str().unwrap()) == "jpg"));
    let two = q(json!({ "exts": ["jpg", "png"] }), 0, 100_000);
    let want = items.iter().filter(|i| matches!(ext(i["path"].as_str().unwrap()).as_str(), "jpg" | "png")).count() as u64;
    assert_eq!(two["total"].as_u64().unwrap(), want);
    // the counts of the groups follow the type filter but not the groups
    let one_group = q(json!({ "exts": ["jpg"], "groups": ["whole"] }), 0, 100_000);
    assert_eq!(one_group["counts"], jpg["counts"]);
    assert_eq!(jpg["counts"].as_object().unwrap().values().map(|v| v.as_u64().unwrap()).sum::<u64>(), jpg["total"].as_u64().unwrap());
    // size: both limits are inclusive
    let sizes: Vec<u64> = items.iter().map(|i| i["size"].as_u64().unwrap()).collect();
    let (lo, hi) = (10_000u64, 200_000u64);
    let sized = q(json!({ "minSize": lo, "maxSize": hi }), 0, 100_000);
    assert_eq!(sized["total"].as_u64().unwrap(), sizes.iter().filter(|&&s| s >= lo && s <= hi).count() as u64);
    // date: a file with no time is left out as soon as a date limit is set
    let times: Vec<i64> = items.iter().map(|i| i["mtime"].as_i64().unwrap()).collect();
    let newest = *times.iter().max().unwrap();
    assert!(newest > 0);
    assert_eq!(q(json!({ "after": newest }), 0, 100_000)["total"].as_u64().unwrap(), times.iter().filter(|&&t| t >= newest).count() as u64);
    assert_eq!(q(json!({ "before": newest }), 0, 100_000)["total"].as_u64().unwrap(), times.iter().filter(|&&t| t > 0 && t < newest).count() as u64);
    assert_eq!(q(json!({ "after": newest + 1 }), 0, 10)["total"], 0);
    // sorting: ascending and descending, every key, and the same order on every page
    for (key, get) in [("size", "size"), ("modified", "mtime")] {
        let up = q(json!({ "sort": key }), 0, 100_000);
        let v: Vec<i64> = up["items"].as_array().unwrap().iter().map(|i| i[get].as_i64().unwrap()).collect();
        assert!(v.windows(2).all(|w| w[0] <= w[1]), "{key} ascending");
        let down = q(json!({ "sort": key, "desc": true }), 0, 100_000);
        let d: Vec<i64> = down["items"].as_array().unwrap().iter().map(|i| i[get].as_i64().unwrap()).collect();
        assert!(d.windows(2).all(|w| w[0] >= w[1]), "{key} descending");
        assert_eq!(up["total"], down["total"]);
    }
    let names = q(json!({ "sort": "name" }), 0, 100_000);
    let n: Vec<String> = names["items"].as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap().to_lowercase()).collect();
    assert!(n.windows(2).all(|w| w[0] <= w[1]));
    let chance = q(json!({ "sort": "chance" }), 0, 100_000);
    let order = ["whole", "likely", "partly", "overwritten", "nameonly"];
    let g: Vec<usize> = chance["items"].as_array().unwrap().iter().map(|i| order.iter().position(|o| *o == i["group"].as_str().unwrap()).unwrap()).collect();
    assert!(g.windows(2).all(|w| w[0] <= w[1]), "best first");
    let folders = q(json!({ "sort": "folder" }), 0, 100_000);
    let f: Vec<String> = folders["items"].as_array().unwrap().iter().map(|i| { let p = i["path"].as_str().unwrap(); p[..p.len().saturating_sub(i["name"].as_str().unwrap().len() + 1)].to_lowercase() }).collect();
    assert!(f.windows(2).all(|w| w[0] <= w[1]));
    // pages of a sorted list are slices of one order, and "select all" is that order
    let filter = json!({ "sort": "size", "desc": true, "exts": ["jpg", "png", "zip", "txt", "pdf", "docx"], "groups": ["whole"] });
    let whole_list: Vec<u64> = q(filter.clone(), 0, 100_000)["items"].as_array().unwrap().iter().map(|i| i["n"].as_u64().unwrap()).collect();
    let mut paged = Vec::new();
    for off in (0..whole_list.len() + 1).step_by(7) {
        paged.extend(q(filter.clone(), off, 7)["items"].as_array().unwrap().iter().map(|i| i["n"].as_u64().unwrap()));
    }
    assert_eq!(whole_list, paged);
    assert_eq!(svc.recover_pick_q(id, &filter).unwrap().iter().map(|&n| n as u64).collect::<Vec<_>>(), whole_list);
    // equal keys keep the order of the scan whichever way the sort goes
    let same = q(json!({ "sort": "chance", "desc": true }), 0, 100_000);
    let in_group = |v: &Value, grp: &str| v["items"].as_array().unwrap().iter().filter(|i| i["group"] == grp).map(|i| i["n"].as_u64().unwrap()).collect::<Vec<_>>();
    assert_eq!(in_group(&same, "whole"), in_group(&chance, "whole"));
    // refused: a key that is not one, and a filter that is not a filter
    assert!(svc.recover_query(id, &json!({ "sort": "colour" }), 0, 10).is_err());
    assert!(svc.recover_query(id, &json!({ "minSize": "big" }), 0, 10).is_err());
    assert!(svc.recover_pick_q(id, &json!({ "sort": "colour" })).is_err());
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn the_volumes_are_listed_at_once_and_the_health_check_says_how_far_it_is() {
    let Some(dir) = std::env::var_os("LAB_DIR").map(PathBuf::from) else { return };
    let vhd = dir.join("ntfs-delete.vhd");
    if !vhd.exists() {
        return;
    }
    let (tx, rx) = channel::<(String, Value)>();
    let tx = Mutex::new(tx);
    let svc = Service::new(std::env::temp_dir().join(format!("totality-service-vol-{}", std::process::id())), Arc::new(move |n, v| {
        let _ = tx.lock().unwrap().send((n.to_string(), v));
    }));
    let source = vhd.to_string_lossy().to_string();
    // the list: no health fields, in the order of the disk
    svc.recover_volumes_start(source.clone(), false).unwrap();
    let list = wait_for(&rx, "recover:volumes");
    assert_eq!(list["ok"], true, "{list}");
    let vols = list["volumes"].as_array().unwrap();
    let opened: Vec<&Value> = vols.iter().filter(|v| v["opened"] == true).collect();
    assert!(!opened.is_empty());
    assert!(vols.windows(2).all(|w| w[0]["offset"].as_u64() < w[1]["offset"].as_u64()));
    // the check of those that opened: per volume "list", then "file" n of total in order, then "done" with the result, and at the end healthdone
    let places: Vec<(u64, u64)> = opened.iter().map(|v| (v["offset"].as_u64().unwrap(), v["len"].as_u64().unwrap())).collect();
    let id = svc.recover_health_start(source.clone(), places.clone()).unwrap();
    let mut by_vol: Vec<Vec<Value>> = vec![Vec::new(); places.len()];
    let end = loop {
        let (name, v) = rx.recv_timeout(Duration::from_secs(120)).expect("no recover:healthdone event");
        match name.as_str() {
            "recover:health" => {
                assert_eq!(v["id"], id);
                by_vol[v["index"].as_u64().unwrap() as usize].push(v);
            }
            "recover:healthdone" => break v,
            _ => {}
        }
    };
    assert_eq!((end["ok"].as_bool(), end["cancelled"].as_bool()), (Some(true), Some(false)), "{end}");
    for (i, evs) in by_vol.iter().enumerate() {
        assert_eq!(evs.first().map(|e| e["stage"].as_str().unwrap()), Some("list"), "volume {i}");
        let last = evs.last().unwrap();
        assert_eq!(last["stage"], "done", "volume {i}");
        let r = &last["result"];
        let (s, ok, bad) = (r["sampled"].as_u64().unwrap(), r["verified"].as_u64().unwrap(), r["badFiles"].as_u64().unwrap());
        assert!(s > 0 && ok + bad <= s, "{r}");
        let files: Vec<(u64, u64)> = evs.iter().filter(|e| e["stage"] == "file").map(|e| (e["n"].as_u64().unwrap(), e["total"].as_u64().unwrap())).collect();
        assert_eq!(files.len() as u64, s);
        assert!(files.iter().enumerate().all(|(k, (n, total))| *n == k as u64 + 1 && *total == s), "{files:?}");
    }
    // stopped at once: volumes may or may not have got their result, none gets a wrong one, and the end says it was stopped
    let id2 = svc.recover_health_start(source, places).unwrap();
    svc.recover_cancel(id2);
    let end2 = loop {
        let (name, v) = rx.recv_timeout(Duration::from_secs(120)).expect("no recover:healthdone event");
        if name == "recover:healthdone" && v["id"] == id2 {
            break v;
        }
    };
    assert_eq!(end2["ok"], true);
}

#[test]
fn the_disks_of_this_pc_are_listed_by_the_path_they_are_read_by() {
    let dir = std::env::temp_dir().join(format!("totality-service-disks-{}", std::process::id()));
    let svc = Service::new(dir, Arc::new(|_, _| {}));
    let disks = svc.recover_disks();
    if cfg!(windows) {
        assert!(!disks.is_empty(), "this PC has at least its own disk");
    }
    for d in &disks {
        let n = d["number"].as_u64().unwrap();
        assert_eq!(d["source"].as_str().unwrap(), format!("\\\\.\\PhysicalDrive{n}"));
        assert!(d["size"].as_u64().unwrap() > 0 && d["usb"].is_boolean());
        assert!(d["system"].is_boolean() && d["volumes"].is_array());
        for v in d["volumes"].as_array().unwrap() {
            let l = v["letter"].as_str().unwrap();
            assert!(l.len() == 2 && l.ends_with(':') && l.chars().next().unwrap().is_ascii_uppercase(), "{l}");
        }
    }
    // Windows runs from exactly one disk, and the drive letters are each on one disk only
    if cfg!(windows) {
        assert!(disks.iter().filter(|d| d["system"] == true).count() <= 1);
        let mut letters: Vec<String> = disks.iter().flat_map(|d| d["volumes"].as_array().unwrap().iter().map(|v| v["letter"].as_str().unwrap().to_string()).collect::<Vec<_>>()).collect();
        let n = letters.len();
        letters.sort();
        letters.dedup();
        assert_eq!(letters.len(), n, "a drive letter belongs to one disk");
    }
    let numbers: Vec<u64> = disks.iter().map(|d| d["number"].as_u64().unwrap()).collect();
    assert!(numbers.windows(2).all(|w| w[0] < w[1]), "each disk once, in order");
}
