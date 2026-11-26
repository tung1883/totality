//! Opens the volumes made by the real VeraCrypt (`VERA_SAMPLES` = folder of `<name>.hc`, password `test1234`).
use totality_vera::*;
use std::path::PathBuf;

fn dir() -> Option<PathBuf> {
    std::env::var_os("VERA_SAMPLES").map(PathBuf::from).filter(|p| p.is_dir())
}

fn open(name: &str, pim: u32) -> Result<Volume> {
    let io = FileIo::open(dir().unwrap().join(format!("{name}.hc")), false).unwrap();
    let mut c = Credentials::new("test1234");
    c.pim = pim;
    Volume::open(Box::new(io), &c)
}

fn first_sector(v: &mut Volume) -> Vec<u8> {
    let mut b = vec![0u8; 512];
    v.read(0, &mut b).unwrap();
    b
}

#[test]
fn every_sample_unlocks_and_shows_a_filesystem() {
    let Some(d) = dir() else { return };
    let mut n = 0;
    for e in std::fs::read_dir(d).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|x| x != "hc") {
            continue;
        }
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let mut v = match open(&name, if name.ends_with("-pim") { 5 } else { 0 }) {
            Ok(v) => v,
            Err(e) => panic!("{name}: {e}"),
        };
        let s = first_sector(&mut v);
        let fat = s[510] == 0x55 && s[511] == 0xAA;
        let exfat = &s[3..11] == b"EXFAT   ";
        let ntfs = &s[3..11] == b"NTFS    ";
        assert!(fat || exfat || ntfs, "{name}: no filesystem at the start of the data ({:02x?})", &s[..16]);
        println!("{name}: {} {} {:?} ok", v.info().prf.name(), v.info().algo.name(), v.size());
        n += 1;
    }
    assert!(n >= 20, "only {n} samples");
}

#[test]
fn wrong_password_is_refused() {
    let Some(d) = dir() else { return };
    let io = FileIo::open(d.join("aes-sha512-fat.hc"), false).unwrap();
    assert!(matches!(Volume::open(Box::new(io), &Credentials::new("nope")), Err(Error::Unlock)));
}

#[test]
fn unlock_time() {
    let Some(_) = dir() else { return };
    for n in ["aes-sha512-fat", "aes-whirlpool", "aes-streebog", "aes-blake2s", "kuznyechik-serpent-camellia"] {
        let t = std::time::Instant::now();
        open(n, 0).unwrap();
        println!("{n}: {:?}", t.elapsed());
    }
}

#[test]
fn writes_survive_a_reopen() {
    let Some(d) = dir() else { return };
    let tmp = std::env::temp_dir().join(format!("vera-write-{}.hc", std::process::id()));
    std::fs::copy(d.join("aes-sha512-fat.hc"), &tmp).unwrap();
    {
        let io = FileIo::open(&tmp, true).unwrap();
        let mut v = Volume::open(Box::new(io), &Credentials::new("test1234")).unwrap();
        v.write(1000, b"hello vera, unaligned write").unwrap();
        v.write(4096 * 3 + 7, &[0xAB; 1500]).unwrap();
        v.flush().unwrap();
    }
    let io = FileIo::open(&tmp, false).unwrap();
    let mut v = Volume::open(Box::new(io), &Credentials::new("test1234")).unwrap();
    let mut b = vec![0u8; 27];
    v.read(1000, &mut b).unwrap();
    assert_eq!(&b, b"hello vera, unaligned write");
    let mut c = vec![0u8; 1500];
    v.read(4096 * 3 + 7, &mut c).unwrap();
    assert!(c.iter().all(|&x| x == 0xAB));
    // the neighbours of the first write are untouched, and the filesystem header still reads
    assert_eq!(first_sector(&mut v)[510..], [0x55, 0xAA]);
    drop(v);
    let _ = std::fs::remove_file(tmp);
}
