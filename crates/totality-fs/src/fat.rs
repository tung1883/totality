//! FAT12/16/32 through the `fatfs` crate.
use crate::{split, Fs, FsEntry, Result, Stream};
use fatfs::{FileSystem, FsOptions};
use std::io::{Read, Seek, SeekFrom, Write};

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn to_unix(t: fatfs::DateTime) -> i64 {
    crate::local_offset() * -1 + days(t.date.year as i64, t.date.month as i64, t.date.day as i64) * 86400 + t.time.hour as i64 * 3600 + t.time.min as i64 * 60 + t.time.sec as i64
}

fn from_unix(s: i64) -> fatfs::DateTime {
    let s = s + crate::local_offset();
    let (y, m, d) = civil(s.div_euclid(86400));
    let r = s.rem_euclid(86400);
    let y = (y.clamp(1980, 2107)) as u16;
    fatfs::DateTime { date: fatfs::Date { year: y, month: m as u16, day: d as u16 }, time: fatfs::Time { hour: (r / 3600) as u16, min: (r / 60 % 60) as u16, sec: (r % 60) as u16, millis: 0 } }
}

#[derive(Debug)]
struct Clock;
static CLOCK: Clock = Clock;
impl fatfs::TimeProvider for Clock {
    fn get_current_date(&self) -> fatfs::Date {
        self.get_current_date_time().date
    }
    fn get_current_date_time(&self) -> fatfs::DateTime {
        from_unix(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64))
    }
}

type Inner = FileSystem<Box<dyn Stream>>;

pub struct FatFs {
    fs: Inner,
    writable: bool,
}

// `fatfs` 0.3 keeps `&'static dyn` references to its time provider and OEM converter, which it does not mark `Sync`.
// Both are stateless statics here (our `CLOCK` and the crate's own converter), so moving the filesystem to another
// thread shares nothing mutable.
unsafe impl Send for FatFs {}

impl FatFs {
    pub fn open(s: Box<dyn Stream>, writable: bool) -> Result<FatFs> {
        let fs = FileSystem::new(s, FsOptions::new().time_provider(&CLOCK).update_accessed_date(false))?;
        Ok(FatFs { fs, writable })
    }

    fn deny(&self) -> Result<()> {
        if self.writable {
            Ok(())
        } else {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "opened read-only"))
        }
    }
}

impl Fs for FatFs {
    fn kind(&self) -> &'static str {
        match self.fs.fat_type() {
            fatfs::FatType::Fat12 => "FAT12",
            fatfs::FatType::Fat16 => "FAT16",
            fatfs::FatType::Fat32 => "FAT32",
        }
    }
    fn label(&mut self) -> String {
        self.fs.volume_label()
    }
    fn serial(&self) -> String {
        format!("{:08x}", self.fs.volume_id())
    }

    fn list(&mut self, path: &str) -> Result<Vec<FsEntry>> {
        let root = self.fs.root_dir();
        let dir = if path.is_empty() { root } else { root.open_dir(path)? };
        let mut out = Vec::new();
        for e in dir.iter() {
            let e = e?;
            let name = e.file_name();
            if name == "." || name == ".." {
                continue;
            }
            out.push(FsEntry { is_dir: e.is_dir(), size: if e.is_dir() { 0 } else { e.len() }, mtime: to_unix(e.modified()), name });
        }
        Ok(out)
    }

    fn stat(&mut self, path: &str) -> Result<Option<FsEntry>> {
        if path.is_empty() {
            return Ok(Some(FsEntry { name: String::new(), is_dir: true, size: 0, mtime: 0 }));
        }
        let (dir, name) = split(path);
        let listed = match self.list(dir) {
            Ok(l) => l,
            // the folder it would be in does not exist either
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(listed.into_iter().find(|e| e.name.eq_ignore_ascii_case(name)))
    }

    fn read(&mut self, path: &str, off: u64, buf: &mut [u8]) -> Result<usize> {
        let mut f = self.fs.root_dir().open_file(path)?;
        f.seek(SeekFrom::Start(off))?;
        let mut n = 0;
        while n < buf.len() {
            match f.read(&mut buf[n..])? {
                0 => break,
                k => n += k,
            }
        }
        Ok(n)
    }

    fn write_file(&mut self, path: &str, src: &mut dyn Read, mtime: i64) -> Result<u64> {
        self.deny()?;
        let root = self.fs.root_dir();
        let mut f = root.create_file(path)?;
        f.truncate()?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n])?;
            total += n as u64;
        }
        if mtime > 0 {
            #[allow(deprecated)]
            f.set_modified(from_unix(mtime));
        }
        f.flush()?;
        Ok(total)
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        self.deny()?;
        self.fs.root_dir().create_dir(path)?;
        Ok(())
    }

    fn remove(&mut self, path: &str) -> Result<()> {
        self.deny()?;
        self.fs.root_dir().remove(path)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.deny()?;
        let root = self.fs.root_dir();
        root.rename(from, &root, to)
    }

    fn free_total(&mut self) -> Result<(u64, u64)> {
        let s = self.fs.stats()?;
        let c = s.cluster_size() as u64;
        Ok((s.free_clusters() as u64 * c, s.total_clusters() as u64 * c))
    }

    fn flush(&mut self) -> Result<()> {
        Ok(()) // fatfs writes through; its allocation info is saved when the filesystem is dropped
    }
}
