//! Sealed-sender envelopes, PROTOCOL.md §5.4.
//!
//! `sealed = eph_pub (32) || XChaCha20-Poly1305(key, nonce, Inner, aad = SEAL_CONTEXT)`
//! where `key || nonce = HKDF-SHA256(ikm = X25519(eph, recipient_olm_curve25519),
//! info = SEAL_CONTEXT || eph_pub || recipient_pub)`. A fresh ephemeral key per
//! envelope makes the derived key unique, so the nonce can be derived too.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use mesh_proto::{Envelope, Inner, Message, PROTOCOL_VERSION};
use sha2::Sha256;
use vodozemac::{Curve25519PublicKey, Curve25519SecretKey};
use zeroize::Zeroizing;

use crate::olm::{MessageType, OlmAccount};
use crate::{CryptoError, Result};

/// HKDF info prefix and AEAD associated data for sealing.
pub const SEAL_CONTEXT: &[u8] = b"mesh/seal/v1";

const EPH_LEN: usize = 32;
const TAG_LEN: usize = 16;

fn derive(shared: &[u8; 32], eph_pub: &[u8; 32], recipient: &[u8; 32]) -> (XChaCha20Poly1305, XNonce) {
    let mut okm = Zeroizing::new([0u8; 56]);
    let mut info = Vec::with_capacity(SEAL_CONTEXT.len() + 64);
    info.extend_from_slice(SEAL_CONTEXT);
    info.extend_from_slice(eph_pub);
    info.extend_from_slice(recipient);
    Hkdf::<Sha256>::new(None, shared)
        .expand(&info, okm.as_mut())
        .expect("56 bytes is a valid HKDF-SHA256 output length");
    let cipher = XChaCha20Poly1305::new_from_slice(&okm[..32]).expect("32-byte key");
    let nonce: [u8; 24] = okm[32..].try_into().expect("24-byte nonce");
    (cipher, XNonce::from(nonce))
}

/// Seal an Olm message for a recipient, identified by their Olm Curve25519 key.
pub fn seal_envelope(
    recipient_olm_curve25519: &[u8],
    sender_identity_key: &[u8; 32],
    kind: MessageType,
    olm_ciphertext: &[u8],
) -> Result<Envelope> {
    let recipient = Curve25519PublicKey::from_slice(recipient_olm_curve25519)
        .map_err(|_| CryptoError::InvalidKey)?;
    let inner = Inner {
        sender_identity_key: sender_identity_key.to_vec(),
        olm_message_type: kind as u32,
        olm_ciphertext: olm_ciphertext.to_vec(),
    };

    let eph = Curve25519SecretKey::new();
    let eph_pub = Curve25519PublicKey::from(&eph).to_bytes();
    let shared = eph.diffie_hellman(&recipient).ok_or(CryptoError::InvalidKey)?;
    let (cipher, nonce) = derive(shared.as_bytes(), &eph_pub, &recipient.to_bytes());

    let plaintext = Zeroizing::new(inner.encode_to_vec());
    let ct = cipher
        .encrypt(&nonce, Payload { msg: &plaintext, aad: SEAL_CONTEXT })
        .map_err(|_| CryptoError::Decrypt)?;

    let mut sealed = Vec::with_capacity(EPH_LEN + ct.len());
    sealed.extend_from_slice(&eph_pub);
    sealed.extend_from_slice(&ct);
    Ok(Envelope { version: PROTOCOL_VERSION, sealed })
}

/// Open an envelope addressed to `account`. Returns the sender's IK, the Olm
/// message type and the Olm ciphertext. The sender's IK is *claimed*: it is
/// only authenticated once the Olm message decrypts under that contact's session.
pub fn open_envelope(account: &OlmAccount, envelope: &Envelope) -> Result<([u8; 32], MessageType, Vec<u8>)> {
    if envelope.version != PROTOCOL_VERSION {
        return Err(CryptoError::UnsupportedVersion(envelope.version));
    }
    if envelope.sealed.len() < EPH_LEN + TAG_LEN {
        return Err(CryptoError::Malformed("sealed too short"));
    }
    let (eph_bytes, ct) = envelope.sealed.split_at(EPH_LEN);
    let eph = Curve25519PublicKey::from_slice(eph_bytes).map_err(|_| CryptoError::InvalidKey)?;

    let secret = account.curve25519_secret()?;
    let shared = secret.diffie_hellman(&eph).ok_or(CryptoError::InvalidKey)?;
    let (cipher, nonce) = derive(shared.as_bytes(), &eph.to_bytes(), &account.curve25519());

    let plaintext = Zeroizing::new(
        cipher
            .decrypt(&nonce, Payload { msg: ct, aad: SEAL_CONTEXT })
            .map_err(|_| CryptoError::Decrypt)?,
    );
    let inner = Inner::decode(plaintext.as_slice())?;
    let sender: [u8; 32] = inner
        .sender_identity_key
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::Malformed("sender_identity_key"))?;
    let kind = MessageType::from_wire(inner.olm_message_type)?;
    Ok((sender, kind, inner.olm_ciphertext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_round_trip() {
        let bob = OlmAccount::new();
        let env = seal_envelope(&bob.curve25519(), &[7; 32], MessageType::PreKey, b"olm-ct").unwrap();
        assert_eq!(env.version, 1);
        let (sender, kind, ct) = open_envelope(&bob, &env).unwrap();
        assert_eq!(sender, [7; 32]);
        assert_eq!(kind, MessageType::PreKey);
        assert_eq!(ct, b"olm-ct");
    }

    #[test]
    fn every_flipped_byte_fails_to_open() {
        let bob = OlmAccount::new();
        let env = seal_envelope(&bob.curve25519(), &[7; 32], MessageType::Normal, b"hello").unwrap();
        for i in 0..env.sealed.len() {
            let mut bad = env.clone();
            bad.sealed[i] ^= 0x01;
            assert!(open_envelope(&bob, &bad).is_err(), "flip at {i} accepted");
        }
    }

    #[test]
    fn unlinkable_and_only_recipient_can_open() {
        let bob = OlmAccount::new();
        let eve = OlmAccount::new();
        let a = seal_envelope(&bob.curve25519(), &[7; 32], MessageType::Normal, b"same").unwrap();
        let b = seal_envelope(&bob.curve25519(), &[7; 32], MessageType::Normal, b"same").unwrap();
        // Fresh ephemeral key each time: no shared bytes to link the two.
        assert_ne!(a.sealed[..32], b.sealed[..32]);
        assert_ne!(a.sealed[32..], b.sealed[32..]);
        assert!(matches!(open_envelope(&eve, &a), Err(CryptoError::Decrypt)));
    }

    #[test]
    fn rejects_bad_envelopes() {
        let bob = OlmAccount::new();
        let mut env = seal_envelope(&bob.curve25519(), &[7; 32], MessageType::Normal, b"x").unwrap();
        env.version = 2;
        assert!(matches!(open_envelope(&bob, &env), Err(CryptoError::UnsupportedVersion(2))));
        let short = Envelope { version: 1, sealed: vec![0; 47] };
        assert!(matches!(open_envelope(&bob, &short), Err(CryptoError::Malformed(_))));
        // All-zero ephemeral key is non-contributory.
        let zero = Envelope { version: 1, sealed: vec![0; 64] };
        assert!(open_envelope(&bob, &zero).is_err());
        assert!(seal_envelope(&[1; 5], &[7; 32], MessageType::Normal, b"x").is_err());
        assert!(seal_envelope(&[0; 32], &[7; 32], MessageType::Normal, b"x").is_err());
    }
}
