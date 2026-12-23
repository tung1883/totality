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
    assert_eq!(v["kind"], "NTFS");
    assert!(v["verified"].as_u64().unwrap() > 0, "{v}");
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
