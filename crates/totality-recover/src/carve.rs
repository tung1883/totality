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
    /// where in the file the magic sits
    at: usize,
    /// the longest file looked for, in bytes
    max: u64,
}

const MIB: u64 = 1 << 20;
const SIGS: &[Sig] = &[
    Sig { ext: "jpg", at: 0, magic: &[0xFF, 0xD8, 0xFF], max: 128 * MIB },
    Sig { ext: "png", at: 0, magic: b"\x89PNG\r\n\x1a\n", max: 128 * MIB },
    Sig { ext: "gif", at: 0, magic: b"GIF8", max: 64 * MIB },
    Sig { ext: "pdf", at: 0, magic: b"%PDF-", max: 256 * MIB },
    Sig { ext: "zip", at: 0, magic: b"PK\x03\x04", max: 512 * MIB },
    Sig { ext: "7z", at: 0, magic: &[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C], max: 512 * MIB },
    Sig { ext: "bmp", at: 0, magic: b"BM", max: 256 * MIB },
    Sig { ext: "riff", at: 0, magic: b"RIFF", max: 4096 * MIB },
    Sig { ext: "mp4", at: 4, magic: b"ftyp", max: 8192 * MIB },
    Sig { ext: "sqlite", at: 0, magic: b"SQLite format 3\0", max: 4096 * MIB },
    Sig { ext: "ogg", at: 0, magic: b"OggS", max: 512 * MIB },
    Sig { ext: "exe", at: 0, magic: b"MZ", max: 512 * MIB },
];

/// For `verify`: where a file of this type ends, by its own structure, or None when the structure does not hold.
pub(crate) fn structural_end(ext: &str, d: &[u8]) -> Option<usize> {
    match ext {
        "bmp" | "riff" | "sqlite" | "exe" | "mp4" | "ogg" => end_of(ext, d),
        _ => None,
    }
}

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
        "bmp" | "riff" | "sqlite" | "exe" => header_len(ext, d).filter(|&l| l <= d.len()),

        "ogg" => {
            let mut at = 0usize;
            loop {
                let h = d.get(at..at + 27)?;
                if &h[..4] != b"OggS" || h[4] != 0 {
                    return None;
                }
                let segs = h[26] as usize;
                let table = d.get(at + 27..at + 27 + segs)?;
                at += 27 + segs + table.iter().map(|&b| b as usize).sum::<usize>();
                if at > d.len() {
                    return None;
                }
                if h[5] & 4 != 0 {
                    return Some(at); // the last page of the stream
                }
            }
        }
        "mp4" => mp4_end(d),
        _ => None,
    }
}

/// For the types that state their own length in the first bytes: that length, when the header is sound. It needs only the
/// start of the file, so a hit can be checked (and its true size known) before any of the file is read.
fn header_len(ext: &str, d: &[u8]) -> Option<usize> {
    match ext {
        "bmp" => {
            // "BM", the file size, two reserved words, the offset of the pixels, then a header of a known size
            let h = d.get(..30)?;
            let size = u32::from_le_bytes(h[2..6].try_into().unwrap()) as usize;
            let (pixels, dib) = (u32::from_le_bytes(h[10..14].try_into().unwrap()) as usize, u32::from_le_bytes(h[14..18].try_into().unwrap()));
            (h[6..10] == [0; 4] && [12, 40, 52, 56, 64, 108, 124].contains(&dib) && pixels >= 14 + dib as usize && pixels < size).then_some(size)
        }
        "riff" => {
            // the size in the header counts the whole file after its first eight bytes, padding included
            let h = d.get(..12)?;
            let end = 8 + u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            (matches!(&h[8..12], b"WAVE" | b"AVI " | b"WEBP") && end > 12).then_some(end)
        }
        "sqlite" => {
            let h = d.get(..100)?;
            let page = match u16::from_be_bytes([h[16], h[17]]) {
                1 => 65536usize,
                n if n >= 512 && n.is_power_of_two() => n as usize,
                _ => return None,
            };
            let pages = u32::from_be_bytes(h[28..32].try_into().unwrap()) as usize;
            // the page count only counts when the file's change counter agrees with the one stored beside it
            (h[24..28] == h[92..96] && pages > 0).then(|| page.checked_mul(pages)).flatten()
        }
        "exe" => {
            let pe = u32::from_le_bytes(d.get(0x3C..0x40)?.try_into().unwrap()) as usize;
            if !(0x40..=0x1000).contains(&pe) || d.get(pe..pe + 4)? != b"PE\0\0" {
                return None;
            }
            let (n, opt) = (u16::from_le_bytes(d.get(pe + 6..pe + 8)?.try_into().unwrap()) as usize, u16::from_le_bytes(d.get(pe + 20..pe + 22)?.try_into().unwrap()) as usize);
            if n == 0 || n > 96 {
                return None;
            }
            let mut end = 0usize;
            for i in 0..n {
                let s = d.get(pe + 24 + opt + i * 40..pe + 24 + opt + i * 40 + 40)?;
                let (raw, ptr) = (u32::from_le_bytes(s[16..20].try_into().unwrap()) as usize, u32::from_le_bytes(s[20..24].try_into().unwrap()) as usize);
                end = end.max(ptr.checked_add(raw)?);
            }
            // a signed file carries its certificate after the last section; the data directory says where
            let cert_dir = pe + 24 + opt.saturating_sub(16 * 8) + 4 * 8; // directory 4 of the table at the end of the optional header
            if opt >= 16 * 8 + 96 {
                if let (Some(a), Some(b)) = (d.get(cert_dir..cert_dir + 4), d.get(cert_dir + 4..cert_dir + 8)) {
                    let (off, len) = (u32::from_le_bytes(a.try_into().unwrap()) as usize, u32::from_le_bytes(b.try_into().unwrap()) as usize);
                    if off != 0 && len != 0 && off >= end && off.saturating_add(len) <= d.len() {
                        end = off + len;
                    }
                }
            }
            (end > pe).then_some(end)
        }
        _ => None,
    }
}

/// The boxes of an MP4, QuickTime or HEIC file: each says its own size, and they follow one another to the end.
fn mp4_end(d: &[u8]) -> Option<usize> {
    let mut at = 0usize;
    let mut boxes = 0;
    while let Some(h) = d.get(at..at + 8) {
        let ty = &h[4..8];
        if !ty.iter().all(|&b| b.is_ascii_alphanumeric() || b == b' ') {
            break;
        }
        let size = match u32::from_be_bytes(h[..4].try_into().unwrap()) {
            0 => break, // "to the end of the file": the length is not known
            1 => u64::from_be_bytes(d.get(at + 8..at + 16)?.try_into().unwrap()) as usize,
            n => n as usize,
        };
        if size < 8 || at.checked_add(size)? > d.len() {
            break;
        }
        at += size;
        boxes += 1;
    }
    // it must start with a file type box and hold at least a data box or a movie box
    (boxes >= 2 && &d[4..8] == b"ftyp").then_some(at)
}

/// [`mp4_end`] for a file too big to read whole: walks the boxes with one small read each. `room` is how far the file may go.
fn mp4_len<S: Source>(src: &mut S, first: u64, room: u64) -> Option<u64> {
    let mut at = 0u64;
    let mut boxes = 0;
    let mut h = [0u8; 16];
    while at + 8 <= room {
        src.read_at(first + at, &mut h[..8]).ok()?;
        if !h[4..8].iter().all(|&b| b.is_ascii_alphanumeric() || b == b' ') || (at == 0 && &h[4..8] != b"ftyp") {
            break;
        }
        let size = match u32::from_be_bytes(h[..4].try_into().unwrap()) {
            0 => break,
            1 => {
                src.read_at(first + at + 8, &mut h[8..16]).ok()?;
                u64::from_be_bytes(h[8..16].try_into().unwrap())
            }
            n => n as u64,
        };
        if size < 8 || at.checked_add(size)? > room {
            break;
        }
        at += size;
        boxes += 1;
    }
    (boxes >= 2).then_some(at)
}

/// The extension a file of a family really has.
fn refine_ext(sig: &str, d: &[u8]) -> Option<String> {
    Some(match sig {
        "riff" => match d.get(8..12)? {
            b"WAVE" => "wav",
            b"AVI " => "avi",
            _ => "webp",
        },
        "mp4" => match d.get(8..12)? {
            b"qt  " => "mov",
            b"M4A " => "m4a",
            b"M4V " => "m4v",
            b"heic" | b"heix" | b"mif1" | b"msf1" => "heic",
            b"avif" => "avif",
            b if b.starts_with(b"3g") => "3gp",
            _ => "mp4",
        },
        other => other,
    }
    .to_string())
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

/// A byte pattern with wildcards and masks, looked for at one offset or any offset in a range of the first 4096 bytes of a file.
/// A byte matches when `byte & mask == value & mask`: a mask of `0xFF` is an exact byte, `0x00` is any byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    pub at: usize,
    pub at_max: usize,
    pub bytes: Vec<u8>,
    pub mask: Vec<u8>,
}

/// How much of a file's start a signature may reach into.
pub const HEAD: usize = 4096;

impl Pattern {
    pub fn exact(at: usize, bytes: &[u8]) -> Pattern {
        Pattern { at, at_max: at, bytes: bytes.to_vec(), mask: vec![0xFF; bytes.len()] }
    }

    /// The offset where the pattern matches `head`, the first of the allowed ones.
    pub fn find(&self, head: &[u8]) -> Option<usize> {
        (self.at..=self.at_max).find(|&o| head.get(o..o + self.bytes.len()).is_some_and(|w| w.iter().zip(&self.bytes).zip(&self.mask).all(|((b, v), m)| b & m == v & m)))
    }

    /// Different bytes it fixes completely. DMDE's rule of thumb: a signature with fewer than 4 is too likely to turn up by chance to end other files.
    pub fn distinct_fixed(&self) -> usize {
        let mut seen: Vec<u8> = self.bytes.iter().zip(&self.mask).filter(|(_, &m)| m == 0xFF).map(|(&b, _)| b).collect();
        seen.sort_unstable();
        seen.dedup();
        seen.len()
    }
}

/// A file type the user defined, see [`parse_types`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileType {
    pub ext: String,
    /// the start of the file
    pub magic: Pattern,
    /// the bytes that end the file (the file ends after the first one found)
    pub footer: Option<Vec<u8>>,
    /// or a fixed length
    pub size: Option<u64>,
    /// or: the file runs to the next reliable signature of any type, or to the end of the free space
    pub until_next: bool,
    /// the longest file looked for
    pub max: u64,
    /// the shortest file accepted: a hit that ends sooner is a false alarm
    pub min: u64,
    /// other places a file may start, any one of them (OR) in place of `magic`
    pub or: Vec<Pattern>,
    /// more bytes that must all be there (AND)
    pub and: Vec<Pattern>,
    /// bytes that must not be there (AND NOT): rules out look-alikes
    pub not: Vec<Pattern>,
    /// the signature has at least four different fixed bytes, so a hit of this type may end a file that runs `until_next`
    pub reliable: bool,
    /// the file may hold other types inside (a video with thumbnails): other signatures do not end it
    pub container: bool,
}

impl FileType {
    /// A type with just a start signature (exact bytes at offset 0) and a fixed size or a footer set by the caller.
    pub fn new(ext: &str, magic: &[u8]) -> FileType {
        let magic = Pattern::exact(0, magic);
        FileType { ext: ext.into(), reliable: magic.distinct_fixed() >= 4, magic, footer: None, size: None, until_next: false, max: 64 << 20, min: 0, or: Vec::new(), and: Vec::new(), not: Vec::new(), container: false }
    }

    /// Where the start signature ends when this type matches the start of a file: (the magic OR any alternative) AND all of `and` AND NOT any of `not`.
    pub fn start_end(&self, head: &[u8]) -> Option<usize> {
        let end = std::iter::once(&self.magic).chain(&self.or).find_map(|p| p.find(head).map(|o| o + p.bytes.len()))?;
        (self.and.iter().all(|p| p.find(head).is_some()) && !self.not.iter().any(|p| p.find(head).is_some())).then_some(end)
    }

    pub fn matches(&self, head: &[u8]) -> bool {
        self.start_end(head).is_some()
    }
}

/// Hex bytes with `??` for any byte and `VV&MM` for a byte of which only the bits set in `MM` count: `02&03` is a byte whose two low bits are 2.
fn pattern_bytes(s: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let s: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    let (mut bytes, mut mask) = (Vec::new(), Vec::new());
    let mut i = 0;
    let digit = |c: Option<&char>| c.and_then(|c| c.to_digit(16)).map(|d| d as u8);
    while i < s.len() {
        if s[i] == '?' && s.get(i + 1) == Some(&'?') {
            bytes.push(0);
            mask.push(0);
            i += 2;
            continue;
        }
        let (Some(h), Some(l)) = (digit(s.get(i)), digit(s.get(i + 1))) else { return Err(format!("'{}' is not hexadecimal bytes (use ?? for any byte, VV&MM for a mask)", s.iter().collect::<String>())) };
        i += 2;
        let value = h << 4 | l;
        if s.get(i) == Some(&'&') {
            let (Some(mh), Some(ml)) = (digit(s.get(i + 1)), digit(s.get(i + 2))) else { return Err("a mask needs two hex digits after '&'".into()) };
            // bits the mask leaves free carry no meaning: keep them clear, so equal patterns are equal
            bytes.push(value & (mh << 4 | ml));
            mask.push(mh << 4 | ml);
            i += 3;
        } else {
            bytes.push(value);
            mask.push(0xFF);
        }
    }
    if bytes.is_empty() {
        return Err("empty pattern".into());
    }
    if mask.iter().all(|&m| m == 0) {
        return Err("a pattern of only wildcards matches everything".into());
    }
    Ok((bytes, mask))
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

/// `N` or `MIN..MAX`: the offsets a pattern may start at.
fn offsets(s: &str) -> Result<(usize, usize), String> {
    let num = |x: &str| x.parse::<usize>().map_err(|_| format!("'{x}' is not a number"));
    match s.split_once("..") {
        Some((a, b)) => {
            let (a, b) = (num(a)?, num(b)?);
            if a > b {
                return Err(format!("the offsets '{s}' run backwards"));
            }
            Ok((a, b))
        }
        None => {
            let n = num(s)?;
            Ok((n, n))
        }
    }
}

fn pattern(at: (usize, usize), spec: &str) -> Result<Pattern, String> {
    let (bytes, mask) = pattern_bytes(spec)?;
    if at.1 + bytes.len() > HEAD {
        return Err(format!("the pattern reaches past the first {HEAD} bytes of a file"));
    }
    Ok(Pattern { at: at.0, at_max: at.1, bytes, mask })
}

fn yes_no(v: &str, key: &str) -> Result<bool, String> {
    match v {
        "yes" | "true" | "1" => Ok(true),
        "no" | "false" | "0" => Ok(false),
        _ => Err(format!("{key} is yes or no")),
    }
}

/// Reads a list of file types, one per line: `ext=xyz magic=48454144 [at=0] (footer=464F4F54 | size=4096 | until=next) [min=1K] [max=64M]`.
/// A pattern (`magic`, and the `or`, `and`, `not` below) is hex bytes, with `??` for any byte and `VV&MM` for a byte of which only the bits of
/// the mask count; `at=N` or `at=MIN..MAX` says where in the first 4096 bytes it may be. Also, each repeatable:
/// `or=OFFSET:PATTERN` (another place a file may start), `and=OFFSET:PATTERN` (more bytes that must be there), `not=OFFSET:PATTERN` (bytes that
/// rule a hit out); OFFSET may be a range too. `until=next` makes the file run to the next reliable signature (four or more different fixed
/// bytes, `reliable=no` or `yes` overrides) or to the end of the free space; `container=yes` keeps other signatures inside the file from ending it.
/// A line starting with `#` is a comment. A type needs a footer, a size or `until=next`, so that the search knows where a file ends.
pub fn parse_types(text: &str) -> Result<Vec<FileType>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let err = |m: String| format!("line {}: {m}", n + 1);
        let (mut ext, mut magic, mut at, mut footer, mut size, mut max, mut min) = (None, None, (0usize, 0usize), None, None, 64u64 << 20, 0u64);
        let (mut or, mut and, mut not): (Vec<Pattern>, Vec<Pattern>, Vec<Pattern>) = (Vec::new(), Vec::new(), Vec::new());
        let (mut until_next, mut reliable, mut container) = (false, None, false);
        // OFFSET:PATTERN, the offset first (a pattern never contains ':')
        let place = |v: &str| -> Result<Pattern, String> {
            let (o, h) = v.split_once(':').ok_or_else(|| format!("'{v}' is not OFFSET:PATTERN"))?;
            pattern(offsets(o)?, h)
        };
        for word in line.split_whitespace() {
            let (k, v) = word.split_once('=').ok_or_else(|| err(format!("'{word}' is not key=value")))?;
            match k {
                "ext" => ext = Some(v.trim_start_matches('.').to_ascii_lowercase()),
                "magic" => magic = Some(v.to_string()),
                "at" => at = offsets(v).map_err(&err)?,
                "footer" => footer = Some(hex(v).map_err(&err)?),
                "size" => size = Some(bytes(v).map_err(&err)?),
                "max" => max = bytes(v).map_err(&err)?,
                "min" => min = bytes(v).map_err(&err)?,
                "until" if v == "next" => until_next = true,
                "until" => return Err(err("until can only be 'next'".into())),
                "reliable" => reliable = Some(yes_no(v, "reliable").map_err(&err)?),
                "container" => container = yes_no(v, "container").map_err(&err)?,
                "or" => or.push(place(v).map_err(&err)?),
                "and" => and.push(place(v).map_err(&err)?),
                "not" => not.push(place(v).map_err(&err)?),
                other => return Err(err(format!("unknown key '{other}'"))),
            }
        }
        let ext = ext.filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric())).ok_or_else(|| err("needs ext=NAME (letters and digits)".into()))?;
        let magic = pattern(at, &magic.ok_or_else(|| err("needs magic=HEX".into()))?).map_err(&err)?;
        if footer.is_none() && size.is_none() && !until_next {
            return Err(err("needs footer=HEX, size=BYTES or until=next, so that the end of a file is known".into()));
        }
        if min > max {
            return Err(err("min is larger than max".into()));
        }
        let reliable = reliable.unwrap_or_else(|| magic.distinct_fixed() >= 4);
        out.push(FileType { ext, magic, footer, size, until_next, max, min, or, and, not, reliable, container });
    }
    Ok(out)
}

/// Where a custom type's file ends in `data` (which starts at the file's first byte), or None when it does not end inside it. For `until=next`:
/// the first cluster boundary where a reliable signature of a built-in type or of `types` starts; `end_known` says the data reaches the end of the
/// free space (or of `max`), so running to its end is the answer when no signature is met.
fn custom_end(t: &FileType, data: &[u8], cluster: usize, types: &[FileType], end_known: bool) -> Option<usize> {
    if let Some(size) = t.size {
        return (size as usize <= data.len()).then_some(size as usize);
    }
    if t.until_next {
        if !t.container {
            let mut at = cluster.max(1);
            while at < data.len() {
                let head = &data[at..data.len().min(at + HEAD)];
                let built_in = SIGS.iter().any(|s| s.reliable() && head.get(s.at..s.at + s.magic.len()) == Some(s.magic));
                if built_in || types.iter().any(|o| o.reliable && o.matches(head)) {
                    return Some(at);
                }
                at += cluster.max(1);
            }
        }
        return end_known.then_some(data.len());
    }
    let footer = t.footer.as_ref()?;
    let from = t.start_end(&data[..data.len().min(HEAD)])?;
    let p = data.get(from..)?.windows(footer.len()).position(|w| w == &footer[..])?;
    Some(from + p + footer.len())
}

impl Pattern {
    fn to_text(&self) -> String {
        self.bytes.iter().zip(&self.mask).map(|(b, m)| match m {
            0xFF => format!("{b:02X}"),
            0 => "??".to_string(),
            m => format!("{:02X}&{m:02X}", b & m),
        }).collect()
    }

    fn offsets_text(&self) -> String {
        if self.at == self.at_max { self.at.to_string() } else { format!("{}..{}", self.at, self.at_max) }
    }
}

impl FileType {
    /// The line of a types file that [`parse_types`] reads back as this type.
    pub fn to_line(&self) -> String {
        let mut l = format!("ext={} magic={}", self.ext, self.magic.to_text());
        if self.magic.at != 0 || self.magic.at_max != 0 {
            l += &format!(" at={}", self.magic.offsets_text());
        }
        if let Some(f) = &self.footer {
            l += &format!(" footer={}", f.iter().map(|b| format!("{b:02X}")).collect::<String>());
        }
        if let Some(s) = self.size {
            l += &format!(" size={s}");
        }
        if self.until_next {
            l += " until=next";
        }
        if self.min > 0 {
            l += &format!(" min={}", self.min);
        }
        if self.max != 64 << 20 {
            l += &format!(" max={}", self.max);
        }
        for (k, ps) in [("or", &self.or), ("and", &self.and), ("not", &self.not)] {
            for p in ps {
                l += &format!(" {k}={}:{}", p.offsets_text(), p.to_text());
            }
        }
        if self.reliable != (self.magic.distinct_fixed() >= 4) {
            l += if self.reliable { " reliable=yes" } else { " reliable=no" };
        }
        if self.container {
            l += " container=yes";
        }
        l
    }
}

/// Makes a file type from sample files of it: the first 32 bytes they all have in common become the signature (bytes where they differ
/// are wildcards), and the end is a footer they all share, a fixed size when they are all the same length, or else `until=next`. Needs two
/// samples or more; refuses a signature with fewer than four different fixed bytes, which would also match unrelated data.
pub fn signature_from_samples(samples: &[&[u8]], ext: &str) -> Result<FileType, String> {
    if samples.len() < 2 {
        return Err("two sample files at least are needed to tell what they have in common".into());
    }
    let shortest = samples.iter().map(|s| s.len()).min().unwrap_or(0).min(32);
    let mut bytes = Vec::new();
    let mut mask = Vec::new();
    for i in 0..shortest {
        let same = samples.iter().all(|s| s[i] == samples[0][i]);
        bytes.push(if same { samples[0][i] } else { 0 });
        mask.push(if same { 0xFF } else { 0 });
    }
    // trailing wildcards say nothing
    while mask.last() == Some(&0) {
        mask.pop();
        bytes.pop();
    }
    if bytes.is_empty() {
        return Err("the samples have no start in common".into());
    }
    let magic = Pattern { at: 0, at_max: 0, bytes, mask };
    if magic.distinct_fixed() < 4 {
        return Err(format!("too generic: the samples share only {} different fixed bytes at their start (need 4); use samples that differ more, or more of them", magic.distinct_fixed()));
    }
    let mut ft = FileType::new(ext, b"");
    ft.reliable = true;
    ft.magic = magic;
    let first_len = samples[0].len();
    if samples.iter().all(|s| s.len() == first_len) {
        ft.size = Some(first_len as u64);
    } else {
        let tail = (1..=16).take_while(|&n| samples.iter().all(|s| s.len() >= n && s[s.len() - n] == samples[0][samples[0].len() - n])).last().unwrap_or(0);
        if tail >= 4 {
            ft.footer = Some(samples[0][first_len - tail..].to_vec());
        } else {
            ft.until_next = true;
        }
    }
    ft.max = (samples.iter().map(|s| s.len() as u64).max().unwrap_or(0) * 4).max(1 << 20);
    Ok(ft)
}

/// What a type makes of one file, for the "test this type" command: does its start signature match the file, and where would it end.
pub struct TypeTest {
    pub matched: bool,
    pub length: Option<usize>,
}

pub fn test_type(t: &FileType, data: &[u8], cluster: usize) -> TypeTest {
    let matched = t.matches(&data[..data.len().min(HEAD)]);
    let length = if matched { custom_end(t, data, cluster, &[], true).filter(|&l| l as u64 >= t.min) } else { None };
    TypeTest { matched, length }
}

impl Sig {
    /// At least four different bytes: the rule for a signature that may end another file.
    fn reliable(&self) -> bool {
        let mut b = self.magic.to_vec();
        b.sort_unstable();
        b.dedup();
        b.len() >= 4
    }
}

/// Checks one candidate type at cluster `ci`: where the file would end, and its first bytes. Types that state their length in
/// the header (and MP4, which is walked box by box) never read the file itself; the others read as far as the type allows.
/// One type that matches the start of a file: its extension, the longest file looked for, and the user's definition (None for a built-in).
type Candidate<'a> = (String, u64, Option<&'a FileType>);

fn probe<S: Source>(src: &mut S, map: &CarveMap, ci: u64, cand: &Candidate, types: &[FileType], end_of_source: u64) -> Option<(usize, Vec<u8>)> {
    let (ext, max, custom) = (cand.0.as_str(), cand.1, cand.2);
    let first = map.start + ci * map.cluster;
    let mut clusters = 0u64;
    while ci + clusters < map.count && clusters * map.cluster < max && !map.is_used(ci + clusters) {
        clusters += 1;
    }
    let room = (clusters * map.cluster).min(end_of_source.saturating_sub(first));
    let read = |src: &mut S, n: u64| -> Option<Vec<u8>> {
        let mut v = vec![0u8; n as usize];
        src.read_at(first, &mut v).ok()?;
        Some(v)
    };
    // A window of 1 MB first, four times larger each time the end of the file is not inside it: a hit costs about the size of
    // the file, not the whole free space behind it.
    let grow = |src: &mut S, end: &dyn Fn(&[u8]) -> Option<usize>, first_window: u64| -> Option<(usize, Vec<u8>)> {
        let mut window = first_window.clamp(1, room.max(1)).min(room);
        loop {
            let data = read(src, window)?;
            if let Some(l) = end(&data) {
                return Some((l, data));
            }
            if window >= room {
                return None;
            }
            window = (window * 4).min(room);
        }
    };
    let (len, start) = if let Some(t) = custom {
        let first_window = t.size.unwrap_or(1 << 20);
        let cluster = map.cluster as usize;
        let (l, d) = grow(src, &|d| custom_end(t, d, cluster, types, d.len() as u64 >= room).filter(|&l| l as u64 >= t.min), first_window)?;
        (l, d)
    } else if matches!(ext, "bmp" | "riff" | "sqlite" | "exe") {
        let mut head = read(src, room.min(512))?;
        if ext == "exe" {
            // the PE header is somewhere in the first few KB: only a plausible pointer to it is worth reading further for
            let pe = u32::from_le_bytes(head.get(0x3C..0x40)?.try_into().unwrap());
            if !(0x40..=0x1000).contains(&pe) {
                return None;
            }
            head = read(src, room.min(16384))?;
        }
        let len = header_len(ext, &head)?;
        if len as u64 > room {
            return None;
        }
        (len, head)
    } else if ext == "mp4" {
        let len = mp4_len(src, first, room)?;
        (len as usize, read(src, room.min(4096))?)
    } else {
        grow(src, &|d| end_of(ext, d), 1 << 20)?
    };
    (len > 16).then(|| (len, start[..start.len().min(4096)].to_vec()))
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
        // the next piece is known: let the source read it while this one is searched
        if idx + n < map.count {
            let (next, nn) = (map.start + (idx + n) * map.cluster, step.min(map.count - idx - n));
            if next + nn * map.cluster <= end_of_source {
                src.prefetch(next, (nn * map.cluster) as usize);
            }
        }
        let mut k = 0u64;
        while k < n {
            let ci = idx + k;
            if map.is_used(ci) {
                k += 1;
                continue;
            }
            let head = &buf[(k * map.cluster) as usize..((k + 1) * map.cluster) as usize];
            // every type whose start matches, built-in ones first; the first that holds up wins
            let mut candidates: Vec<Candidate> = SIGS.iter().filter(|s| head.get(s.at..s.at + s.magic.len()) == Some(s.magic)).map(|s| (s.ext.to_string(), s.max, None)).collect();
            // a custom signature may reach 4096 bytes into the file, past the first cluster
            let head_at = (k * map.cluster) as usize;
            let head4k = &buf[head_at..buf.len().min(head_at + HEAD)];
            candidates.extend(types.iter().filter(|t| t.matches(head4k)).map(|t| (t.ext.clone(), t.max, Some(t))));
            let first = map.start + ci * map.cluster;
            let hit = candidates.iter().find_map(|cand| probe(src, map, ci, cand, types, end_of_source).map(|(len, start)| (cand.0.clone(), cand.2, len, start)));
            match hit {
                Some((sig_ext, custom, len, start)) => {
                    let ext: String = if custom.is_some() { sig_ext.clone() } else if sig_ext == "zip" { zip_kind(&start[..start.len().min(len)]).to_string() } else { refine_ext(&sig_ext, &start).unwrap_or_else(|| sig_ext.clone()) };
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
                None => k += 1,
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
        assert_eq!(types[1], FileType { size: Some(2048), ..FileType::new("rec", b"REC1") });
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
