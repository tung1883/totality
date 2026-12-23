//! Saves a scan to a text file and reads it back, so a long search over a big disk never has to be repeated.
use crate::{Data, Found, Rating, Run, Scan};
use std::io::{self, BufRead, Write};

const MAGIC: &str = "TOTALITY-SCAN 1";

pub(crate) fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\t' => o.push_str("\\t"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            c => o.push(c),
        }
    }
    o
}

pub(crate) fn unesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('t') => o.push('\t'),
            Some('n') => o.push('\n'),
            Some('r') => o.push('\r'),
            Some(x) => o.push(x),
            None => {}
        }
    }
    o
}

fn rating_word(r: Rating) -> &'static str {
    r.word()
}

fn rating_from(s: &str) -> Rating {
    match s {
        "intact" => Rating::Intact,
        "likely" => Rating::Likely,
        "partly" => Rating::Partly,
        "overwritten" => Rating::Overwritten,
        _ => Rating::Unknown,
    }
}

fn encode_runs(runs: &[Run]) -> String {
    runs.iter().map(|r| format!("{}:{}:{}", r.vcn, r.lcn.map_or("-".to_string(), |l| l.to_string()), r.len)).collect::<Vec<_>>().join(",")
}

fn decode_runs(rest: &str) -> io::Result<Vec<Run>> {
    let mut runs = Vec::new();
    for part in rest.split(',').filter(|p| !p.is_empty()) {
        let f: Vec<&str> = part.split(':').collect();
        if f.len() != 3 {
            return Err(bad("bad run"));
        }
        runs.push(Run {
            vcn: f[0].parse().map_err(|_| bad("bad run"))?,
            lcn: if f[1] == "-" { None } else { Some(f[1].parse().map_err(|_| bad("bad run"))?) },
            len: f[2].parse().map_err(|_| bad("bad run"))?,
        });
    }
    Ok(runs)
}

fn encode_data(d: &Data) -> String {
    match d {
        Data::None => "none".into(),
        Data::Resident(b) => format!("res:{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
        Data::Runs(runs) => format!("runs:{}", encode_runs(runs)),
        Data::Compressed { runs, unit } => format!("lznt1:{unit};{}", encode_runs(runs)),
        Data::Span { offset } => format!("span:{offset}"),
        Data::Unsupported(why) => format!("unsup:{}", esc(why)),
    }
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn decode_data(s: &str) -> io::Result<Data> {
    if s == "none" {
        return Ok(Data::None);
    }
    let (kind, rest) = s.split_once(':').ok_or_else(|| bad("bad data field"))?;
    Ok(match kind {
        "res" => {
            let mut v = Vec::with_capacity(rest.len() / 2);
            for i in (0..rest.len()).step_by(2) {
                v.push(u8::from_str_radix(rest.get(i..i + 2).ok_or_else(|| bad("bad hex"))?, 16).map_err(|_| bad("bad hex"))?);
            }
            Data::Resident(v)
        }
        "runs" => Data::Runs(decode_runs(rest)?),
        "lznt1" => {
            let (unit, runs) = rest.split_once(';').ok_or_else(|| bad("bad compressed data field"))?;
            let unit: u32 = unit.parse().map_err(|_| bad("bad compression unit"))?;
            if unit == 0 || unit > 1 << 16 {
                return Err(bad("bad compression unit"));
            }
            Data::Compressed { runs: decode_runs(runs)?, unit }
        }
        "span" => Data::Span { offset: rest.parse().map_err(|_| bad("bad span"))? },
        // the reasons are fixed texts of this program; a text read back is kept for the life of the process
        "unsup" => Data::Unsupported(Box::leak(unesc(rest).into_boxed_str())),
        _ => return Err(bad("unknown data kind")),
    })
}

pub fn save(scan: &Scan, w: &mut impl Write) -> io::Result<()> {
    writeln!(w, "{MAGIC}")?;
    writeln!(w, "S\t{}\t{}", scan.records, scan.damaged_records)?;
    for f in &scan.items {
        writeln!(
            w,
            "I\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            f.id,
            esc(&f.path),
            esc(&f.name),
            f.size,
            f.mtime,
            f.is_dir as u8,
            f.deleted as u8,
            rating_word(f.rating),
            esc(&f.note),
            encode_data(&f.data)
        )?;
    }
    Ok(())
}

pub fn load(r: impl BufRead) -> io::Result<Scan> {
    let mut lines = r.lines();
    if lines.next().transpose()?.as_deref() != Some(MAGIC) {
        return Err(bad("not a saved scan of this program"));
    }
    let mut scan = Scan::default();
    for line in lines {
        let line = line?;
        let f: Vec<&str> = line.split('\t').collect();
        match f.first().copied() {
            Some("S") if f.len() == 3 => {
                scan.records = f[1].parse().map_err(|_| bad("bad summary"))?;
                scan.damaged_records = f[2].parse().map_err(|_| bad("bad summary"))?;
            }
            Some("I") if f.len() == 11 => scan.items.push(Found {
                id: f[1].parse().map_err(|_| bad("bad id"))?,
                path: unesc(f[2]),
                name: unesc(f[3]),
                size: f[4].parse().map_err(|_| bad("bad size"))?,
                mtime: f[5].parse().map_err(|_| bad("bad time"))?,
                is_dir: f[6] == "1",
                deleted: f[7] == "1",
                rating: rating_from(f[8]),
                note: unesc(f[9]),
                data: decode_data(f[10])?,
            }),
            Some("") | None => {}
            _ => return Err(bad("unknown line in the saved scan")),
        }
    }
    Ok(scan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_survives_saving() {
        let item = |id, data| Found { id, path: format!("a\tb/n{id}\\x"), name: "n\nx".into(), size: 7, mtime: -5, is_dir: false, deleted: true, rating: Rating::Likely, note: "t\tt".into(), data };
        let scan = Scan {
            items: vec![
                item(1, Data::None),
                item(2, Data::Resident(vec![0, 255, 16])),
                item(3, Data::Runs(vec![Run { vcn: 0, lcn: Some(9), len: 2 }, Run { vcn: 2, lcn: None, len: 1 }])),
                item(4, Data::Span { offset: 4096 }),
                item(5, Data::Unsupported("compressed")),
                item(6, Data::Compressed { runs: vec![Run { vcn: 0, lcn: Some(100), len: 5 }, Run { vcn: 5, lcn: None, len: 11 }], unit: 16 }),
            ],
            records: 10,
            damaged_records: 2,
            unreadable_bytes: 0,
        };
        let mut bytes = Vec::new();
        save(&scan, &mut bytes).unwrap();
        let back = load(io::Cursor::new(bytes)).unwrap();
        assert_eq!(back.records, 10);
        assert_eq!(back.damaged_records, 2);
        assert_eq!(back.items.len(), scan.items.len());
        for (a, b) in scan.items.iter().zip(&back.items) {
            assert_eq!((a.id, &a.path, &a.name, a.size, a.mtime, a.rating, &a.note), (b.id, &b.path, &b.name, b.size, b.mtime, b.rating, &b.note));
            assert_eq!(format!("{:?}", a.data), format!("{:?}", b.data));
        }
    }

    #[test]
    fn a_foreign_file_is_refused() {
        assert!(load(io::Cursor::new(b"hello\n".to_vec())).is_err());
    }
}
