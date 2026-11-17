//! Locator records (PROTOCOL.md §6.3): where a user's device can be reached,
//! published to the DHT so that only contacts can find or read it.
//!
//! ```text
//! epoch      = floor(unix_time / 86400)
//! record_key = HMAC-SHA256(LS, "mesh/loc/key" || u64_be(epoch))
//! record_enc = HKDF-SHA256(ikm = LS, info = "mesh/loc/enc" || u64_be(epoch))
//! record_val = nonce(24) || XChaCha20-Poly1305(record_enc, Locator, aad = record_key)
//! ```
//!
//! The signature is by IK over `"mesh/loc/v1" || Locator` encoded with an
//! empty `signature` field (prost encodes fields in order, so this is stable).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use mesh_proto::{Locator, Message};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::identity::{IdentityKey, verify};
use crate::util::random;
use crate::{CryptoError, Result};

/// Signature context for a locator.
pub const LOCATOR_CONTEXT: &[u8] = b"mesh/loc/v1";
/// Seconds per locator epoch.
pub const LOCATOR_EPOCH_SECS: u64 = 86_400;
/// Locator records expire from the DHT after this long (36 h).
pub const LOCATOR_TTL_SECS: u64 = 36 * 3600;
/// Largest sealed record we publish or accept.
pub const MAX_LOCATOR_RECORD: usize = 8 * 1024;

/// The epoch containing `unix_secs`.
pub fn locator_epoch(unix_secs: u64) -> u64 {
    unix_secs / LOCATOR_EPOCH_SECS
}

/// The DHT key for `epoch`. Only holders of LS can compute it.
pub fn locator_record_key(ls: &[u8; 32], epoch: u64) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(ls).expect("HMAC takes any key length");
    mac.update(b"mesh/loc/key");
    mac.update(&epoch.to_be_bytes());
    mac.finalize().into_bytes().into()
}

fn record_enc_key(ls: &[u8; 32], epoch: u64) -> Zeroizing<[u8; 32]> {
    let mut info = b"mesh/loc/enc".to_vec();
    info.extend_from_slice(&epoch.to_be_bytes());
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, ls).expand(&info, key.as_mut()).expect("32 bytes is a valid HKDF length");
    key
}

fn signed_bytes(loc: &Locator) -> Vec<u8> {
    Locator { signature: Vec::new(), ..loc.clone() }.encode_to_vec()
}

/// Build and sign a locator for our current device key and addresses.
pub fn sign_locator(ik: &IdentityKey, device_key: &[u8; 32], addrs: Vec<String>, published_at: u64) -> Locator {
    let mut loc = Locator { device_key: device_key.to_vec(), addrs, published_at, signature: Vec::new() };
    loc.signature = ik.sign(LOCATOR_CONTEXT, &signed_bytes(&loc)).to_vec();
    loc
}

/// Check a locator's IK signature. DHT nodes can return anything (§6.3).
pub fn verify_locator(ik_public: &[u8], loc: &Locator) -> Result<()> {
    if loc.device_key.len() != 32 {
        return Err(CryptoError::Malformed("locator device key"));
    }
    verify(ik_public, LOCATOR_CONTEXT, &signed_bytes(loc), &loc.signature)
}

/// Encrypt a signed locator into a record value for `epoch`.
pub fn seal_locator(ls: &[u8; 32], epoch: u64, loc: &Locator) -> Result<Vec<u8>> {
    let key = record_enc_key(ls, epoch);
    let aad = locator_record_key(ls, epoch);
    let nonce: [u8; 24] = random();
    let ct = XChaCha20Poly1305::new_from_slice(key.as_ref()).expect("32-byte key")
        .encrypt(&XNonce::from(nonce), Payload { msg: &loc.encode_to_vec(), aad: &aad })
        .map_err(|_| CryptoError::Decrypt)?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&ct);
    if out.len() > MAX_LOCATOR_RECORD {
        return Err(CryptoError::TooLarge);
    }
    Ok(out)
}

/// Decrypt a record value for `epoch` and verify it against the contact's IK.
pub fn open_locator(ls: &[u8; 32], epoch: u64, ik_public: &[u8], value: &[u8]) -> Result<Locator> {
    if value.len() < 24 + 16 || value.len() > MAX_LOCATOR_RECORD {
        return Err(CryptoError::Malformed("locator record length"));
    }
    let key = record_enc_key(ls, epoch);
    let aad = locator_record_key(ls, epoch);
    let (nonce, ct) = value.split_at(24);
    let pt = Zeroizing::new(
        XChaCha20Poly1305::new_from_slice(key.as_ref()).expect("32-byte key")
            .decrypt(&XNonce::try_from(nonce).expect("24-byte nonce"), Payload { msg: ct, aad: &aad })
            .map_err(|_| CryptoError::Decrypt)?,
    );
    let loc = Locator::decode(pt.as_slice())?;
    verify_locator(ik_public, &loc)?;
    Ok(loc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (IdentityKey, [u8; 32], Locator) {
        let ik = IdentityKey::generate();
        let loc = sign_locator(&ik, &[7; 32], vec!["/ip4/1.2.3.4/udp/1/quic-v1".into()], 1_700_000_000);
        (ik, [9; 32], loc)
    }

    #[test]
    fn epoch_and_keys_depend_on_ls_and_epoch() {
        assert_eq!(locator_epoch(86_399), 0);
        assert_eq!(locator_epoch(86_400), 1);
        let a = locator_record_key(&[1; 32], 5);
        assert_ne!(a, locator_record_key(&[1; 32], 6));
        assert_ne!(a, locator_record_key(&[2; 32], 5));
        assert_eq!(a, locator_record_key(&[1; 32], 5));
    }

    #[test]
    fn seal_open_round_trip() {
        let (ik, ls, loc) = fixture();
        let rec = seal_locator(&ls, 10, &loc).unwrap();
        assert_eq!(open_locator(&ls, 10, &ik.public(), &rec).unwrap(), loc);
        // A fresh nonce each time.
        assert_ne!(rec, seal_locator(&ls, 10, &loc).unwrap());
    }

    #[test]
    fn wrong_epoch_ls_ik_or_tamper_fails() {
        let (ik, ls, loc) = fixture();
        let rec = seal_locator(&ls, 10, &loc).unwrap();
        assert!(open_locator(&ls, 11, &ik.public(), &rec).is_err());
        assert!(open_locator(&[8; 32], 10, &ik.public(), &rec).is_err());
        let other = IdentityKey::generate();
        assert!(matches!(open_locator(&ls, 10, &other.public(), &rec), Err(CryptoError::BadSignature)));
        for i in [0, 24, rec.len() - 1] {
            let mut bad = rec.clone();
            bad[i] ^= 1;
            assert!(open_locator(&ls, 10, &ik.public(), &bad).is_err(), "byte {i}");
        }
        assert!(open_locator(&ls, 10, &ik.public(), &rec[..30]).is_err());
    }

    #[test]
    fn signature_covers_every_field() {
        let (ik, _, loc) = fixture();
        verify_locator(&ik.public(), &loc).unwrap();
        let mut l = loc.clone();
        l.addrs.push("/ip4/6.6.6.6/tcp/1".into());
        assert!(verify_locator(&ik.public(), &l).is_err());
        let mut l = loc.clone();
        l.published_at += 1;
        assert!(verify_locator(&ik.public(), &l).is_err());
        let mut l = loc.clone();
        l.device_key[0] ^= 1;
        assert!(verify_locator(&ik.public(), &l).is_err());
        let mut l = loc;
        l.device_key.pop();
        assert!(verify_locator(&ik.public(), &l).is_err());
    }

    #[test]
    fn a_forged_record_signed_by_someone_else_is_rejected() {
        let (ik, ls, _) = fixture();
        let mallory = IdentityKey::generate();
        let forged = sign_locator(&mallory, &[7; 32], vec![], 1);
        let rec = seal_locator(&ls, 3, &forged).unwrap();
        assert!(open_locator(&ls, 3, &ik.public(), &rec).is_err());
    }

    #[test]
    fn oversized_locator_is_refused() {
        let (ik, ls, _) = fixture();
        let loc = sign_locator(&ik, &[7; 32], vec!["x".repeat(MAX_LOCATOR_RECORD)], 1);
        assert!(matches!(seal_locator(&ls, 1, &loc), Err(CryptoError::TooLarge)));
    }
}
