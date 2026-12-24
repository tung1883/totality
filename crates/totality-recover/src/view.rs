//! Two plain-text views of a disk: the bytes at a place (hex), and which parts of a volume are in use (usage map).
use crate::carve::CarveMap;
use crate::source::Source;
use std::io;

/// `length` bytes from `offset`, 16 to a line: offset, hex bytes, printable characters. Reads whole lines; the last one may be short.
pub fn hexdump<S: Source + ?Sized>(src: &mut S, offset: u64, length: u64) -> io::Result<String> {
    let total = src.len();
    if offset >= total {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("offset {offset} is past the end ({total})")));
    }
    let length = length.min(total - offset).min(1 << 20) as usize;
    let mut buf = vec![0u8; length];
    src.read_at(offset, &mut buf)?;
    let mut out = String::new();
    for (i, line) in buf.chunks(16).enumerate() {
        out.push_str(&format!("{:010x}  ", offset + (i * 16) as u64));
        for j in 0..16 {
            match line.get(j) {
                Some(b) => out.push_str(&format!("{b:02x} ")),
                None => out.push_str("   "),
            }
            if j == 7 {
                out.push(' ');
            }
        }
        out.push_str(" |");
        out.extend(line.iter().map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { '.' }));
        out.push_str("|\n");
    }
    Ok(out)
}

/// A picture of the volume in `width` columns: each character is a stretch of clusters, `#` mostly used, `+` half, `-` a few,
/// `.` all free. Then how many bytes one character stands for.
pub fn usage_map(map: &CarveMap, width: usize) -> String {
    let width = width.max(8);
    let rows = (map.count as usize).div_ceil(width * 64).max(1);
    let cells = width * rows;
    let per = map.count.div_ceil(cells as u64).max(1);
    let mut out = String::new();
    let mut used_total = 0u64;
    for r in 0..rows {
        for c in 0..width {
            let from = (r * width + c) as u64 * per;
            if from >= map.count {
                out.push(' ');
                continue;
            }
            let to = (from + per).min(map.count);
            let used = (from..to).filter(|&i| map.used.get((i / 8) as usize).is_some_and(|b| b >> (i % 8) & 1 != 0)).count() as u64;
            used_total += used;
            let share = used * 100 / (to - from);
            out.push(match share {
                0 if used == 0 => '.',
                0..=24 => '-',
                25..=74 => '+',
                _ => '#',
            });
        }
        out.push('\n');
    }
    out.push_str(&format!("one character = {} cluster(s) of {} bytes ({} bytes); {} of {} clusters in use\n", per, map.cluster, per * map.cluster, used_total, map.count));
    out
}

/// How many of the bits `from..to` (bit i = byte i/8, bit i%8) are set; whole bytes are counted at once.
pub fn count_set(bits: &[u8], from: u64, to: u64) -> u64 {
    let to = to.min(bits.len() as u64 * 8);
    if from >= to {
        return 0;
    }
    let (fb, tb) = ((from / 8) as usize, ((to - 1) / 8) as usize);
    let mask = |lo: u64, hi: u64| -> u8 { (((1u16 << (hi - lo)) - 1) << lo) as u8 }; // bits lo..hi of one byte
    if fb == tb {
        return (bits[fb] & mask(from % 8, (to - 1) % 8 + 1)).count_ones() as u64;
    }
    let mut n = (bits[fb] & mask(from % 8, 8)).count_ones() as u64 + (bits[tb] & mask(0, (to - 1) % 8 + 1)).count_ones() as u64;
    n += bits[fb + 1..tb].iter().map(|b| b.count_ones() as u64).sum::<u64>();
    n
}

/// The volume as `cells` stretches of clusters, each with the share of its clusters that are in use (0.0 to 1.0): the data of the usage strip.
/// Stretches differ by at most one cluster in size; fewer clusters than cells give fewer cells.
pub fn usage_cells(map: &CarveMap, cells: usize) -> Vec<f32> {
    let cells = (cells.max(1) as u64).min(map.count.max(1));
    (0..cells)
        .map(|i| {
            let (from, to) = (i * map.count / cells, (i + 1) * map.count / cells);
            if to <= from { 0.0 } else { count_set(&map.used, from, to) as f32 / (to - from) as f32 }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem(Vec<u8>);
    impl Source for Mem {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            buf.copy_from_slice(&self.0[off as usize..off as usize + buf.len()]);
            Ok(())
        }
    }

    #[test]
    fn hexdump_layout() {
        let mut d = vec![0u8; 40];
        d[16..21].copy_from_slice(b"hello");
        d[21] = 0xFF;
        let text = hexdump(&mut Mem(d), 16, 20).unwrap();
        assert_eq!(text, "0000000010  68 65 6c 6c 6f ff 00 00  00 00 00 00 00 00 00 00  |hello...........|\n0000000020  00 00 00 00                                       |....|\n");
        assert!(hexdump(&mut Mem(vec![0; 4]), 9, 1).is_err());
    }

    #[test]
    fn usage_map_shows_used_and_free_stretches() {
        // 1024 clusters: the first 256 used, then 256 free, then every other cluster used, then free
        let mut used = vec![0u8; 128];
        for i in 0..1024u64 {
            let on = i < 256 || (512..768).contains(&i) && i % 2 == 0;
            if on {
                used[(i / 8) as usize] |= 1 << (i % 8);
            }
        }
        let text = usage_map(&CarveMap { start: 0, cluster: 4096, count: 1024, used }, 16);
        let first: Vec<&str> = text.lines().collect();
        assert_eq!(first[0], "####....++++....");
        assert!(first[1].starts_with("one character = 64 cluster(s)"), "{}", first[1]);
        assert!(first[1].contains("384 of 1024 clusters in use"), "{}", first[1]);
    }

    #[test]
    fn counting_set_bits_agrees_with_counting_one_by_one() {
        let bits: Vec<u8> = (0..40u32).map(|i| (i.wrapping_mul(2654435761) >> 7) as u8).collect();
        let slow = |from: u64, to: u64| (from..to.min(320)).filter(|&i| bits[(i / 8) as usize] >> (i % 8) & 1 != 0).count() as u64;
        for from in 0..70 {
            for to in 0..340 {
                assert_eq!(count_set(&bits, from, to), slow(from, to), "{from}..{to}");
            }
        }
        assert_eq!(count_set(&[], 0, 10), 0);
    }

    #[test]
    fn usage_cells_are_shares_that_add_up_to_the_map() {
        let used: Vec<u8> = vec![0xFF, 0xFF, 0x00, 0x00, 0x0F, 0x00, 0xFF, 0x01];
        let map = CarveMap { start: 0, cluster: 4096, count: 64, used };
        let want = (0..64u64).filter(|&i| map.used[(i / 8) as usize] >> (i % 8) & 1 != 0).count() as f32 / 64.0;
        for cells in [1, 3, 8, 10, 64, 200] {
            let c = usage_cells(&map, cells);
            assert_eq!(c.len(), cells.min(64));
            assert!(c.iter().all(|&x| (0.0..=1.0).contains(&x)));
            // cells of unequal size: weigh each by the clusters it holds
            let n = c.len() as u64;
            let total: f32 = c.iter().enumerate().map(|(i, x)| x * ((i as u64 + 1) * 64 / n - i as u64 * 64 / n) as f32).sum::<f32>() / 64.0;
            assert!((total - want).abs() < 1e-4, "{cells} cells: {total} vs {want}");
        }
        assert_eq!(usage_cells(&CarveMap { start: 0, cluster: 512, count: 0, used: vec![] }, 10), vec![0.0]);
    }
}
