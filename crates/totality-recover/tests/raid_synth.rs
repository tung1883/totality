//! RAID reassembly and detection on arrays cut from an NTFS image built in memory.
use totality_recover::raid::{detect, volume_score, Layout, Raid, RaidSource};
use totality_recover::source::{MemSource, Source};
use totality_recover::testkit::*;
use totality_recover::volume::Volume;

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(5).wrapping_add(seed)).collect()
}

/// A PNG of `size` bytes whose structure and checksums are right, so a scan can tell it is whole.
fn png(size: usize, seed: u8) -> Vec<u8> {
    use totality_recover::verify::crc32;
    let chunk = |ty: &[u8; 4], data: &[u8]| {
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        let mut body = ty.to_vec();
        body.extend_from_slice(data);
        c.extend_from_slice(&body);
        c.extend_from_slice(&crc32(&body).to_be_bytes());
        c
    };
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    out.extend(chunk(b"IHDR", &ihdr));
    let pad = size - out.len() - 12 - 12;
    out.extend(chunk(b"IDAT", &body(pad, seed)));
    out.extend(chunk(b"IEND", &[]));
    out
}

/// A volume big enough for several stripes and with files spread through it.
fn volume() -> Vec<u8> {
    let mut im = NtfsImage::new();
    let d = im.add_dir(5, "data");
    for i in 0..6 {
        im.add_file(d, &format!("f{i}.png"), &png(20_000 + i * 3000, i as u8));
    }
    let gone = im.add_file(d, "gone.png", &png(30_000, 99));
    im.delete(gone);
    im.finish()
}

/// Cuts a logical image into disks, written independently of `RaidSource` (its own arithmetic and its own reading of the layouts).
fn cut(image: &[u8], n: usize, layout: Layout, stripe: usize, order: &[usize]) -> Vec<Vec<u8>> {
    cut_with(image, &Spec { n, layout, stripe, order: order.to_vec(), delay: 1, data_offset: 0 })
}

struct Spec {
    n: usize,
    layout: Layout,
    stripe: usize,
    order: Vec<usize>,
    delay: usize,
    data_offset: usize,
}

/// GF(2^8) multiplication the slow way (shift and add, reducing by 0x11D), so nothing is shared with the library's tables.
fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0;
    for _ in 0..8 {
        if b & 1 != 0 {
            p ^= a;
        }
        let high = a & 0x80;
        a <<= 1;
        if high != 0 {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    p
}

fn gpow(n: usize) -> u8 {
    (0..n).fold(1u8, |x, _| gmul(x, 2))
}

/// For one row: the position of P and of Q (if any) and the position of each of the data chunks in order.
fn roles(layout: Layout, n: usize, step: usize) -> (Option<usize>, Option<usize>, Vec<usize>) {
    use Layout::*;
    let two = matches!(layout, Raid6LeftSymmetric | Raid6LeftAsymmetric | Raid6RightSymmetric | Raid6RightAsymmetric);
    let left = matches!(layout, Raid5LeftSymmetric | Raid5LeftAsymmetric | Raid6LeftSymmetric | Raid6LeftAsymmetric);
    let sym = matches!(layout, Raid5LeftSymmetric | Raid5RightSymmetric | Raid6LeftSymmetric | Raid6RightSymmetric);
    match layout {
        Raid0 => (None, None, (0..n).collect()),
        Raid4 => (Some(n - 1), None, (0..n - 1).collect()),
        _ => {
            let p = if left { n - 1 - step % n } else { step % n };
            if !two {
                let data = (0..n - 1).map(|i| if sym { (p + 1 + i) % n } else if i >= p { i + 1 } else { i }).collect();
                (Some(p), None, data)
            } else if sym {
                (Some(p), Some((p + 1) % n), (0..n - 2).map(|i| (p + 2 + i) % n).collect())
            } else if p == n - 1 {
                (Some(p), Some(0), (0..n - 2).map(|i| i + 1).collect())
            } else {
                (Some(p), Some(p + 1), (0..n - 2).map(|i| if i >= p { i + 2 } else { i }).collect())
            }
        }
    }
}

fn cut_with(image: &[u8], s: &Spec) -> Vec<Vec<u8>> {
    let (n, stripe) = (s.n, s.stripe);
    let mut by_pos: Vec<Vec<u8>>;
    if s.layout == Layout::Jbod {
        // unequal disks, one after another
        let cuts: Vec<usize> = (0..n).map(|k| image.len() * (k + 1) * (k + 2) / ((n + 1) * (n + 2))).collect();
        let mut from = 0;
        by_pos = (0..n)
            .map(|k| {
                let to = if k + 1 == n { image.len() } else { cuts[k].max(from) };
                let mut d = vec![0xEEu8; s.data_offset];
                d.extend_from_slice(&image[from..to]);
                from = to;
                d
            })
            .collect();
    } else {
        let width = match s.layout {
            Layout::Raid0 => n,
            Layout::Raid4 | Layout::Raid5LeftSymmetric | Layout::Raid5LeftAsymmetric | Layout::Raid5RightSymmetric | Layout::Raid5RightAsymmetric => n - 1,
            _ => n - 2,
        };
        let chunks = image.len().div_ceil(stripe);
        let rows = chunks.div_ceil(width);
        // the area before the data holds a marker, so a wrong data offset reads garbage and not zeros
        by_pos = vec![[vec![0xEEu8; s.data_offset], vec![0u8; rows * stripe]].concat(); n];
        for row in 0..rows {
            let (p, q, data) = roles(s.layout, n, row / s.delay);
            for (i, &pos) in data.iter().enumerate() {
                let c = row * width + i;
                if c >= chunks {
                    break;
                }
                let from = c * stripe;
                let to = (from + stripe).min(image.len());
                let at = s.data_offset + row * stripe;
                by_pos[pos][at..at + (to - from)].copy_from_slice(&image[from..to]);
            }
            let at = s.data_offset + row * stripe;
            if let Some(p) = p {
                let mut x = vec![0u8; stripe];
                for &pos in &data {
                    for (a, b) in x.iter_mut().zip(&by_pos[pos][at..at + stripe]) {
                        *a ^= b;
                    }
                }
                by_pos[p][at..at + stripe].copy_from_slice(&x);
            }
            if let Some(q) = q {
                // Q = sum of g^k * D_k, the data taken in order from the position after Q around the ring
                let ring: Vec<usize> = (1..=n).map(|k| (q + k) % n).filter(|&x| Some(x) != p && x != q).collect();
                let mut y = vec![0u8; stripe];
                for (k, &pos) in ring.iter().enumerate() {
                    let g = gpow(k);
                    for (a, b) in y.iter_mut().zip(&by_pos[pos][at..at + stripe]) {
                        *a ^= gmul(g, *b);
                    }
                }
                by_pos[q][at..at + stripe].copy_from_slice(&y);
            }
        }
    }
    // disk `order[pos]` of the list holds array position `pos`
    let mut out = vec![Vec::new(); n];
    for (pos, d) in by_pos.into_iter().enumerate() {
        out[s.order[pos]] = d;
    }
    out
}

fn array(image: &[u8], n: usize, layout: Layout, stripe: usize, order: Vec<usize>, missing: Option<usize>) -> RaidSource<MemSource> {
    let disks = cut(image, n, layout, stripe, &order);
    let list: Vec<Option<MemSource>> = disks.into_iter().enumerate().map(|(i, d)| (Some(i) != missing).then_some(MemSource(d))).collect();
    RaidSource::new(list, Raid::new(layout, stripe as u64, order)).unwrap()
}

fn same(a: &mut RaidSource<MemSource>, image: &[u8]) {
    let n = image.len();
    assert!(a.len() >= n as u64);
    let mut got = vec![0u8; n];
    a.read_at(0, &mut got).unwrap();
    assert!(got == image, "the array does not read back as the image");
}

#[test]
fn the_3_disk_left_symmetric_layout_is_the_md_one() {
    // 3 disks, 4-byte chunks marked by their number: row 0 is D0 D1 P, row 1 D3 P D2, row 2 P D4 D5
    let mut image = Vec::new();
    for c in 0u8..6 {
        image.extend_from_slice(&[c + 1; 512]);
    }
    let disks = cut(&image, 3, Layout::Raid5LeftSymmetric, 512, &[0, 1, 2]);
    assert_eq!(disks[0][0], 1); // D0
    assert_eq!(disks[1][0], 2); // D1
    assert_eq!(disks[2][512], 3); // D2 in row 1 lives on disk 2
    assert_eq!(disks[0][512], 4); // D3
    assert_eq!(disks[1][1024], 5); // D4
    assert_eq!(disks[2][1024], 6); // D5
    let mut a = array(&image, 3, Layout::Raid5LeftSymmetric, 512, vec![0, 1, 2], None);
    same(&mut a, &image);
}

#[test]
fn every_layout_reads_back() {
    let image = volume();
    for (n, layout) in [(2usize, Layout::Raid0), (3, Layout::Raid0), (3, Layout::Raid5LeftSymmetric), (3, Layout::Raid5LeftAsymmetric), (4, Layout::Raid5RightSymmetric), (4, Layout::Raid5RightAsymmetric), (5, Layout::Raid5LeftSymmetric)] {
        for stripe in [4096usize, 16384, 65536] {
            let mut a = array(&image, n, layout, stripe, (0..n).collect(), None);
            same(&mut a, &image);
        }
    }
}

#[test]
fn reads_that_are_odd_sizes_and_cross_chunks() {
    let image = volume();
    let mut a = array(&image, 4, Layout::Raid5LeftSymmetric, 16384, (0..4).collect(), None);
    for (off, len) in [(1usize, 1usize), (16383, 2), (16384 * 3 - 5, 20000), (0, image.len()), (100_000, 3)] {
        let mut b = vec![0u8; len.min(image.len() - off)];
        a.read_at(off as u64, &mut b).unwrap();
        assert_eq!(b, &image[off..off + b.len()]);
    }
    let mut b = [0u8; 4];
    assert!(a.read_at(a.len() - 2, &mut b).is_err());
}

#[test]
fn a_raid5_with_one_disk_missing_is_rebuilt_from_parity() {
    let image = volume();
    for missing in 0..4 {
        let mut a = array(&image, 4, Layout::Raid5LeftSymmetric, 16384, (0..4).collect(), Some(missing));
        same(&mut a, &image);
    }
}

#[test]
fn raid0_cannot_lose_a_disk_and_raid5_not_two() {
    let image = volume();
    let disks = cut(&image, 3, Layout::Raid0, 4096, &[0, 1, 2]);
    let list = vec![Some(MemSource(disks[0].clone())), None, Some(MemSource(disks[2].clone()))];
    assert!(RaidSource::new(list, Raid::new(Layout::Raid0, 4096, vec![0, 1, 2])).is_err());
    let d5 = cut(&image, 4, Layout::Raid5LeftSymmetric, 4096, &[0, 1, 2, 3]);
    let list = vec![Some(MemSource(d5[0].clone())), None, None, Some(MemSource(d5[3].clone()))];
    assert!(RaidSource::new(list, Raid::new(Layout::Raid5LeftSymmetric, 4096, vec![0, 1, 2, 3])).is_err());
}

#[test]
fn a_mirror_reads_from_whichever_copy_is_there() {
    let image = volume();
    let list = vec![None, Some(MemSource(image.clone()))];
    let mut a = RaidSource::new(list, Raid::new(Layout::Raid1, 4096, vec![0, 1])).unwrap();
    let mut b = vec![0u8; image.len()];
    a.read_at(0, &mut b).unwrap();
    assert_eq!(b, image);
}

#[test]
fn bad_settings_are_refused() {
    let m = || Some(MemSource(vec![0u8; 65536]));
    let cfg = |stripe: u64, order: Vec<usize>, layout| Raid::new(layout, stripe, order);
    assert!(RaidSource::new(vec![m(), m(), m()], cfg(3000, vec![0, 1, 2], Layout::Raid0)).is_err(), "not a power of two");
    assert!(RaidSource::new(vec![m(), m(), m()], cfg(4096, vec![0, 1, 1], Layout::Raid0)).is_err(), "a disk twice");
    assert!(RaidSource::new(vec![m(), m(), m()], cfg(4096, vec![0, 1], Layout::Raid0)).is_err(), "order too short");
    assert!(RaidSource::new(vec![m(), m()], cfg(4096, vec![0, 1], Layout::Raid5LeftSymmetric)).is_err(), "RAID 5 on two disks");
    assert!(RaidSource::new(vec![m()], cfg(4096, vec![0], Layout::Raid0)).is_err(), "one disk");
}

#[test]
fn a_volume_on_a_raid_is_scanned_like_any_other() {
    let image = volume();
    let a = array(&image, 4, Layout::Raid5LeftSymmetric, 16384, vec![2, 0, 3, 1], None);
    let raid = std::cell::RefCell::new(Some(a));
    let mut v = Volume::open(|| Ok(raid.borrow_mut().take().expect("NTFS is tried first and needs only one"))).unwrap();
    let scan = v.scan(false, &mut |_, _| true).unwrap();
    assert!(scan.items.iter().any(|f| f.path == "data/gone.png" && f.deleted));
}

fn detect_for(image: &[u8], n: usize, layout: Layout, stripe: usize, order: Vec<usize>, missing: Option<usize>) -> Vec<(Raid, u32)> {
    let disks = cut(image, n, layout, stripe, &order);
    let make = move |i: usize| -> std::io::Result<MemSource> { Ok(MemSource(disks[i].clone())) };
    detect(&make, n, missing, &volume_score).unwrap()
}

#[test]
fn detection_finds_stripe_layout_and_order() {
    let image = volume();
    let order = vec![1, 2, 0];
    let ranked = detect_for(&image, 3, Layout::Raid5LeftSymmetric, 16384, order.clone(), None);
    assert!(!ranked.is_empty(), "nothing scored");
    let best = &ranked[0].0;
    assert_eq!((best.layout, best.stripe, &best.order), (Layout::Raid5LeftSymmetric, 16384, &order));
}

#[test]
fn detection_tells_the_parity_layouts_apart() {
    let image = volume();
    for layout in [Layout::Raid5LeftAsymmetric, Layout::Raid5RightSymmetric, Layout::Raid5RightAsymmetric] {
        let ranked = detect_for(&image, 3, layout, 16384, vec![0, 1, 2], None);
        assert_eq!(ranked[0].0.layout, layout, "{layout:?}");
    }
}

#[test]
fn detection_works_for_raid0_and_with_a_missing_disk() {
    let image = volume();
    let r0 = detect_for(&image, 2, Layout::Raid0, 16384, vec![1, 0], None);
    assert_eq!((r0[0].0.layout, r0[0].0.stripe), (Layout::Raid0, 16384));
    let r5 = detect_for(&image, 4, Layout::Raid5LeftSymmetric, 16384, vec![0, 1, 2, 3], Some(2));
    assert_eq!((r5[0].0.layout, r5[0].0.stripe), (Layout::Raid5LeftSymmetric, 16384));
}

#[test]
fn detection_on_disks_that_are_not_a_raid_finds_nothing() {
    let make = |_: usize| -> std::io::Result<MemSource> { Ok(MemSource(vec![0xAB; 1 << 20])) };
    assert!(detect(&make, 3, None, &volume_score).unwrap().is_empty());
}

#[test]
fn an_array_of_image_files_opens_and_is_detected_by_path() {
    use totality_recover::volume::{detect_raid, open_raid};
    let image = volume();
    let dir = std::env::temp_dir().join(format!("totality-raid-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let order = vec![0, 1, 2];
    let paths: Vec<Option<String>> = cut(&image, 3, Layout::Raid5LeftSymmetric, 16384, &order)
        .into_iter()
        .enumerate()
        .map(|(i, d)| {
            let p = dir.join(format!("disk{i}.img"));
            std::fs::write(&p, d).unwrap();
            Some(p.to_string_lossy().into_owned())
        })
        .collect();
    let cfg = Raid::new(Layout::Raid5LeftSymmetric, 16384, order);
    let mut v = open_raid(&paths, cfg.clone()).unwrap();
    assert!(v.scan(false, &mut |_, _| true).unwrap().items.iter().any(|f| f.name == "f0.png"));
    assert_eq!(detect_raid(&paths).unwrap()[0].0, cfg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A disk image with a GPT holding one partition at 1 MiB that contains `volume`.
fn gpt_disk(volume: &[u8]) -> Vec<u8> {
    let start = 1usize << 20;
    let mut d = vec![0u8; start + volume.len() + (1 << 20)];
    d[512..520].copy_from_slice(b"EFI PART");
    d[512 + 72..512 + 80].copy_from_slice(&2u64.to_le_bytes()); // the table starts at sector 2
    d[512 + 80..512 + 84].copy_from_slice(&1u32.to_le_bytes());
    d[512 + 84..512 + 88].copy_from_slice(&128u32.to_le_bytes());
    let e = 1024;
    d[e..e + 16].copy_from_slice(&[0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7]); // basic data
    d[e + 32..e + 40].copy_from_slice(&((start / 512) as u64).to_le_bytes());
    d[e + 40..e + 48].copy_from_slice(&(((start + volume.len()) / 512 - 1) as u64).to_le_bytes());
    d[start..start + volume.len()].copy_from_slice(volume);
    d
}

#[test]
fn a_raid_that_holds_a_partitioned_disk_is_opened_and_detected() {
    use totality_recover::volume::{detect_raid, open_raid};
    let disk = gpt_disk(&volume());
    let order = vec![2, 0, 1];
    let dir = std::env::temp_dir().join(format!("totality-raid-gpt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<Option<String>> = cut(&disk, 3, Layout::Raid5LeftSymmetric, 16384, &order)
        .into_iter()
        .enumerate()
        .map(|(i, d)| {
            let p = dir.join(format!("d{i}.img"));
            std::fs::write(&p, d).unwrap();
            Some(p.to_string_lossy().into_owned())
        })
        .collect();
    let cfg = Raid::new(Layout::Raid5LeftSymmetric, 16384, order.clone());
    let mut v = open_raid(&paths, cfg.clone()).unwrap();
    assert!(v.scan(false, &mut |_, _| true).unwrap().items.iter().any(|f| f.name == "f0.png"));
    let ranked = detect_raid(&paths).unwrap();
    assert_eq!(ranked[0].0, cfg);
    assert!(ranked.len() < 2 || ranked[0].1 > ranked[1].1, "the right setting must win clearly, not tie: {:?}", ranked.iter().take(3).map(|r| r.1).collect::<Vec<_>>());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- RAID 4, RAID 6, JBOD, delayed parity, data offset ----

use totality_recover::testkit::Failing;

fn spec(n: usize, layout: Layout, stripe: usize) -> Spec {
    Spec { n, layout, stripe, order: (0..n).collect(), delay: 1, data_offset: 0 }
}

fn build(image: &[u8], s: &Spec, missing: &[usize]) -> RaidSource<MemSource> {
    let disks = cut_with(image, s);
    let list: Vec<Option<MemSource>> = disks.into_iter().enumerate().map(|(i, d)| (!missing.contains(&i)).then_some(MemSource(d))).collect();
    let mut cfg = Raid::new(s.layout, s.stripe as u64, s.order.clone());
    cfg.delay = s.delay as u64;
    cfg.data_offset = s.data_offset as u64;
    RaidSource::new(list, cfg).unwrap()
}

const SIX: [Layout; 4] = [Layout::Raid6LeftSymmetric, Layout::Raid6LeftAsymmetric, Layout::Raid6RightSymmetric, Layout::Raid6RightAsymmetric];

#[test]
fn raid4_and_raid6_read_back_whole() {
    let image = volume();
    for n in [3usize, 4, 5] {
        let mut a = build(&image, &spec(n, Layout::Raid4, 4096), &[]);
        same(&mut a, &image);
    }
    for layout in SIX {
        for n in [4usize, 5, 6] {
            for stripe in [4096usize, 16384] {
                let mut a = build(&image, &spec(n, layout, stripe), &[]);
                same(&mut a, &image);
            }
        }
    }
}

#[test]
fn the_5_disk_raid6_left_symmetric_is_laid_out_as_md_does() {
    // by hand: row 0 is Q D0 D1 D2 P, row 1 is D3 D4 D5 P Q (parity P moves from the last disk to the first, Q is the next one after P)
    let mark = |c: u8| vec![c; 512];
    let mut disks: Vec<Vec<u8>> = (0..5).map(|_| vec![0u8; 1024]).collect();
    let put = |disks: &mut Vec<Vec<u8>>, pos: usize, row: usize, v: u8| disks[pos][row * 512..(row + 1) * 512].copy_from_slice(&mark(v));
    for (pos, row, v) in [(1, 0, 1u8), (2, 0, 2), (3, 0, 3), (0, 1, 4), (1, 1, 5), (2, 1, 6)] {
        put(&mut disks, pos, row, v);
    }
    let list: Vec<Option<MemSource>> = disks.into_iter().map(|d| Some(MemSource(d))).collect();
    let mut a = RaidSource::new(list, Raid::new(Layout::Raid6LeftSymmetric, 512, vec![0, 1, 2, 3, 4])).unwrap();
    let mut got = vec![0u8; 6 * 512];
    a.read_at(0, &mut got).unwrap();
    for c in 0..6 {
        assert!(got[c * 512..(c + 1) * 512].iter().all(|&b| b as usize == c + 1), "chunk {c}");
    }
}

#[test]
fn raid4_keeps_its_parity_on_the_last_disk() {
    let image = volume();
    let disks = cut_with(&image, &spec(4, Layout::Raid4, 4096));
    // the last disk is the XOR of the other three, in every row
    for at in (0..disks[0].len()).step_by(997) {
        assert_eq!(disks[3][at], disks[0][at] ^ disks[1][at] ^ disks[2][at]);
    }
}

#[test]
fn raid6_survives_the_loss_of_any_one_disk() {
    let image = volume();
    for layout in SIX {
        for n in [4usize, 5, 6] {
            for missing in 0..n {
                let mut a = build(&image, &spec(n, layout, 4096), &[missing]);
                same(&mut a, &image);
            }
        }
    }
}

#[test]
fn raid6_survives_the_loss_of_any_two_disks() {
    let image = volume();
    for layout in SIX {
        for n in [4usize, 5, 6] {
            for a in 0..n {
                for b in a + 1..n {
                    let mut arr = build(&image, &spec(n, layout, 4096), &[a, b]);
                    same(&mut arr, &image);
                }
            }
        }
    }
}

#[test]
fn raid4_survives_the_loss_of_any_one_disk_the_parity_one_included() {
    let image = volume();
    for missing in 0..4 {
        let mut a = build(&image, &spec(4, Layout::Raid4, 4096), &[missing]);
        same(&mut a, &image);
    }
}

#[test]
fn a_parity_that_moves_every_few_rows_reads_back() {
    let image = volume();
    for (layout, n) in [(Layout::Raid5LeftSymmetric, 4usize), (Layout::Raid6LeftSymmetric, 5), (Layout::Raid6RightAsymmetric, 5)] {
        for delay in [2usize, 3, 7] {
            let s = Spec { delay, ..spec(n, layout, 4096) };
            same(&mut build(&image, &s, &[]), &image);
            same(&mut build(&image, &s, &[1]), &image);
        }
    }
}

#[test]
fn disks_that_start_with_a_metadata_area_read_back() {
    let image = volume();
    for layout in [Layout::Raid0, Layout::Raid4, Layout::Raid5LeftSymmetric, Layout::Raid6LeftSymmetric] {
        let s = Spec { data_offset: 1 << 20, ..spec(5, layout, 16384) };
        same(&mut build(&image, &s, &[]), &image);
    }
    // without telling the offset the array is garbage, which is what detection must rule out
    let s = Spec { data_offset: 1 << 20, ..spec(4, Layout::Raid5LeftSymmetric, 16384) };
    let disks = cut_with(&image, &s);
    let list: Vec<Option<MemSource>> = disks.into_iter().map(|d| Some(MemSource(d))).collect();
    let mut wrong = RaidSource::new(list, Raid::new(Layout::Raid5LeftSymmetric, 16384, vec![0, 1, 2, 3])).unwrap();
    let mut b = vec![0u8; 4096];
    wrong.read_at(0, &mut b).unwrap();
    assert!(b != image[..4096], "the metadata area is not the volume");
}

#[test]
fn a_jbod_is_the_disks_one_after_another() {
    let image = volume();
    let n = 4;
    let s = spec(n, Layout::Jbod, 4096);
    let mut a = build(&image, &s, &[]);
    same(&mut a, &image);
    // a read that starts on one disk and ends on the next
    let disks = cut_with(&image, &s);
    let first = disks[0].len();
    let mut b = vec![0u8; 3000];
    a.read_at(first as u64 - 1500, &mut b).unwrap();
    assert_eq!(b, &image[first - 1500..first + 1500]);
    // in another order, with an offset
    let s2 = Spec { order: vec![2, 0, 3, 1], data_offset: 1 << 20, ..spec(n, Layout::Jbod, 4096) };
    same(&mut build(&image, &s2, &[]), &image);
}

#[test]
fn a_jbod_cannot_lose_a_disk() {
    let image = volume();
    let disks = cut_with(&image, &spec(3, Layout::Jbod, 4096));
    let list = vec![Some(MemSource(disks[0].clone())), None, Some(MemSource(disks[2].clone()))];
    assert!(RaidSource::new(list, Raid::new(Layout::Jbod, 4096, vec![0, 1, 2])).is_err());
}

#[test]
fn what_a_level_cannot_rebuild_is_refused() {
    let m = || Some(MemSource(vec![0u8; 1 << 16]));
    let mk = |layout, order: Vec<usize>, d: Vec<Option<MemSource>>| RaidSource::new(d, Raid::new(layout, 4096, order));
    assert!(mk(Layout::Raid6LeftSymmetric, vec![0, 1, 2], vec![m(), m(), m()]).is_err(), "RAID 6 on three disks");
    assert!(mk(Layout::Raid6LeftSymmetric, vec![0, 1, 2, 3], vec![m(), None, None, None]).is_err(), "RAID 6 with three missing");
    assert!(mk(Layout::Raid6LeftSymmetric, vec![0, 1, 2, 3], vec![m(), None, None, m()]).is_ok(), "RAID 6 with two missing");
    assert!(mk(Layout::Raid4, vec![0, 1], vec![m(), m()]).is_err(), "RAID 4 on two disks");
    assert!(mk(Layout::Raid4, vec![0, 1, 2], vec![m(), None, None]).is_err(), "RAID 4 with two missing");
    assert!(RaidSource::new(vec![m(), m(), m()], Raid { delay: 0, ..Raid::new(Layout::Raid5LeftSymmetric, 4096, vec![0, 1, 2]) }).is_err(), "a delay of zero");
}

#[test]
fn a_read_error_on_a_disk_that_is_there_is_rebuilt_from_parity() {
    let image = volume();
    for layout in [Layout::Raid5LeftSymmetric, Layout::Raid4, Layout::Raid6LeftSymmetric] {
        let n = if layout == Layout::Raid6LeftSymmetric { 5 } else { 4 };
        let s = spec(n, layout, 4096);
        let disks = cut_with(&image, &s);
        // one stretch of disk 1 cannot be read
        let list: Vec<Option<Failing<MemSource>>> = disks.into_iter().enumerate().map(|(i, d)| Some(Failing { inner: MemSource(d), bad: if i == 1 { vec![(40_000, 9_000)] } else { vec![] } })).collect();
        let mut a = RaidSource::new(list, Raid::new(layout, 4096, s.order.clone())).unwrap();
        let mut got = vec![0u8; image.len()];
        a.read_at(0, &mut got).unwrap();
        assert!(got == image, "{layout:?}: the unreadable part must come back from parity");
    }
    // RAID 0 has nothing to rebuild from
    let s = spec(3, Layout::Raid0, 4096);
    let disks = cut_with(&image, &s);
    let list: Vec<Option<Failing<MemSource>>> = disks.into_iter().enumerate().map(|(i, d)| Some(Failing { inner: MemSource(d), bad: if i == 1 { vec![(40_000, 100)] } else { vec![] } })).collect();
    let mut a = RaidSource::new(list, Raid::new(Layout::Raid0, 4096, vec![0, 1, 2])).unwrap();
    let mut got = vec![0u8; image.len()];
    assert!(a.read_at(0, &mut got).is_err());
}

#[test]
fn too_many_failures_at_once_are_an_error_not_wrong_data() {
    let image = volume();
    // RAID 5 with a disk gone and a bad stretch on another: the row cannot be rebuilt
    let s = spec(4, Layout::Raid5LeftSymmetric, 4096);
    let disks = cut_with(&image, &s);
    let list: Vec<Option<Failing<MemSource>>> = disks.into_iter().enumerate().map(|(i, d)| (i != 2).then_some(Failing { inner: MemSource(d), bad: if i == 1 { vec![(0, 1 << 20)] } else { vec![] } })).collect();
    let mut a = RaidSource::new(list, Raid::new(Layout::Raid5LeftSymmetric, 4096, vec![0, 1, 2, 3])).unwrap();
    let mut got = vec![0u8; 4096];
    let r = (0..40u64).map(|k| a.read_at(k * 4096, &mut got)).any(|r| r.is_err());
    assert!(r, "some row has both a gone disk and an unreadable one");
}

fn detect_spec(image: &[u8], s: &Spec, missing: Option<usize>) -> Vec<(Raid, u32)> {
    let disks = cut_with(image, s);
    let make = move |i: usize| -> std::io::Result<MemSource> { Ok(MemSource(disks[i].clone())) };
    detect(&make, s.n, missing, &volume_score).unwrap()
}

#[test]
fn detection_finds_raid6_raid4_and_jbod() {
    let image = volume();
    for (layout, n) in [(Layout::Raid6LeftSymmetric, 4usize), (Layout::Raid6RightAsymmetric, 5), (Layout::Raid4, 3), (Layout::Jbod, 3)] {
        let s = Spec { order: (0..n).rev().collect(), ..spec(n, layout, 16384) };
        let started = std::time::Instant::now();
        let ranked = detect_spec(&image, &s, None);
        assert!(!ranked.is_empty(), "{layout:?}: nothing scored");
        let best = &ranked[0].0;
        assert_eq!((best.layout, &best.order), (layout, &s.order), "{layout:?}: {ranked:?}");
        if layout != Layout::Jbod {
            assert_eq!(best.stripe, 16384);
        }
        assert!(started.elapsed().as_secs() < 20, "{layout:?} took {:?}", started.elapsed());
    }
}

#[test]
fn detection_finds_a_data_offset() {
    let image = volume();
    let s = Spec { data_offset: 2048 * 512, ..spec(4, Layout::Raid5LeftSymmetric, 16384) };
    let ranked = detect_spec(&image, &s, None);
    let best = &ranked[0].0;
    assert_eq!((best.layout, best.stripe, best.data_offset), (Layout::Raid5LeftSymmetric, 16384, 2048 * 512), "{ranked:?}");
}

#[test]
fn detection_with_a_disk_missing_in_raid6() {
    let image = volume();
    // one missing disk is the case detect() handles by an argument: RAID 6 with one gone
    let s = spec(5, Layout::Raid6LeftSymmetric, 16384);
    let ranked = detect_spec(&image, &s, Some(3));
    assert_eq!(ranked[0].0.layout, Layout::Raid6LeftSymmetric, "{ranked:?}");
}

#[test]
fn layouts_have_names_that_read_back() {
    for l in [Layout::Raid0, Layout::Raid1, Layout::Jbod, Layout::Raid4, Layout::Raid5LeftSymmetric, Layout::Raid6RightAsymmetric] {
        assert_eq!(Layout::from_name(l.name()), Some(l));
    }
    assert_eq!(Layout::from_name("raid7"), None);
}
