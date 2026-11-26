//! TrueCrypt 7.x mode. The volumes here are built by the test itself from the documented TrueCrypt header layout
//! (magic "TRUE", fixed PBKDF2 counts, no PIM), so they prove the code is self-consistent, not that it matches
//! volumes made by TrueCrypt itself.
use totality_vera::*;

const DATA_AREA: u64 = 131072;

fn be64(v: u64) -> [u8; 8] {
    v.to_be_bytes()
}

/// A volume of `total` host bytes, made the way TrueCrypt 7.x made it.
fn make(total: usize, pw: &str, prf: Prf, algo: &Algo) -> Vec<u8> {
    let salt = [7u8; 64];
    let vol_size = total as u64 - 2 * DATA_AREA;
    let mut dec = vec![0u8; 448];
    dec[0..4].copy_from_slice(b"TRUE");
    dec[4..6].copy_from_slice(&5u16.to_be_bytes()); // header version
    dec[6..8].copy_from_slice(&0x0700u16.to_be_bytes()); // min program 7.0
    dec[28..36].copy_from_slice(&be64(0)); // hidden size
    dec[36..44].copy_from_slice(&be64(vol_size));
    dec[44..52].copy_from_slice(&be64(DATA_AREA)); // encrypted area start
    dec[52..60].copy_from_slice(&be64(vol_size));
    dec[64..68].copy_from_slice(&512u32.to_be_bytes());
    for (i, b) in dec[192..448].iter_mut().enumerate() {
        *b = (i * 7 + 3) as u8; // the master keys
    }
    let c1 = crc32fast::hash(&dec[192..448]);
    dec[8..12].copy_from_slice(&c1.to_be_bytes());
    let c2 = crc32fast::hash(&dec[0..188]);
    dec[188..192].copy_from_slice(&c2.to_be_bytes());

    let mut dk = vec![0u8; 192];
    prf.derive(pw.as_bytes(), &salt, prf.iterations_truecrypt(), &mut dk);
    Keys::new(algo, &dk[..algo.key_len() * 2]).encrypt(0, &mut dec);

    let mut host = vec![0u8; total];
    host[..64].copy_from_slice(&salt);
    host[64..512].copy_from_slice(&dec);
    host
}

fn tc(pw: &str) -> Credentials {
    let mut c = Credentials::new(pw);
    c.truecrypt = true;
    c
}

#[test]
fn opens_a_truecrypt_volume_with_every_hash_and_algorithm() {
    let mut n = 0;
    for algo in Algo::truecrypt() {
        for prf in Prf::TRUECRYPT {
            let host = make(1 << 19, "tc-pass", prf, &algo);
            let mut v = Volume::open(Box::new(MemIo(host)), &tc("tc-pass")).unwrap_or_else(|_| panic!("{} / {}", algo.name(), prf.name()));
            assert_eq!(v.info().prf, prf);
            assert_eq!(v.info().algo, algo);
            assert_eq!(v.size(), (1 << 19) - 2 * DATA_AREA);
            v.write(1000, b"hello truecrypt").unwrap();
            let mut b = [0u8; 15];
            v.read(1000, &mut b).unwrap();
            assert_eq!(&b, b"hello truecrypt");
            n += 1;
        }
    }
    assert_eq!(n, 24);
}

#[test]
fn wrong_password_and_wrong_mode_are_refused() {
    let host = make(1 << 19, "right", Prf::Ripemd160, &Algo::truecrypt()[0]);
    assert!(matches!(Volume::open(Box::new(MemIo(host.clone())), &tc("wrong")), Err(Error::Unlock)));
    // the same volume does not open as a VeraCrypt one (other magic, other iteration counts)
    let mut vera = Credentials::new("right");
    vera.pim = 1;
    assert!(matches!(Volume::open(Box::new(MemIo(host)), &vera), Err(Error::Unlock)));
}
