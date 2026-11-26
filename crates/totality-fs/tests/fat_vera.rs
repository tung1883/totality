use totality_fs::*;
use totality_vera::*;
use std::io::Cursor;

fn sample(name: &str) -> Option<std::path::PathBuf> {
    let d = std::path::PathBuf::from(std::env::var_os("VERA_SAMPLES")?);
    let tmp = std::env::temp_dir().join(format!("fs-{}-{name}.hc", std::process::id()));
    std::fs::copy(d.join(format!("{name}.hc")), &tmp).ok()?;
    Some(tmp)
}

fn open_fs(p: &std::path::Path, writable: bool) -> Box<dyn Fs> {
    let v = Volume::open(Box::new(FileIo::open(p, writable).unwrap()), &Credentials::new("test1234")).unwrap();
    totality_fs::open(Box::new(VolStream::new(v)), writable).unwrap()
}

#[test]
fn fat_inside_veracrypt_read_write() {
    let Some(p) = sample("aes-sha512-fat") else { return };
    {
        let mut fs = open_fs(&p, true);
        assert!(fs.kind().starts_with("FAT"));
        let (free, total) = fs.free_total().unwrap();
        assert!(free > 0 && free <= total);
        fs.mkdir("Docs").unwrap();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        fs.write_file("Docs/Grüße ünïcode.bin", &mut Cursor::new(data.clone()), 1_700_000_000).unwrap();
        fs.write_file("a.txt", &mut Cursor::new(b"hello".to_vec()), 0).unwrap();
        fs.rename("a.txt", "Docs/b.txt").unwrap();
        fs.flush().unwrap();
        let l = fs.list("Docs").unwrap();
        assert_eq!(l.len(), 2, "{l:?}");
        let e = fs.stat("Docs/Grüße ünïcode.bin").unwrap().unwrap();
        assert_eq!(e.size, 300_000);
        assert_eq!(e.mtime, 1_700_000_000);
    }
    let mut fs = open_fs(&p, false);
    let mut b = vec![0u8; 300_000];
    let n = fs.read("Docs/Grüße ünïcode.bin", 0, &mut b).unwrap();
    assert_eq!(n, 300_000);
    assert!(b.iter().enumerate().all(|(i, &x)| x == (i % 251) as u8));
    let mut c = [0u8; 10];
    assert_eq!(fs.read("Docs/b.txt", 1, &mut c).unwrap(), 4);
    assert_eq!(&c[..4], b"ello");
    assert!(fs.write_file("x", &mut Cursor::new(vec![1]), 0).is_err(), "read-only open must refuse writes");
    drop(fs);
    let _ = std::fs::remove_file(p);
}
