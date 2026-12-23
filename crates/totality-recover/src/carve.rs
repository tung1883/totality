//! Finds files by what they start with, for when no file system record is left (after a quick format, for example).
//!
//! Only clusters the file system calls free are looked at, and a file is assumed to lie in one piece from the first
//! cluster, because nothing says otherwise. Every hit is rated `Likely` and its name is made up; the copy is then
//! checked inside by [`crate::verify`], which is what tells a whole file from a guess that ran into other data.
use crate::source::Source;
use crate::verify::{crc32, jpeg_end, png_end};
use crate::{Data, Found, Rating};
use std::io;

/// Which clusters are in use, and where the clusters lie on the source.
pub struct CarveMap {
    /// byte offset of cluster index 0
    pub start: u64,
    /// bytes per cluster
    pub cluster: u64,
    /// number of clusters
    pub count: u64,
    /// one bit per cluster index, set = in use
    pub used: Vec<u8>,
}

impl CarveMap {
    fn is_used(&self, i: u64) -> bool {
        self.used.get((i / 8) as usize).is_some_and(|b| b >> (i % 8) & 1 != 0)
    }
}

struct Sig {
    ext: &'static str,
    magic: &'static [u8],
    /// the longest file looked for, in bytes
    max: u64,
}

const MIB: u64 = 1 << 20;
const SIGS: &[Sig] = &[
    Sig { ext: "jpg", magic: &[0xFF, 0xD8, 0xFF], max: 128 * MIB },
    Sig { ext: "png", magic: b"\x89PNG\r\n\x1a\n", max: 128 * MIB },
    Sig { ext: "gif", magic: b"GIF8", max: 64 * MIB },
    Sig { ext: "pdf", magic: b"%PDF-", max: 256 * MIB },
    Sig { ext: "zip", magic: b"PK\x03\x04", max: 512 * MIB },
    Sig { ext: "7z", magic: &[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C], max: 512 * MIB },
];

/// Where the file that starts at `d[0]` ends, if it does.
fn end_of(ext: &str, d: &[u8]) -> Option<usize> {
    match ext {
        "jpg" => jpeg_end(d).ok(),
        "png" => png_end(d).ok(),
        "gif" => gif_end(d),
        "pdf" => {
            let at = d.windows(5).position(|w| w == b"%%EOF")? + 5;
            Some(at + d[at..].iter().take(2).take_while(|&&b| b == b'\r' || b == b'\n').count())
        }
        "zip" => zip_end(d),
        "7z" => {
            let h = d.get(..32)?;
            if crc32(&h[12..32]) != u32::from_le_bytes(h[8..12].try_into().unwrap()) {
                return None;
            }
            let off = u64::from_le_bytes(h[12..20].try_into().unwrap());
            let size = u64::from_le_bytes(h[20..28].try_into().unwrap());
            let end = 32u64.checked_add(off)?.checked_add(size)?;
            (end <= d.len() as u64).then_some(end as usize)
        }
        _ => None,
    }
}

fn gif_end(d: &[u8]) -> Option<usize> {
    let mut i = 13usize;
    let flags = *d.get(10)?;
    if flags & 0x80 != 0 {
        i += 3 * (1 << ((flags & 7) + 1));
    }
    let skip_blocks = |mut i: usize| -> Option<usize> {
        loop {
            let n = *d.get(i)? as usize;
            i += 1;
            if n == 0 {
                return Some(i);
            }
            i += n;
        }
    };
    loop {
        match *d.get(i)? {
            0x3B => return Some(i + 1),
            0x21 => i = skip_blocks(i + 2)?,
            0x2C => {
                let f = *d.get(i + 9)?;
                i += 10;
                if f & 0x80 != 0 {
                    i += 3 * (1 << ((f & 7) + 1));
                }
                i = skip_blocks(i + 1)?;
            }
            _ => return None,
        }
    }
}

/// A ZIP ends with a record that says where its central directory starts; the right one points back to byte 0.
fn zip_end(d: &[u8]) -> Option<usize> {
    let mut from = 0;
    while let Some(p) = d[from..].windows(4).position(|w| w == b"PK\x05\x06") {
        let p = from + p;
        if let Some(e) = d.get(p..p + 22) {
            let cd_size = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
            let cd_off = u32::from_le_bytes(e[16..20].try_into().unwrap()) as usize;
            let comment = u16::from_le_bytes([e[20], e[21]]) as usize;
            if cd_off.checked_add(cd_size) == Some(p) && p + 22 + comment <= d.len() {
                return Some(p + 22 + comment);
            }
        }
        from = p + 1;
    }
    None
}

/// "docx", "xlsx" or "pptx" for an Office file, else "zip".
fn zip_kind(d: &[u8]) -> &'static str {
    let head = &d[..d.len().min(4096)];
    let has = |s: &[u8]| head.windows(s.len()).any(|w| w == s);
    if has(b"[Content_Types].xml") || has(b"_rels/") {
        if has(b"word/") {
            return "docx";
        }
        if has(b"xl/") {
            return "xlsx";
        }
        if has(b"ppt/") {
            return "pptx";
        }
    }
    "zip"
}

/// Searches the free clusters. `progress(done, total)` is in clusters; it returns false to cancel. Hits are listed as deleted files under `$Carved`.
pub fn carve<S: Source>(src: &mut S, map: &CarveMap, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Vec<Found>> {
    carve_with(src, map, &[], progress)
}

/// A file type the user defined, see [`parse_types`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileType {
    pub ext: String,
    pub magic: Vec<u8>,
    /// where in the file the magic bytes sit
    pub at: usize,
    /// the bytes that end the file (the file ends after the first one found)
    pub footer: Option<Vec<u8>>,
    /// or a fixed length
    pub size: Option<u64>,
    /// the longest file looked for
    pub max: u64,
}

fn hex(s: &str) -> Result<Vec<u8>, String> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if s.is_empty() || !s.len().is_multiple_of(2) || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("'{s}' is not hexadecimal bytes"));
    }
    Ok((0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect())
}

fn bytes(s: &str) -> Result<u64, String> {
    let (num, mult) = match s.chars().last() {
        Some('K' | 'k') => (&s[..s.len() - 1], 1u64 << 10),
        Some('M' | 'm') => (&s[..s.len() - 1], 1 << 20),
        Some('G' | 'g') => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    num.parse::<u64>().map(|n| n * mult).map_err(|_| format!("'{s}' is not a size"))
}

/// Reads a list of file types, one per line: `ext=xyz magic=48454144 [at=0] (footer=464F4F54 | size=4096) [max=64M]`.
/// `magic` and `footer` are hexadecimal bytes; a line starting with `#` is a comment. A type needs a footer or a size, so that
/// the search knows where a file ends.
pub fn parse_types(text: &str) -> Result<Vec<FileType>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let err = |m: String| format!("line {}: {m}", n + 1);
        let (mut ext, mut magic, mut at, mut footer, mut size, mut max) = (None, None, 0usize, None, None, 64u64 << 20);
        for word in line.split_whitespace() {
            let (k, v) = word.split_once('=').ok_or_else(|| err(format!("'{word}' is not key=value")))?;
            match k {
                "ext" => ext = Some(v.trim_start_matches('.').to_ascii_lowercase()),
                "magic" => magic = Some(hex(v).map_err(&err)?),
                "at" => at = v.parse().map_err(|_| err(format!("'{v}' is not a number")))?,
                "footer" => footer = Some(hex(v).map_err(&err)?),
                "size" => size = Some(bytes(v).map_err(&err)?),
                "max" => max = bytes(v).map_err(&err)?,
                other => return Err(err(format!("unknown key '{other}'"))),
            }
        }
        let ext = ext.filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric())).ok_or_else(|| err("needs ext=NAME (letters and digits)".into()))?;
        let magic = magic.ok_or_else(|| err("needs magic=HEX".into()))?;
        if footer.is_none() && size.is_none() {
            return Err(err("needs footer=HEX or size=BYTES, so that the end of a file is known".into()));
        }
        out.push(FileType { ext, magic, at, footer, size, max });
    }
    Ok(out)
}

fn custom_end(t: &FileType, data: &[u8]) -> Option<usize> {
    if let Some(size) = t.size {
        return (size as usize <= data.len()).then_some(size as usize);
    }
    let footer = t.footer.as_ref()?;
    let from = t.at + t.magic.len();
    let p = data.get(from..)?.windows(footer.len()).position(|w| w == &footer[..])?;
    Some(from + p + footer.len())
}

/// [`carve`], also looking for the file types in `types` (checked after the built-in ones).
pub fn carve_with<S: Source>(src: &mut S, map: &CarveMap, types: &[FileType], progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Vec<Found>> {
    let mut found: Vec<Found> = Vec::new();
    let end_of_source = src.len();
    let step = (4 * MIB / map.cluster).max(1);
    let mut idx = 0u64;
    let mut serial = 0u64;
    let mut buf = vec![0u8; (step * map.cluster) as usize];
    while idx < map.count {
        let n = step.min(map.count - idx);
        let at = map.start + idx * map.cluster;
        let bytes = (n * map.cluster) as usize;
        if at + bytes as u64 > end_of_source || src.read_at(at, &mut buf[..bytes]).is_err() {
            idx += n;
            continue;
        }
        let mut k = 0u64;
        while k < n {
            let ci = idx + k;
            if map.is_used(ci) {
                k += 1;
                continue;
            }
            let head = &buf[(k * map.cluster) as usize..((k + 1) * map.cluster) as usize];
            let hit: Option<(String, u64, Option<&FileType>)> = SIGS
                .iter()
                .find(|s| head.starts_with(s.magic))
                .map(|s| (s.ext.to_string(), s.max, None))
                .or_else(|| types.iter().find(|t| head.get(t.at..t.at + t.magic.len()) == Some(&t.magic[..])).map(|t| (t.ext.clone(), t.max, Some(t))));
            let Some((sig_ext, sig_max, custom)) = hit else {
                k += 1;
                continue;
            };
            // read on from here: as far as the file may go, but not into clusters that are in use
            let first = map.start + ci * map.cluster;
            let mut room = 0u64;
            while ci + room < map.count && room * map.cluster < sig_max && !map.is_used(ci + room) {
                room += 1;
            }
            let want = (room * map.cluster).min(end_of_source.saturating_sub(first)) as usize;
            let mut data = vec![0u8; want];
            if src.read_at(first, &mut data).is_err() {
                k += 1;
                continue;
            }
            let end = match custom {
                Some(t) => custom_end(t, &data),
                None => end_of(&sig_ext, &data),
            };
            match end {
                Some(len) if len > 16 => {
                    let ext: String = if custom.is_none() && sig_ext == "zip" { zip_kind(&data[..len]).to_string() } else { sig_ext.clone() };
                    serial += 1;
                    let name = format!("{ext}_{serial:06}.{ext}");
                    found.push(Found {
                        id: first,
                        path: format!("$Carved/{ext}/{name}"),
                        name,
                        size: len as u64,
                        mtime: 0,
                        is_dir: false,
                        deleted: true,
                        rating: Rating::Likely,
                        note: "found by its first bytes; the name is made up and the file is assumed to lie in one piece".into(),
                        data: Data::Span { offset: first },
                    });
                    k += (len as u64).div_ceil(map.cluster).max(1);
                }
                _ => k += 1,
            }
        }
        idx += n;
        if !progress(idx, map.count) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gif_with_one_frame() {
        // header, 1x1 logical screen, no colour table, one image descriptor with data, trailer
        let mut g = b"GIF89a".to_vec();
        g.extend_from_slice(&[1, 0, 1, 0, 0, 0, 0]);
        g.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3B]);
        assert_eq!(gif_end(&g), Some(g.len()));
        assert_eq!(gif_end(&g[..g.len() - 2]), None);
    }

    #[test]
    fn file_types_can_be_defined_by_the_user() {
        let types = parse_types("# my formats\next=xyz magic=54585A31 footer=5A595854 max=1M\next=.REC magic=52454331 at=0 size=2K\n").unwrap();
        assert_eq!(types.len(), 2);
        assert_eq!(types[1], FileType { ext: "rec".into(), magic: b"REC1".to_vec(), at: 0, footer: None, size: Some(2048), max: 64 << 20 });
        for bad in ["magic=00", "ext=a magic=00", "ext=a magic=0 size=1", "ext=a magic=00 size=x", "ext=a magic=00 size=1 what=2"] {
            assert!(parse_types(bad).is_err(), "{bad}");
        }
        // an in-memory disk of 512-byte clusters, all free: one "xyz" file with a footer, one "rec" file of fixed size
        let mut disk = vec![0u8; 512 * 64];
        let mut x = b"TXZ1".to_vec();
        x.extend((0u8..200).collect::<Vec<u8>>());
        x.extend(b"ZYXT");
        disk[512 * 3..512 * 3 + x.len()].copy_from_slice(&x);
        disk[512 * 20..512 * 20 + 4].copy_from_slice(b"REC1");
        disk[512 * 20 + 4..512 * 20 + 2048].fill(7);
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
        let map = CarveMap { start: 0, cluster: 512, count: 64, used: vec![0u8; 8] };
        assert!(carve(&mut Mem(disk.clone()), &map, &mut |_, _| true).unwrap().is_empty(), "built-in types alone find nothing here");
        let found = carve_with(&mut Mem(disk), &map, &types, &mut |_, _| true).unwrap();
        let sizes: Vec<(String, u64)> = found.iter().map(|f| (f.path.clone(), f.size)).collect();
        assert_eq!(sizes, vec![("$Carved/xyz/xyz_000001.xyz".to_string(), x.len() as u64), ("$Carved/rec/rec_000002.rec".to_string(), 2048)]);
    }

    #[test]
    fn pdf_ends_after_eof_marker() {
        let d = b"%PDF-1.4 stuff %%EOF\nmore bytes";
        assert_eq!(end_of("pdf", d), Some(21));
    }
}
