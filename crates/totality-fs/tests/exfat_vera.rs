use totality_fs::*;
use totality_vera::*;
use std::io::Cursor;

fn sample(name: &str) -> Option<std::path::PathBuf> {
    let d = std::path::PathBuf::from(std::env::var_os("VERA_SAMPLES")?);
    let tmp = std::env::temp_dir().join(format!("exfat-{}-{name}.hc", std::process::id()));
    std::fs::copy(d.join(format!("{name}.hc")), &tmp).ok()?;
    Some(tmp)
}

fn open_fs(p: &std::path::Path, writable: bool) -> Box<dyn Fs> {
    let v = Volume::open(Box::new(FileIo::open(p, writable).unwrap()), &Credentials::new("test1234")).unwrap();
    totality_fs::open(Box::new(VolStream::new(v)), writable).unwrap()
}

#[test]
fn exfat_made_by_veracrypt_reads_and_writes() {
    let Some(p) = sample("aes-sha512-exfat") else { return };
    {
        let mut fs = open_fs(&p, true);
        assert_eq!(fs.kind(), "exFAT");
        let (free, total) = fs.free_total().unwrap();
        assert!(free > 0 && free <= total, "{free} {total}");
        let root = fs.list("").unwrap(); assert!(root.iter().all(|e| e.name == "System Volume Information"), "{root:?}");
        fs.mkdir("Docs").unwrap();
        fs.mkdir("Docs/Sub").unwrap();
        let data: Vec<u8> = (0..700_000u32).map(|i| (i % 253) as u8).collect();
        fs.write_file("Docs/Grüße ünïcode.bin", &mut Cursor::new(data.clone()), 1_700_000_000).unwrap();
        fs.write_file("a.txt", &mut Cursor::new(b"hello".to_vec()), 0).unwrap();
        fs.write_file("empty", &mut Cursor::new(Vec::new()), 0).unwrap();
        fs.rename("a.txt", "Docs/Sub/b.txt").unwrap();
        // many files: forces the directory to grow past one cluster
        for i in 0..300 {
            fs.write_file(&format!("Docs/file-with-a-longish-name-{i:04}.txt"), &mut Cursor::new(vec![i as u8; 10]), 0).unwrap();
        }
        let l = fs.list("Docs").unwrap();
        assert_eq!(l.len(), 302, "{}", l.len());
        let e = fs.stat("Docs/Grüße ünïcode.bin").unwrap().unwrap();
        assert_eq!((e.size, e.mtime), (700_000, 1_700_000_000));
        assert_eq!(fs.stat("docs/GRÜSSE").unwrap(), None);
        assert!(fs.stat("DOCS/sub/B.TXT").unwrap().is_some(), "lookups ignore case");
        fs.remove("Docs/file-with-a-longish-name-0007.txt").unwrap();
        fs.flush().unwrap();
    }
    let mut fs = open_fs(&p, false);
    let mut b = vec![0u8; 700_000];
    assert_eq!(fs.read("Docs/Grüße ünïcode.bin", 0, &mut b).unwrap(), 700_000);
    assert!(b.iter().enumerate().all(|(i, &x)| x == (i % 253) as u8));
    let mut c = [0u8; 10];
    assert_eq!(fs.read("Docs/Sub/b.txt", 1, &mut c).unwrap(), 4);
    assert_eq!(&c[..4], b"ello");
    assert_eq!(fs.list("Docs").unwrap().len(), 301);
    assert_eq!(fs.stat("empty").unwrap().unwrap().size, 0);
    assert!(fs.write_file("x", &mut Cursor::new(vec![1]), 0).is_err());
    drop(fs);
    let _ = std::fs::remove_file(p);
}

#[test]
fn our_exfat_formatter_makes_a_volume_we_can_use() {
    let mut mem = std::io::Cursor::new(vec![0u8; 8 << 20]);
    totality_fs::format_exfat(&mut mem, 8 << 20, "MYVOL").unwrap();
    mem.set_position(0);
    let mut fs = totality_fs::open(Box::new(mem), true).unwrap();
    assert_eq!(fs.kind(), "exFAT");
    assert_eq!(fs.label(), "MYVOL");
    fs.mkdir("x").unwrap();
    fs.write_file("x/y.txt", &mut Cursor::new(b"data".to_vec()), 5).unwrap();
    let mut b = [0u8; 4];
    assert_eq!(fs.read("x/y.txt", 0, &mut b).unwrap(), 4);
    assert_eq!(&b, b"data");
}

#[test]
fn directories_grow() {
    let mut mem = std::io::Cursor::new(vec![0u8; 8 << 20]);
    totality_fs::format_exfat(&mut mem, 8 << 20, "G").unwrap();
    mem.set_position(0);
    let mut fs = totality_fs::open(Box::new(mem), true).unwrap();
    fs.mkdir("Docs").unwrap();
    for i in 0..300 {
        fs.write_file(&format!("Docs/file-with-a-longish-name-{i:04}.txt"), &mut Cursor::new(vec![i as u8; 10]), 0).unwrap();
        let n = fs.list("Docs").unwrap().len();
        assert_eq!(n, i + 1, "after file {i}");
    }
}

#[test]
fn ntfs_made_by_veracrypt_reads() {
    let Some(p) = sample("aes-sha512-ntfs") else { return };
    let mut fs = open_fs(&p, false);
    assert_eq!(fs.kind(), "NTFS");
    assert!(!fs.writable());
    let (free, total) = fs.free_total().unwrap();
    assert!(free > 0 && free < total, "{free} {total}");
    let root = fs.list("").unwrap();
    println!("root: {root:?}");
    assert!(root.iter().all(|e| !e.name.starts_with('$')), "metadata files stay hidden");
    assert!(fs.write_file("x", &mut Cursor::new(vec![1]), 0).is_err());
    drop(fs);
    let _ = std::fs::remove_file(p);
}

#[test]
fn format_then_use_fat_and_exfat() {
    for kind in [FsKind::Fat, FsKind::ExFat] {
        let mut mem = std::io::Cursor::new(vec![0u8; 16 << 20]);
        totality_fs::format(&mut mem, kind, 16 << 20, "NEWVOL").unwrap();
        mem.set_position(0);
        let mut fs = totality_fs::open(Box::new(mem), true).unwrap();
        fs.mkdir("d").unwrap();
        fs.write_file("d/f.txt", &mut Cursor::new(b"zz".to_vec()), 0).unwrap();
        assert_eq!(fs.list("d").unwrap().len(), 1);
        assert_eq!(fs.label().trim(), "NEWVOL", "{}", fs.kind());
    }
}

/// Writes volumes for trying in the real VeraCrypt / Windows (`VERA_OUT` = folder).
#[test]
fn make_interop_volumes() {
    let Some(out) = std::env::var_os("VERA_OUT") else { return };
    let out = std::path::PathBuf::from(out);
    for (name, kind) in [("interop-exfat", FsKind::ExFat), ("interop-fat", FsKind::Fat)] {
        let p = out.join(format!("{name}.hc"));
        let _ = std::fs::remove_file(&p);
        let mut c = Credentials::new("interop pass 1");
        c.pim = 0;
        totality_vera::create_container(&p, 16 << 20, &CreateParams { algo: Algo::from_name("AES").unwrap(), prf: Prf::Sha512, creds: c.clone(), quick: true }, &|_, _| true).unwrap();
        let v = Volume::open(Box::new(FileIo::open(&p, true).unwrap()), &c).unwrap();
        let size = v.size();
        let mut s = VolStream::new(v);
        totality_fs::format(&mut s, kind, size, "TESTVOL").unwrap();
        s.volume().flush().unwrap();
        let v = s.into_volume();
        let mut fs = totality_fs::open(Box::new(VolStream::new(v)), true).unwrap();
        fs.mkdir("Docs").unwrap();
        fs.mkdir("Docs/Sub").unwrap();
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        fs.write_file("Docs/Grüße ünïcode.bin", &mut Cursor::new(data), 1_700_000_000).unwrap();
        fs.write_file("Docs/Sub/hello.txt", &mut Cursor::new(b"hello from block".to_vec()), 0).unwrap();
        fs.write_file("empty.txt", &mut Cursor::new(Vec::new()), 0).unwrap();
        for i in 0..200 {
            fs.write_file(&format!("Docs/file-with-a-longish-name-{i:04}.txt"), &mut Cursor::new(format!("file {i}").into_bytes()), 0).unwrap();
        }
        fs.flush().unwrap();
    }
}

/// After `make_interop_volumes` and a Windows session that added `Docs/written-by-windows.txt`.
#[test]
fn read_what_windows_wrote() {
    let Some(out) = std::env::var_os("VERA_OUT") else { return };
    let out = std::path::PathBuf::from(out);
    for name in ["interop-exfat", "interop-fat"] {
        let p = out.join(format!("{name}.hc"));
        let v = Volume::open(Box::new(FileIo::open(&p, false).unwrap()), &Credentials::new("interop pass 1")).unwrap();
        let mut fs = totality_fs::open(Box::new(VolStream::new(v)), false).unwrap();
        let list = fs.list("Docs").unwrap();
        assert!(list.iter().any(|e| e.name == "written-by-windows.txt"), "{name}: {} entries", list.len());
        let mut b = vec![0u8; 64];
        let n = fs.read("Docs/written-by-windows.txt", 0, &mut b).unwrap();
        assert!(String::from_utf8_lossy(&b[..n]).starts_with("windows says hi"), "{name}");
        let (free, total) = fs.free_total().unwrap();
        println!("{name}: ok, {} entries in Docs, free {free} of {total}", list.len());
    }
}
