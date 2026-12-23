//! Measurements, not checks: run with `cargo test --release -p totality-recover --test perf -- --ignored --nocapture`.
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;
use totality_recover::carve::{carve, CarveMap};
use totality_recover::source::{MemSource, Source};
use totality_recover::testkit::png;

struct Counting(MemSource, Rc<Cell<u64>>);
impl Source for Counting {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.1.set(self.1.get() + buf.len() as u64);
        self.0.read_at(off, buf)
    }
}

/// Carves a disk that is all free space with `files` PNGs of 1 MiB spread over it. Returns (files found, bytes read / disk size).
fn carve_formatted(disk_mib: usize, files: usize) -> (usize, f64, std::time::Duration) {
    const MIB: usize = 1 << 20;
    let mut d = vec![0u8; disk_mib * MIB];
    for i in 0..files {
        let f = png(MIB, i as u8);
        let at = i * (disk_mib / files) * MIB;
        d[at..at + f.len()].copy_from_slice(&f);
    }
    let map = CarveMap { start: 0, cluster: 4096, count: (disk_mib * MIB / 4096) as u64, used: vec![0u8; disk_mib * MIB / 4096 / 8] };
    let read = Rc::new(Cell::new(0));
    let mut src = Counting(MemSource(d), read.clone());
    let t = Instant::now();
    let found = carve(&mut src, &map, &mut |_, _| true).unwrap();
    (found.len(), read.get() as f64 / (disk_mib * MIB) as f64, t.elapsed())
}

/// Before the window growth a hit read everything behind it: 46 times the disk. It must stay near one read of the disk.
#[test]
fn carving_does_not_read_far_more_than_the_disk() {
    let (found, amplification, _) = carve_formatted(64, 25);
    assert_eq!(found, 25);
    assert!(amplification <= 3.0, "read {amplification:.1}x the disk");
}

#[test]
#[ignore]
fn carving_a_formatted_disk_full_of_files() {
    let (found, amplification, took) = carve_formatted(256, 100);
    println!("{found} files found on a 256 MiB disk in {took:.2?}; {amplification:.1}x the disk read");
}

// ---- NTFS scan of a large file table (measured before and after the P2/P3 changes) ----

use totality_recover::ntfs::Ntfs;
use totality_recover::testkit::{Content, Rec, CLUSTER, RECORD};

fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// An NTFS volume with `records` file records and an MFT in `mft_runs` pieces (a gap of one cluster between pieces), `dirs` folders under
/// the root with the files spread over them, and `big` extra files: the first with `big_clusters` clusters, the others with one cluster.
/// Only the file table and the bitmap exist on the image: data clusters are claimed but never read by a scan.
fn big_ntfs(records: u64, mft_runs: u64, dirs: u64, big: u64, big_clusters: u64) -> Vec<u8> {
    let mft_clusters = (records * RECORD as u64).div_ceil(CLUSTER);
    let per = mft_clusters.div_ceil(mft_runs);
    let mft_start = 4u64;
    let mut runs = Vec::new();
    let (mut left, mut at) = (mft_clusters, mft_start);
    while left > 0 {
        let n = per.min(left);
        runs.push((n, at));
        at += n + 1;
        left -= n;
    }
    // room for the bitmap of the whole volume between the file table and the data
    let room = (at + big_clusters + big + 4096).div_ceil(8).div_ceil(CLUSTER) + 2;
    let data_start = at + room;
    let total_clusters = data_start + big_clusters + big + 64;
    let bitmap_bytes = total_clusters.div_ceil(8);
    let bitmap_clusters = bitmap_bytes.div_ceil(CLUSTER);
    let bitmap_at = at;
    assert!(bitmap_at + bitmap_clusters <= data_start);
    let mut img = vec![0u8; (data_start * CLUSTER) as usize];
    img[3..11].copy_from_slice(b"NTFS    ");
    img[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
    img[0x0D] = 8;
    put64(&mut img, 0x28, total_clusters * 8 - 1);
    put64(&mut img, 0x30, mft_start);
    img[0x40] = 0xF6;
    img[510] = 0x55;
    img[511] = 0xAA;
    let rec = |number: u64, dir: bool, parent: u64, name: String, content: Content| Rec { number, seq: 1, in_use: true, dir, parent, parent_seq: if parent == 5 { 5 } else { 1 }, name, content, lsn: 1, magic: *b"FILE" };
    let put = |img: &mut Vec<u8>, r: Rec| {
        // the record lies inside the run that holds its byte position
        let byte = r.number * RECORD as u64;
        let (mut skip, mut where_) = (byte / CLUSTER, 0u64);
        for &(n, lcn) in &runs {
            if skip < n {
                where_ = (lcn + skip) * CLUSTER + byte % CLUSTER;
                break;
            }
            skip -= n;
        }
        let b = r.to_bytes();
        img[where_ as usize..where_ as usize + RECORD].copy_from_slice(&b);
    };
    put(&mut img, rec(0, false, 5, "$MFT".into(), Content::Runs(runs.clone(), records * RECORD as u64)));
    put(&mut img, rec(5, true, 5, ".".into(), Content::None));
    put(&mut img, rec(6, false, 5, "$Bitmap".into(), Content::Runs(vec![(bitmap_clusters, bitmap_at)], bitmap_bytes)));
    for d in 0..dirs {
        put(&mut img, rec(16 + d, true, 5, format!("dir{d}"), Content::None));
    }
    let first_file = 16 + dirs;
    let file = |img: &mut Vec<u8>, n: u64, content: Content| {
        let parent = 16 + n % dirs;
        put(img, rec(n, false, parent, format!("file{n}.dat"), content));
    };
    for n in 0..big {
        let (lcn, len) = if n == 0 { (data_start, big_clusters) } else { (data_start + big_clusters + n, 1) };
        file(&mut img, first_file + n, Content::Runs(vec![(len, lcn)], len * CLUSTER));
    }
    for n in first_file + big..records {
        file(&mut img, n, Content::Resident(vec![n as u8; 16]));
    }
    img
}

fn time_scan(label: &str, img: Vec<u8>) {
    let t = Instant::now();
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let opened = t.elapsed();
    let t = Instant::now();
    let scan = v.scan().unwrap();
    println!("{label}: open {opened:.2?}, scan {:.2?}, {} items", t.elapsed(), scan.items.len());
}

#[test]
#[ignore]
fn ntfs_scan_of_a_large_file_table() {
    time_scan("200k resident files, MFT in 100 pieces, 1000 folders", big_ntfs(200_000, 100, 1000, 0, 0));
    time_scan("one file of 4M clusters + 100k files of 1 cluster", big_ntfs(120_000, 20, 1000, 100_001, 4_000_000));
    time_scan("only the file of 4M clusters (rating loop alone)", big_ntfs(40, 1, 4, 1, 4_000_000));
    time_scan("only the file of 40M clusters (a 160 GB file)", big_ntfs(40, 1, 4, 1, 40_000_000));
    time_scan("200k files, MFT in 140 pieces (the most one record holds)", big_ntfs(200_000, 140, 1000, 0, 0));
}

// ---- is read-ahead worth it? (the gate of the plan's phase 8) ----

/// Read-ahead can only hide the time the scan spends parsing behind the time the disk spends reading. This measures the parsing: the whole
/// `scan_deep` over a big in-memory volume, per MiB, and works out the best gain read-ahead could give against disks of several speeds.
#[test]
#[ignore]
fn how_much_could_read_ahead_hide() {
    let img = big_ntfs(120_000, 20, 1000, 0, 0);
    let mib = img.len() as f64 / (1 << 20) as f64;
    let mut v = Ntfs::open(MemSource(img)).unwrap();
    let t = Instant::now();
    v.scan_deep(&mut |_, _| true).unwrap();
    let cpu_per_mib = t.elapsed().as_secs_f64() * 1000.0 / mib;
    println!("scan_deep parses {mib:.0} MiB at {cpu_per_mib:.2} ms per MiB ({:.0} MB/s)", 1000.0 / cpu_per_mib);
    for (name, read_ms) in [("HDD, 150 MB/s sequential", 1000.0 / 150.0), ("HDD in jumping order, 150 MB/s + 8 ms seek", 1000.0 / 150.0 + 8.0), ("SATA SSD, 500 MB/s", 1000.0 / 500.0), ("NVMe, 3000 MB/s", 1000.0 / 3000.0)] {
        let (serial, overlapped) = (read_ms + cpu_per_mib, read_ms.max(cpu_per_mib));
        println!("{name:<46} read {read_ms:6.2} ms/MiB: one after the other {serial:6.2}, overlapped {overlapped:6.2}: gain {:.2}x", serial / overlapped);
    }
}
