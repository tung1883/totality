//! NTFS scans on small images built in memory (see `testkit`), so every expected result is known exactly.
use totality_recover::ntfs::Ntfs;
use totality_recover::testkit::*;
use totality_recover::{Data, Found, Rating};

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed)).collect()
}

fn find<'a>(items: &'a [Found], path: &str) -> &'a Found {
    items.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} not found among {:?}", items.iter().map(|f| &f.path).collect::<Vec<_>>()))
}

#[test]
fn a_plain_image_lists_live_and_deleted_files() {
    let mut im = NtfsImage::new();
    let dir = im.add_dir(5, "docs");
    im.add_file(dir, "keep.txt", b"hello");
    let gone = im.add_file(dir, "gone.bin", &body(10_000, 1));
    im.delete(gone);
    let mut v = Ntfs::open(im.source()).unwrap();
    let scan = v.scan().unwrap();
    assert!(!find(&scan.items, "docs/keep.txt").deleted);
    let g = find(&scan.items, "docs/gone.bin");
    assert!(g.deleted);
    assert_eq!(g.rating, Rating::Intact);
    assert_eq!(g.size, 10_000);
    assert!(matches!(g.data, Data::Runs(_)));
}

use std::time::Duration;
use totality_recover::source::{MemSource, Source};

/// The records of a quick-formatted volume: a new empty table, the old records still lying in the free space.
fn quick_formatted() -> (Vec<u8>, u64) {
    let mut old = NtfsImage::new();
    let dir = old.add_dir(5, "photos");
    old.add_file(dir, "a.jpg", &body(9000, 3));
    let b = old.add_file(dir, "b.jpg", &body(5000, 4));
    let old_bytes = old.finish();
    // the new volume: a fresh table elsewhere, and the old table's clusters now count as free
    let mut fresh = NtfsImage::new();
    let at = NtfsImage::record_offset(16);
    let n = 8 * RECORD;
    let mft_old = &old_bytes[NtfsImage::record_offset(0)..NtfsImage::record_offset(0) + 64 * RECORD];
    // plant the old records in free clusters of the new volume (cluster 300 on)
    let dest = (300 * CLUSTER) as usize;
    fresh.bytes[dest..dest + n].copy_from_slice(&mft_old[16 * RECORD..16 * RECORD + n]);
    let _ = at;
    (fresh.finish(), b)
}

#[test]
fn deep_scan_finds_records_the_table_no_longer_lists() {
    let (img, _) = quick_formatted();
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    assert!(v.scan().unwrap().items.iter().all(|f| f.name != "a.jpg"));
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    let a = find(&deep.items, "photos/a.jpg");
    assert!(a.deleted);
    assert_eq!(a.size, 9000);
    find(&deep.items, "photos/b.jpg");
}

#[test]
fn deep_scan_reports_progress_up_to_the_whole_volume() {
    let (img, _) = quick_formatted();
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let mut last = (0, 0);
    v.scan_deep(&mut |d, t| {
        last = (d, t);
        true
    })
    .unwrap();
    assert!(last.1 > 0 && last.0 == last.1, "the last report must say everything is done: {last:?}");
}

#[test]
fn deep_scan_can_be_cancelled() {
    let (img, _) = quick_formatted();
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let e = v.scan_deep(&mut |_, _| false).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
}

/// Image where the volume is larger than one scan piece, so ordering and resuming can be seen: the old records sit far apart.
fn big_with_strays(strays: &[(usize, u64)]) -> Vec<u8> {
    let mut old = NtfsImage::new();
    for (i, _) in strays.iter().enumerate() {
        old.add_file(5, &format!("f{i}.txt"), b"x");
    }
    let old_bytes = old.finish();
    let mut img = vec![0u8; 8 << 20];
    let small = NtfsImage::new().finish();
    img[..small.len()].copy_from_slice(&small);
    for (i, &(at, _)) in strays.iter().enumerate() {
        let r = &old_bytes[NtfsImage::record_offset(16 + i as u64)..][..RECORD];
        img[at..at + RECORD].copy_from_slice(r);
    }
    // the boot sector says the volume is as large as the image
    let clusters = (img.len() as u64) / CLUSTER;
    img[0x28..0x30].copy_from_slice(&(clusters * 8 - 1).to_le_bytes());
    img
}

#[test]
fn a_cancelled_deep_scan_resumes_and_gives_the_same_result() {
    let strays = [(1usize << 20, 0u64), (3 << 20, 0), (5 << 20, 0), (7 << 20, 0)];
    let img = big_with_strays(&strays);
    let ck = std::env::temp_dir().join(format!("totality-ntfs-deep-{}.ck", std::process::id()));
    let _ = std::fs::remove_file(&ck);

    let mut full = Ntfs::open(MemSource(img.clone())).unwrap();
    let want = full.scan_deep(&mut |_, _| true).unwrap();
    let names = |s: &totality_recover::Scan| {
        let mut v: Vec<String> = s.items.iter().filter(|f| f.name.starts_with('f')).map(|f| f.name.clone()).collect();
        v.sort();
        v
    };
    assert_eq!(names(&want).len(), 4);

    // stop after three pieces, then run again with the same checkpoint
    let mut first = Ntfs::open(MemSource(img.clone())).unwrap();
    first.set_checkpoint(&ck, Duration::from_secs(3600));
    let mut calls = 0;
    let e = first
        .scan_deep(&mut |_, _| {
            calls += 1;
            calls < 3
        })
        .unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
    assert!(ck.exists(), "stopping must save the checkpoint");

    let mut second = Ntfs::open(MemSource(img)).unwrap();
    second.set_checkpoint(&ck, Duration::from_secs(3600));
    let mut pieces_left = 0;
    let got = second
        .scan_deep(&mut |_, _| {
            pieces_left += 1;
            true
        })
        .unwrap();
    assert_eq!(names(&got), names(&want));
    assert_eq!(pieces_left, 8 - 3, "the resumed scan must not redo the pieces already done");
    assert!(!ck.exists(), "a finished scan removes its checkpoint");
}

#[test]
fn a_checkpoint_of_another_volume_is_ignored() {
    let img = big_with_strays(&[(1 << 20, 0)]);
    let ck = std::env::temp_dir().join(format!("totality-ntfs-deep-other-{}.ck", std::process::id()));
    std::fs::write(&ck, "TOTALITY-NTFSDEEP 1\nV\t999\t1024\nP\t4\t1\t5\t0\n").unwrap();
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    v.set_checkpoint(&ck, Duration::from_secs(3600));
    let mut pieces = 0;
    v.scan_deep(&mut |_, _| {
        pieces += 1;
        true
    })
    .unwrap();
    assert_eq!(pieces, 8);
    let _ = std::fs::remove_file(&ck);
}

#[test]
fn a_garbled_checkpoint_is_ignored() {
    let img = big_with_strays(&[(1 << 20, 0)]);
    let ck = std::env::temp_dir().join(format!("totality-ntfs-deep-garbled-{}.ck", std::process::id()));
    std::fs::write(&ck, "not a checkpoint\n\u{0}\u{1}").unwrap();
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    v.set_checkpoint(&ck, Duration::from_secs(3600));
    assert!(v.scan_deep(&mut |_, _| true).is_ok());
    let _ = std::fs::remove_file(&ck);
}

#[test]
fn the_scan_goes_around_unreadable_stretches() {
    let strays = [(1usize << 20, 0u64), (5 << 20, 0)];
    let img = big_with_strays(&strays);
    // the second half of the second stray record cannot be read; the first must still be found
    let failing = Failing { inner: MemSource(img.clone()), bad: vec![((5 << 20) + 512, 512)] };
    let mut v = Ntfs::open(failing).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(scan.items.iter().any(|f| f.name == "f0.txt"));
    assert!(scan.items.iter().all(|f| f.name != "f1.txt"), "that record sat in the unreadable sector");
    assert_eq!(scan.unreadable_bytes, 512, "exactly the bad sector, not the block around it");
}

#[test]
fn a_bad_sector_inside_a_record_does_not_hide_its_neighbours() {
    // two stray records back to back; the sector of the second is unreadable, the first is intact
    let img = big_with_strays(&[(2 << 20, 0), ((2 << 20) + 1024, 0)]);
    let failing = Failing { inner: MemSource(img), bad: vec![((2 << 20) + 1024, 512)] };
    let mut v = Ntfs::open(failing).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(scan.items.iter().any(|f| f.name == "f0.txt"));
}

#[test]
fn records_marked_baad_are_read() {
    let mut img = big_with_strays(&[(2 << 20, 0)]);
    img[2 << 20..(2 << 20) + 4].copy_from_slice(b"BAAD");
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    let f = scan.items.iter().find(|f| f.name == "f0.txt").expect("a BAAD record is still a record");
    assert_ne!(f.rating, Rating::Intact, "a record chkdsk marked damaged is never called intact");
    assert!(f.note.contains("damaged"));
}

#[test]
fn a_newer_stray_copy_wins() {
    let mut a = NtfsImage::new();
    a.add_file(5, "old.txt", b"x");
    let old = a.finish();
    let mut b = NtfsImage::new();
    b.add_file(5, "new.txt", b"x");
    let mut newer = b.finish()[NtfsImage::record_offset(16)..][..RECORD].to_vec();
    newer[8..16].copy_from_slice(&99u64.to_le_bytes()); // a higher log sequence number
    let mut img = vec![0u8; 4 << 20];
    let small = NtfsImage::new().finish();
    img[..small.len()].copy_from_slice(&small);
    img[(1 << 20)..(1 << 20) + RECORD].copy_from_slice(&old[NtfsImage::record_offset(16)..][..RECORD]);
    img[(3 << 20)..(3 << 20) + RECORD].copy_from_slice(&newer);
    img[0x28..0x30].copy_from_slice(&(((4u64 << 20) / CLUSTER) * 8 - 1).to_le_bytes());
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(scan.items.iter().any(|f| f.name == "new.txt"));
    assert!(scan.items.iter().all(|f| f.name != "old.txt"));
}

#[test]
fn a_live_record_always_beats_a_stray_copy() {
    let mut a = NtfsImage::new();
    a.add_file(5, "stale.txt", b"x");
    let stale = a.finish()[NtfsImage::record_offset(16)..][..RECORD].to_vec();
    let mut b = NtfsImage::new();
    b.add_file(5, "live.txt", b"x");
    let mut img = b.finish();
    let at = 300 * CLUSTER as usize;
    img[at..at + RECORD].copy_from_slice(&stale);
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let scan = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(scan.items.iter().any(|f| f.name == "live.txt" && !f.deleted));
    assert!(scan.items.iter().all(|f| f.name != "stale.txt"));
}

// ---- index blocks ----

/// A volume where a folder's file records are gone but its index block is still on the disk.
fn lost_records() -> Vec<u8> {
    let mut im = NtfsImage::new();
    let dir = im.add_dir(5, "projects");
    let sub = im.add_dir(dir, "2019");
    let f = im.add_file(sub, "report.docx", &body(3000, 9));
    let _ = f;
    let mut img = im.finish();
    // the records of the sub folder's file and of the sub folder are overwritten (zeros), the index blocks remain
    let (sub_no, f_no) = (sub, f);
    for n in [sub_no, f_no] {
        let at = NtfsImage::record_offset(n);
        img[at..at + RECORD].fill(0);
    }
    let a = indx_block(dir, &[(sub_no, 1, "2019", 0, true)]);
    let b = indx_block(sub_no, &[(f_no, 1, "report.docx", 3000, false)]);
    img[(200 * CLUSTER) as usize..][..4096].copy_from_slice(&a);
    img[(201 * CLUSTER) as usize..][..4096].copy_from_slice(&b);
    img
}

#[test]
fn index_blocks_name_files_whose_records_are_gone() {
    let mut v = Ntfs::open(MemSource(lost_records())).unwrap();
    assert!(v.scan().unwrap().items.iter().all(|f| f.name != "report.docx"), "the plain scan cannot know");
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    let f = find(&deep.items, "projects/2019/report.docx");
    assert!(f.deleted);
    assert_eq!(f.size, 3000);
    assert_eq!(f.rating, Rating::Unknown);
    assert!(matches!(f.data, Data::Unsupported(_)));
    assert_eq!(f.mtime, 1_577_836_800);
    let sub = find(&deep.items, "projects/2019");
    assert!(sub.is_dir);
}

#[test]
fn a_file_whose_record_survives_is_not_listed_twice() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "d");
    let f = im.add_file(d, "kept.txt", b"abc");
    let mut img = im.finish();
    let blk = indx_block(d, &[(f, 1, "kept.txt", 3, false)]);
    img[(200 * CLUSTER) as usize..][..4096].copy_from_slice(&blk);
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert_eq!(deep.items.iter().filter(|x| x.name == "kept.txt").count(), 1);
}

#[test]
fn a_reused_record_number_does_not_hide_the_old_name() {
    // the folder lists "old.txt" as record 16 with sequence 1; record 16 now belongs to another file with sequence 7
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "d");
    let f = im.add_file(d, "now.txt", b"abc");
    let mut img = im.finish();
    let at = NtfsImage::record_offset(f);
    img[at + 0x10..at + 0x12].copy_from_slice(&7u16.to_le_bytes());
    let blk = indx_block(d, &[(f, 1, "old.txt", 3, false)]);
    img[(200 * CLUSTER) as usize..][..4096].copy_from_slice(&blk);
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(deep.items.iter().any(|x| x.name == "old.txt" && x.deleted));
    assert!(deep.items.iter().any(|x| x.name == "now.txt" && !x.deleted));
}

#[test]
fn an_index_block_with_wrong_check_values_is_ignored() {
    let mut img = lost_records();
    // break the update sequence of the second block
    img[(201 * CLUSTER) as usize + 510] ^= 0xFF;
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(deep.items.iter().all(|f| f.name != "report.docx"));
}

#[test]
fn a_name_whose_folder_is_unknown_goes_under_orphan() {
    let mut img = NtfsImage::new().finish();
    let blk = indx_block(77, &[(40, 1, "lonely.txt", 5, false)]);
    img[(200 * CLUSTER) as usize..][..4096].copy_from_slice(&blk);
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    find(&deep.items, "$Orphan/dir-77/lonely.txt");
}

#[test]
fn short_dos_names_are_not_listed_as_files() {
    let mut blk = indx_block(5, &[(40, 1, "LONGNA~1.TXT", 5, false)]);
    // set the namespace of the entry to DOS (2) and fix the update sequence again
    let usa = 0x28;
    for i in 1..9 {
        let end = i * 512;
        blk[end - 2] = blk[usa + i * 2];
        blk[end - 1] = blk[usa + i * 2 + 1];
    }
    blk[0x40 + 0x10 + 0x41] = 2;
    totality_recover::testkit::fixup(&mut blk);
    let mut img = NtfsImage::new().finish();
    img[(200 * CLUSTER) as usize..][..4096].copy_from_slice(&blk);
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(deep.items.iter().all(|f| f.name != "LONGNA~1.TXT"));
}

#[test]
fn a_garbage_index_block_never_panics() {
    // every byte of an otherwise valid block, in turn, set to 0xFF
    let good = indx_block(5, &[(40, 1, "a.txt", 5, false), (41, 1, "b.txt", 6, true)]);
    for i in (0..4096).step_by(7) {
        let mut img = NtfsImage::new().finish();
        let mut blk = good.clone();
        blk[i] = 0xFF;
        img[(200 * CLUSTER) as usize..][..4096].copy_from_slice(&blk);
        let mut v = Ntfs::open(MemSource(img)).unwrap();
        let _ = v.scan_deep(&mut |_, _| true).unwrap();
    }
}

#[test]
fn the_source_is_never_written() {
    // MemSource has no write path; this documents it by checking the image is unchanged after a deep scan
    let img = lost_records();
    let copy = img.clone();
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    v.scan_deep(&mut |_, _| true).unwrap();
    let src = v.source();
    let mut again = vec![0u8; copy.len()];
    src.read_at(0, &mut again).unwrap();
    assert_eq!(again, copy);
}

#[test]
fn files_of_one_lost_folder_stay_together() {
    // folder 20's record is gone; two files and a sub folder name it as their parent
    let mut im = NtfsImage::new();
    let (a, b) = (im.add_file(20, "one.txt", b"1"), im.add_file(20, "two.txt", b"2"));
    let mut img = im.finish();
    let _ = (a, b);
    let mut v = Ntfs::open(MemSource(std::mem::take(&mut img))).unwrap();
    let scan = v.scan().unwrap();
    let one = find(&scan.items, "$Orphan/dir-20/one.txt");
    let two = find(&scan.items, "$Orphan/dir-20/two.txt");
    assert!(!one.deleted && !two.deleted);
}

#[test]
fn a_known_part_of_a_broken_chain_keeps_its_names() {
    // file -> folder "inner" (record known) -> folder 33 (gone)
    let mut im = NtfsImage::new();
    let inner = im.add_dir(33, "inner");
    im.add_file(inner, "deep.txt", b"x");
    let mut v = Ntfs::open(im.source()).unwrap();
    let scan = v.scan().unwrap();
    find(&scan.items, "$Orphan/dir-33/inner/deep.txt");
}

// ---- a damaged boot sector ----

#[test]
fn a_zeroed_boot_sector_is_replaced_by_the_copy_at_the_end() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    im.add_file(d, "a.txt", b"hello");
    let mut img = im.finish();
    img[..512].fill(0);
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    find(&v.scan().unwrap().items, "docs/a.txt");
}

#[test]
fn with_both_boot_sectors_gone_it_is_refused_not_guessed() {
    let mut img = NtfsImage::new().finish();
    let n = img.len();
    img[..512].fill(0);
    img[n - 512..].fill(0);
    assert!(Ntfs::open(MemSource(img)).is_err());
}

#[test]
fn a_boot_sector_with_wrong_numbers_is_not_replaced_by_the_copy() {
    // the primary has its signature but a wrong table position: the copy is only for a missing sector, so this fails
    let mut img = NtfsImage::new().finish();
    img[0x30..0x38].copy_from_slice(&9999u64.to_le_bytes());
    assert!(Ntfs::open(MemSource(img)).is_err());
}

// ---- compressed files ----

use totality_recover::testkit::CUnit;
use totality_recover::verify::Verdict;

const TEXT_RAW: &[u8] = include_bytes!("data/lznt1/text64k.raw");
const TEXT_LZ: &[u8] = include_bytes!("data/lznt1/text64k.lznt1");
const COUNTER_RAW: &[u8] = include_bytes!("data/lznt1/counter.raw");
const COUNTER_LZ: &[u8] = include_bytes!("data/lznt1/counter.lznt1");
const MIXED_RAW: &[u8] = include_bytes!("data/lznt1/mixed.raw");
const MIXED_LZ: &[u8] = include_bytes!("data/lznt1/mixed.lznt1");

/// 64 KB that no compressor can shrink.
fn noise64k() -> Vec<u8> {
    let mut x = 0x2545_F491u32;
    (0..65536)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 11) as u8
        })
        .collect()
}

/// The four units of the test file: compressed with a sparse tail, stored raw, sparse, and a short compressed last one.
fn compressed_file() -> (NtfsImage, u64, Vec<u8>) {
    let mut want = TEXT_RAW.to_vec();
    want.extend(noise64k());
    want.extend(vec![0u8; 65536]);
    want.extend(COUNTER_RAW);
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let n = im.add_compressed_file(d, "packed.dat", &[CUnit::Lznt1(TEXT_LZ.to_vec()), CUnit::Raw(noise64k()), CUnit::Sparse, CUnit::Lznt1(COUNTER_LZ.to_vec())], want.len() as u64);
    (im, n, want)
}

fn recover_to_bytes(v: &mut Ntfs<MemSource>, f: &Found) -> (Vec<u8>, totality_recover::Report) {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!("totality-ntfs-comp-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let r = v.recover(f, &p).unwrap();
    let b = std::fs::read(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    (b, r)
}

#[test]
fn a_compressed_file_comes_back_byte_for_byte() {
    let (im, _, want) = compressed_file();
    let mut v = Ntfs::open(im.source()).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "docs/packed.dat").clone();
    assert!(matches!(f.data, Data::Compressed { unit: 16, .. }));
    assert_eq!(f.size, want.len() as u64);
    assert!(f.note.contains("compressed"), "{}", f.note);
    let (got, r) = recover_to_bytes(&mut v, &f);
    assert_eq!(r.missing, 0);
    assert!(got == want, "{} bytes back, {} expected", got.len(), want.len());
}

#[test]
fn a_deleted_compressed_file_is_recovered_and_rated_like_any_other() {
    let (mut im, n, want) = compressed_file();
    im.delete(n);
    let mut v = Ntfs::open(im.source()).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "docs/packed.dat").clone();
    assert!(f.deleted);
    assert_eq!(f.rating, Rating::Intact, "{}", f.note);
    assert!(recover_to_bytes(&mut v, &f).0 == want);
}

#[test]
fn a_compressed_file_over_a_stream_that_does_not_decompress_is_flagged() {
    // the first unit's data is damaged in the middle of a chunk: that unit is missing, the others come back
    let (im, _, want) = compressed_file();
    let mut img = im.finish();
    let probe = Ntfs::open(MemSource(img.clone())).unwrap().scan().unwrap();
    let Data::Compressed { runs, .. } = &probe.items.iter().find(|f| f.name == "packed.dat").unwrap().data else { panic!() };
    let first = runs[0].lcn.unwrap() as usize * 4096;
    img[first + 5000] ^= 0xFF;
    img[first + 5001] = 0xFF;
    img[first + 5002] = 0xFF;
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "docs/packed.dat").clone();
    let (got, r) = recover_to_bytes(&mut v, &f);
    assert_eq!(got.len(), want.len());
    if r.missing > 0 {
        assert_eq!(r.missing, 65536, "exactly the damaged unit");
        assert!(got[..65536].iter().all(|&b| b == 0));
    }
    assert_eq!(&got[65536..], &want[65536..], "the other units are untouched");
}

#[test]
fn a_compressed_unit_that_is_all_sparse_or_raw_needs_no_decompression() {
    let mut want = noise64k();
    want.extend(vec![0u8; 65536]);
    let mut im = NtfsImage::new();
    im.add_compressed_file(5, "raw.dat", &[CUnit::Raw(noise64k()), CUnit::Sparse], 2 * 65536);
    let mut v = Ntfs::open(im.source()).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "raw.dat").clone();
    assert!(recover_to_bytes(&mut v, &f).0 == want);
}

#[test]
fn a_unit_of_several_kinds_of_chunks_decompresses() {
    // the "mixed" vector holds text, noise (stored chunks) and zeros (long matches) in one 40 KB stream
    let mut im = NtfsImage::new();
    im.add_compressed_file(5, "mixed.dat", &[CUnit::Lznt1(MIXED_LZ.to_vec())], MIXED_RAW.len() as u64);
    let mut v = Ntfs::open(im.source()).unwrap();
    let scan = v.scan().unwrap();
    let f = find(&scan.items, "mixed.dat").clone();
    assert!(recover_to_bytes(&mut v, &f).0 == MIXED_RAW);
}

#[test]
fn a_compressed_file_survives_save_and_load_of_a_scan() {
    let (im, _, _) = compressed_file();
    let mut v = Ntfs::open(im.source()).unwrap();
    let scan = v.scan().unwrap();
    let mut bytes = Vec::new();
    totality_recover::save::save(&scan, &mut bytes).unwrap();
    let back = totality_recover::save::load(std::io::Cursor::new(bytes)).unwrap();
    let a = find(&scan.items, "docs/packed.dat");
    let b = find(&back.items, "docs/packed.dat");
    match (&a.data, &b.data) {
        (Data::Compressed { runs: r1, unit: u1 }, Data::Compressed { runs: r2, unit: u2 }) => assert_eq!((r1, u1), (r2, u2)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn damage_to_a_compressed_file_never_panics_or_runs_away() {
    let (im, _, want) = compressed_file();
    let img = im.finish();
    let rec = NtfsImage::record_offset(17); // the file's record (16 is the folder)
    let spots: Vec<usize> = (rec..rec + 1024).step_by(3).chain((0..4).flat_map(|u| (u * 4096..u * 4096 + 4096).step_by(131).map(move |o| 24 * 4096 + o))).collect();
    for at in spots {
        let mut b = img.clone();
        b[at] ^= 0xFF;
        let Ok(mut v) = Ntfs::open(MemSource(b)) else { continue };
        let Ok(scan) = v.scan() else { continue };
        for f in scan.items.iter().filter(|f| f.name == "packed.dat") {
            if f.size > 1 << 28 {
                continue; // a size field damaged to an absurd value is refused or costs only zeros; skip the copy
            }
            let p = std::env::temp_dir().join(format!("totality-ntfs-comp-fuzz-{}", std::process::id()));
            let _ = std::fs::remove_file(&p);
            if v.recover(f, &p).is_ok() {
                let got = std::fs::read(&p).unwrap();
                assert!(got.len() as u64 <= f.size.max(want.len() as u64));
            }
            let _ = std::fs::remove_file(&p);
        }
    }
}

#[test]
fn the_verdict_of_a_recovered_compressed_file_reflects_the_missing_unit() {
    // a damaged unit makes `missing` non-zero, which the volume turns into a Damaged verdict
    use totality_recover::volume::Volume;
    let (im, _, _) = compressed_file();
    let mut img = im.finish();
    let probe = Ntfs::open(MemSource(img.clone())).unwrap().scan().unwrap();
    let Data::Compressed { runs, .. } = &probe.items.iter().find(|f| f.name == "packed.dat").unwrap().data else { panic!() };
    let first = runs[0].lcn.unwrap() as usize * 4096;
    for b in &mut img[first..first + 4096] {
        *b = 0xFF; // a chunk header with a wrong signature
    }
    let mut vol = Volume::open(|| Ok(MemSource(img.clone()))).unwrap();
    let scan = vol.scan(false, &mut |_, _| true).unwrap();
    let f = find(&scan.items, "docs/packed.dat").clone();
    let p = std::env::temp_dir().join(format!("totality-ntfs-comp-verdict-{}", std::process::id()));
    let _ = std::fs::remove_file(&p);
    let r = vol.recover(&f, &p).unwrap();
    let _ = std::fs::remove_file(&p);
    assert!(r.missing > 0);
    assert!(matches!(r.verdict, Verdict::Damaged(_)));
}

// ---- names left in the slack of a folder's index block ----

use totality_recover::testkit::indx_block_with_slack;

fn put_block(img: &mut [u8], cluster: u64, blk: &[u8]) {
    img[(cluster * CLUSTER) as usize..][..4096].copy_from_slice(blk);
}

/// Where the first slack entry starts in a block that has no live entries (header 0x40, terminator 0x10).
const SLACK0: usize = 0x50;

#[test]
fn a_name_in_the_slack_of_a_folder_is_found_when_the_files_record_is_gone() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let mut img = im.finish();
    put_block(&mut img, 200, &indx_block_with_slack(d, &[], &[(40, 3, "ghost.doc", 1234, false)]));
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    assert!(v.scan().unwrap().items.iter().all(|f| f.name != "ghost.doc"));
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    let f = find(&deep.items, "docs/ghost.doc");
    assert!(f.deleted);
    assert_eq!((f.size, f.rating), (1234, Rating::Unknown));
    assert!(f.note.contains("left over"), "{}", f.note);
}

#[test]
fn a_live_entry_wins_over_a_stale_copy_of_the_same_file() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let mut img = im.finish();
    put_block(&mut img, 200, &indx_block_with_slack(d, &[(40, 3, "new.txt", 5, false)], &[(40, 3, "old.txt", 5, false)]));
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert_eq!(deep.items.iter().filter(|f| f.id == 40).count(), 1);
    find(&deep.items, "docs/new.txt");
}

#[test]
fn a_stale_name_of_a_file_whose_record_survives_is_not_listed_twice() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let f = im.add_file(d, "kept.txt", b"abc");
    let gone = im.add_file(d, "gone.txt", &body(5000, 3));
    im.delete(gone);
    let mut img = im.finish();
    put_block(&mut img, 200, &indx_block_with_slack(d, &[(f, 1, "kept.txt", 3, false)], &[(gone, 1, "gone.txt", 5000, false), (f, 1, "kept.txt", 3, false)]));
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert_eq!(deep.items.iter().filter(|x| x.name == "kept.txt").count(), 1);
    // the deleted file's record is still there (sequence one higher): the record gives the data, the slack adds nothing
    let g = deep.items.iter().filter(|x| x.name == "gone.txt").collect::<Vec<_>>();
    assert_eq!(g.len(), 1);
    assert!(matches!(g[0].data, Data::Runs(_)));
}

/// What a folder really leaves: the end marker is written over the first 16 bytes of the last dropped entry, so its file number and lengths are
/// gone and only its key is left. Found on a real volume (lab disk `ntfs-streams`); the name is still worth listing, without a file number.
#[test]
fn an_entry_whose_header_the_end_marker_overwrote_is_listed_by_its_key() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let img = im.finish();
    let mut blk = indx_block_with_slack(d, &[(41, 1, "live.txt", 4, false)], &[(40, 3, "dropped_name.txt", 1234, false)]);
    // the end marker of the list sits where the stale entry's header begins: write it there (what removing the entry does)
    let first_slack = SLACK0 + 0x68; // where the slack of an empty list starts, and the live entry of 0x68 bytes
    assert_eq!(&blk[first_slack - 0x10 + 8..first_slack - 0x10 + 14], &[0x10, 0, 0, 0, 2, 0], "the layout this test assumes");
    // stale entry starts at `first_slack`: overwrite its 16 header bytes the way the marker would
    blk[first_slack..first_slack + 16].fill(0);
    blk[first_slack + 8] = 0x10;
    blk[first_slack + 12] = 2;
    let mut image = img.clone();
    put_block(&mut image, 200, &blk);
    let mut v = Ntfs::open(MemSource(image)).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    let f = deep.items.iter().find(|f| f.name == "dropped_name.txt").expect("the name is listed although its header is gone");
    assert_eq!((f.size, f.deleted, f.rating), (1234, true, Rating::Unknown));
    assert!(f.path.starts_with("docs/"), "{}", f.path);
    assert!(f.note.contains("left over"), "{}", f.note);
    // the same name once, however often the block repeats it
    assert_eq!(deep.items.iter().filter(|f| f.name == "dropped_name.txt").count(), 1);
}

/// A header that does not agree with its key (zero sequence, a system file number, an odd length) is not trusted for the file number: the name is
/// still listed when the key itself is sound, and the file number then stays unknown.
#[test]
fn a_damaged_header_costs_the_file_number_not_the_name() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let img = im.finish();
    let good = indx_block_with_slack(d, &[], &[(40, 3, "ok.txt", 10, false)]);
    let cases: Vec<(&str, Box<dyn Fn(&mut Vec<u8>)>)> = vec![
        ("a sequence number of zero", Box::new(|b| {
            b[SLACK0 + 6] = 0;
            b[SLACK0 + 7] = 0;
        })),
        ("a system file number", Box::new(|b| b[SLACK0] = 5)),
        ("a length that is not a multiple of 8", Box::new(|b| b[SLACK0 + 8] |= 1)),
    ];
    for (what, hurt) in cases {
        let mut blk = good.clone();
        hurt(&mut blk);
        let mut image = img.clone();
        put_block(&mut image, 200, &blk);
        let deep = Ntfs::open(MemSource(image)).unwrap().scan_deep(&mut |_, _| true).unwrap();
        let f = deep.items.iter().find(|f| f.name == "ok.txt").unwrap_or_else(|| panic!("{what}: the name is lost"));
        assert_eq!(f.id, 0, "{what}: the file number must not be taken from a header that disagrees with its key");
    }
}

#[test]
fn bytes_that_only_look_a_little_like_entries_are_not_listed() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let img = im.finish();
    let good = indx_block_with_slack(d, &[], &[(40, 3, "ok.txt", 10, false)]);
    let cases: Vec<(&str, Box<dyn Fn(&mut Vec<u8>)>)> = vec![
        ("a control character in the name", Box::new(|b| b[SLACK0 + 0x10 + 0x42] = 7)),
        ("a time before 1995", Box::new(|b| b[SLACK0 + 0x10 + 0x08 + 7] = 0)),
        ("a time after 2040", Box::new(|b| b[SLACK0 + 0x10 + 0x10 + 7] = 0x7F)),
        ("the DOS name space", Box::new(|b| b[SLACK0 + 0x10 + 0x41] = 2)),
        ("a size larger than the allocation", Box::new(|b| {
            b[SLACK0 + 0x10 + 0x28..SLACK0 + 0x10 + 0x30].copy_from_slice(&5u64.to_le_bytes());
            b[SLACK0 + 0x10 + 0x30..SLACK0 + 0x10 + 0x38].copy_from_slice(&99u64.to_le_bytes());
        })),
        ("a name longer than the key", Box::new(|b| b[SLACK0 + 0x10 + 0x40] = 200)),
        ("noise", Box::new(|b| {
            for (i, x) in b[SLACK0..SLACK0 + 600].iter_mut().enumerate() {
                *x = (i as u32).wrapping_mul(2654435761) as u8;
            }
        })),
    ];
    for (what, hurt) in cases {
        let mut blk = good.clone();
        hurt(&mut blk);
        let mut image = img.clone();
        put_block(&mut image, 200, &blk);
        let mut v = Ntfs::open(MemSource(image)).unwrap();
        let deep = v.scan_deep(&mut |_, _| true).unwrap();
        assert!(deep.items.iter().all(|f| f.name != "ok.txt"), "{what}: must not be listed");
    }
    // and the undamaged block does list it, so the cases above test the check and not the setup
    let mut image = img.clone();
    put_block(&mut image, 200, &good);
    let deep = Ntfs::open(MemSource(image)).unwrap().scan_deep(&mut |_, _| true).unwrap();
    find(&deep.items, "docs/ok.txt");
}

#[test]
fn an_entry_cut_off_by_the_end_of_the_block_is_not_listed() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let mut img = im.finish();
    // one good name early in the slack (proves the block is read) and, at its very end, the first bytes of an entry that would run past it
    let mut blk = indx_block_with_slack(d, &[], &[(40, 3, "early.txt", 10, false)]);
    let cut = indx_block_with_slack(d, &[], &[(41, 3, "cut.txt", 10, false)]);
    // bytes 4094 and 4095 belong to the update sequence: copy up to them only
    blk[4094 - 0x5E..4094].copy_from_slice(&cut[SLACK0..SLACK0 + 0x5E]);
    put_block(&mut img, 200, &blk);
    let deep = Ntfs::open(MemSource(img)).unwrap().scan_deep(&mut |_, _| true).unwrap();
    find(&deep.items, "docs/early.txt");
    assert!(deep.items.iter().all(|f| f.name != "cut.txt"));
}

#[test]
fn flipping_any_byte_of_a_block_with_slack_never_panics() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let img = im.finish();
    let good = indx_block_with_slack(d, &[(41, 1, "live.txt", 4, false)], &[(40, 3, "a.txt", 10, false), (42, 2, "b.txt", 20, true)]);
    for i in (0..4096).step_by(5) {
        let mut blk = good.clone();
        blk[i] ^= 0xFF;
        let mut image = img.clone();
        put_block(&mut image, 200, &blk);
        let mut v = Ntfs::open(MemSource(image)).unwrap();
        let _ = v.scan_deep(&mut |_, _| true).unwrap();
    }
}

#[test]
fn a_healthy_volume_gains_no_extra_items_from_the_slack() {
    // a volume whose folders were never touched has no slack entries: the deep scan lists exactly what the plain scan does
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    im.add_file(d, "a.txt", b"1");
    im.add_file(d, "b.txt", &body(5000, 1));
    let mut v = Ntfs::open(im.source()).unwrap();
    let plain = v.scan().unwrap().items.len();
    let deep = v.scan_deep(&mut |_, _| true).unwrap().items.len();
    assert_eq!(plain, deep);
}

// ---- images inside the file system's log ----

use totality_recover::testkit::Rec;

/// A file record as the log might hold it: a file that is not in the table.
fn stale_record(number: u64, name: &str) -> Vec<u8> {
    Rec { number, seq: 2, in_use: false, dir: false, parent: 5, parent_seq: 5, name: name.into(), content: totality_recover::testkit::Content::Resident(b"from the log".to_vec()), lsn: 50, magic: *b"FILE" }.to_bytes()
}

fn log_with(parts: &[(usize, Vec<u8>)], len: usize) -> Vec<u8> {
    let mut log = vec![0u8; len];
    for (at, bytes) in parts {
        log[*at..*at + bytes.len()].copy_from_slice(bytes);
    }
    log
}

#[test]
fn a_record_image_inside_the_log_is_found_and_labelled() {
    let mut im = NtfsImage::new();
    // 296 is a multiple of 8 and not of 512: a search of the disk by sectors cannot see it
    im.set_logfile(&log_with(&[(296, stale_record(40, "fromlog.txt"))], 20_000));
    let mut v = Ntfs::open(im.source()).unwrap();
    assert!(v.scan().unwrap().items.iter().all(|f| f.name != "fromlog.txt"));
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    let f = find(&deep.items, "fromlog.txt");
    assert!(f.deleted);
    assert_eq!(f.rating, Rating::Likely);
    assert!(f.note.contains("log"), "{}", f.note);
    assert!(matches!(f.data, Data::Resident(_)));
}

#[test]
fn an_index_page_inside_the_log_gives_its_names_as_leftovers() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let page = indx_block(d, &[(41, 1, "paged.txt", 77, false)]);
    im.set_logfile(&log_with(&[(8 * 100, page)], 30_000));
    let mut v = Ntfs::open(im.source()).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    let f = find(&deep.items, "docs/paged.txt");
    assert_eq!((f.size, f.rating, f.deleted), (77, Rating::Unknown, true));
}

#[test]
fn a_live_file_is_never_replaced_by_its_old_image_in_the_log() {
    let mut im = NtfsImage::new();
    let n = im.add_file(5, "real.txt", b"live");
    im.set_logfile(&log_with(&[(64, stale_record(n, "old-name.txt"))], 8192));
    let mut v = Ntfs::open(im.source()).unwrap();
    let deep = v.scan_deep(&mut |_, _| true).unwrap();
    assert!(deep.items.iter().all(|f| f.name != "old-name.txt"));
    assert!(!find(&deep.items, "real.txt").deleted);
}

#[test]
fn a_log_that_is_not_there_or_is_noise_adds_nothing() {
    // the same volume with a log of zeros is the baseline (the log file itself is listed as a file)
    let mut plain = NtfsImage::new();
    plain.add_file(5, "a.txt", b"1");
    plain.set_logfile(&vec![0u8; 40_000]);
    let none = Ntfs::open(plain.source()).unwrap().scan_deep(&mut |_, _| true).unwrap().items.len();
    let mut im = NtfsImage::new();
    im.add_file(5, "a.txt", b"1");
    let noise: Vec<u8> = (0..40_000u32).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8).collect();
    im.set_logfile(&noise);
    assert_eq!(Ntfs::open(im.source()).unwrap().scan_deep(&mut |_, _| true).unwrap().items.len(), none);
    // record 2 destroyed: the scan goes on without it
    let mut im = NtfsImage::new();
    im.add_file(5, "a.txt", b"1");
    let mut img = im.finish();
    let at = NtfsImage::record_offset(2);
    img[at..at + 1024].fill(0);
    assert!(Ntfs::open(MemSource(img)).unwrap().scan_deep(&mut |_, _| true).is_ok());
}

#[test]
fn damage_to_the_log_never_panics() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let log = log_with(&[(296, stale_record(40, "fromlog.txt")), (8 * 300, indx_block(d, &[(41, 1, "paged.txt", 77, false)]))], 24_000);
    im.set_logfile(&log);
    let img = im.finish();
    let start = img.windows(400).position(|w| w == &log[296..696]).unwrap() - 296; // long enough to be only the log's copy
    for i in (0..log.len()).step_by(11) {
        let mut b = img.clone();
        b[start + i] ^= 0xFF;
        let _ = Ntfs::open(MemSource(b)).unwrap().scan_deep(&mut |_, _| true).unwrap();
    }
}

// ---- read hints ----

/// Records the hints a scan gives and whether the next read is the one hinted.
struct Hinting {
    inner: MemSource,
    last: std::cell::Cell<Option<(u64, usize)>>,
    hits: std::rc::Rc<std::cell::Cell<u32>>,
    big_misses: std::rc::Rc<std::cell::Cell<u32>>,
}

impl totality_recover::source::Source for Hinting {
    fn len(&self) -> u64 {
        self.inner.len()
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        if buf.len() >= 64 << 10 {
            if self.last.get() == Some((off, buf.len())) {
                self.hits.set(self.hits.get() + 1);
            } else {
                self.big_misses.set(self.big_misses.get() + 1);
            }
        }
        self.inner.read_at(off, buf)
    }
    fn prefetch(&mut self, off: u64, len: usize) {
        self.last.set(Some((off, len)));
    }
}

#[test]
fn the_deep_scan_tells_the_source_what_it_will_read_next() {
    let img = big_with_strays(&[(1 << 20, 0), (5 << 20, 0)]);
    let (hits, misses) = (std::rc::Rc::new(std::cell::Cell::new(0)), std::rc::Rc::new(std::cell::Cell::new(0)));
    let src = Hinting { inner: MemSource(img), last: Default::default(), hits: hits.clone(), big_misses: misses.clone() };
    let mut v = Ntfs::open(src).unwrap();
    v.scan_deep(&mut |_, _| true).unwrap();
    // 8 pieces: the first has no hint before it, each of the other 7 is read exactly as hinted
    assert_eq!(hits.get(), 7, "hinted reads that came as hinted");
    // the file table reads before the scan are big too (the MFT is read in pieces) and are not hinted; nothing else is
    assert!(misses.get() <= 3, "{} big reads that were not hinted", misses.get());
}

#[test]
fn a_record_that_lies_where_another_number_belongs_is_not_listed() {
    // a copy of a record in another slot of the table: a stretch moved or read through a wrong RAID layout. It knows its own number.
    let mut im = NtfsImage::new();
    let a = im.add_file(5, "real.txt", b"abc");
    let mut img = im.finish();
    let (from, to) = (NtfsImage::record_offset(a), NtfsImage::record_offset(40));
    let copy = img[from..from + RECORD].to_vec();
    img[to..to + RECORD].copy_from_slice(&copy);
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let scan = v.scan().unwrap();
    assert_eq!(scan.items.iter().filter(|f| f.name == "real.txt").count(), 1, "listed once, at its own number");
    assert!(scan.damaged_records >= 1, "the copy counts as damaged");
}

// ---- alternate data streams ----

#[test]
fn streams_are_listed_only_when_asked_for_and_come_back_whole() {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "docs");
    let f = im.add_file(d, "a.txt", b"main data");
    im.add_stream(f, "Zone.Identifier", b"[ZoneTransfer]\r\nZoneId=3\r\n");
    let big = body(9000, 6);
    im.add_stream(f, "big", &big);
    let mut v = Ntfs::open(im.source()).unwrap();
    let off = v.scan().unwrap();
    assert!(off.items.iter().all(|x| !x.name.contains(':')), "streams are off by default");
    v.set_streams(true);
    let on = v.scan().unwrap();
    let small = find(&on.items, "docs/a.txt:Zone.Identifier").clone();
    assert_eq!((small.size, small.deleted, small.rating), (26, false, Rating::Intact));
    assert!(small.note.contains("alternate data stream"));
    let long = find(&on.items, "docs/a.txt:big").clone();
    assert_eq!(long.size, 9000);
    assert_eq!(recover_to_bytes(&mut v, &small).0, b"[ZoneTransfer]\r\nZoneId=3\r\n");
    assert!(recover_to_bytes(&mut v, &long).0 == big);
    // the file itself is unchanged by having streams
    assert_eq!(recover_to_bytes(&mut v, find(&on.items, "docs/a.txt")).0, b"main data");
    assert_eq!(on.items.len(), off.items.len() + 2);
}

#[test]
fn the_streams_of_a_deleted_file_are_deleted_too() {
    let mut im = NtfsImage::new();
    let f = im.add_file(5, "gone.txt", b"x");
    let big = body(7000, 2);
    im.add_stream(f, "meta", &big);
    im.delete(f);
    let mut v = Ntfs::open(im.source()).unwrap();
    v.set_streams(true);
    let scan = v.scan().unwrap();
    let s = find(&scan.items, "gone.txt:meta").clone();
    assert!(s.deleted);
    assert_eq!(s.rating, Rating::Intact, "{}", s.note);
    assert!(recover_to_bytes(&mut v, &s).0 == big);
}

#[test]
fn streams_are_found_through_the_common_door() {
    use totality_recover::volume::Volume;
    let mut im = NtfsImage::new();
    let f = im.add_file(5, "a.txt", b"x");
    im.add_stream(f, "s", b"stream");
    let img = im.finish();
    let mut v = Volume::open(|| Ok(MemSource(img.clone()))).unwrap();
    v.set_streams(true);
    assert!(v.scan(false, &mut |_, _| true).unwrap().items.iter().any(|x| x.path == "a.txt:s"));
}

#[test]
fn damage_to_a_stream_never_panics() {
    let mut im = NtfsImage::new();
    let f = im.add_file(5, "a.txt", b"x");
    im.add_stream(f, "small", b"abc");
    im.add_stream(f, "large", &body(5000, 1));
    let img = im.finish();
    let rec = NtfsImage::record_offset(f);
    for i in (0..RECORD).step_by(3) {
        let mut b = img.clone();
        b[rec + i] ^= 0xFF;
        if let Ok(mut v) = Ntfs::open(MemSource(b)) {
            v.set_streams(true);
            let _ = v.scan();
            let _ = v.scan_deep(&mut |_, _| true);
        }
    }
}
