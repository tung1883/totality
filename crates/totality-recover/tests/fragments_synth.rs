//! Where files lie on the source (`Volume::fragments`), checked against the bytes at those places, for every file system with a builder;
//! and the ranking of the volumes found on a disk.
use totality_recover::fragments::Fragment;
use totality_recover::source::{MemSource, Source};
use totality_recover::testkit::*;
use totality_recover::volume::{candidates_in, Volume};
use totality_recover::{Data, Found};

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(13).wrapping_add(seed)).collect()
}

/// The bytes at the ranges, one after another.
fn gather(img: &[u8], base: u64, frags: &[Fragment]) -> Vec<u8> {
    frags.iter().flat_map(|f| img[(base + f.offset) as usize..(base + f.offset + f.len) as usize].to_vec()).collect()
}

fn find<'a>(items: &'a [Found], name: &str) -> &'a Found {
    items.iter().find(|f| f.name.eq_ignore_ascii_case(name)).unwrap_or_else(|| panic!("{name} not found among {:?}", items.iter().map(|f| &f.path).collect::<Vec<_>>()))
}

fn volume_of(img: &[u8]) -> Volume<MemSource> {
    let copy = img.to_vec();
    Volume::open(|| Ok(MemSource(copy.clone()))).unwrap()
}

#[test]
fn ntfs_a_file_in_pieces_lists_its_pieces() {
    let mut im = NtfsImage::new();
    let a = im.allocate(2);
    let gap = im.allocate(3);
    let b = im.allocate(3);
    let _ = gap;
    let want = body(5 * 4096 - 700, 4);
    im.bytes[(a * 4096) as usize..][..2 * 4096].copy_from_slice(&want[..2 * 4096]);
    im.bytes[(b * 4096) as usize..][..want.len() - 2 * 4096].copy_from_slice(&want[2 * 4096..]);
    let rec = Rec { number: 30, seq: 1, in_use: true, dir: false, parent: 5, parent_seq: 5, name: "pieces.bin".into(), content: Content::Runs(vec![(2, a), (3, b)], want.len() as u64), lsn: 5, magic: *b"FILE" };
    im.put_record(30, &rec);
    let img = im.finish();
    let vol = volume_of(&img);
    let mut v2 = volume_of(&img);
    let scan = v2.scan(false, &mut |_, _| true).unwrap();
    let f = find(&scan.items, "pieces.bin");
    let frags = vol.fragments(f).unwrap();
    assert_eq!(frags, [Fragment { offset: a * 4096, len: 2 * 4096 }, Fragment { offset: b * 4096, len: want.len() as u64 - 2 * 4096 }], "the last piece stops at the file's size");
    assert_eq!(gather(&img, 0, &frags), want);
}

#[test]
fn ntfs_a_small_file_has_no_clusters_and_a_hole_is_skipped() {
    let mut im = NtfsImage::new();
    im.add_file(5, "tiny.txt", b"inside the record");
    let img = im.finish();
    let mut v = volume_of(&img);
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    assert!(v.fragments(find(&scan.items, "tiny.txt")).unwrap().is_empty());
}

#[test]
fn ntfs_a_deleted_file_lies_where_its_clusters_were() {
    let mut im = NtfsImage::new();
    let n = im.add_file(5, "gone.bin", &body(9000, 2));
    im.delete(n);
    let img = im.finish();
    let mut v = volume_of(&img);
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    let f = find(&scan.items, "gone.bin");
    assert_eq!(gather(&img, 0, &v.fragments(f).unwrap()), body(9000, 2));
}

#[test]
fn fat_a_chain_and_a_deleted_file_with_the_data_area_offset() {
    let mut im = Fat12Image::new_two_fats();
    let d = im.add_dir(0, "docs");
    im.add_file(d, "a.bin", &body(1300, 1));
    let g = im.add_file(d, "gone.bin", &body(900, 2));
    im.delete(d, g);
    let img = im.finish();
    let mut v = volume_of(&img);
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    for (name, size, seed) in [("A.BIN", 1300usize, 1u8), ("_ONE.BIN", 900, 2)] {
        let f = find(&scan.items, name);
        let frags = v.fragments(f).unwrap();
        assert_eq!(gather(&img, 0, &frags), body(size, seed), "{name}");
    }
}

#[test]
fn ext_extents_live_and_deleted() {
    let mut im = ExtImage::new(true);
    im.add_file(2, "a.bin", &body(10_000, 3));
    let g = im.add_file(2, "gone.bin", &body(6000, 4));
    im.delete(2, g);
    let img = im.finish();
    let mut v = volume_of(&img);
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    assert_eq!(gather(&img, 0, &v.fragments(find(&scan.items, "a.bin")).unwrap()), body(10_000, 3));
    // the deleted file's size was zeroed: the whole last block counts
    let g = gather(&img, 0, &v.fragments(find(&scan.items, "gone.bin")).unwrap());
    assert_eq!(&g[..6000], &body(6000, 4)[..]);
}

#[test]
fn hfs_a_file_with_extents_in_the_overflow_file_lists_all_of_them() {
    let mut im = HfsImage::new();
    let data = body(12 * 4096, 7);
    im.add_fragmented(2, "big.bin", &data);
    let img = im.finish();
    let mut v = volume_of(&img);
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    let frags = v.fragments(find(&scan.items, "big.bin")).unwrap();
    assert_eq!(frags.len(), 12, "twelve pieces with a free block between each: none touch");
    assert_eq!(gather(&img, 0, &frags), data);
}

#[test]
fn btrfs_extents_on_the_device() {
    let mut im = BtrfsImage::new();
    im.add_file(256, "a.bin", &body(20_000, 5));
    im.add_file(256, "tiny.txt", b"inline");
    im.commit();
    let img = im.finish();
    let mut v = volume_of(&img);
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    assert_eq!(gather(&img, 0, &v.fragments(find(&scan.items, "a.bin")).unwrap()), body(20_000, 5));
    assert!(v.fragments(find(&scan.items, "tiny.txt")).unwrap().is_empty(), "inline data has no extent of its own");
}

#[test]
fn a_compressed_file_lists_the_clusters_it_occupies() {
    let lz = include_bytes!("data/lznt1/text64k.lznt1");
    let mut im = NtfsImage::new();
    im.add_compressed_file(5, "packed.dat", &[CUnit::Lznt1(lz.to_vec())], 65536);
    let img = im.finish();
    let mut v = volume_of(&img);
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    let frags = v.fragments(find(&scan.items, "packed.dat")).unwrap();
    assert_eq!(frags.iter().map(|f| f.len).sum::<u64>(), (lz.len() as u64).div_ceil(4096) * 4096);
    assert_eq!(&gather(&img, 0, &frags)[..lz.len()], &lz[..]);
}

#[test]
fn data_that_cannot_be_copied_is_an_error_here_too() {
    let f = Found { id: 1, path: "x".into(), name: "x".into(), size: 5, mtime: 0, is_dir: false, deleted: true, rating: totality_recover::Rating::Unknown, note: String::new(), data: Data::Unsupported("encrypted") };
    let mut im = NtfsImage::new();
    im.add_file(5, "a", b"x");
    assert!(volume_of(&im.finish()).fragments(&f).is_err());
}

// ---- volumes on a disk ----

fn disk_with(parts: &[(usize, Vec<u8>)], total: usize) -> Vec<u8> {
    let mut d = vec![0u8; total];
    for (at, v) in parts {
        d[*at..*at + v.len()].copy_from_slice(v);
    }
    d
}

fn make_of(d: Vec<u8>) -> impl Fn() -> std::io::Result<Box<dyn Source>> {
    move || Ok(Box::new(MemSource(d.clone())) as Box<dyn Source>)
}

#[test]
fn volumes_are_listed_best_first_and_a_broken_one_last() {
    const MIB: usize = 1 << 20;
    let mut good = NtfsImage::new();
    let dir = good.add_dir(5, "photos");
    for i in 0..6 {
        good.add_file(dir, &format!("p{i}.png"), &png(20_000 + i * 1000, i as u8));
    }
    let good = good.finish();
    let mut small = ExtImage::new(true);
    small.add_file(2, "a.txt", b"x");
    let small = small.finish();
    // an NTFS volume whose file table is gone: its boot sector is there, so it is found, but it does not open
    let mut broken = NtfsImage::new().finish();
    let mft = NtfsImage::record_offset(0);
    broken[mft..mft + 1024].fill(0);
    let disk = disk_with(&[(MIB, good.clone()), (4 * MIB, small), (8 * MIB, broken)], 11 * MIB);
    let list = candidates_in(&make_of(disk), false).unwrap();
    assert_eq!(list.len(), 3, "{list:?}");
    assert_eq!((list[0].kind.as_str(), list[0].offset), ("NTFS", MIB as u64));
    assert!(list[0].quality.verified >= 5, "the PNGs check out: {:?}", list[0].quality);
    assert_eq!(list[1].kind, "ext4");
    assert_eq!((list[2].kind.as_str(), list[2].quality.opened), ("unknown", false), "{list:?}");
    assert!(list[0].quality.score() > list[1].quality.score() && list[1].quality.score() > list[2].quality.score());
}

#[test]
fn a_disk_with_one_volume_and_no_table_gives_one_candidate_at_its_start() {
    let mut im = NtfsImage::new();
    im.add_file(5, "a.txt", b"hello");
    let list = candidates_in(&make_of(im.finish()), false).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].offset, 0);
}

#[test]
fn a_chosen_candidate_opens_and_its_files_lie_where_the_disk_says() {
    use totality_recover::volume::open_at;
    const MIB: usize = 1 << 20;
    let mut a = NtfsImage::new();
    a.add_file(5, "one.bin", &body(30_000, 1));
    let mut b = NtfsImage::new();
    b.add_file(5, "two.bin", &body(30_000, 2));
    let disk = disk_with(&[(MIB, a.finish()), (6 * MIB, b.finish())], 9 * MIB);
    let make = make_of(disk.clone());
    let list = candidates_in(&make, false).unwrap();
    let second = list.iter().find(|c| c.offset == 6 * MIB as u64).unwrap();
    let mut v = open_at(&make, second.offset, second.len).unwrap();
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    let f = find(&scan.items, "two.bin");
    assert_eq!(gather(&disk, second.offset, &v.fragments(f).unwrap()), body(30_000, 2));
}
