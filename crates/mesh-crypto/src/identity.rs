//! Identity key (IK) and device key (DK), PROTOCOL.md §4.1.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use mesh_proto::{DeviceCertificate, KeyUpdate};
use zeroize::Zeroizing;

use crate::util::{array, concat, random};
use crate::{CryptoError, Result};

/// Signature context for a DK certificate.
pub const DEVICE_CERT_CONTEXT: &[u8] = b"mesh/dk/v1";
/// Signature context for a fallback-key announcement (`KeyUpdate`).
pub const FALLBACK_KEY_CONTEXT: &[u8] = b"mesh/fbk/v1";

macro_rules! ed25519_key {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        pub struct $name(SigningKey);

        impl $name {
            /// Generate a fresh key from the OS RNG.
            pub fn generate() -> Self {
                let seed = Zeroizing::new(random::<32>());
                Self(SigningKey::from_bytes(&seed))
            }

            /// Restore from the 32-byte secret seed.
            pub fn from_secret_bytes(seed: &[u8; 32]) -> Self {
                Self(SigningKey::from_bytes(seed))
            }

            /// The 32-byte secret seed, for storage. Zeroized on drop.
            pub fn secret_bytes(&self) -> Zeroizing<[u8; 32]> {
                Zeroizing::new(self.0.to_bytes())
            }

            /// The 32-byte public key.
            pub fn public(&self) -> [u8; 32] {
                self.0.verifying_key().to_bytes()
            }

            /// Ed25519 over `context || message`.
            pub fn sign(&self, context: &[u8], message: &[u8]) -> [u8; 64] {
                self.0.sign(&concat(context, &[message])).to_bytes()
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_tuple(stringify!($name)).field(&"<redacted>").finish()
            }
        }
    };
}

ed25519_key!(IdentityKey, "Long-term Ed25519 identity key. *Is* the user; never leaves the device.");
ed25519_key!(DeviceKey, "Ed25519 transport key; its public half becomes the libp2p PeerId. Rotatable.");
ed25519_key!(MailboxKey, "Mailbox owner key (MOK): one per mailbox, so the operator never sees IK (§7.2).");

/// Verify an Ed25519 signature over `context || message` (strict: rejects
/// small-order keys and malleable signatures).
pub fn verify(public_key: &[u8], context: &[u8], message: &[u8], signature: &[u8]) -> Result<()> {
    let pk: [u8; 32] = array(public_key, "public key length")?;
    let vk = VerifyingKey::from_bytes(&pk).map_err(|_| CryptoError::InvalidKey)?;
    let sig = Signature::from_slice(signature).map_err(|_| CryptoError::BadSignature)?;
    vk.verify_strict(&concat(context, &[message]), &sig)
        .map_err(|_| CryptoError::BadSignature)
}

fn key_with_time(device_key: &[u8], issued_at: u64) -> Vec<u8> {
    concat(&[], &[device_key, &issued_at.to_be_bytes()])
}

/// Sign a DK certificate with the identity key.
pub fn certify_device(ik: &IdentityKey, device_key: &[u8; 32], issued_at: u64) -> DeviceCertificate {
    let signature = ik.sign(DEVICE_CERT_CONTEXT, &key_with_time(device_key, issued_at));
    DeviceCertificate { device_key: device_key.to_vec(), issued_at, signature: signature.to_vec() }
}

/// Check a DK certificate against the expected IK; returns the DK public key.
pub fn verify_device_certificate(ik_public: &[u8], cert: &DeviceCertificate) -> Result<[u8; 32]> {
    let dk: [u8; 32] = array(&cert.device_key, "device key length")?;
    verify(
        ik_public,
        DEVICE_CERT_CONTEXT,
        &key_with_time(&dk, cert.issued_at),
        &cert.signature,
    )?;
    Ok(dk)
}

/// Sign a new fallback key announcement (§5.2).
pub fn sign_key_update(ik: &IdentityKey, fallback_key: &[u8; 32], issued_at: u64) -> KeyUpdate {
    let msg = key_with_time(fallback_key, issued_at);
    KeyUpdate {
        fallback_key: fallback_key.to_vec(),
        issued_at,
        signature: ik.sign(FALLBACK_KEY_CONTEXT, &msg).to_vec(),
    }
}

/// Check a `KeyUpdate` against the sender's IK; returns the new fallback key.
pub fn verify_key_update(ik_public: &[u8], update: &KeyUpdate) -> Result<[u8; 32]> {
    let key: [u8; 32] = array(&update.fallback_key, "fallback key length")?;
    verify(
        ik_public,
        FALLBACK_KEY_CONTEXT,
        &key_with_time(&key, update.issued_at),
        &update.signature,
    )?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_restore_from_secret() {
        let ik = IdentityKey::generate();
        let again = IdentityKey::from_secret_bytes(&ik.secret_bytes());
        assert_eq!(ik.public(), again.public());
        let dk = DeviceKey::generate();
        assert_eq!(DeviceKey::from_secret_bytes(&dk.secret_bytes()).public(), dk.public());
        assert_ne!(ik.public(), dk.public());
        assert_eq!(format!("{ik:?}"), "IdentityKey(\"<redacted>\")");
        assert_eq!(format!("{dk:?}"), "DeviceKey(\"<redacted>\")");
    }

    #[test]
    fn device_certificate_round_trip_and_tamper() {
        let ik = IdentityKey::generate();
        let dk = DeviceKey::generate();
        let cert = certify_device(&ik, &dk.public(), 1_700_000_000);
        assert_eq!(verify_device_certificate(&ik.public(), &cert).unwrap(), dk.public());

        let mut bad = cert.clone();
        bad.device_key[0] ^= 1;
        assert!(verify_device_certificate(&ik.public(), &bad).is_err());
        let mut bad = cert.clone();
        bad.issued_at += 1;
        assert!(verify_device_certificate(&ik.public(), &bad).is_err());
        let other = IdentityKey::generate();
        assert!(verify_device_certificate(&other.public(), &cert).is_err());
        let mut bad = cert;
        bad.device_key.pop();
        assert!(matches!(
            verify_device_certificate(&ik.public(), &bad),
            Err(CryptoError::Malformed(_))
        ));
    }

    #[test]
    fn key_update_round_trip_and_context_separation() {
        let ik = IdentityKey::generate();
        let key = [9u8; 32];
        let update = sign_key_update(&ik, &key, 42);
        assert_eq!(verify_key_update(&ik.public(), &update).unwrap(), key);

        // A DK certificate signature must not verify as a KeyUpdate.
        let cert = certify_device(&ik, &key, 42);
        let forged = KeyUpdate { fallback_key: key.to_vec(), issued_at: 42, signature: cert.signature };
        assert!(verify_key_update(&ik.public(), &forged).is_err());

        let mut bad = update;
        bad.signature[10] ^= 0x80;
        assert!(verify_key_update(&ik.public(), &bad).is_err());
    }

    #[test]
    fn verify_rejects_bad_inputs() {
        let ik = IdentityKey::generate();
        let sig = ik.sign(b"ctx", b"msg");
        assert!(verify(&ik.public(), b"ctx", b"msg", &sig).is_ok());
        assert!(verify(&ik.public(), b"ctx2", b"msg", &sig).is_err());
        assert!(verify(&ik.public()[..31], b"ctx", b"msg", &sig).is_err());
        assert!(verify(&ik.public(), b"ctx", b"msg", &sig[..63]).is_err());
    }
}
