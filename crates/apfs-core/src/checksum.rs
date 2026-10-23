//! Fletcher-64 object checksums, CRC32C name hashes, name folding.
use unicode_normalization::UnicodeNormalization;

const M32: u64 = 0xFFFF_FFFF;

/// Fletcher-64 over `buf` (the object minus its first 8 bytes).
pub fn fletcher64(buf: &[u8]) -> u64 {
    let n = buf.len() / 4;
    let (mut s1, mut s2) = (0u64, 0u64);
    // s2 = sum of running s1 = sum (n-i)*w_i; reduce every 1024 words to stay inside u64
    for chunk in buf[..n * 4].chunks(4096) {
        for w in chunk.chunks_exact(4) {
            s1 += u32::from_le_bytes([w[0], w[1], w[2], w[3]]) as u64;
            s2 += s1;
        }
        s1 %= M32;
        s2 %= M32;
    }
    let c1 = M32 - ((s1 + s2) % M32);
    let c2 = M32 - ((s1 + c1) % M32);
    (c2 << 32) | c1
}

pub fn set_cksum(b: &mut [u8]) {
    let c = fletcher64(&b[8..]);
    b[0..8].copy_from_slice(&c.to_le_bytes());
}

pub fn check_cksum(b: &[u8]) -> bool {
    b.len() >= 8 && u64::from_le_bytes(b[0..8].try_into().unwrap()) == fletcher64(&b[8..])
}

const fn make_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC: [u32; 256] = make_table();

/// Raw CRC32C (no final xor), as the kernel's crc32c().
pub fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = CRC[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

fn nfd(s: &str) -> String {
    s.nfd().collect()
}

/// `NFD(name)`, or `NFD(casefold(NFD(name)))` when case-folding.
pub fn fold_name(name: &str, case_fold: bool) -> String {
    let s = nfd(name);
    if case_fold {
        nfd(&caseless::default_case_fold_str(&s))
    } else {
        s
    }
}

/// The `name_len_and_hash` hash part (already shifted into bits 10..32).
pub fn name_hash(name: &str, case_fold: bool) -> u32 {
    let s = fold_name(name, case_fold);
    let mut h = 0xFFFF_FFFFu32;
    for ch in s.chars() {
        h = crc32c(h, &(ch as u32).to_le_bytes());
    }
    (h & 0x3F_FFFF) << 10
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_check_value() {
        // standard CRC-32C check value of "123456789" is 0xE3069283 (with init/final xor of 0xFFFFFFFF)
        assert_eq!(!crc32c(0xFFFF_FFFF, b"123456789"), 0xE306_9283);
    }

    #[test]
    fn name_hash_matches_python() {
        // expected values generated with apfs_native.name_hash (Python 3 casefold + NFD)
        let long = "x".repeat(200);
        let names = [
            "a", "Hello.txt", "ÄÖÜ straße", "e\u{301}cole", "ﬁle", "İstanbul", "日本語.txt", "ǅ", "Σίσυφος", &long,
        ];
        let plain = [
            2035789824u32, 459081728, 658788352, 3062079488, 3099479040, 3299698688, 2613069824, 3769586688,
            2347867136, 1508386816,
        ];
        let folded = [
            2035789824u32, 3797651456, 2543534080, 3062079488, 972129280, 1034678272, 2613069824, 1787539456,
            2871778304, 1508386816,
        ];
        for (i, n) in names.iter().enumerate() {
            assert_eq!(name_hash(n, false), plain[i], "plain {n}");
            assert_eq!(name_hash(n, true), folded[i], "folded {n}");
        }
    }

    #[test]
    fn fletcher_roundtrip() {
        let mut b = vec![0u8; 4096];
        for (i, x) in b.iter_mut().enumerate().skip(8) {
            *x = (i * 7 + 3) as u8;
        }
        set_cksum(&mut b);
        assert!(check_cksum(&b));
        b[100] ^= 1;
        assert!(!check_cksum(&b));
    }

    #[test]
    fn fletcher_matches_naive() {
        let buf: Vec<u8> = (0..4088u32).map(|i| (i.wrapping_mul(2654435761) >> 7) as u8).collect();
        let n = buf.len() / 4;
        let words: Vec<u64> = buf.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap()) as u64).collect();
        let s1: u64 = words.iter().sum::<u64>() % M32;
        let s2: u64 = words.iter().enumerate().map(|(i, w)| (n - i) as u64 * w % M32).sum::<u64>() % M32;
        let c1 = M32 - ((s1 + s2) % M32);
        let c2 = M32 - ((s1 + c1) % M32);
        assert_eq!(fletcher64(&buf), (c2 << 32) | c1);
    }
}
