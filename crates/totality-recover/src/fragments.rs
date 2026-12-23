//! Where a file's bytes lie on the source: a list of byte ranges, merged where they touch. DMDE offers the same as a "sector list": it
//! lets another program copy just those sectors (a partial clone), or find which recovered files touch unreadable stretches of a
//! disk (the bad-sector log written by `image`). Ranges are on the volume's source; add the volume's start to get disk positions.
use crate::{Data, Run};
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fragment {
    pub offset: u64,
    pub len: u64,
}

/// The ranges of a file. `unit` is the size of one cluster (or block) of the file system, and a cluster `c` lies at byte `base + c * unit`.
/// Holes (sparse parts) are not on the disk and are left out. The last range stops at the file's size, except for compressed files, whose
/// clusters are listed whole (their size on disk has no relation to the size of the file).
pub fn of_data(data: &Data, size: u64, unit: u64, base: i64) -> io::Result<Vec<Fragment>> {
    let from_runs = |runs: &[Run], clip: bool| -> Vec<Fragment> {
        let mut out: Vec<Fragment> = Vec::new();
        for r in runs {
            let Some(lcn) = r.lcn else { continue };
            let (mut from, mut to) = (r.vcn * unit, (r.vcn + r.len) * unit);
            if clip {
                to = to.min(size);
                if from >= to {
                    continue;
                }
            }
            // the disk position of the first byte of the part kept
            let start = base + (lcn * unit) as i64 + (from - r.vcn * unit) as i64;
            from = from.min(to);
            let (offset, len) = (start.max(0) as u64, to - from);
            match out.last_mut() {
                Some(l) if l.offset + l.len == offset => l.len += len,
                _ => out.push(Fragment { offset, len }),
            }
        }
        out
    };
    match data {
        Data::Runs(runs) => Ok(from_runs(runs, true)),
        Data::Compressed { runs, .. } => Ok(from_runs(runs, false)),
        Data::Span { offset } => Ok(vec![Fragment { offset: *offset, len: size }]),
        Data::None | Data::Resident(_) => Ok(Vec::new()),
        Data::Unsupported(why) => Err(io::Error::new(io::ErrorKind::Unsupported, *why)),
    }
}

/// The parts of `fragments` that lie inside any of `ranges` (byte ranges `(start, length)`).
pub fn within(fragments: &[Fragment], ranges: &[(u64, u64)]) -> Vec<Fragment> {
    let mut out = Vec::new();
    for f in fragments {
        for &(s, l) in ranges {
            let (a, b) = (f.offset.max(s), (f.offset + f.len).min(s + l));
            if a < b {
                out.push(Fragment { offset: a, len: b - a });
            }
        }
    }
    out.sort_by_key(|f| f.offset);
    out
}

/// `A-B,C-D,...` in sectors (both ends included, as sector lists are written), or `A..B` with the end excluded in bytes: returns byte ranges.
pub fn parse_ranges(s: &str, sector: u64, in_bytes: bool) -> Result<Vec<(u64, u64)>, String> {
    let mut out = Vec::new();
    for part in s.split(',').filter(|p| !p.trim().is_empty()) {
        let part = part.trim();
        let (a, b) = part.split_once('-').ok_or_else(|| format!("'{part}' is not A-B"))?;
        let num = |x: &str| x.trim().parse::<u64>().map_err(|_| format!("'{x}' is not a number"));
        let (a, b) = (num(a)?, num(b)?);
        if b < a {
            return Err(format!("the range '{part}' runs backwards"));
        }
        out.push(if in_bytes { (a, b - a + 1) } else { (a * sector, (b - a + 1) * sector) });
    }
    Ok(out)
}

/// The log `image` writes beside an image: one line per unreadable stretch, "start length" in bytes.
pub fn parse_bad_log(text: &str) -> Result<Vec<(u64, u64)>, String> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let mut w = l.split_whitespace();
            match (w.next().and_then(|x| x.parse().ok()), w.next().and_then(|x| x.parse().ok()), w.next()) {
                (Some(s), Some(n), None) => Ok((s, n)),
                _ => Err(format!("'{l}' is not 'start length'")),
            }
        })
        .collect()
}

pub struct Row {
    pub path: String,
    pub size: u64,
    pub fragments: Vec<Fragment>,
}

/// How the lists are shown: in sectors of `sector` bytes (first sector, how many) or in bytes (offset, length).
#[derive(Clone, Copy)]
pub enum Unit {
    Sectors(u64),
    Bytes,
}

impl Unit {
    fn span(self, f: &Fragment) -> (u64, u64) {
        match self {
            Unit::Sectors(s) => (f.offset / s, (f.offset + f.len).div_ceil(s) - f.offset / s),
            Unit::Bytes => (f.offset, f.len),
        }
    }
}

pub fn format_text(rows: &[Row], unit: Unit) -> String {
    let mut s = String::new();
    for r in rows {
        s += &format!("{}  ({} bytes)\n", r.path, r.size);
        if r.fragments.is_empty() {
            s += "    no clusters of its own (the data is inside the file's record, or empty)\n";
        }
        for f in &r.fragments {
            let (a, n) = unit.span(f);
            s += &match unit {
                Unit::Sectors(_) => format!("    sectors {a}-{} ({n})\n", a + n - 1),
                Unit::Bytes => format!("    bytes {a}-{} ({n})\n", a + n - 1),
            };
        }
    }
    s
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn format_csv(rows: &[Row], unit: Unit) -> String {
    let mut s = match unit {
        Unit::Sectors(_) => "path,size,first_sector,sector_count\n".to_string(),
        Unit::Bytes => "path,size,offset,length\n".to_string(),
    };
    for r in rows {
        for f in &r.fragments {
            let (a, n) = unit.span(f);
            s += &format!("{},{},{a},{n}\n", csv_field(&r.path), r.size);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(vcn: u64, lcn: Option<u64>, len: u64) -> Run {
        Run { vcn, lcn, len }
    }

    #[test]
    fn runs_become_merged_ranges_cut_at_the_size() {
        // three runs: the first two touch on the disk, a hole, then a run elsewhere; the file is 10 clusters of 100 bytes minus 30
        let d = Data::Runs(vec![run(0, Some(10), 2), run(2, Some(12), 3), run(5, None, 2), run(7, Some(50), 3)]);
        let f = of_data(&d, 970, 100, 0).unwrap();
        assert_eq!(f, [Fragment { offset: 1000, len: 500 }, Fragment { offset: 5000, len: 270 }]);
    }

    #[test]
    fn a_base_shifts_every_range_and_may_be_negative() {
        let d = Data::Runs(vec![run(0, Some(2), 1)]);
        // FAT: the data area starts before cluster 2's nominal place when it is smaller than two clusters
        assert_eq!(of_data(&d, 100, 100, -100).unwrap(), [Fragment { offset: 100, len: 100 }]);
        assert_eq!(of_data(&d, 100, 100, 1000).unwrap(), [Fragment { offset: 1200, len: 100 }]);
    }

    #[test]
    fn other_kinds_of_data() {
        assert!(of_data(&Data::None, 0, 4096, 0).unwrap().is_empty());
        assert!(of_data(&Data::Resident(vec![1, 2, 3]), 3, 4096, 0).unwrap().is_empty());
        assert_eq!(of_data(&Data::Span { offset: 777 }, 50, 4096, 0).unwrap(), [Fragment { offset: 777, len: 50 }]);
        assert!(of_data(&Data::Unsupported("encrypted"), 10, 4096, 0).is_err());
        // a compressed file lists the clusters it occupies, not a size of its own
        let c = Data::Compressed { runs: vec![run(0, Some(5), 3), run(3, None, 13)], unit: 16 };
        assert_eq!(of_data(&c, 65536, 4096, 0).unwrap(), [Fragment { offset: 5 * 4096, len: 3 * 4096 }]);
    }

    #[test]
    fn ranges_are_cut_to_what_lies_inside() {
        let f = [Fragment { offset: 1000, len: 500 }, Fragment { offset: 5000, len: 300 }];
        assert_eq!(within(&f, &[(1200, 100), (5250, 1000)]), [Fragment { offset: 1200, len: 100 }, Fragment { offset: 5250, len: 50 }]);
        assert!(within(&f, &[(0, 1000), (1500, 3500)]).is_empty(), "touching is not overlapping");
    }

    #[test]
    fn range_text_is_parsed_in_sectors_or_bytes() {
        assert_eq!(parse_ranges("2-3, 10-10", 512, false).unwrap(), [(1024, 1024), (5120, 512)]);
        assert_eq!(parse_ranges("100-199", 512, true).unwrap(), [(100, 100)]);
        assert!(parse_ranges("5-3", 512, false).is_err());
        assert!(parse_ranges("a-b", 512, false).is_err());
        assert!(parse_ranges("7", 512, false).is_err());
    }

    #[test]
    fn the_bad_log_of_image_reads_back() {
        assert_eq!(parse_bad_log("4096 8192\n40960 512\n").unwrap(), [(4096, 8192), (40960, 512)]);
        assert!(parse_bad_log("12\n").is_err());
        assert!(parse_bad_log("1 2 3\n").is_err());
    }

    #[test]
    fn the_two_formats() {
        let rows = vec![Row { path: "a/b, c.txt".into(), size: 1200, fragments: vec![Fragment { offset: 1000, len: 600 }, Fragment { offset: 8192, len: 512 }] }, Row { path: "small".into(), size: 5, fragments: vec![] }];
        let t = format_text(&rows, Unit::Sectors(512));
        assert!(t.contains("a/b, c.txt  (1200 bytes)\n    sectors 1-3 (3)\n    sectors 16-16 (1)\n"), "{t}");
        assert!(t.contains("small  (5 bytes)\n    no clusters of its own"));
        let c = format_csv(&rows, Unit::Sectors(512));
        assert_eq!(c, "path,size,first_sector,sector_count\n\"a/b, c.txt\",1200,1,3\n\"a/b, c.txt\",1200,16,1\n");
        assert_eq!(format_csv(&rows, Unit::Bytes), "path,size,offset,length\n\"a/b, c.txt\",1200,1000,600\n\"a/b, c.txt\",1200,8192,512\n");
    }
}
