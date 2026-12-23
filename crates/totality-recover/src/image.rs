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
