use aes_gcm::{
    aead::{Aead, AeadCore, KeyInit, OsRng},
    Aes256Gcm, Key, Nonce,
};
use totality_core::{Error, Result};

/// Normalize a passphrase to exactly 32 bytes by padding/truncating with b'0' (0x30).
pub fn normalize_key(s: &str) -> [u8; 32] {
    let mut key = [b'0'; 32];
    let bytes = s.as_bytes();
    let len = bytes.len().min(32);
    key[..len].copy_from_slice(&bytes[..len]);
    key
}

/// Encrypt plaintext. Wire format: `iv(12) | auth_tag(16) | ciphertext`.
pub fn encrypt(key: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|e| Error::apfs(format!("swarm encrypt: {e}")))?;
    // aes-gcm appends auth_tag to ciphertext, so ciphertext = actual_ct + tag(16)
    let mut out = Vec::with_capacity(12 + ciphertext.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypt data in `iv(12) | auth_tag(16) | ciphertext` wire format.
pub fn decrypt(key: &[u8; 32], data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 12 + 16 {
        return Err(Error::apfs("swarm decrypt: data too short"));
    }
    let nonce = Nonce::from_slice(&data[..12]);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    cipher
        .decrypt(nonce, &data[12..])
        .map_err(|e| Error::apfs(format!("swarm decrypt: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_empty() {
        let key = normalize_key("testkey");
        let ct = encrypt(&key, b"").unwrap();
        let pt = decrypt(&key, &ct).unwrap();
        assert_eq!(pt, b"");
    }

    #[test]
    fn roundtrip_data() {
        let key = normalize_key("my-secret-passphrase");
        let data = b"hello world from totality-swarm";
        let ct = encrypt(&key, data).unwrap();
        let pt = decrypt(&key, &ct).unwrap();
        assert_eq!(pt, data);
    }

    #[test]
    fn wrong_key_fails() {
        let key1 = normalize_key("key1");
        let key2 = normalize_key("key2");
        let ct = encrypt(&key1, b"secret").unwrap();
        assert!(decrypt(&key2, &ct).is_err());
    }

    #[test]
    fn normalize_key_padding() {
        let k = normalize_key("abc");
        assert_eq!(&k[..3], b"abc");
        assert_eq!(&k[3..], &[b'0'; 29]);
    }

    #[test]
    fn normalize_key_truncation() {
        let long = "a".repeat(100);
        let k = normalize_key(&long);
        assert_eq!(k, [b'a'; 32]);
    }
}
