//! Copies a disk or partition into an image file, reading around damage: the way to work on a failing drive, because every
//! later step then reads the copy instead of the drive. Sectors that cannot be read are written as zeros and listed in a
//! log; a copy that was stopped can be continued. Reads only the source.
use crate::source::Source;
use std::fs::OpenOptions;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;

/// Reads are widened to this by the sources anyway, so a failed read is retried in pieces of this size.
const SECTOR: u64 = 4096;
const CHUNK: u64 = 1 << 20;
/// How often an unreadable piece is tried again before it is given up on.
const TRIES: u32 = 2;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImageReport {
    /// bytes written to the image in this run (including zeros for unreadable parts)
    pub written: u64,
    /// where this run started (non-zero when a copy was continued)
    pub started_at: u64,
    /// unreadable stretches as (start, length) in bytes of the source, adjacent ones merged
    pub bad: Vec<(u64, u64)>,
}

impl ImageReport {
    pub fn bad_bytes(&self) -> u64 {
        self.bad.iter().map(|b| b.1).sum()
    }
}

/// `image` must not exist, unless `resume` is set: then the copy goes on from the last whole chunk of what is there.
/// `progress(done, total)` returns false to stop; what was written so far stays and can be resumed.
pub fn copy_image<S: Source + ?Sized>(src: &mut S, image: &Path, resume: bool, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<ImageReport> {
    let total = src.len();
    let mut out = if resume {
        OpenOptions::new().read(true).write(true).create(true).truncate(false).open(image)?
    } else {
        OpenOptions::new().write(true).create_new(true).open(image)?
    };
    let start = if resume { out.metadata()?.len() / CHUNK * CHUNK } else { 0 };
    out.set_len(start)?;
    out.seek(SeekFrom::Start(start))?;
    let mut report = ImageReport { started_at: start, ..ImageReport::default() };
    let mut buf = vec![0u8; CHUNK as usize];
    let mut pos = start;
    while pos < total {
        let n = CHUNK.min(total - pos) as usize;
        if src.read_at(pos, &mut buf[..n]).is_err() {
            // find out which pieces are the bad ones
            let mut at = 0usize;
            while at < n {
                let k = (SECTOR as usize).min(n - at);
                let mut ok = false;
                for _ in 0..TRIES {
                    if src.read_at(pos + at as u64, &mut buf[at..at + k]).is_ok() {
                        ok = true;
                        break;
                    }
                }
                if !ok {
                    buf[at..at + k].fill(0);
                    let s = pos + at as u64;
                    match report.bad.last_mut() {
                        Some(last) if last.0 + last.1 == s => last.1 += k as u64,
                        _ => report.bad.push((s, k as u64)),
                    }
                }
                at += k;
            }
        }
        out.write_all(&buf[..n])?;
        report.written += n as u64;
        pos += n as u64;
        if !progress(pos, total) {
            out.flush()?;
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
    out.flush()?;
    Ok(report)
}

/// How to copy a disk that is failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageOptions {
    /// How many times the whole disk is gone over, at least 1. The first pass copies what reads easily and leaves the bad stretches for later; each
    /// further pass tries the sectors still missing again, with more attempts per sector, and writes what finally reads into the image in place.
    pub passes: u32,
    /// Go through the disk from its end to its start in the first pass, and in the further passes against the direction of the one before. A head
    /// that struggles at the start of a bad zone often reads the zone from the other end.
    pub reverse: bool,
}

impl Default for ImageOptions {
    fn default() -> Self {
        ImageOptions { passes: 1, reverse: false }
    }
}

/// Attempts per sector in the later passes.
const LATER_TRIES: u32 = 3;
/// A bad range of at least this is not taken apart sector by sector when both its ends fail: it is left for a later pass as it is.
const SOLID: u64 = 64 << 10;

/// Reads `[pos, pos + len)` into `buf` (which holds exactly those bytes), narrowing down what cannot be read: a read that fails is split in halves,
/// and a stretch of `SOLID` or more whose first and last sectors both fail is given up on at once, without the thousands of reads that
/// taking it apart would cost on a failing drive. What cannot be read is added to `pending` (merged) and left as zeros in `buf`.
fn read_narrowing<S: Source + ?Sized>(src: &mut S, pos: u64, buf: &mut [u8], pending: &mut Vec<(u64, u64)>) {
    if src.read_at(pos, buf).is_ok() {
        return;
    }
    let len = buf.len() as u64;
    let mut give_up = len <= SECTOR;
    if !give_up && len >= SOLID {
        let (mut first, mut last) = (vec![0u8; SECTOR as usize], vec![0u8; SECTOR as usize]);
        give_up = src.read_at(pos, &mut first).is_err() && src.read_at(pos + len - SECTOR, &mut last).is_err();
    }
    if give_up {
        buf.fill(0);
        match pending.last_mut() {
            Some(l) if l.0 + l.1 == pos => l.1 += len,
            _ => pending.push((pos, len)),
        }
        return;
    }
    let half = (len / 2).div_ceil(SECTOR) * SECTOR;
    let (a, b) = buf.split_at_mut(half as usize);
    read_narrowing(src, pos, a, pending);
    read_narrowing(src, pos + half, b, pending);
}

/// [`copy_image`] for a failing drive: the first pass copies fast and leaves bad stretches for later, further passes come back to them (see
/// [`ImageOptions`]). With `passes == 1` and no `reverse` this is `copy_image`. A copy with several passes cannot be resumed.
/// The image ends up the size of the source; sectors that never read are zeros, and `ImageReport::bad` lists them.
pub fn copy_image_with<S: Source + ?Sized>(src: &mut S, image: &Path, resume: bool, opts: ImageOptions, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<ImageReport> {
    let opts = ImageOptions { passes: opts.passes.max(1), ..opts };
    if opts.passes == 1 && !opts.reverse {
        return copy_image(src, image, resume, progress);
    }
    if resume {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a copy with several passes or in reverse cannot be resumed"));
    }
    let total = src.len();
    let mut out = OpenOptions::new().read(true).write(true).create_new(true).open(image)?;
    out.set_len(total)?;
    let mut report = ImageReport::default();
    let mut pending: Vec<(u64, u64)> = Vec::new();
    let steps = total.div_ceil(CHUNK).max(1);
    // pass 1: every chunk once, in the direction asked
    let mut buf = vec![0u8; CHUNK as usize];
    for k in 0..steps {
        let i = if opts.reverse { steps - 1 - k } else { k };
        let pos = i * CHUNK;
        let n = CHUNK.min(total - pos) as usize;
        let before = pending.len();
        read_narrowing(src, pos, &mut buf[..n], &mut pending);
        // ranges found while going backwards arrive from the end to the start: put them in order, and join neighbours
        if opts.reverse && pending.len() > before {
            pending[before..].reverse();
        }
        out.seek(SeekFrom::Start(pos))?;
        out.write_all(&buf[..n])?;
        report.written += n as u64;
        if !progress((k + 1) * CHUNK.min(total), total * u64::from(opts.passes)) {
            out.flush()?;
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
    pending.sort_unstable();
    pending = merge(pending);
    // the later passes: what is still missing, sector by sector, against the direction of the pass before
    for pass in 2..=opts.passes {
        let backwards = opts.reverse == (pass % 2 == 1);
        let mut still: Vec<(u64, u64)> = Vec::new();
        let mut ranges = pending.clone();
        if backwards {
            ranges.reverse();
        }
        let missing: u64 = pending.iter().map(|r| r.1).sum::<u64>().max(1);
        let mut done = 0u64;
        for (start, len) in ranges {
            let sectors: Vec<u64> = (0..len.div_ceil(SECTOR)).collect();
            let order: Vec<u64> = if backwards { sectors.into_iter().rev().collect() } else { sectors };
            for s in order {
                let (at, k) = (start + s * SECTOR, SECTOR.min(len - s * SECTOR) as usize);
                let mut piece = vec![0u8; k];
                if (0..LATER_TRIES).any(|_| src.read_at(at, &mut piece).is_ok()) {
                    out.seek(SeekFrom::Start(at))?;
                    out.write_all(&piece)?;
                } else {
                    still.push((at, k as u64));
                }
                done += k as u64;
                if !progress(total + (u64::from(pass) - 2) * total + total * done / missing, total * u64::from(opts.passes)) {
                    out.flush()?;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
            }
        }
        still.sort_unstable();
        pending = merge(still);
        if pending.is_empty() {
            break;
        }
    }
    let _ = progress(total * u64::from(opts.passes), total * u64::from(opts.passes));
    out.flush()?;
    report.bad = pending;
    Ok(report)
}

/// Joins ranges (sorted by start) that touch.
fn merge(sorted: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (s, l) in sorted {
        match out.last_mut() {
            Some(last) if last.0 + last.1 >= s => last.1 = (last.0 + last.1).max(s + l) - last.0,
            _ => out.push((s, l)),
        }
    }
    out
}

/// The log as text: one line per unreadable stretch, "start length" in bytes, decimal.
pub fn bad_log(report: &ImageReport) -> String {
    report.bad.iter().map(|(s, l)| format!("{s} {l}\n")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Faulty {
        data: Vec<u8>,
        bad: Vec<(u64, u64)>,
    }
    impl Source for Faulty {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            let end = off + buf.len() as u64;
            if self.bad.iter().any(|&(s, l)| s < end && s + l > off) {
                return Err(io::Error::other("bad sector"));
            }
            buf.copy_from_slice(&self.data[off as usize..end as usize]);
            Ok(())
        }
    }

    fn sample() -> Vec<u8> {
        (0..3 * CHUNK as usize + 12_345).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn unreadable_sectors_become_zeros_and_are_logged() {
        let data = sample();
        let bad = vec![(CHUNK + 4096, 8192), (2 * CHUNK + 40960, 4096)];
        let mut src = Faulty { data: data.clone(), bad };
        let path = std::env::temp_dir().join(format!("totality-image-{}.img", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let r = copy_image(&mut src, &path, false, &mut |_, _| true).unwrap();
        let got = std::fs::read(&path).unwrap();
        assert_eq!(got.len(), data.len());
        let mut want = data.clone();
        want[(CHUNK + 4096) as usize..(CHUNK + 4096 + 8192) as usize].fill(0);
        want[(2 * CHUNK + 40960) as usize..(2 * CHUNK + 40960 + 4096) as usize].fill(0);
        assert!(got == want, "the image differs from the source outside the bad sectors");
        assert_eq!(r.bad, vec![(CHUNK + 4096, 8192), (2 * CHUNK + 40960, 4096)]);
        assert_eq!(bad_log(&r), format!("{} 8192\n{} 4096\n", CHUNK + 4096, 2 * CHUNK + 40960));
        // a second run without --resume refuses to overwrite
        assert!(copy_image(&mut src, &path, false, &mut |_, _| true).is_err());
        let _ = std::fs::remove_file(&path);
    }

    /// Sectors that fail a number of times and then read, and sectors that never do; every read is recorded.
    struct Flaky {
        data: Vec<u8>,
        /// (start, length, how many single-sector reads of each sector fail before it reads; u32::MAX for never)
        zones: Vec<(u64, u64, u32)>,
        failed: std::collections::HashMap<u64, u32>,
        reads: Vec<(u64, usize)>,
    }
    impl Source for Flaky {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            self.reads.push((off, buf.len()));
            let end = off + buf.len() as u64;
            for &(s, l, tries) in &self.zones {
                if s < end && s + l > off {
                    if buf.len() as u64 > SECTOR {
                        // a read of more than a sector through the zone fails, and is not a try of any sector
                        return Err(io::Error::other("flaky zone"));
                    }
                    let c = self.failed.entry(off / SECTOR * SECTOR).or_insert(0);
                    if *c < tries {
                        *c += 1;
                        return Err(io::Error::other("flaky sector"));
                    }
                }
            }
            buf.copy_from_slice(&self.data[off as usize..end as usize]);
            Ok(())
        }
    }

    fn flaky(zones: Vec<(u64, u64, u32)>) -> Flaky {
        Flaky { data: sample(), zones, failed: Default::default(), reads: Vec::new() }
    }

    fn image_path(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("totality-image-multi-{name}-{}.img", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn zeroed(data: &[u8], zones: &[(u64, u64)]) -> Vec<u8> {
        let mut want = data.to_vec();
        for &(s, l) in zones {
            want[s as usize..(s + l) as usize].fill(0);
        }
        want
    }

    #[test]
    fn one_pass_in_the_old_way_is_what_it_was() {
        let mut src = flaky(vec![(CHUNK + 4096, 8192, u32::MAX)]);
        let path = image_path("one");
        let r = copy_image_with(&mut src, &path, false, ImageOptions::default(), &mut |_, _| true).unwrap();
        assert_eq!(r.bad, vec![(CHUNK + 4096, 8192)]);
        assert!(std::fs::read(&path).unwrap() == zeroed(&sample(), &[(CHUNK + 4096, 8192)]));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn later_passes_get_sectors_that_read_on_a_further_try() {
        // a sector whose first four tries fail: the first pass tries it once, the second three times more (still missing), the third reads it
        let zones = vec![(CHUNK + 8192, 4096, 4u32)];
        for (passes, recovered) in [(2u32, false), (3, true)] {
            let mut src = flaky(zones.clone());
            let path = image_path(&format!("passes{passes}"));
            let r = copy_image_with(&mut src, &path, false, ImageOptions { passes, reverse: false }, &mut |_, _| true).unwrap();
            let got = std::fs::read(&path).unwrap();
            if recovered {
                assert!(r.bad.is_empty(), "{:?}", r.bad);
                assert!(got == sample(), "the recovered sector is written where it belongs");
            } else {
                assert_eq!(r.bad, vec![(CHUNK + 8192, 4096)]);
                assert!(got == zeroed(&sample(), &[(CHUNK + 8192, 4096)]));
            }
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn a_solid_bad_zone_costs_few_reads_in_the_first_pass() {
        // 512 KB that never reads, in the middle of a chunk: taking it apart sector by sector would cost over a hundred failed reads
        let zone = (CHUNK + 256 * 1024, 512 * 1024);
        let mut src = flaky(vec![(zone.0, zone.1, u32::MAX)]);
        let path = image_path("solid");
        let r = copy_image_with(&mut src, &path, false, ImageOptions { passes: 2, reverse: false }, &mut |_, _| true).unwrap();
        assert_eq!(r.bad, vec![zone]);
        assert!(std::fs::read(&path).unwrap() == zeroed(&sample(), &[zone]));
        // pass 1 read each chunk once and probed a few ends; pass 2 then went over the 128 sectors of the zone, three tries each
        let in_zone = src.reads.iter().filter(|&&(o, l)| o >= zone.0 && o < zone.0 + zone.1 && l as u64 == SECTOR).count();
        assert!(in_zone <= 128 * 3 + 16, "{in_zone} single-sector reads");
        let before_pass_2 = src.reads.iter().position(|&(o, l)| l as u64 == SECTOR && o >= zone.0 && o < zone.0 + zone.1).unwrap();
        assert!(before_pass_2 < 40, "the zone is skipped, not ground through, in the first pass ({before_pass_2} reads before the first sector read inside it)");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn reverse_goes_from_the_end_of_the_disk_and_back_through_the_bad_zones() {
        let zones = vec![(CHUNK + 4096, 8192, u32::MAX), (2 * CHUNK + 40960, 4096, u32::MAX)];
        let mut src = flaky(zones.clone());
        let path = image_path("reverse");
        let r = copy_image_with(&mut src, &path, false, ImageOptions { passes: 1, reverse: true }, &mut |_, _| true).unwrap();
        let want = zeroed(&sample(), &[(CHUNK + 4096, 8192), (2 * CHUNK + 40960, 4096)]);
        assert!(std::fs::read(&path).unwrap() == want);
        assert_eq!(r.bad, vec![(CHUNK + 4096, 8192), (2 * CHUNK + 40960, 4096)], "in order, whichever way the disk was read");
        // the first read is of the last chunk, and chunks come in descending order
        let chunks: Vec<u64> = src.reads.iter().filter(|r| r.1 as u64 == CHUNK || r.0 == 3 * CHUNK).map(|r| r.0).collect();
        assert_eq!(chunks.first(), Some(&(3 * CHUNK)), "the last, short chunk first");
        assert!(chunks.windows(2).all(|w| w[0] > w[1]), "{chunks:?}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_second_pass_goes_against_the_first() {
        let zone = (CHUNK, 5 * 4096);
        let mut src = flaky(vec![(zone.0, zone.1, u32::MAX)]);
        let path = image_path("direction");
        copy_image_with(&mut src, &path, false, ImageOptions { passes: 2, reverse: false }, &mut |_, _| true).unwrap();
        let second: Vec<u64> = src.reads.iter().filter(|&&(o, l)| l as u64 == SECTOR && o >= zone.0 && o < zone.0 + zone.1).map(|r| r.0).collect();
        // the first pass leaves the zone as it is (probes of its ends aside); the second goes from its end to its start, three tries for each sector
        let tail: Vec<u64> = second.iter().rev().take(15).rev().copied().collect();
        let sectors: Vec<u64> = tail.iter().step_by(3).copied().collect();
        assert!(sectors.windows(2).all(|w| w[0] > w[1]), "{sectors:?}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn several_passes_cannot_be_resumed_and_never_overwrite() {
        let mut src = flaky(vec![]);
        let path = image_path("resume");
        assert!(copy_image_with(&mut src, &path, true, ImageOptions { passes: 2, reverse: false }, &mut |_, _| true).is_err());
        copy_image_with(&mut src, &path, false, ImageOptions { passes: 2, reverse: false }, &mut |_, _| true).unwrap();
        assert!(copy_image_with(&mut src, &path, false, ImageOptions { passes: 2, reverse: false }, &mut |_, _| true).is_err(), "an existing image is not overwritten");
        assert!(std::fs::read(&path).unwrap() == sample());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_pass_can_be_cancelled() {
        let mut src = flaky(vec![(CHUNK, 8192, u32::MAX)]);
        let path = image_path("cancel");
        let e = copy_image_with(&mut src, &path, false, ImageOptions { passes: 3, reverse: true }, &mut |_, _| false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn ranges_are_merged_and_the_end_of_the_source_is_handled() {
        assert_eq!(merge(vec![(0, 10), (10, 5), (20, 5), (22, 10)]), vec![(0, 15), (20, 12)]);
        // a source that is not a whole number of chunks or sectors
        let mut src = Flaky { data: (0..CHUNK as usize + 1000).map(|i| (i % 97) as u8).collect(), zones: vec![(CHUNK, 1000, u32::MAX)], failed: Default::default(), reads: Vec::new() };
        let path = image_path("odd");
        let r = copy_image_with(&mut src, &path, false, ImageOptions { passes: 2, reverse: true }, &mut |_, _| true).unwrap();
        assert_eq!(r.bad, vec![(CHUNK, 1000)]);
        assert_eq!(std::fs::read(&path).unwrap().len(), CHUNK as usize + 1000);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_stopped_copy_can_be_continued() {
        let data = sample();
        let mut src = Faulty { data: data.clone(), bad: vec![] };
        let path = std::env::temp_dir().join(format!("totality-image-resume-{}.img", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut calls = 0;
        let stopped = copy_image(&mut src, &path, false, &mut |_, _| {
            calls += 1;
            calls < 2
        });
        assert_eq!(stopped.err().map(|e| e.kind()), Some(io::ErrorKind::Interrupted));
        // a torn last write: some extra bytes past the last whole chunk
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[9, 9, 9]).unwrap();
        drop(f);
        let r = copy_image(&mut src, &path, true, &mut |_, _| true).unwrap();
        assert_eq!(r.started_at, 2 * CHUNK);
        assert!(std::fs::read(&path).unwrap() == data);
        let _ = std::fs::remove_file(&path);
    }
}
