//! Encryption of what leaves the computer: AES-256-GCM under a key that scrypt derives from the passphrase,
//! so that guessing the passphrase is slow and costs memory.
//!
//! A sealed piece is `TSW2 | salt (16) | nonce (12) | ciphertext and tag`. The salt travels with the piece:
//! the passphrase is all it takes to decrypt it. Finding the pieces again needs the manifest database.

use aes_gcm::{
    aead::{Aead, AeadCore, KeyInit, OsRng},
    Aes256Gcm, Key, Nonce,
};
use rand::RngCore;
use std::collections::HashMap;
use std::sync::Mutex;
use totality_core::{Error, Result};

const MAGIC: &[u8; 4] = b"TSW2";
const SALT: usize = 16;
const NONCE: usize = 12;
const HEADER: usize = MAGIC.len() + SALT + NONCE;
/// scrypt with 64 MiB of memory
const LOG_N: u8 = 16;

/// A passphrase, with the keys already derived from it.
pub struct Vault {
    passphrase: String,
    salt: [u8; SALT],
    keys: Mutex<HashMap<[u8; SALT], [u8; 32]>>,
}

impl Vault {
    pub fn new(passphrase: &str) -> Self {
        let mut salt = [0u8; SALT];
        rand::thread_rng().fill_bytes(&mut salt);
        Self { passphrase: passphrase.to_string(), salt, keys: Mutex::default() }
    }

    fn key(&self, salt: &[u8; SALT]) -> Result<[u8; 32]> {
        let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = keys.get(salt) {
            return Ok(*key);
        }
        let params = scrypt::Params::new(LOG_N, 8, 1, 32).map_err(|e| Error::apfs(format!("swarm key: {e}")))?;
        let mut key = [0u8; 32];
        scrypt::scrypt(self.passphrase.as_bytes(), salt, &params, &mut key).map_err(|e| Error::apfs(format!("swarm key: {e}")))?;
        keys.insert(*salt, key);
        Ok(key)
    }

    /// A key for things that need only be unguessable, such as the names of pieces.
    pub fn naming_key(&self) -> Result<[u8; 32]> {
        self.key(&self.salt)
    }

    pub fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let key = self.key(&self.salt)?;
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let sealed = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key))
            .encrypt(&nonce, plain)
            .map_err(|e| Error::apfs(format!("swarm encrypt: {e}")))?;
        let mut out = Vec::with_capacity(HEADER + sealed.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    pub fn open(&self, data: &[u8]) -> Result<Vec<u8>> {
        if data.len() < HEADER + 16 || &data[..MAGIC.len()] != MAGIC {
            return Err(Error::apfs("swarm decrypt: this is not a piece that Totality stored"));
        }
        let salt: [u8; SALT] = data[MAGIC.len()..MAGIC.len() + SALT].try_into().expect("length checked");
        let key = self.key(&salt)?;
        Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key))
            .decrypt(Nonce::from_slice(&data[MAGIC.len() + SALT..HEADER]), &data[HEADER..])
            .map_err(|_| Error::apfs("swarm decrypt: wrong passphrase, or the data was changed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_computer_needs_only_the_passphrase() {
        let sealed = Vault::new("correct horse battery").seal(b"hello").unwrap();
        assert_eq!(Vault::new("correct horse battery").open(&sealed).unwrap(), b"hello");
        assert!(Vault::new("correct horse batterz").open(&sealed).is_err());
    }

    #[test]
    fn short_and_long_passphrases_do_not_collide() {
        // padding used to make these the same key
        let sealed = Vault::new("abcdefghijkl").seal(b"x").unwrap();
        assert!(Vault::new("abcdefghijkl0").open(&sealed).is_err());
        let long = "a".repeat(40);
        let sealed = Vault::new(&long).seal(b"x").unwrap();
        assert!(Vault::new(&long[..32]).open(&sealed).is_err());
    }

    #[test]
    fn changed_or_foreign_data_is_refused() {
        let vault = Vault::new("correct horse battery");
        let sealed = vault.seal(b"").unwrap();
        assert_eq!(vault.open(&sealed).unwrap(), b"");
        for at in [0, 5, 22, sealed.len() - 1] {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert!(vault.open(&changed).is_err(), "byte {at}");
        }
        assert!(vault.open(b"TSW2 short").is_err());
    }
}
