//! Keyfiles are folded into the password: each file feeds a CRC-32 stream into a 64-byte pool, and the pool is
//! added (byte by byte, mod 256) to the password padded with zeros to 64 bytes.
const POOL: usize = 64;
const MAX_READ: usize = 1 << 20;

fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    for (i, e) in t.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *e = c;
    }
    t
}

/// `len` random bytes for a new keyfile (VeraCrypt makes 64; up to 1 MiB count).
pub fn random_keyfile(len: usize) -> Vec<u8> {
    let mut v = vec![0u8; len.clamp(64, MAX_READ)];
    getrandom::getrandom(&mut v).expect("the system random source failed");
    v
}

pub fn apply_keyfiles(password: &[u8], keyfiles: &[Vec<u8>]) -> Vec<u8> {
    if keyfiles.is_empty() {
        return password.to_vec();
    }
    let table = crc_table();
    let mut pool = [0u8; POOL];
    for kf in keyfiles {
        let (mut crc, mut pos) = (0xFFFF_FFFFu32, 0usize);
        for &b in &kf[..kf.len().min(MAX_READ)] {
            crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
            for shift in [24, 16, 8, 0] {
                pool[pos] = pool[pos].wrapping_add((crc >> shift) as u8);
                pos += 1;
            }
            if pos >= POOL {
                pos = 0;
            }
        }
    }
    let mut out = password.to_vec();
    if out.len() < POOL {
        out.resize(POOL, 0);
    }
    for i in 0..POOL {
        out[i] = out[i].wrapping_add(pool[i]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_keyfiles_leaves_the_password() {
        assert_eq!(apply_keyfiles(b"abc", &[]), b"abc");
    }

    #[test]
    fn keyfile_changes_and_pads_the_password() {
        let a = apply_keyfiles(b"abc", &[vec![1, 2, 3, 4, 5]]);
        assert_eq!(a.len(), 64);
        assert_ne!(&a[..3], b"abc");
        assert_eq!(a, apply_keyfiles(b"abc", &[vec![1, 2, 3, 4, 5]]));
    }
}
