//! btrfs scans on small images built in memory (see `testkit`).
use totality_recover::btrfs::Btrfs;
use totality_recover::source::MemSource;
use totality_recover::testkit::BtrfsImage;
use totality_recover::{Data, Found, Rating};

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(9).wrapping_add(seed)).collect()
}

fn find<'a>(items: &'a [Found], path: &str) -> &'a Found {
    items.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} not found among {:?}", items.iter().map(|f| &f.path).collect::<Vec<_>>()))
}

fn recovered(v: &mut Btrfs<MemSource>, f: &Found) -> Vec<u8> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!("totality-btrfs-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let r = v.recover(f, &p).unwrap();
    assert_eq!(r.missing, 0);
    let b = std::fs::read(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    b
}

#[test]
fn a_live_tree_is_listed_and_copied() {
    let mut im = BtrfsImage::new();
    let d = im.add_dir(256, "docs");
    im.add_file(d, "big.bin", &body(20_000, 1));
    im.add_file(d, "small.txt", b"inline contents");
    im.add_file(256, "top.bin", &body(5000, 2));
    im.commit();
    let mut v = Btrfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    let big = find(&scan.items, "docs/big.bin").clone();
    assert_eq!((big.size, big.rating, big.deleted), (20_000, Rating::Intact, false));
    assert_eq!(recovered(&mut v, &big), body(20_000, 1));
    let small = find(&scan.items, "docs/small.txt").clone();
    assert!(matches!(small.data, Data::Resident(_)));
    assert_eq!(recovered(&mut v, &small), b"inline contents");
    assert!(find(&scan.items, "docs").is_dir);
    assert_eq!(find(&scan.items, "top.bin").mtime, 1_577_836_800);
}

#[test]
fn a_plain_scan_does_not_see_a_deleted_file() {
    let mut im = BtrfsImage::new();
    im.add_file(256, "keep.bin", &body(5000, 1));
    let g = im.add_file(256, "gone.bin", &body(9000, 2));
    im.commit();
    im.delete(g);
    im.commit();
    let mut v = Btrfs::open(MemSource(im.finish())).unwrap();
    assert!(v.scan().unwrap().items.iter().all(|f| f.name != "gone.bin"));
}

#[test]
fn the_deep_scan_finds_a_deleted_file_in_an_older_copy_of_the_tree() {
    let mut im = BtrfsImage::new();
    let d = im.add_dir(256, "photos");
    im.add_file(d, "keep.bin", &body(5000, 1));
    let g = im.add_file(d, "gone.bin", &body(9000, 2));
    im.commit();
    im.delete(g);
    im.commit();
    let mut v = Btrfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    let f = find(&scan.items, "photos/gone.bin").clone();
    assert!(f.deleted);
    assert_eq!((f.size, f.rating), (9000, Rating::Likely));
    assert_eq!(recovered(&mut v, &f), body(9000, 2));
    assert!(!find(&scan.items, "photos/keep.bin").deleted);
    assert_eq!(scan.items.iter().filter(|x| x.name == "keep.bin").count(), 1, "a live file is not listed again from the old copy");
}

#[test]
fn a_deleted_file_whose_extent_is_in_use_again_is_rated_down() {
    let mut im = BtrfsImage::new();
    let g = im.add_file(256, "gone.bin", &body(9000, 2));
    im.commit();
    im.delete(g);
    im.commit();
    let mut v = Btrfs::open(MemSource(im.finish())).unwrap();
    assert_eq!(find(&v.scan_deep(&mut |_, _| true).unwrap().items, "gone.bin").rating, Rating::Likely, "its space is free");
    // the same story, but another file now lives where the deleted one's data was
    let mut im = BtrfsImage::new();
    let g = im.add_file(256, "gone.bin", &body(9000, 2));
    im.commit();
    im.delete(g);
    im.add_file_over(g, 256, "new.bin", &body(9000, 7));
    im.commit();
    let mut v = Btrfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    let f = find(&scan.items, "gone.bin");
    assert_eq!(f.rating, Rating::Overwritten, "{}", f.note);
    assert_eq!(find(&scan.items, "new.bin").rating, Rating::Intact);
}

#[test]
fn a_name_that_cannot_be_traced_is_put_under_orphan_or_lost() {
    let mut im = BtrfsImage::new();
    im.add_file(999, "stray.bin", &body(100, 1)); // its folder does not exist
    im.commit();
    let mut v = Btrfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    find(&scan.items, "$Orphan/dir-999/stray.bin");
}

#[test]
fn compressed_data_is_reported_not_guessed() {
    let mut im = BtrfsImage::new();
    im.add_compressed_file(256, "z.bin", &body(9000, 1));
    im.commit();
    let mut v = Btrfs::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "z.bin");
    assert!(matches!(f.data, Data::Unsupported(_)));
    assert_eq!(f.rating, Rating::Unknown);
}

#[test]
fn a_block_that_claims_another_address_is_not_a_node() {
    // copy a valid old leaf to a different place: its header says where it was, so the deep scan must refuse the copy
    let mut im = BtrfsImage::new();
    let g = im.add_file(256, "gone.bin", &body(9000, 2));
    im.commit();
    im.delete(g);
    im.commit();
    let mut img = im.finish();
    // the first file-tree leaf is the third node of the chunk's tree area
    let old = (0x10_0000 + 2 * 16384 + 16384 * 0) as usize; // first commit's file tree leaf
    let copy = img[old..old + 16384].to_vec();
    img[0x40_0000..0x40_0000 + 16384].copy_from_slice(&copy);
    // make the real old leaf unreadable to prove the copy alone does not bring the file back
    img[old..old + 16384].fill(0);
    let mut v = Btrfs::open(MemSource(img)).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(scan.items.iter().all(|f| f.name != "gone.bin"));
}

#[test]
fn deep_scans_report_progress_and_can_be_cancelled() {
    let mut im = BtrfsImage::new();
    im.add_file(256, "a", b"x");
    im.commit();
    let img = im.finish();
    let mut v = Btrfs::open(MemSource(img.clone())).unwrap();
    let mut last = (0, 0);
    v.scan_deep(&mut |d, t| {
        last = (d, t);
        true
    })
    .unwrap();
    assert!(last.1 > 0 && last.0 == last.1);
    let mut v = Btrfs::open(MemSource(img)).unwrap();
    assert_eq!(v.scan_deep(&mut |_, _| false).unwrap_err().kind(), std::io::ErrorKind::Interrupted);
}

#[test]
fn several_devices_are_refused_with_a_clear_message() {
    let mut im = BtrfsImage::new();
    im.add_file(256, "a", b"x");
    im.commit();
    let mut img = im.finish();
    img[0x10000 + 0x88] = 2;
    let mut v = Btrfs::open(MemSource(img)).unwrap();
    let e = v.scan().unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
}

#[test]
fn garbage_and_damage_never_panic() {
    let mut im = BtrfsImage::new();
    let d = im.add_dir(256, "d");
    let a = im.add_file(d, "a", &body(5000, 1));
    im.add_file(d, "b", b"small");
    im.commit();
    im.delete(a);
    im.commit();
    let img = im.finish();
    let spots: Vec<usize> = (0x10000..0x10000 + 0x400).step_by(7).chain((0x10_0000..0x10_0000 + 6 * 16384).step_by(97)).collect();
    for at in spots {
        let mut b = img.clone();
        b[at] ^= 0xFF;
        if let Ok(mut v) = Btrfs::open(MemSource(b)) {
            let _ = v.scan_deep(&mut |_, _| true);
        }
    }
    let mut bad = img.clone();
    bad[0x10040] = 0;
    assert!(Btrfs::open(MemSource(bad)).is_err());
}

#[test]
fn it_opens_through_the_common_door() {
    use totality_recover::volume::Volume;
    let mut im = BtrfsImage::new();
    im.add_file(256, "a", b"hello");
    im.commit();
    let img = im.finish();
    let mut v = Volume::open(|| Ok(MemSource(img.clone()))).unwrap();
    assert_eq!(v.kind(), "btrfs");
    assert!(v.scan(true, &mut |_, _| true).unwrap().items.iter().any(|f| f.name == "a"));
    assert!(v.usage().is_ok());
}
