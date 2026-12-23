//! HFS+ scans on small images built in memory (see `testkit`).
use totality_recover::hfs::Hfs;
use totality_recover::source::MemSource;
use totality_recover::testkit::HfsImage;
use totality_recover::{Found, Rating};

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(3).wrapping_add(seed)).collect()
}

fn find<'a>(items: &'a [Found], path: &str) -> &'a Found {
    items.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} not found among {:?}", items.iter().map(|f| &f.path).collect::<Vec<_>>()))
}

fn recovered(v: &mut Hfs<MemSource>, f: &Found) -> Vec<u8> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!("totality-hfs-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let r = v.recover(f, &p).unwrap();
    assert_eq!(r.missing, 0);
    let b = std::fs::read(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    b
}

#[test]
fn a_live_tree_is_listed_and_copied() {
    let mut im = HfsImage::new();
    let d = im.add_folder(2, "Documents");
    im.add_file(d, "notes.txt", &body(9000, 1));
    im.add_file(2, "top.bin", &body(100, 2));
    let mut v = Hfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    let n = find(&scan.items, "Documents/notes.txt").clone();
    assert_eq!((n.size, n.rating, n.deleted), (9000, Rating::Intact, false));
    assert_eq!(n.mtime, 3_700_000_000 - 2_082_844_800);
    assert_eq!(recovered(&mut v, &n), body(9000, 1));
    assert!(find(&scan.items, "Documents").is_dir);
    find(&scan.items, "top.bin");
}

#[test]
fn many_records_over_several_leaves_are_all_read() {
    let mut im = HfsImage::new();
    let d = im.add_folder(2, "d");
    for i in 0..25 {
        im.add_file(d, &format!("file-{i:02}.txt"), &body(10 + i, i as u8));
    }
    let mut v = Hfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    assert_eq!(scan.items.iter().filter(|f| f.path.starts_with("d/file-")).count(), 25);
}

#[test]
fn names_keep_non_ascii_characters() {
    let mut im = HfsImage::new();
    im.add_file(2, "Zażółć gęślą jaźń 日本語.txt", b"x");
    let mut v = Hfs::open(MemSource(im.finish())).unwrap();
    find(&v.scan().unwrap().items, "Zażółć gęślą jaźń 日本語.txt");
}

#[test]
fn a_fragmented_file_is_joined_from_the_overflow_file() {
    let mut im = HfsImage::new();
    let data = body(12 * 4096, 7); // twelve pieces: eight in the record, four in the overflow file
    im.add_fragmented(2, "big.bin", &data);
    let mut v = Hfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "big.bin").clone();
    assert_eq!(f.rating, Rating::Intact);
    assert_eq!(recovered(&mut v, &f), data);
}

#[test]
fn a_plain_scan_does_not_list_deleted_files() {
    let mut im = HfsImage::new();
    im.add_file(2, "keep.txt", &body(10, 1));
    let g = im.add_file(2, "gone.txt", &body(5000, 2));
    im.delete(g);
    let mut v = Hfs::open(MemSource(im.finish())).unwrap();
    assert!(v.scan().unwrap().items.iter().all(|f| f.name != "gone.txt"));
}

#[test]
fn a_deleted_last_record_is_found_in_the_leaf_s_free_space() {
    let mut im = HfsImage::new();
    im.add_file(2, "keep.txt", &body(10, 1));
    let g = im.add_file(2, "gone.txt", &body(5000, 2)); // the last record of its leaf
    im.delete(g);
    let mut v = Hfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    let f = find(&scan.items, "gone.txt").clone();
    assert!(f.deleted);
    assert_eq!(f.rating, Rating::Likely);
    assert_eq!(f.size, 5000);
    assert_eq!(recovered(&mut v, &f), body(5000, 2));
}

#[test]
fn a_live_file_is_not_listed_again_from_a_stale_copy() {
    let mut im = HfsImage::new();
    let a = im.add_file(2, "a.txt", &body(10, 1));
    im.add_file(2, "b.txt", &body(10, 2));
    im.delete(a); // the records after it move down; b.txt's bytes now also lie in the free space
    let mut v = Hfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    assert_eq!(scan.items.iter().filter(|f| f.name == "b.txt").count(), 1);
    assert!(!find(&scan.items, "b.txt").deleted);
}

#[test]
fn a_leaf_the_tree_gave_up_still_gives_its_records() {
    let mut im = HfsImage::new();
    let d = im.add_folder(2, "d");
    let ids: Vec<u32> = (0..12).map(|i| im.add_file(d, &format!("f{i:02}.dat"), &body(100, i as u8))).collect();
    let mut probe = HfsImage::new();
    let _ = &mut probe;
    // abandon the second leaf (the first holds the volume and folder records and some files)
    im.abandon_leaf(2);
    let img = im.finish();
    let mut v = Hfs::open(MemSource(img)).unwrap();
    let plain = v.scan().unwrap();
    let missing: Vec<&u32> = ids.iter().filter(|&&i| !plain.items.iter().any(|f| f.id == i as u64)).collect();
    assert!(!missing.is_empty(), "abandoning a leaf must hide files from the plain scan");
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    for id in missing {
        let f = deep.items.iter().find(|f| f.id == *id as u64).expect("found in the abandoned leaf");
        assert!(f.deleted);
    }
}

#[test]
fn blocks_in_use_again_lower_the_rating() {
    let mut im = HfsImage::new();
    im.add_file(2, "keep.txt", &body(10, 1));
    let g = im.add_file(2, "gone.txt", &body(5000, 2));
    im.delete(g);
    let mut img = im.finish();
    // the allocation bitmap says the deleted file's blocks (16.. after keep.txt at 16) are used: they always are in this
    // builder, which marks everything allocated; clear them to model a freed file, then set one again
    let first = 17usize; // keep.txt = block 16, gone.txt = blocks 17 and 18
    for b in [17usize, 18] {
        img[4096 + b / 8] &= !(0x80 >> (b % 8));
    }
    let mut free = Hfs::open(MemSource(img.clone())).unwrap();
    assert_eq!(find(&free.scan_deep(&mut |_, _| true).unwrap().items, "gone.txt").rating, Rating::Likely);
    img[4096 + first / 8] |= 0x80 >> (first % 8);
    let mut one = Hfs::open(MemSource(img.clone())).unwrap();
    assert_eq!(find(&one.scan_deep(&mut |_, _| true).unwrap().items, "gone.txt").rating, Rating::Partly);
    img[4096 + 18 / 8] |= 0x80 >> (18 % 8);
    let mut both = Hfs::open(MemSource(img)).unwrap();
    assert_eq!(find(&both.scan_deep(&mut |_, _| true).unwrap().items, "gone.txt").rating, Rating::Overwritten);
}

#[test]
fn a_folder_whose_record_is_gone_puts_its_files_under_orphan() {
    let mut im = HfsImage::new();
    let d = im.add_folder(2, "lost");
    im.add_file(d, "x.txt", b"x");
    im.delete(d);
    let mut v = Hfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    find(&scan.items, &format!("$Orphan/dir-{d}/x.txt"));
}

#[test]
fn garbage_and_damage_never_panic() {
    let mut im = HfsImage::new();
    let d = im.add_folder(2, "d");
    let a = im.add_file(d, "a", &body(5000, 1));
    im.add_fragmented(d, "f", &body(10 * 4096, 2));
    im.delete(a);
    let img = im.finish();
    for at in (1024..1024 + 0x160).chain((8192..8192 + 1024).step_by(3)).chain((20480..20480 + 600).step_by(5)) {
        let mut b = img.clone();
        b[at] ^= 0xFF;
        if let Ok(mut v) = Hfs::open(MemSource(b)) {
            let _ = v.scan_deep(&mut |_, _| true);
        }
    }
    let mut bad = img.clone();
    bad[1024] = 0;
    assert!(Hfs::open(MemSource(bad)).is_err());
}

#[test]
fn it_opens_through_the_common_door_and_the_source_is_untouched() {
    use totality_recover::volume::Volume;
    let mut im = HfsImage::new();
    im.add_file(2, "a", b"hello");
    let img = im.finish();
    let mut v = Volume::open(|| Ok(MemSource(img.clone()))).unwrap();
    assert_eq!(v.kind(), "HFS+");
    v.scan(true, &mut |_, _| true).unwrap();
    use totality_recover::source::Source;
    let mut again = vec![0u8; img.len()];
    match &mut v {
        Volume::Hfs(h) => h.source().read_at(0, &mut again).unwrap(),
        _ => unreachable!(),
    }
    assert_eq!(again, img);
}
