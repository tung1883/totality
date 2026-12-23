//! Looks inside a recovered file and says whether it is whole. Knows JPEG, PNG, GIF, PDF, ZIP (and so DOCX and the like)
//! and plain text; anything else is left unchecked. A pass means "the structure and every checksum the format carries
//! are right", not "the picture looks fine".
use std::io;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Verdict {
    /// The format's own structure and checksums all hold.
    Good,
    /// Something is wrong, and what.
    Damaged(String),
    /// The format is not known, but the file holds whole blocks of zeros, which is what erased or never-written space
    /// looks like. A file that really contains such gaps (a disk image) is flagged too, so this is a warning, not a finding.
    Suspect(String),
    /// Not a format this knows, and nothing looked wrong.
    #[default]
    Unchecked,
}

impl Verdict {
    pub fn word(&self) -> &'static str {
        match self {
            Verdict::Good => "verified",
            Verdict::Damaged(_) => "damaged",
            Verdict::Suspect(_) => "suspect",
            Verdict::Unchecked => "unchecked",
        }
    }
}

/// How many whole 4 KB blocks of the file are all zeros (a file shorter than one block counts none).
pub fn zero_blocks(path: &Path) -> io::Result<usize> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut buf = [0u8; 4096];
    let mut n = 0;
    loop {
        let mut got = 0;
        while got < buf.len() {
            match f.read(&mut buf[got..])? {
                0 => break,
                k => got += k,
            }
        }
        if got < buf.len() {
            return Ok(n);
        }
        if buf.iter().all(|&b| b == 0) {
            n += 1;
        }
    }
}

pub fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    !data.iter().fold(!0u32, |c, &b| t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8))
}

/// Checks the file at `path`. `name` is only used for its extension when the bytes do not say what the file is.
pub fn verify_file(path: &Path, name: &str) -> io::Result<Verdict> {
    let len = std::fs::metadata(path)?.len();
    if len > 512 << 20 {
        return Ok(Verdict::Unchecked);
    }
    let data = std::fs::read(path)?;
    Ok(verify_bytes(&data, name))
}

pub fn verify_bytes(data: &[u8], name: &str) -> Verdict {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let result = if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        jpeg(data)
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(data)
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        if data.last() == Some(&0x3B) {
            Ok(())
        } else {
            Err("the GIF has no trailer".to_string())
        }
    } else if data.starts_with(b"%PDF") {
        let tail = &data[data.len().saturating_sub(2048)..];
        if tail.windows(5).any(|w| w == b"%%EOF") {
            Ok(())
        } else {
            Err("the PDF has no %%EOF marker".to_string())
        }
    } else if data.starts_with(b"PK\x03\x04") {
        zip(data)
    } else if let Some(family) = structural_family(data, &ext) {
        match crate::carve::structural_end(family, data) {
            Some(end) if end == data.len() => Ok(()),
            // a program may carry data after its last section (an installer): the structure is fine, the rest is unknown
            Some(end) if family == "exe" && end < data.len() => return Verdict::Unchecked,
            Some(end) => Err(format!("the file's own structure ends at byte {end}, but the file has {} bytes", data.len())),
            None => Err(format!("the {family} structure does not hold together")),
        }
    } else if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "gif" | "pdf" | "zip" | "docx" | "xlsx" | "pptx") {
        Err(format!("a .{ext} file that does not start like one"))
    } else if matches!(ext.as_str(), "txt" | "csv" | "md" | "log" | "json" | "xml" | "html" | "htm" | "ini" | "cfg") {
        text(data)
    } else {
        return Verdict::Unchecked;
    };
    match result {
        Ok(()) => Verdict::Good,
        Err(why) => Verdict::Damaged(why),
    }
}

/// Which of the length-carrying families `data` claims to be, by its first bytes (and, for programs, its name).
fn structural_family(data: &[u8], ext: &str) -> Option<&'static str> {
    if data.starts_with(b"BM") && ext == "bmp" {
        Some("bmp")
    } else if data.starts_with(b"RIFF") && matches!(ext, "wav" | "avi" | "webp") {
        Some("riff")
    } else if data.starts_with(b"SQLite format 3\0") {
        Some("sqlite")
    } else if data.get(4..8) == Some(b"ftyp") {
        Some("mp4")
    } else if data.starts_with(b"OggS") {
        Some("ogg")
    } else if data.starts_with(b"MZ") && matches!(ext, "exe" | "dll" | "sys" | "scr") {
        Some("exe")
    } else {
        None
    }
}

fn text(data: &[u8]) -> Result<(), String> {
    if data.contains(&0) {
        return Err("text with zero bytes".into());
    }
    std::str::from_utf8(data).map(|_| ()).or_else(|_| {
        // legacy 8-bit text is fine as long as it is mostly printable
        let odd = data.iter().filter(|&&b| b < 9 || (b > 13 && b < 32)).count();
        if odd * 50 < data.len().max(1) {
            Ok(())
        } else {
            Err("not text".to_string())
        }
    })
}

fn jpeg(d: &[u8]) -> Result<(), String> {
    let end = jpeg_end(d)?;
    if d[end..].iter().any(|&b| b != 0) {
        return Err("data after the end marker".into());
    }
    Ok(())
}

/// Walks the segments of a JPEG and returns the index just after its end marker.
pub(crate) fn jpeg_end(d: &[u8]) -> Result<usize, String> {
    let mut i = 2usize;
    let mut frames = 0;
    loop {
        // skip fill bytes between segments
        while d.get(i) == Some(&0xFF) && d.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        if d.get(i) != Some(&0xFF) {
            return Err(format!("expected a marker at byte {i}"));
        }
        let Some(&m) = d.get(i + 1) else { return Err("ends inside a marker".into()) };
        i += 2;
        match m {
            0xD9 => {
                return if frames == 0 { Err("no image data before the end marker".into()) } else { Ok(i) };
            }
            0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        let Some(len) = d.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { return Err("ends inside a segment header".into()) };
        if len < 2 || i + len > d.len() {
            return Err(format!("segment 0xFF{m:02X} runs past the end of the file"));
        }
        if matches!(m, 0xC0..=0xC2) {
            frames += 1;
        }
        i += len;
        if m == 0xDA {
            // entropy-coded data: every 0xFF must be followed by 0x00 or a restart marker until the next real marker
            loop {
                let Some(&b) = d.get(i) else { return Err("the image data is cut off".into()) };
                if b != 0xFF {
                    i += 1;
                    continue;
                }
                match d.get(i + 1) {
                    Some(0x00) | Some(0xD0..=0xD7) => i += 2,
                    Some(_) => break,
                    None => return Err("the image data is cut off".into()),
                }
            }
        }
    }
}

fn png(d: &[u8]) -> Result<(), String> {
    let end = png_end(d)?;
    if end == d.len() {
        Ok(())
    } else {
        Err("data after IEND".into())
    }
}

/// Walks the chunks of a PNG, checking each checksum, and returns the index just after IEND.
pub(crate) fn png_end(d: &[u8]) -> Result<usize, String> {
    let mut i = 8usize;
    let mut first = true;
    loop {
        let Some(h) = d.get(i..i + 8) else { return Err("ends before IEND".into()) };
        let len = u32::from_be_bytes(h[..4].try_into().unwrap()) as usize;
        let kind = &h[4..8];
        let end = i + 8 + len;
        let Some(crc) = d.get(end..end + 4) else { return Err(format!("chunk {} is cut off", String::from_utf8_lossy(kind))) };
        if first && kind != b"IHDR" {
            return Err("the first chunk is not IHDR".into());
        }
        first = false;
        if crc32(&d[i + 4..end]) != u32::from_be_bytes(crc.try_into().unwrap()) {
            return Err(format!("chunk {} fails its checksum", String::from_utf8_lossy(kind)));
        }
        i = end + 4;
        if kind == b"IEND" {
            return Ok(i);
        }
    }
}

fn zip(d: &[u8]) -> Result<(), String> {
    let from = d.len().saturating_sub(65_557);
    let eocd = d[from..].windows(4).rposition(|w| w == b"PK\x05\x06").map(|p| p + from).ok_or("no end of central directory (the end of the file is missing)")?;
    let e = d.get(eocd..eocd + 22).ok_or("the end record is cut off")?;
    let count = u16::from_le_bytes([e[10], e[11]]) as usize;
    let cd_size = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
    let cd_off = u32::from_le_bytes(e[16..20].try_into().unwrap()) as usize;
    if cd_off.checked_add(cd_size).is_none_or(|x| x > eocd) {
        return Err("the central directory lies outside the file".into());
    }
    let mut p = cd_off;
    for n in 0..count {
        let c = d.get(p..p + 46).ok_or("the central directory is cut off")?;
        if &c[..4] != b"PK\x01\x02" {
            return Err(format!("entry {n} of the central directory is damaged"));
        }
        let method = u16::from_le_bytes([c[10], c[11]]);
        let crc = u32::from_le_bytes(c[16..20].try_into().unwrap());
        let csize = u32::from_le_bytes(c[20..24].try_into().unwrap()) as usize;
        let usize_ = u32::from_le_bytes(c[24..28].try_into().unwrap()) as usize;
        let (nl, el, cl) = (u16::from_le_bytes([c[28], c[29]]) as usize, u16::from_le_bytes([c[30], c[31]]) as usize, u16::from_le_bytes([c[32], c[33]]) as usize);
        let local = u32::from_le_bytes(c[42..46].try_into().unwrap()) as usize;
        let l = d.get(local..local + 30).ok_or("a local header is outside the file")?;
        if &l[..4] != b"PK\x03\x04" {
            return Err(format!("entry {n} has no local header where the directory says"));
        }
        let start = local + 30 + u16::from_le_bytes([l[26], l[27]]) as usize + u16::from_le_bytes([l[28], l[29]]) as usize;
        let body = d.get(start..start + csize).ok_or_else(|| format!("entry {n}'s data runs past the end of the file"))?;
        let plain = match method {
            0 => body.to_vec(),
            8 => inflate(body, usize_)?,
            _ => {
                p += 46 + nl + el + cl;
                continue; // a method this cannot unpack: the structure is fine, the content is unchecked
            }
        };
        if plain.len() != usize_ || crc32(&plain) != crc {
            return Err(format!("entry {n} fails its checksum"));
        }
        p += 46 + nl + el + cl;
    }
    Ok(())
}

// ---- inflate (RFC 1951), enough to check ZIP entries ----

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u32,
    n: u32,
}

impl Bits<'_> {
    fn need(&mut self, k: u32) -> Result<u32, String> {
        while self.n < k {
            let b = *self.d.get(self.pos).ok_or("the compressed data is cut off")?;
            self.pos += 1;
            self.buf |= (b as u32) << self.n;
            self.n += 8;
        }
        let v = self.buf & ((1u32 << k) - 1);
        self.buf >>= k;
        self.n -= k;
        Ok(v)
    }
}

struct Huff {
    count: [u16; 16],
    symbol: Vec<u16>,
}

fn huff(lengths: &[u8]) -> Huff {
    let mut count = [0u16; 16];
    for &l in lengths {
        count[l as usize] += 1;
    }
    let mut offs = [0u16; 16];
    for i in 1..15 {
        offs[i + 1] = offs[i] + count[i];
    }
    let mut symbol = vec![0u16; lengths.len()];
    for (s, &l) in lengths.iter().enumerate() {
        if l != 0 {
            symbol[offs[l as usize] as usize] = s as u16;
            offs[l as usize] += 1;
        }
    }
    Huff { count, symbol }
}

fn decode(b: &mut Bits, h: &Huff) -> Result<u16, String> {
    let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
    for len in 1..16 {
        code |= b.need(1)? as i32;
        let count = h.count[len] as i32;
        if code - count < first {
            return Ok(h.symbol[(index + (code - first)) as usize]);
        }
        index += count;
        first += count;
        first <<= 1;
        code <<= 1;
    }
    Err("bad compressed data".into())
}

fn inflate(data: &[u8], expect: usize) -> Result<Vec<u8>, String> {
    const LBASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
    const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
    const DBASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
    const DEXT: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
    let mut b = Bits { d: data, pos: 0, buf: 0, n: 0 };
    let mut out: Vec<u8> = Vec::with_capacity(expect.min(1 << 26));
    let limit = expect.max(1);
    loop {
        let last = b.need(1)?;
        match b.need(2)? {
            0 => {
                b.buf = 0;
                b.n = 0;
                let h = b.d.get(b.pos..b.pos + 4).ok_or("the compressed data is cut off")?;
                let len = u16::from_le_bytes([h[0], h[1]]) as usize;
                if u16::from_le_bytes([h[2], h[3]]) != !(len as u16) {
                    return Err("a stored block has a bad length".into());
                }
                let body = b.d.get(b.pos + 4..b.pos + 4 + len).ok_or("the compressed data is cut off")?;
                out.extend_from_slice(body);
                b.pos += 4 + len;
            }
            t @ (1 | 2) => {
                let (lit, dist) = if t == 1 {
                    let mut l = [8u8; 288];
                    l[144..256].fill(9);
                    l[256..280].fill(7);
                    (huff(&l), huff(&[5u8; 30]))
                } else {
                    let (nlen, ndist, ncode) = (b.need(5)? as usize + 257, b.need(5)? as usize + 1, b.need(4)? as usize + 4);
                    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
                    let mut cl = [0u8; 19];
                    for &o in ORDER.iter().take(ncode) {
                        cl[o] = b.need(3)? as u8;
                    }
                    let ch = huff(&cl);
                    let mut lengths = vec![0u8; nlen + ndist];
                    let mut i = 0;
                    while i < nlen + ndist {
                        let sym = decode(&mut b, &ch)?;
                        if sym < 16 {
                            lengths[i] = sym as u8;
                            i += 1;
                        } else {
                            let (prev, rep) = match sym {
                                16 => {
                                    if i == 0 {
                                        return Err("bad code lengths".into());
                                    }
                                    (lengths[i - 1], 3 + b.need(2)? as usize)
                                }
                                17 => (0, 3 + b.need(3)? as usize),
                                _ => (0, 11 + b.need(7)? as usize),
                            };
                            if i + rep > nlen + ndist {
                                return Err("bad code lengths".into());
                            }
                            lengths[i..i + rep].fill(prev);
                            i += rep;
                        }
                    }
                    (huff(&lengths[..nlen]), huff(&lengths[nlen..]))
                };
                loop {
                    let sym = decode(&mut b, &lit)? as usize;
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let s = sym - 257;
                        if s >= 29 {
                            return Err("bad length code".into());
                        }
                        let len = LBASE[s] as usize + b.need(LEXT[s] as u32)? as usize;
                        let ds = decode(&mut b, &dist)? as usize;
                        if ds >= 30 {
                            return Err("bad distance code".into());
                        }
                        let d = DBASE[ds] as usize + b.need(DEXT[ds] as u32)? as usize;
                        if d > out.len() {
                            return Err("a distance reaches before the start".into());
                        }
                        for _ in 0..len {
                            out.push(out[out.len() - d]);
                        }
                    }
                    if out.len() > limit + 258 {
                        return Err("more data than the entry says".into());
                    }
                }
            }
            _ => return Err("a block of unknown type".into()),
        }
        if last == 1 {
            return Ok(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_of_known_text() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn text_checks() {
        assert_eq!(verify_bytes(b"hello world\n", "a.txt"), Verdict::Good);
        assert!(matches!(verify_bytes(&[0u8; 40], "a.txt"), Verdict::Damaged(_)));
        assert_eq!(verify_bytes(&[1, 2, 3], "a.dat"), Verdict::Unchecked);
    }

    #[test]
    fn a_cut_jpeg_is_damaged() {
        // SOI, a quantisation table segment, then nothing
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x04, 0x01, 0x02];
        assert!(matches!(verify_bytes(&j, "a.jpg"), Verdict::Damaged(_)));
        // a minimal "image": frame header, scan header, a few data bytes, end
        j.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x04, 0x00, 0x00, 0x12, 0x34, 0xFF, 0x00, 0xFF, 0xD9]);
        assert_eq!(verify_bytes(&j, "a.jpg"), Verdict::Good);
        // cut the end off: no end marker any more
        j.truncate(j.len() - 2);
        assert!(matches!(verify_bytes(&j, "a.jpg"), Verdict::Damaged(_)));
    }

    #[test]
    fn stored_and_deflated_zip_entries() {
        // "hello" stored: local header + data + central directory + end record
        let data = b"hello";
        let crc = crc32(data);
        let mut z = Vec::new();
        z.extend_from_slice(b"PK\x03\x04");
        z.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&crc.to_le_bytes());
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&[1, 0, 0, 0]);
        z.push(b'a');
        z.extend_from_slice(data);
        let cd = z.len();
        z.extend_from_slice(b"PK\x01\x02");
        z.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&crc.to_le_bytes());
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&5u32.to_le_bytes());
        z.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.push(b'a');
        let cd_len = z.len() - cd;
        z.extend_from_slice(b"PK\x05\x06");
        z.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend_from_slice(&(cd_len as u32).to_le_bytes());
        z.extend_from_slice(&(cd as u32).to_le_bytes());
        z.extend_from_slice(&[0, 0]);
        assert_eq!(verify_bytes(&z, "a.zip"), Verdict::Good);
        z[36] ^= 1; // flip a bit of the data
        assert!(matches!(verify_bytes(&z, "a.zip"), Verdict::Damaged(_)));
        // a fixed-Huffman block for "a" (known good stream)
        assert_eq!(inflate(&[0x4B, 0x04, 0x00], 1).unwrap(), b"a");
    }
}
