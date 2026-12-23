//! FAT scans on small images built in memory (see `testkit`).
use totality_recover::fat::Fat;
use totality_recover::source::MemSource;
use totality_recover::testkit::Fat12Image;
use totality_recover::{Found, Rating};

fn find<'a>(items: &'a [Found], path: &str) -> &'a Found {
    items.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} not found among {:?}", items.iter().map(|f| &f.path).collect::<Vec<_>>()))
}

fn data(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(13).wrapping_add(seed)).collect()
}

#[test]
fn the_plain_scan_lists_a_tree() {
    let mut im = Fat12Image::new();
    let d = im.add_dir(0, "photos");
    im.add_file(d, "a.jpg", &data(900, 1));
    let mut v = Fat::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    assert_eq!(find(&scan.items, "PHOTOS/A.JPG").size, 900);
}

/// The root folder is wiped (a quick format): the folders still exist as clusters.
fn wiped_root() -> Vec<u8> {
    let mut im = Fat12Image::new();
    let photos = im.add_dir(0, "photos");
    im.add_file(photos, "a.jpg", &data(900, 1));
    let trip = im.add_dir(photos, "trip");
    im.add_file(trip, "b.jpg", &data(1500, 2));
    im.add_file(0, "top.txt", &data(100, 3));
    im.wipe_root();
    im.finish()
}

#[test]
fn a_plain_scan_finds_nothing_after_the_root_is_wiped() {
    let mut v = Fat::open(MemSource(wiped_root())).unwrap();
    assert!(v.scan().unwrap().items.is_empty());
}

#[test]
fn a_deep_scan_finds_folders_nothing_lists() {
    let mut v = Fat::open(MemSource(wiped_root())).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    let paths: Vec<&str> = scan.items.iter().map(|f| f.path.as_str()).collect();
    // photos is at cluster 2: it is the top of a lost tree; trip sits inside it and keeps its name
    let a = find(&scan.items, "$Lost/dir-2/A.JPG");
    assert_eq!(a.size, 900);
    assert!(!a.deleted, "its clusters are still chained: it is a live file whose folder was lost; {paths:?}");
    let t = find(&scan.items, "$Lost/dir-2/TRIP");
    assert!(t.is_dir);
    let b = find(&scan.items, "$Lost/dir-2/TRIP/B.JPG");
    assert_eq!(b.size, 1500);
    assert!(scan.items.iter().all(|f| f.name != "TOP.TXT"), "a file in the wiped root has no trace left");
}

#[test]
fn a_file_found_in_a_lost_folder_can_be_recovered() {
    let mut v = Fat::open(MemSource(wiped_root())).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    let b = find(&scan.items, "$Lost/dir-2/TRIP/B.JPG").clone();
    let dir = std::env::temp_dir().join(format!("totality-fat-lost-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let r = v.recover(&b, &dir.join("b.jpg")).unwrap();
    assert_eq!(r.missing, 0);
    assert_eq!(std::fs::read(dir.join("b.jpg")).unwrap(), data(1500, 2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deleted_files_in_a_lost_folder_are_rated_like_any_deleted_file() {
    let mut im = Fat12Image::new();
    let d = im.add_dir(0, "docs");
    let f = im.add_file(d, "gone.txt", &data(700, 5));
    im.delete(d, f);
    im.wipe_root();
    let mut v = Fat::open(MemSource(im.finish())).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    let g = scan.items.iter().find(|x| x.name.ends_with("GONE.TXT") || x.name.contains("ONE.TXT")).expect("the deleted file");
    assert!(g.deleted);
    assert_eq!(g.rating, Rating::Likely);
}

#[test]
fn a_deep_scan_adds_nothing_when_all_folders_are_listed() {
    let mut im = Fat12Image::new();
    let d = im.add_dir(0, "docs");
    im.add_file(d, "x.txt", &data(10, 1));
    let img = im.finish();
    let plain = Fat::open(MemSource(img.clone())).unwrap().scan().unwrap();
    let deep = Fat::open(MemSource(img)).unwrap().scan_deep(&mut |_, _| true).unwrap();
    assert_eq!(plain.items.len(), deep.items.len());
    assert!(deep.items.iter().all(|f| !f.path.starts_with("$Lost")));
}

#[test]
fn a_deleted_folder_is_found_once_not_twice() {
    let mut im = Fat12Image::new();
    let d = im.add_dir(0, "old");
    im.add_file(d, "x.txt", &data(10, 1));
    im.delete(0, d);
    let mut v = Fat::open(MemSource(im.finish())).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert_eq!(deep.items.iter().filter(|f| f.name.ends_with("X.TXT")).count(), 1);
}

#[test]
fn a_cancelled_deep_scan_stops() {
    let mut v = Fat::open(MemSource(wiped_root())).unwrap();
    let e = v.scan_deep(&mut |_, _| false).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
}

#[test]
fn two_folders_pointing_at_each_other_do_not_loop() {
    let mut im = Fat12Image::new();
    let a = im.add_dir(0, "a");
    let b = im.add_dir(a, "b");
    im.wipe_root();
    let mut img = im.finish();
    // make a's ".." name b as its parent: a cycle
    let at = Fat12Image::cluster_at(a) + 32 + 0x1A;
    img[at..at + 2].copy_from_slice(&(b as u16).to_le_bytes());
    let mut v = Fat::open(MemSource(img)).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(deep.items.iter().any(|f| f.path.starts_with("$Lost")));
}

// ---- the two copies of the allocation table ----

use totality_recover::fat::FatTable;
use totality_recover::testkit::Failing;

/// A volume with two FATs and a few files of several clusters each (so a broken chain shows).
fn two_fats() -> (Vec<u8>, Vec<(String, usize)>) {
    let mut im = Fat12Image::new_two_fats();
    let d = im.add_dir(0, "docs");
    let mut files = Vec::new();
    for (parent, name, n) in [(0usize, "a.bin", 2000usize), (0, "b.bin", 5000), (d, "c.bin", 3000), (d, "d.bin", 4500)] {
        im.add_file(parent, name, &data(n, n as u8));
        files.push((name.to_uppercase(), n));
    }
    (im.finish(), files)
}

/// How many live files have a chain that holds together (Data::Runs, as recover would copy them).
fn sound(v: &mut Fat<MemSource>) -> usize {
    v.scan().unwrap().items.iter().filter(|f| !f.is_dir && !f.deleted && matches!(f.data, totality_recover::Data::Runs(_))).count()
}

#[test]
fn identical_tables_are_followed_without_fuss() {
    let (img, _) = two_fats();
    let mut v = Fat::open(MemSource(img)).unwrap();
    assert!(v.table_report().contains("the same"), "{}", v.table_report());
    assert_eq!(sound(&mut v), 4);
}

#[test]
fn a_wiped_first_table_is_given_up_for_the_second() {
    let (mut img, _) = two_fats();
    let at = Fat12Image::fat_off(0);
    img[at..at + 1024].fill(0);
    let mut v = Fat::open(MemSource(img)).unwrap();
    assert!(v.table_report().contains("second"), "{}", v.table_report());
    assert_eq!(sound(&mut v), 4);
}

#[test]
fn a_wiped_second_table_leaves_the_first_in_use() {
    let (mut img, _) = two_fats();
    let at = Fat12Image::fat_off(1);
    img[at..at + 1024].fill(0);
    let mut v = Fat::open(MemSource(img)).unwrap();
    assert!(v.table_report().contains("first"), "{}", v.table_report());
    assert_eq!(sound(&mut v), 4);
}

#[test]
fn unreadable_sectors_in_each_copy_are_filled_from_the_other() {
    let (img, _) = two_fats();
    // the first sector of the first table and the second sector of the second table cannot be read
    let bad = vec![(Fat12Image::fat_off(0) as u64, 512), (Fat12Image::fat_off(1) as u64 + 512, 512)];
    let mut v = Fat::open(Failing { inner: MemSource(img), bad }).unwrap();
    let scan = v.scan().unwrap();
    assert_eq!(scan.items.iter().filter(|f| !f.is_dir && !f.deleted && matches!(f.data, totality_recover::Data::Runs(_))).count(), 4);
    assert!(v.table_report().contains("the same"), "after filling the gaps the copies agree: {}", v.table_report());
}

#[test]
fn a_sector_unreadable_in_both_copies_is_not_invented() {
    let (img, _) = two_fats();
    let bad = vec![(Fat12Image::fat_off(0) as u64, 512), (Fat12Image::fat_off(1) as u64, 512)];
    let mut v = Fat::open(Failing { inner: MemSource(img), bad }).unwrap();
    let scan = v.scan().unwrap();
    let ok = scan.items.iter().filter(|f| !f.is_dir && !f.deleted && matches!(f.data, totality_recover::Data::Runs(_))).count();
    assert!(ok < 4, "the chains in the lost sector cannot be known");
}

#[test]
fn damage_in_different_places_picks_the_copy_with_more_sound_files() {
    let (img, _) = two_fats();
    // find which clusters a.bin and d.bin use, then break one chain in each copy: the first copy loses two files' links, the second one
    let mut broken_first = img.clone();
    let mut broken_second = img.clone();
    let (a1, a2) = (Fat12Image::fat_off(0), Fat12Image::fat_off(1));
    // the table bytes of clusters 2..8 (a.bin: 2, b.bin: 5, ...): zero a different stretch in each copy
    broken_first[a1 + 3..a1 + 12].fill(0);
    broken_second[a2 + 3..a2 + 6].fill(0);
    let mut both = img.clone();
    both[a1 + 3..a1 + 12].fill(0);
    both[a2 + 3..a2 + 6].fill(0);
    let mut v = Fat::open(MemSource(both)).unwrap();
    assert!(v.table_report().contains("differ"), "{}", v.table_report());
    let chosen = sound(&mut v);
    v.set_table(FatTable::First).unwrap();
    let first = sound(&mut v);
    v.set_table(FatTable::Second).unwrap();
    let second = sound(&mut v);
    assert_eq!(chosen, first.max(second), "auto must pick the better copy ({first} or {second})");
    assert_ne!(first, second, "the test damage must make the copies differ in quality");
}

#[test]
fn forcing_a_damaged_copy_shows_the_damage() {
    let (mut img, _) = two_fats();
    let at = Fat12Image::fat_off(1);
    img[at..at + 1024].fill(0);
    let mut v = Fat::open(MemSource(img)).unwrap();
    v.set_table(FatTable::Second).unwrap();
    assert!(sound(&mut v) < 4);
    v.set_table(FatTable::Auto).unwrap();
    assert_eq!(sound(&mut v), 4, "auto goes back to the good copy");
}

#[test]
fn a_volume_with_one_table_cannot_follow_a_second() {
    let mut im = Fat12Image::new();
    im.add_file(0, "a.bin", &data(100, 1));
    let mut v = Fat::open(MemSource(im.finish())).unwrap();
    assert!(v.set_table(FatTable::Second).is_err());
    assert!(v.set_table(FatTable::Auto).is_ok());
    assert!(v.table_report().contains("one FAT"));
}

#[test]
fn damage_to_either_table_never_panics() {
    let (img, _) = two_fats();
    for copy in 0..2 {
        for at in (0..1024).step_by(7) {
            let mut b = img.clone();
            b[Fat12Image::fat_off(copy) + at] ^= 0xFF;
            if let Ok(mut v) = Fat::open(MemSource(b)) {
                let _ = v.scan_deep(&mut |_, _| true);
            }
        }
    }
}

#[test]
fn the_volume_door_exposes_the_choice() {
    use totality_recover::volume::Volume;
    let (mut img, _) = two_fats();
    let at = Fat12Image::fat_off(0);
    img[at..at + 1024].fill(0);
    let mut v = Volume::open(|| Ok(MemSource(img.clone()))).unwrap();
    assert!(v.fat_report().unwrap().contains("second"));
    v.set_fat_table(FatTable::First).unwrap();
    assert!(v.fat_report().unwrap().contains("first"));
}
