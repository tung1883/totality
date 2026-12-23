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
}
