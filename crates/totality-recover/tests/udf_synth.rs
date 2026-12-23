//! UDF on small volumes built in memory (see `testkit::UdfImage`): live trees, deletions as different programs leave them, reused space,
//! entries no folder lists, and damage.
use totality_recover::source::MemSource;
use totality_recover::testkit::UdfImage;
use totality_recover::udf::Udf;
use totality_recover::{Data, Found, Rating};

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed)).collect()
}

fn find<'a>(items: &'a [Found], path: &str) -> &'a Found {
    items.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} not found among {:?}", items.iter().map(|f| &f.path).collect::<Vec<_>>()))
}

fn recovered(v: &mut Udf<MemSource>, f: &Found) -> Vec<u8> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!("totality-udf-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let r = v.recover(f, &p).unwrap();
    assert_eq!(r.missing, 0);
    let b = std::fs::read(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    b
}

#[test]
fn a_live_tree_is_listed_and_copied() {
    let mut im = UdfImage::new();
    let d = im.add_dir(1, "docs");
    im.add_file(d, "big.bin", &body(5000, 1));
    im.add_file(d, "tiny.txt", b"inside the entry");
    im.add_file(1, "top.bin", &body(2048, 2));
    let mut v = Udf::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    let big = find(&scan.items, "docs/big.bin").clone();
    assert_eq!((big.size, big.rating, big.deleted), (5000, Rating::Intact, false));
    assert_eq!(big.mtime, 1_749_988_800);
    assert_eq!(recovered(&mut v, &big), body(5000, 1));
    let tiny = find(&scan.items, "docs/tiny.txt").clone();
    assert!(matches!(tiny.data, Data::Resident(_)));
    assert_eq!(recovered(&mut v, &tiny), b"inside the entry");
    assert!(find(&scan.items, "docs").is_dir);
    assert_eq!(recovered(&mut v, find(&scan.items, "top.bin")), body(2048, 2));
}

#[test]
fn a_deleted_file_whose_entry_is_kept_comes_back_with_its_data() {
    let mut im = UdfImage::new();
    im.add_file(1, "keep.bin", &body(3000, 1));
    im.add_file(1, "gone.bin", &body(7000, 2));
    im.delete(1, "gone.bin", false);
    let mut v = Udf::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "gone.bin").clone();
    assert!(f.deleted);
    assert_eq!(f.rating, Rating::Likely, "{}", f.note);
    assert_eq!(recovered(&mut v, &f), body(7000, 2));
    assert!(!find(&scan.items, "keep.bin").deleted);
}

#[test]
fn a_deleted_file_whose_pointer_was_zeroed_is_listed_by_name_only() {
    let mut im = UdfImage::new();
    let d = im.add_dir(1, "docs");
    im.add_file(d, "gone.bin", &body(7000, 2));
    im.delete(d, "gone.bin", true);
    let mut v = Udf::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "docs/gone.bin");
    assert!(f.deleted);
    assert_eq!(f.rating, Rating::Unknown);
    assert!(matches!(f.data, Data::Unsupported(_)));
}

#[test]
fn blocks_used_again_lower_the_rating() {
    let mut im = UdfImage::new();
    let fe = im.add_file(1, "gone.bin", &body(3 * 2048, 2));
    let first = im.data_block(fe);
    im.delete(1, "gone.bin", false);
    let mut one = UdfImage::new();
    let fe1 = one.add_file(1, "gone.bin", &body(3 * 2048, 2));
    let f1 = one.data_block(fe1);
    one.delete(1, "gone.bin", false);
    one.reuse(f1 + 1, 1);
    let mut all = UdfImage::new();
    let fe2 = all.add_file(1, "gone.bin", &body(3 * 2048, 2));
    let f2 = all.data_block(fe2);
    all.delete(1, "gone.bin", false);
    all.reuse(f2, 3);
    let _ = first;
    for (img, want) in [(im.finish(), Rating::Likely), (one.finish(), Rating::Partly), (all.finish(), Rating::Overwritten)] {
        let scan = Udf::open(MemSource(img)).unwrap().scan().unwrap();
        assert_eq!(find(&scan.items, "gone.bin").rating, want);
    }
}

#[test]
fn a_deleted_folder_gives_its_files_as_deleted() {
    let mut im = UdfImage::new();
    let d = im.add_dir(1, "old");
    im.add_file(d, "inside.bin", &body(4000, 5));
    im.delete(1, "old", false);
    let mut v = Udf::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    assert!(find(&scan.items, "old").deleted);
    let f = find(&scan.items, "old/inside.bin").clone();
    assert!(f.deleted);
    assert_eq!(recovered(&mut v, &f), body(4000, 5));
}

#[test]
fn an_entry_no_folder_lists_is_found_by_the_deep_scan_only() {
    let mut im = UdfImage::new();
    im.add_file(1, "a.bin", &body(100, 1));
    im.add_orphan(&body(6000, 9));
    let mut v = Udf::open(MemSource(im.finish())).unwrap();
    assert!(v.scan().unwrap().items.iter().all(|f| !f.path.starts_with("$Lost")));
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    let f = deep.items.iter().find(|f| f.path.starts_with("$Lost/")).expect("the orphan").clone();
    assert_eq!(f.size, 6000);
    assert!(f.deleted);
    assert_eq!(recovered(&mut v, &f), body(6000, 9));
    assert_eq!(deep.items.iter().filter(|f| f.name == "a.bin").count(), 1, "a listed file is not listed again");
}

#[test]
fn a_deep_scan_can_be_cancelled() {
    let mut im = UdfImage::new();
    im.add_file(1, "a.bin", &body(100, 1));
    let mut v = Udf::open(MemSource(im.finish())).unwrap();
    assert_eq!(v.scan_deep(&mut |_, _| false).unwrap_err().kind(), std::io::ErrorKind::Interrupted);
}

#[test]
fn a_virtual_or_sparable_partition_is_refused_with_a_clear_message() {
    let mut im = UdfImage::new();
    im.add_file(1, "a.bin", &body(100, 1));
    let mut img = im.finish();
    img[33 * 2048 + 440] = 2; // the partition map is of type 2: virtual, sparable or metadata
    let e = Udf::open(MemSource(img.clone())).err().unwrap();
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
    assert!(e.to_string().contains("virtual"), "{e}");
    // and the common door passes the message on instead of saying that no volume was found
    let e = totality_recover::volume::Volume::open(|| Ok(MemSource(img.clone()))).err().unwrap();
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
}

#[test]
fn it_opens_through_the_common_door_and_lists_fragments() {
    use totality_recover::volume::Volume;
    let mut im = UdfImage::new();
    im.add_file(1, "a.bin", &body(5000, 3));
    let img = im.finish();
    let mut v = Volume::open(|| Ok(MemSource(img.clone()))).unwrap();
    assert_eq!(v.kind(), "UDF");
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    let f = find(&scan.items, "a.bin");
    let frags = v.fragments(f).unwrap();
    let bytes: Vec<u8> = frags.iter().flat_map(|fr| img[fr.offset as usize..(fr.offset + fr.len) as usize].to_vec()).collect();
    assert_eq!(bytes, body(5000, 3));
    assert!(v.usage().is_ok());
}

#[test]
fn garbage_and_damage_never_panic() {
    let mut im = UdfImage::new();
    let d = im.add_dir(1, "docs");
    im.add_file(d, "a.bin", &body(5000, 1));
    im.add_file(d, "b.txt", b"small");
    im.add_file(1, "gone.bin", &body(3000, 2));
    im.delete(1, "gone.bin", false);
    im.add_orphan(&body(2500, 3));
    let img = im.finish();
    // the anchor, the volume descriptors, the file set, the root and the folders, the bitmap
    let regions: Vec<(usize, usize)> = vec![(256 * 2048, 64), (32 * 2048, 600), (33 * 2048, 700), (288 * 2048, 600), ((288 + 1) * 2048, 400), ((288 + 3) * 2048, 80), ((288 + 4) * 2048, 300), ((288 + 5) * 2048, 400)];
    for (at, len) in regions {
        for i in (0..len).step_by(3) {
            let mut b = img.clone();
            b[at + i] ^= 0xFF;
            if let Ok(mut v) = Udf::open(MemSource(b)) {
                let _ = v.scan_deep(&mut |_, _| true);
            }
        }
    }
    assert!(Udf::open(MemSource(vec![0u8; 1 << 20])).is_err());
}
