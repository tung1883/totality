//! NTFS writer against a volume formatted by Windows itself. It needs a fixed VHD whose only partition starts at 1 MiB
//! (made with diskpart; see tools/ntfs-vhd-check.ps1) and does nothing without NTFS_VHD set:
//!
//!   NTFS_VHD=<file.vhd> NTFS_MANIFEST=<out.tsv> cargo test --release -p totality-fs --test ntfs_vhd -- --nocapture
//!
//! The manifest it writes (path, size, sha256) is what Windows must see afterwards, after `chkdsk` passes.
use totality_fs::{Fs, NtfsFs, Stream};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};

struct Part {
    f: File,
    off: u64,
    len: u64,
    pos: u64,
}

impl Read for Part {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = b.len().min(self.len.saturating_sub(self.pos) as usize);
        self.f.seek(SeekFrom::Start(self.off + self.pos))?;
        let k = self.f.read(&mut b[..n])?;
        self.pos += k as u64;
        Ok(k)
    }
}
impl Write for Part {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.pos + b.len() as u64 > self.len {
            return Err(std::io::Error::other("write past the end of the partition"));
        }
        self.f.seek(SeekFrom::Start(self.off + self.pos))?;
        self.f.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.f.flush()
    }
}
impl Seek for Part {
    fn seek(&mut self, p: SeekFrom) -> std::io::Result<u64> {
        self.pos = match p {
            SeekFrom::Start(n) => n,
            SeekFrom::End(d) => (self.len as i64 + d) as u64,
            SeekFrom::Current(d) => (self.pos as i64 + d) as u64,
        };
        Ok(self.pos)
    }
}

fn open_part(path: &str) -> Box<dyn Stream> {
    let mut f = OpenOptions::new().read(true).write(true).open(path).unwrap();
    f.seek(SeekFrom::Start(1 << 20)).unwrap();
    let mut boot = [0u8; 512];
    f.read_exact(&mut boot).unwrap();
    let sectors = u64::from_le_bytes(boot[40..48].try_into().unwrap());
    Box::new(Part { f, off: 1 << 20, len: (sectors + 1) * 512, pos: 0 })
}

fn data(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

type Model = BTreeMap<String, Option<Vec<u8>>>;

fn put(fs: &mut dyn Fs, m: &mut Model, path: &str, bytes: Vec<u8>) {
    let n = fs.write_file(path, &mut Cursor::new(bytes.clone()), 1_700_000_000).unwrap_or_else(|e| panic!("write {path}: {e}"));
    assert_eq!(n, bytes.len() as u64, "{path}");
    m.insert(path.to_string(), Some(bytes));
}

fn dir(fs: &mut dyn Fs, m: &mut Model, path: &str) {
    fs.mkdir(path).unwrap_or_else(|e| panic!("mkdir {path}: {e}"));
    m.insert(path.to_string(), None);
}

fn read_all(fs: &mut dyn Fs, path: &str, size: u64) -> Vec<u8> {
    let mut out = vec![0u8; size as usize];
    let mut at = 0usize;
    while at < out.len() {
        let n = fs.read(path, at as u64, &mut out[at..(at + (1 << 20)).min(size as usize)]).unwrap();
        assert!(n > 0, "short read of {path} at {at}");
        at += n;
    }
    out
}

/// Everything under `p` that this test knows about must be there with the right bytes, and nothing else.
fn walk(fs: &mut dyn Fs, p: &str, m: &Model, seen: &mut usize) {
    for e in fs.list(p).unwrap() {
        let path = if p.is_empty() { e.name.clone() } else { format!("{p}/{}", e.name) };
        if p.is_empty() && e.name == "System Volume Information" {
            continue;
        }
        let Some(want) = m.get(&path) else { panic!("unexpected entry {path}") };
        *seen += 1;
        match want {
            None => {
                assert!(e.is_dir, "{path} should be a folder");
                walk(fs, &path, m, seen);
            }
            Some(bytes) => {
                assert!(!e.is_dir, "{path} should be a file");
                assert_eq!(e.size, bytes.len() as u64, "size of {path}");
                assert!(read_all(fs, &path, e.size) == *bytes, "content of {path}");
            }
        }
    }
}

fn verify(fs: &mut dyn Fs, m: &Model, what: &str) {
    let mut seen = 0;
    walk(fs, "", m, &mut seen);
    assert_eq!(seen, m.len(), "{what}: some expected entries are missing");
    println!("  verified after {what}: {seen} entries");
}

#[test]
fn writes_what_windows_accepts() {
    let Ok(vhd) = std::env::var("NTFS_VHD") else {
        eprintln!("NTFS_VHD not set: skipping");
        return;
    };
    let mut fs = NtfsFs::open(open_part(&vhd), true).unwrap();
    assert!(fs.writable());
    let mut m: Model = BTreeMap::new();
    // what Windows put there (contents known from the setup script)
    m.insert("small.txt".into(), Some(b"hello ntfs".to_vec()));
    m.insert("docs".into(), None);
    m.insert("docs/a.txt".into(), Some(b"inside docs".to_vec()));
    m.insert("Zażółć gęślą jaźń.txt".into(), Some(b"unicode".to_vec()));
    m.insert("many".into(), None);
    for i in 1..=400 {
        m.insert(format!("many/file-with-a-fairly-long-name-number-{i:04}.txt"), Some(format!("n{i}").into_bytes()));
    }
    // big.bin is random from Windows: take it as read
    let big = fs.stat("big.bin").unwrap().unwrap();
    m.insert("big.bin".into(), Some(read_all(&mut fs, "big.bin", big.size)));
    verify(&mut fs, &m, "reading what Windows made");

    // 1. new small and big files, a folder, a file in it
    put(&mut fs, &mut m, "new-small.txt", b"made by Totality".to_vec());
    put(&mut fs, &mut m, "new-big.bin", data(1, 5 << 20));
    dir(&mut fs, &mut m, "newdir");
    put(&mut fs, &mut m, "newdir/inner.txt", data(2, 100));
    put(&mut fs, &mut m, "newdir/inner-big.bin", data(3, 300_000));
    verify(&mut fs, &m, "creating files and a folder");

    // 2. a folder with enough files to need an index of several blocks, and more records than the MFT has
    dir(&mut fs, &mut m, "bulk");
    for i in 0..350 {
        put(&mut fs, &mut m, &format!("bulk/item-{i:04}-with-a-longer-name-so-the-index-fills-up-sooner.dat"), data(100 + i, 20 + (i as usize * 7) % 900));
    }
    verify(&mut fs, &m, "350 new files in one folder");

    // 3. overwrite: small becomes big, big becomes small, big becomes bigger
    put(&mut fs, &mut m, "small.txt", data(7, 40_000));
    put(&mut fs, &mut m, "docs/a.txt", b"short".to_vec());
    put(&mut fs, &mut m, "big.bin", data(8, 700_000));
    put(&mut fs, &mut m, "new-big.bin", data(9, 6 << 20));
    put(&mut fs, &mut m, "new-small.txt", Vec::new());
    verify(&mut fs, &m, "overwriting");

    // 4. rename and move
    fs.rename("docs/a.txt", "docs/renamed-file.txt").unwrap();
    let v = m.remove("docs/a.txt").unwrap();
    m.insert("docs/renamed-file.txt".into(), v);
    fs.rename("small.txt", "newdir/moved.txt").unwrap();
    let v = m.remove("small.txt").unwrap();
    m.insert("newdir/moved.txt".into(), v);
    fs.rename("docs", "docs-renamed").unwrap();
    let kids: Vec<String> = m.keys().filter(|k| k.starts_with("docs/") || *k == "docs").cloned().collect();
    for k in kids {
        let v = m.remove(&k).unwrap();
        m.insert(k.replacen("docs", "docs-renamed", 1), v);
    }
    verify(&mut fs, &m, "renaming and moving");

    // 5. delete: most of the big folder (index shrinks), a big file, then the rest
    for i in 0..300 {
        let p = format!("bulk/item-{i:04}-with-a-longer-name-so-the-index-fills-up-sooner.dat");
        fs.remove(&p).unwrap();
        m.remove(&p);
    }
    fs.remove("new-big.bin").unwrap();
    m.remove("new-big.bin");
    for i in 1..=400 {
        let p = format!("many/file-with-a-fairly-long-name-number-{i:04}.txt");
        fs.remove(&p).unwrap();
        m.remove(&p);
    }
    fs.remove("many").unwrap();
    m.remove("many");
    verify(&mut fs, &m, "deleting");
    assert!(fs.remove("newdir").is_err(), "a folder with files in it must not be removed");

    // refusals
    assert!(fs.mkdir("newdir").is_err());
    assert!(fs.write_file("bad:name.txt", &mut Cursor::new(vec![1]), 0).is_err());
    assert!(fs.rename("newdir", "newdir/inside").is_err());

    // 6. a fresh open sees the same thing
    fs.flush().unwrap();
    drop(fs);
    let mut fs = NtfsFs::open(open_part(&vhd), true).unwrap();
    verify(&mut fs, &m, "reopening");
    drop(fs);

    // the manifest for the Windows side
    if let Ok(out) = std::env::var("NTFS_MANIFEST") {
        let mut t = String::new();
        for (p, v) in &m {
            match v {
                None => t += &format!("D\t{p}\t0\t-\n"),
                Some(b) => t += &format!("F\t{p}\t{}\t{}\n", b.len(), Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect::<String>()),
            }
        }
        std::fs::write(out, t).unwrap();
    }
}

/// A tree that Windows made (with 8.3 short names switched on, so long names have a hidden DOS twin in the index):
/// read it all, then overwrite, rename, move and delete inside it, and add to it.
#[test]
fn changes_a_tree_windows_made() {
    let Ok(vhd) = std::env::var("NTFS_VHD2") else {
        eprintln!("NTFS_VHD2 not set: skipping");
        return;
    };
    let mut fs = NtfsFs::open(open_part(&vhd), true).unwrap();
    let mut m: Model = BTreeMap::new();
    fn load(fs: &mut dyn Fs, p: &str, m: &mut Model) {
        for e in fs.list(p).unwrap() {
            if p.is_empty() && e.name == "System Volume Information" {
                continue;
            }
            let path = if p.is_empty() { e.name.clone() } else { format!("{p}/{}", e.name) };
            if e.is_dir {
                m.insert(path.clone(), None);
                load(fs, &path, m);
            } else {
                let b = read_all(fs, &path, e.size);
                m.insert(path, Some(b));
            }
        }
    }
    load(&mut fs, "", &mut m);
    println!("  Windows made {} entries", m.len());
    assert!(m.len() > 100);
    verify(&mut fs, &m, "reading the Windows tree");

    let files: Vec<String> = m.iter().filter(|(_, v)| v.is_some()).map(|(k, _)| k.clone()).collect();
    dir(&mut fs, &mut m, "moved-here");
    for (i, f) in files.iter().enumerate() {
        let (d, n) = match f.rsplit_once('/') {
            Some((d, n)) => (d.to_string(), n.to_string()),
            None => (String::new(), f.clone()),
        };
        let join = |d: &str, n: &str| if d.is_empty() { n.to_string() } else { format!("{d}/{n}") };
        match i % 6 {
            0 => put(&mut fs, &mut m, f, data(500 + i as u64, (i * 331) % 9000)),
            1 => {
                let to = join(&d, &format!("renamed {n}"));
                fs.rename(f, &to).unwrap_or_else(|e| panic!("rename {f}: {e}"));
                let v = m.remove(f).unwrap();
                m.insert(to, v);
            }
            2 => {
                fs.remove(f).unwrap_or_else(|e| panic!("remove {f}: {e}"));
                m.remove(f);
            }
            3 => {
                let to = format!("moved-here/{i}-{n}");
                fs.rename(f, &to).unwrap_or_else(|e| panic!("move {f}: {e}"));
                let v = m.remove(f).unwrap();
                m.insert(to, v);
            }
            _ => {}
        }
    }
    verify(&mut fs, &m, "changing the Windows tree");
    // a folder with a short name that Windows made keeps working when renamed
    let dirs: Vec<String> = m.iter().filter(|(k, v)| v.is_none() && !k.contains('/') && *k != "moved-here").map(|(k, _)| k.clone()).collect();
    if let Some(d) = dirs.first() {
        let to = format!("{d} renamed");
        fs.rename(d, &to).unwrap();
        let kids: Vec<String> = m.keys().filter(|k| *k == d || k.starts_with(&format!("{d}/"))).cloned().collect();
        for k in kids {
            let v = m.remove(&k).unwrap();
            m.insert(k.replacen(d.as_str(), &to, 1), v);
        }
    }
    verify(&mut fs, &m, "renaming a folder");
    fs.flush().unwrap();
    drop(fs);
    let mut fs = NtfsFs::open(open_part(&vhd), true).unwrap();
    verify(&mut fs, &m, "reopening");
    drop(fs);
    if let Ok(out) = std::env::var("NTFS_MANIFEST2") {
        let mut t = String::new();
        for (p, v) in &m {
            match v {
                None => t += &format!("D	{p}	0	-
"),
                Some(b) => t += &format!("F	{p}	{}	{}
", b.len(), Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect::<String>()),
            }
        }
        std::fs::write(out, t).unwrap();
    }
}

/// NTFS inside an encrypted vault: put a Windows-made NTFS image into a new vault, change it through the vault, then copy
/// the decrypted data back into the VHD so Windows can check it.
#[test]
fn ntfs_inside_a_vault() {
    use totality_vera::{Algo, Credentials, CreateParams, FileIo, Prf, VolStream, Volume};
    let (Ok(vhd), Ok(vault)) = (std::env::var("NTFS_VHD4"), std::env::var("NTFS_VAULT")) else {
        eprintln!("NTFS_VHD4 / NTFS_VAULT not set: skipping");
        return;
    };
    let mut part = open_part(&vhd);
    let len = part.seek(SeekFrom::End(0)).unwrap();
    part.seek(SeekFrom::Start(0)).unwrap();
    let mut image = vec![0u8; len as usize];
    part.read_exact(&mut image).unwrap();
    drop(part);

    let mut creds = Credentials::new("vault-pass-1234");
    creds.pim = 1;
    let path = std::path::PathBuf::from(&vault);
    let _ = std::fs::remove_file(&path);
    totality_vera::create_container(&path, len + 2 * 131072, &CreateParams { algo: Algo::all()[5].clone(), prf: Prf::Sha512, creds: creds.clone(), quick: true }, &|_, _| true).unwrap();
    {
        let mut v = Volume::open(Box::new(FileIo::open(&path, true).unwrap()), &creds).unwrap();
        assert_eq!(v.size(), len);
        for (i, c) in image.chunks(1 << 20).enumerate() {
            v.write((i as u64) << 20, c).unwrap();
        }
        v.flush().unwrap();
    }
    let mut m: Model = BTreeMap::new();
    {
        let v = Volume::open(Box::new(FileIo::open(&path, true).unwrap()), &creds).unwrap();
        let mut fs = NtfsFs::open(Box::new(VolStream::new(v)), true).unwrap();
        assert!(fs.writable());
        m.insert("small.txt".into(), Some(b"hello ntfs".to_vec()));
        m.insert("docs".into(), None);
        m.insert("docs/a.txt".into(), Some(b"inside docs".to_vec()));
        m.insert("Zażółć gęślą jaźń.txt".into(), Some(b"unicode".to_vec()));
        m.insert("many".into(), None);
        for i in 1..=400 {
            m.insert(format!("many/file-with-a-fairly-long-name-number-{i:04}.txt"), Some(format!("n{i}").into_bytes()));
        }
        let big = fs.stat("big.bin").unwrap().unwrap();
        m.insert("big.bin".into(), Some(read_all(&mut fs, "big.bin", big.size)));
        verify(&mut fs, &m, "reading NTFS through the vault");
        dir(&mut fs, &mut m, "from-vault");
        put(&mut fs, &mut m, "from-vault/note.txt", b"written through the vault".to_vec());
        put(&mut fs, &mut m, "from-vault/big.bin", data(21, 3 << 20));
        for i in 0..120 {
            put(&mut fs, &mut m, &format!("from-vault/entry-{i:03}-with-a-long-enough-name-to-need-blocks.dat"), data(300 + i, 50 + i as usize * 11));
        }
        put(&mut fs, &mut m, "small.txt", data(22, 25_000));
        fs.rename("docs/a.txt", "from-vault/moved-a.txt").unwrap();
        let v = m.remove("docs/a.txt").unwrap();
        m.insert("from-vault/moved-a.txt".into(), v);
        for i in 1..=200 {
            let p = format!("many/file-with-a-fairly-long-name-number-{i:04}.txt");
            fs.remove(&p).unwrap();
            m.remove(&p);
        }
        verify(&mut fs, &m, "changing NTFS through the vault");
        fs.flush().unwrap();
    }
    // reopen from scratch (new key derivation, new stream) and verify again
    let v = Volume::open(Box::new(FileIo::open(&path, false).unwrap()), &creds).unwrap();
    let mut vs = VolStream::new(v);
    {
        let probe = Volume::open(Box::new(FileIo::open(&path, false).unwrap()), &creds).unwrap();
        let mut fs = NtfsFs::open(Box::new(VolStream::new(probe)), false).unwrap();
        verify(&mut fs, &m, "reopening the vault");
    }
    // the decrypted volume goes back into the VHD partition
    vs.seek(SeekFrom::Start(0)).unwrap();
    let mut out = open_part(&vhd);
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    while done < len {
        let n = ((len - done) as usize).min(buf.len());
        vs.read_exact(&mut buf[..n]).unwrap();
        out.write_all(&buf[..n]).unwrap();
        done += n as u64;
    }
    out.flush().unwrap();
    if let Ok(o) = std::env::var("NTFS_MANIFEST4") {
        let mut t = String::new();
        for (p, v) in &m {
            match v {
                None => t += &format!("D	{p}	0	-
"),
                Some(b) => t += &format!("F	{p}	{}	{}
", b.len(), Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect::<String>()),
            }
        }
        std::fs::write(o, t).unwrap();
    }
}

/// Writes that start failing after a set number of them: a stand-in for the power going out in the middle of a change.
struct Flaky {
    inner: Part,
    left: std::sync::Arc<std::sync::atomic::AtomicI64>,
}
impl Read for Flaky {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(b)
    }
}
impl Write for Flaky {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.left.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) <= 0 {
            return Err(std::io::Error::other("injected failure (the power went out)"));
        }
        self.inner.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
impl Seek for Flaky {
    fn seek(&mut self, p: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(p)
    }
}

#[test]
fn a_crash_in_the_middle_leaves_a_volume_windows_can_repair() {
    let (Ok(vhd), Ok(after)) = (std::env::var("NTFS_VHD5"), std::env::var("NTFS_FAIL_AFTER")) else {
        eprintln!("NTFS_VHD5 / NTFS_FAIL_AFTER not set: skipping");
        return;
    };
    let after: i64 = after.parse().unwrap();
    // 1. a clean baseline
    let mut m: Model = BTreeMap::new();
    {
        let mut fs = NtfsFs::open(open_part(&vhd), true).unwrap();
        m.insert("small.txt".into(), Some(b"hello ntfs".to_vec()));
        m.insert("docs".into(), None);
        m.insert("docs/a.txt".into(), Some(b"inside docs".to_vec()));
        m.insert("Zażółć gęślą jaźń.txt".into(), Some(b"unicode".to_vec()));
        m.insert("many".into(), None);
        for i in 1..=400 {
            m.insert(format!("many/file-with-a-fairly-long-name-number-{i:04}.txt"), Some(format!("n{i}").into_bytes()));
        }
        let big = fs.stat("big.bin").unwrap().unwrap();
        m.insert("big.bin".into(), Some(read_all(&mut fs, "big.bin", big.size)));
        dir(&mut fs, &mut m, "base");
        for i in 0..30 {
            put(&mut fs, &mut m, &format!("base/keep-{i:02}.dat"), data(900 + i, 100 + i as usize * 500));
        }
        verify(&mut fs, &m, "the baseline");
    }
    if let Ok(o) = std::env::var("NTFS_MANIFEST6") {
        let mut t = String::new();
        for (p, v) in &m {
            match v {
                None => t += &format!("D	{p}	0	-
"),
                Some(b) => t += &format!("F	{p}	{}	{}
", b.len(), Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect::<String>()),
            }
        }
        std::fs::write(o, t).unwrap();
    }
    // 2. the power goes out part-way through writing a 2 MB file into a big folder
    let left = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(i64::MAX));
    let p = open_part(&vhd);
    drop(p);
    let mut f = OpenOptions::new().read(true).write(true).open(&vhd).unwrap();
    f.seek(SeekFrom::Start(1 << 20)).unwrap();
    let mut boot = [0u8; 512];
    f.read_exact(&mut boot).unwrap();
    let sectors = u64::from_le_bytes(boot[40..48].try_into().unwrap());
    let flaky = Flaky { inner: Part { f, off: 1 << 20, len: (sectors + 1) * 512, pos: 0 }, left: left.clone() };
    let mut fs = NtfsFs::open(Box::new(flaky), true).unwrap();
    left.store(after, std::sync::atomic::Ordering::SeqCst);
    let r = fs.write_file("many/crash-file.bin", &mut Cursor::new(data(77, 2 << 20)), 0);
    assert!(r.is_err(), "the injected failure was never reached: raise or lower NTFS_FAIL_AFTER");
    println!("  the write failed as planned: {}", r.unwrap_err());
    // after a failed write Totality refuses to go on writing to this volume
    assert!(fs.write_file("another.txt", &mut Cursor::new(vec![1]), 0).is_err());
    drop(fs);
    // 3. a fresh open sees a dirty volume and refuses to write to it
    let fs = NtfsFs::open(open_part(&vhd), true).unwrap();
    assert!(!fs.writable(), "a volume left dirty must open read-only");
    println!("  reopened read-only because the volume is marked dirty");
}
