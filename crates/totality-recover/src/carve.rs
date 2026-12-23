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
            let Some(sig) = SIGS.iter().find(|s| head.starts_with(s.magic)) else {
                k += 1;
                continue;
            };
            // read on from here: as far as the file may go, but not into clusters that are in use
            let first = map.start + ci * map.cluster;
            let mut room = 0u64;
            while ci + room < map.count && room * map.cluster < sig.max && !map.is_used(ci + room) {
                room += 1;
            }
            let want = (room * map.cluster).min(end_of_source.saturating_sub(first)) as usize;
            let mut data = vec![0u8; want];
            if src.read_at(first, &mut data).is_err() {
                k += 1;
                continue;
            }
            match end_of(sig.ext, &data) {
                Some(len) if len > 16 => {
                    let ext = if sig.ext == "zip" { zip_kind(&data[..len]) } else { sig.ext };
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
    fn pdf_ends_after_eof_marker() {
        let d = b"%PDF-1.4 stuff %%EOF\nmore bytes";
        assert_eq!(end_of("pdf", d), Some(21));
    }
}
