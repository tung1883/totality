//! ext2/ext4 scans on small images built in memory (see `testkit`).
use totality_recover::ext::Ext;
use totality_recover::source::MemSource;
use totality_recover::testkit::ExtImage;
use totality_recover::{Data, Found, Rating};

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(11).wrapping_add(seed)).collect()
}

fn find<'a>(items: &'a [Found], path: &str) -> &'a Found {
    items.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} not found among {:?}", items.iter().map(|f| &f.path).collect::<Vec<_>>()))
}

fn recovered(v: &mut Ext<MemSource>, f: &Found) -> Vec<u8> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!("totality-ext-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let _ = std::fs::remove_file(&p);
    let r = v.recover(f, &p).unwrap();
    assert_eq!(r.missing, 0);
    let b = std::fs::read(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    b
}

#[test]
fn a_live_tree_is_listed_and_copied() {
    let mut im = ExtImage::new(true);
    let d = im.add_dir(2, "docs");
    im.add_file(d, "a.txt", &body(10_000, 1));
    im.add_file(2, "top.bin", &body(100, 2));
    let mut v = Ext::open(MemSource(im.finish())).unwrap();
    assert_eq!(v.kind(), "ext4");
    let scan = v.scan().unwrap();
    let a = find(&scan.items, "docs/a.txt").clone();
    assert!(!a.deleted);
    assert_eq!((a.size, a.rating), (10_000, Rating::Intact));
    assert_eq!(recovered(&mut v, &a), body(10_000, 1));
    assert_eq!(find(&scan.items, "top.bin").size, 100);
    assert!(find(&scan.items, "docs").is_dir);
}

#[test]
fn a_deleted_ext4_file_is_found_by_its_name_and_its_leftover_extent() {
    let mut im = ExtImage::new(true);
    let d = im.add_dir(2, "photos");
    im.add_file(d, "keep.jpg", &body(5000, 1));
    let g = im.add_file(d, "gone.jpg", &body(9000, 7));
    im.delete(d, g);
    let mut v = Ext::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "photos/gone.jpg").clone();
    assert!(f.deleted);
    assert_eq!(f.rating, Rating::Likely, "leftovers are never better than likely");
    assert_eq!(f.size, 3 * 4096, "the size was zeroed: the whole blocks count");
    let got = recovered(&mut v, &f);
    assert_eq!(&got[..9000], &body(9000, 7)[..]);
}

#[test]
fn a_deleted_ext2_file_keeps_its_size_and_blocks() {
    let mut im = ExtImage::new(false);
    let g = im.add_file(2, "old.txt", &body(7000, 3));
    im.delete(2, g);
    let mut v = Ext::open(MemSource(im.finish())).unwrap();
    assert_eq!(v.kind(), "ext3"); // it has a journal
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "old.txt").clone();
    assert!(f.deleted);
    assert_eq!(f.size, 7000);
    assert_eq!(recovered(&mut v, &f), body(7000, 3));
}

#[test]
fn blocks_reused_by_another_file_lower_the_rating() {
    let mut im = ExtImage::new(false);
    let g = im.add_file(2, "old.txt", &body(7000, 3));
    im.add_file(2, "new.txt", &body(100, 9));
    im.delete(2, g);
    let mut img = im.finish();
    // mark the deleted file's first block as used again, as a new file would have
    let first = u32::from_le_bytes(img[ExtImage::inode_offset(11) + 0x28..][..4].try_into().unwrap()) as usize;
    img[2 * 4096 + first / 8] |= 1 << (first % 8);
    let mut v = Ext::open(MemSource(img)).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "old.txt");
    assert_eq!(f.rating, Rating::Partly, "{}", f.note);
}

#[test]
fn the_journal_gives_back_the_inode_a_delete_destroyed() {
    let mut im = ExtImage::new(true);
    let d = im.add_dir(2, "work");
    let g = im.add_file(d, "report.odt", &body(9000, 5));
    im.log_inode_table(); // the file system logs the table before the delete changes it
    im.delete(d, g);
    let img = im.finish();
    let mut v = Ext::open(MemSource(img.clone())).unwrap();
    let plain = v.scan().unwrap();
    assert_eq!(find(&plain.items, "work/report.odt").size, 3 * 4096, "without the journal the size is lost");
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    let f = find(&deep.items, "work/report.odt").clone();
    assert_eq!(f.size, 9000, "the journal's copy still has the real size");
    assert_eq!(f.rating, Rating::Likely);
    assert!(f.note.contains("journal"));
    assert_eq!(recovered(&mut v, &f), body(9000, 5));
}

#[test]
fn the_newest_journal_copy_with_the_file_alive_wins() {
    let mut im = ExtImage::new(true);
    let g = im.add_file(2, "log.txt", &body(5000, 1));
    im.log_inode_table();
    im.delete(2, g);
    im.log_inode_table(); // this copy already shows the deleted state; it must not be used
    let mut v = Ext::open(MemSource(im.finish())).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert_eq!(find(&deep.items, "log.txt").size, 5000);
}

#[test]
fn a_file_with_no_name_goes_under_lost() {
    let mut im = ExtImage::new(true);
    let n = im.add_file(2, "x.txt", &body(100, 1));
    let mut img = im.finish();
    // erase the root folder's block: the inode stays, its name is gone
    let root_block = 48usize;
    img[root_block * 4096..(root_block + 1) * 4096].fill(0);
    let _ = n;
    let mut v = Ext::open(MemSource(img)).unwrap();
    let scan = v.scan().unwrap();
    assert_eq!(find(&scan.items, "$Lost/inode-11").size, 100);
}

#[test]
fn a_deleted_files_data_is_not_called_intact() {
    let mut im = ExtImage::new(true);
    let g = im.add_file(2, "a.bin", &body(100, 1));
    im.delete(2, g);
    let mut v = Ext::open(MemSource(im.finish())).unwrap();
    let scan = v.scan().unwrap();
    assert_ne!(find(&scan.items, "a.bin").rating, Rating::Intact);
}

#[test]
fn a_damaged_superblock_is_refused_and_garbage_does_not_panic() {
    let img = ExtImage::new(true).finish();
    let mut bad = img.clone();
    bad[1024 + 0x38] = 0;
    assert!(Ext::open(MemSource(bad)).is_err());
    for at in (1024..1024 + 256).step_by(3) {
        let mut b = img.clone();
        b[at] ^= 0xFF;
        if let Ok(mut v) = Ext::open(MemSource(b)) {
            let _ = v.scan_deep(&mut |_, _| true);
        }
    }
    for at in (ExtImage::inode_offset(2)..ExtImage::inode_offset(2) + 256).step_by(5) {
        let mut b = img.clone();
        b[at] ^= 0xFF;
        if let Ok(mut v) = Ext::open(MemSource(b)) {
            let _ = v.scan_deep(&mut |_, _| true);
        }
    }
}

#[test]
fn an_ext_volume_opens_through_the_common_door() {
    use totality_recover::volume::Volume;
    let mut im = ExtImage::new(true);
    im.add_file(2, "a.txt", b"hello");
    let img = im.finish();
    let v = Volume::open(|| Ok(MemSource(img.clone()))).unwrap();
    assert_eq!(v.kind(), "ext4");
}

#[test]
fn nothing_is_written_to_the_source() {
    let mut im = ExtImage::new(true);
    let g = im.add_file(2, "a.bin", &body(100, 1));
    im.log_inode_table();
    im.delete(2, g);
    let img = im.finish();
    let mut v = Ext::open(MemSource(img.clone())).unwrap();
    v.scan_deep(&mut |_, _| true).unwrap();
    use totality_recover::source::Source;
    let mut again = vec![0u8; img.len()];
    v.source().read_at(0, &mut again).unwrap();
    assert_eq!(again, img);
    let _ = Data::None;
}

// ---- finding volumes on a disk without a partition table ----

fn in_a_disk(image: &[u8], at: usize, total: usize) -> Vec<u8> {
    let mut d = vec![0u8; total];
    d[at..at + image.len()].copy_from_slice(image);
    d
}

#[test]
fn ext_hfs_and_btrfs_volumes_are_found_by_their_own_structures() {
    use totality_recover::source::find_volumes;
    use totality_recover::testkit::{BtrfsImage, HfsImage};
    const MIB: usize = 1 << 20;
    let mut e = ExtImage::new(true);
    e.add_file(2, "a", b"x");
    let ext = e.finish();
    let mut h = HfsImage::new();
    h.add_file(2, "a", b"x");
    let hfs = h.finish();
    let mut b = BtrfsImage::new();
    b.add_file(256, "a", b"x");
    b.commit();
    let btrfs = b.finish();
    for (name, image) in [("ext", ext), ("hfs", hfs), ("btrfs", btrfs)] {
        let mut disk = MemSource(in_a_disk(&image, 2 * MIB, 2 * MIB + image.len() + MIB));
        let found = find_volumes(&mut disk, false);
        assert_eq!(found.len(), 1, "{name}: {found:?}");
        assert_eq!((found[0].offset, found[0].len), (2 * MIB as u64, image.len() as u64), "{name}");
    }
}

#[test]
fn an_empty_disk_and_random_bytes_have_no_volumes() {
    use totality_recover::source::find_volumes;
    assert!(find_volumes(&mut MemSource(vec![0u8; 8 << 20]), false).is_empty());
    let noise: Vec<u8> = (0..(8u32 << 20)).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    assert!(find_volumes(&mut MemSource(noise), true).is_empty());
}
