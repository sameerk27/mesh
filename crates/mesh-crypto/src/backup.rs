//! Encrypted backup header (BUILD_PLAN P7; PROTOCOL.md §9).
//!
//! A backup file is this header followed by a SQLCipher database encrypted
//! under a random 32-byte *backup key*. The header wraps that key, plus the
//! BLAKE3 hash of the database bytes that follow, under a key derived from
//! the user's passphrase with Argon2id:
//!
//! ```text
//! magic    "MESHBAK1"                      8
//! m_kib    Argon2id memory, KiB, LE u32     4
//! t        Argon2id passes, LE u32          4
//! p        Argon2id lanes, LE u32           4
//! salt                                     16
//! nonce    XChaCha20-Poly1305              24
//! wrapped  AEAD(backup key ‖ BLAKE3(db))   64 + 16 tag
//! ```
//!
//! The AEAD's associated data is everything before `wrapped`, so the KDF
//! parameters can't be swapped. The hash covers the database bytes, so the
//! whole file is authenticated, not only each SQLCipher page.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use crate::error::{CryptoError, Result};
use crate::util::random;

pub const BACKUP_MAGIC: &[u8; 8] = b"MESHBAK1";
/// Bytes before the database.
pub const BACKUP_HEADER_LEN: usize = 8 + 12 + 16 + 24 + 64 + 16;
/// Shortest passphrase the core accepts. The app asks for more.
pub const MIN_BACKUP_PASSPHRASE: usize = 8;

/// Argon2id cost. Defaults take about a second on a mid-range phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        Self { m_kib: 64 * 1024, t: 3, p: 1 }
    }
}

impl KdfParams {
    /// Ceilings for parameters read from a file: a crafted backup must not
    /// make the phone allocate gigabytes or spin for hours.
    /// 256 MiB: four times the default, and still allocatable on a phone.
    const MAX_M_KIB: u32 = 256 * 1024;
    const MAX_T: u32 = 16;
    const MAX_P: u32 = 8;

    fn check(self) -> Result<Params> {
        if self.m_kib > Self::MAX_M_KIB || self.t > Self::MAX_T || self.p > Self::MAX_P {
            return Err(CryptoError::Malformed("backup KDF parameters out of range"));
        }
        Params::new(self.m_kib, self.t, self.p, Some(32)).map_err(|_| CryptoError::Malformed("backup KDF parameters"))
    }
}

/// What the header protects.
pub struct BackupSecrets {
    /// SQLCipher key of the database that follows the header.
    pub db_key: Zeroizing<[u8; 32]>,
    /// BLAKE3 of the database bytes.
    pub db_hash: [u8; 32],
}

/// A fresh random SQLCipher key for a backup database.
pub fn new_backup_key() -> Zeroizing<[u8; 32]> {
    Zeroizing::new(random::<32>())
}

fn derive(passphrase: &str, salt: &[u8], params: KdfParams) -> Result<Zeroizing<[u8; 32]>> {
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params.check()?);
    let mut key = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .map_err(|_| CryptoError::Malformed("backup KDF"))?;
    Ok(key)
}

/// Build the header for a database encrypted under `secrets.db_key`.
pub fn seal_backup_header(passphrase: &str, secrets: &BackupSecrets, params: KdfParams) -> Result<Vec<u8>> {
    if passphrase.chars().count() < MIN_BACKUP_PASSPHRASE {
        return Err(CryptoError::Malformed("backup passphrase too short"));
    }
    let salt = random::<16>();
    let nonce = random::<24>();
    let key = derive(passphrase, &salt, params)?;
    let mut h = Vec::with_capacity(BACKUP_HEADER_LEN);
    h.extend_from_slice(BACKUP_MAGIC);
    h.extend_from_slice(&params.m_kib.to_le_bytes());
    h.extend_from_slice(&params.t.to_le_bytes());
    h.extend_from_slice(&params.p.to_le_bytes());
    h.extend_from_slice(&salt);
    h.extend_from_slice(&nonce);
    let mut plain = Zeroizing::new([0u8; 64]);
    plain[..32].copy_from_slice(secrets.db_key.as_ref());
    plain[32..].copy_from_slice(&secrets.db_hash);
    let ct = XChaCha20Poly1305::new_from_slice(key.as_ref())
        .expect("32-byte key")
        .encrypt(&XNonce::from(nonce), Payload { msg: plain.as_ref(), aad: &h })
        .map_err(|_| CryptoError::Decrypt)?;
    h.extend_from_slice(&ct);
    debug_assert_eq!(h.len(), BACKUP_HEADER_LEN);
    Ok(h)
}

/// Whether `bytes` starts like a Mesh backup (for a friendly error message).
pub fn is_backup(bytes: &[u8]) -> bool {
    bytes.starts_with(BACKUP_MAGIC)
}

/// Open a header. A wrong passphrase and a tampered header both give
/// [`CryptoError::Decrypt`].
pub fn open_backup_header(passphrase: &str, header: &[u8]) -> Result<BackupSecrets> {
    if header.len() != BACKUP_HEADER_LEN {
        return Err(CryptoError::Malformed("backup header length"));
    }
    if !is_backup(header) {
        return Err(CryptoError::Malformed("not a Mesh backup"));
    }
    let u32_at = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().expect("4 bytes"));
    let params = KdfParams { m_kib: u32_at(8), t: u32_at(12), p: u32_at(16) };
    let (aad, ct) = header.split_at(BACKUP_HEADER_LEN - 80);
    let salt = &aad[20..36];
    let nonce: [u8; 24] = aad[36..60].try_into().expect("24 bytes");
    let key = derive(passphrase, salt, params)?;
    let plain = Zeroizing::new(
        XChaCha20Poly1305::new_from_slice(key.as_ref())
            .expect("32-byte key")
            .decrypt(&XNonce::from(nonce), Payload { msg: ct, aad })
            .map_err(|_| CryptoError::Decrypt)?,
    );
    let mut db_key = Zeroizing::new([0u8; 32]);
    db_key.copy_from_slice(&plain[..32]);
    Ok(BackupSecrets { db_key, db_hash: plain[32..64].try_into().expect("32 bytes") })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Cheap parameters keep the tests fast; the format is the same.
    const FAST: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };

    fn secrets() -> BackupSecrets {
        BackupSecrets { db_key: Zeroizing::new([7; 32]), db_hash: [9; 32] }
    }

    #[test]
    fn round_trip() {
        let h = seal_backup_header("correct horse battery", &secrets(), FAST).unwrap();
        assert_eq!(h.len(), BACKUP_HEADER_LEN);
        assert!(is_backup(&h));
        let s = open_backup_header("correct horse battery", &h).unwrap();
        assert_eq!((*s.db_key, s.db_hash), ([7; 32], [9; 32]));
    }

    #[test]
    fn salt_and_nonce_are_fresh() {
        let a = seal_backup_header("correct horse battery", &secrets(), FAST).unwrap();
        let b = seal_backup_header("correct horse battery", &secrets(), FAST).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn wrong_passphrase_and_every_flipped_byte_fail() {
        let h = seal_backup_header("correct horse battery", &secrets(), FAST).unwrap();
        assert!(matches!(open_backup_header("correct horse batterY", &h), Err(CryptoError::Decrypt)));
        for i in 0..h.len() {
            let mut t = h.clone();
            t[i] ^= 1;
            assert!(open_backup_header("correct horse battery", &t).is_err(), "byte {i}");
        }
        assert!(open_backup_header("correct horse battery", &h[..h.len() - 1]).is_err());
    }

    #[test]
    fn short_passphrases_and_hostile_parameters_are_refused() {
        assert!(seal_backup_header("short", &secrets(), FAST).is_err());
        let mut h = seal_backup_header("correct horse battery", &secrets(), FAST).unwrap();
        h[8..12].copy_from_slice(&u32::MAX.to_le_bytes()); // 4 TiB of memory
        assert!(matches!(open_backup_header("correct horse battery", &h), Err(CryptoError::Malformed(_))));
        let mut h = seal_backup_header("correct horse battery", &secrets(), FAST).unwrap();
        h[12..16].copy_from_slice(&1000u32.to_le_bytes());
        assert!(matches!(open_backup_header("correct horse battery", &h), Err(CryptoError::Malformed(_))));
    }

    #[test]
    fn default_parameters_are_accepted() {
        assert!(KdfParams::default().check().is_ok());
    }
}
