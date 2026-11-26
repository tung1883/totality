use totality_vera::*;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("vera-create-{}-{name}.hc", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

fn creds(pw: &str) -> Credentials {
    let mut c = Credentials::new(pw);
    c.pim = 1; // 16,000 iterations: the tests are about the format, not about waiting
    c
}

fn open(p: &std::path::Path, pw: &str, rw: bool) -> Result<Volume> {
    Volume::open(Box::new(FileIo::open(p, rw).unwrap()), &creds(pw))
}

#[test]
fn every_algorithm_and_hash_makes_a_usable_volume() {
    let none = |_: u64, _: u64| true;
    for (i, algo) in Algo::all().into_iter().enumerate() {
        let prf = Prf::ALL[i % 5];
        let p = tmp(&format!("a{i}"));
        create_container(&p, 1 << 20 | 1 << 19, &CreateParams { algo: algo.clone(), prf, creds: creds("pw"), quick: i % 2 == 0 }, &none).unwrap();
        {
            let mut v = open(&p, "pw", true).unwrap();
            assert_eq!(v.info().algo, algo);
            assert_eq!(v.info().prf, prf);
            assert_eq!(v.size(), (3 << 19) - 2 * 131072);
            v.write(12345, b"secret").unwrap();
            v.flush().unwrap();
        }
        let mut v = open(&p, "pw", false).unwrap();
        let mut b = [0u8; 6];
        v.read(12345, &mut b).unwrap();
        assert_eq!(&b, b"secret", "{}", algo.name());
        assert!(matches!(open(&p, "nope", false), Err(Error::Unlock)));
        drop(v);
        std::fs::remove_file(p).unwrap();
    }
}

#[test]
fn hidden_volume_and_protection() {
    let none = |_: u64, _: u64| true;
    let p = tmp("hidden");
    let algo = Algo::from_name("AES").unwrap();
    create_container(&p, 4 << 20, &CreateParams { algo: algo.clone(), prf: Prf::Sha512, creds: creds("outer"), quick: true }, &none).unwrap();
    create_hidden(&p, &creds("outer"), 1 << 20, &CreateParams { algo, prf: Prf::Sha256, creds: creds("inner"), quick: true }, &none).unwrap();
    // each password opens its own volume
    let mut outer = open(&p, "outer", true).unwrap();
    let hidden_size = {
        let h = open(&p, "inner", false).unwrap();
        assert_eq!(h.size(), 1 << 20);
        assert!(h.info().slot.hidden());
        h.size()
    };
    assert!(!outer.info().slot.hidden());
    outer.write(0, b"decoy").unwrap();
    drop(outer);
    {
        let mut h = open(&p, "inner", true).unwrap();
        h.write(0, b"truth").unwrap();
        h.flush().unwrap();
    }
    // the outer volume, opened with protection, refuses to write over the hidden area
    let mut prot = Volume::open_protecting(&p, &creds("outer"), &creds("inner")).unwrap();
    prot.write(100, b"fine").unwrap();
    let end = prot.size() - 1000; // inside the hidden area (it sits at the end of the data area)
    assert!(prot.write(end, b"boom").is_err());
    drop(prot);
    let mut h = open(&p, "inner", false).unwrap();
    let mut b = [0u8; 5];
    h.read(0, &mut b).unwrap();
    assert_eq!(&b, b"truth");
    assert_eq!(h.size(), hidden_size);
    std::fs::remove_file(p).unwrap();
}

#[test]
fn change_password_keeps_the_data_and_backup_works() {
    let none = |_: u64, _: u64| true;
    let p = tmp("chg");
    create_container(&p, 1 << 20 | 1 << 19, &CreateParams { algo: Algo::from_name("Serpent-AES").unwrap(), prf: Prf::Sha512, creds: creds("old"), quick: true }, &none).unwrap();
    {
        let mut v = open(&p, "old", true).unwrap();
        v.write(4096, b"payload").unwrap();
        v.flush().unwrap();
    }
    let saved = export_headers(&p).unwrap();
    change_credentials(&p, &creds("old"), &creds("new"), Some(Prf::Whirlpool)).unwrap();
    assert!(matches!(open(&p, "old", false), Err(Error::Unlock)));
    let mut v = open(&p, "new", false).unwrap();
    assert_eq!(v.info().prf, Prf::Whirlpool);
    let mut b = [0u8; 7];
    v.read(4096, &mut b).unwrap();
    assert_eq!(&b, b"payload");
    drop(v);
    // the saved header area still opens with the old password, and putting it back restores the old password
    restore_headers(&p, &saved, &creds("old")).unwrap();
    assert!(open(&p, "old", false).is_ok());
    // a damaged main header is repaired from the backup
    {
        let mut io = FileIo::open(&p, true).unwrap();
        io.write_at(0, &[0u8; 512]).unwrap();
    }
    assert!(open(&p, "old", false).is_err());
    restore_internal_backup(&p, &creds("old")).unwrap();
    assert!(open(&p, "old", false).is_ok());
    // a wrong old password changes nothing
    assert!(matches!(change_credentials(&p, &creds("zzz"), &creds("x"), None), Err(Error::Unlock)));
    assert!(open(&p, "old", false).is_ok());
    std::fs::remove_file(p).unwrap();
}

#[test]
fn keyfiles_are_part_of_the_key() {
    let none = |_: u64, _: u64| true;
    let p = tmp("kf");
    let mut c = creds("pw");
    c.keyfiles = vec![b"some keyfile content".to_vec()];
    create_container(&p, 1 << 20 | 1 << 19, &CreateParams { algo: Algo::from_name("AES").unwrap(), prf: Prf::Sha512, creds: c.clone(), quick: true }, &none).unwrap();
    assert!(Volume::open(Box::new(FileIo::open(&p, false).unwrap()), &c).is_ok());
    assert!(open(&p, "pw", false).is_err(), "password alone must not open it");
    let mut other = creds("pw");
    other.keyfiles = vec![b"another".to_vec()];
    assert!(Volume::open(Box::new(FileIo::open(&p, false).unwrap()), &other).is_err());
    std::fs::remove_file(p).unwrap();
}
