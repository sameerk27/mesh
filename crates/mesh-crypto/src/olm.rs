//! Thin wrapper over vodozemac Olm, PROTOCOL.md §5.1–5.2.
//!
//! Kept deliberately thin (risk table in BUILD_PLAN.md): every type here maps
//! one-to-one onto a vodozemac type, with byte-array keys at the boundary.

use vodozemac::olm::{
    Account, AccountPickle, OlmMessage, Session, SessionConfig, SessionPickle,
};
use std::sync::OnceLock;

use vodozemac::{Curve25519PublicKey, Curve25519SecretKey};

use crate::{CryptoError, Result};

/// Olm wire message type, as carried in `Inner.olm_message_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    /// First message(s) of a session; carries the handshake.
    PreKey = 0,
    /// Ordinary ratchet message.
    Normal = 1,
    /// Not Olm: a Megolm `GroupCiphertext` (§5.5.6), sealed the same way.
    Group = 2,
}

impl MessageType {
    /// Parse the `olm_message_type` wire value.
    pub fn from_wire(v: u32) -> Result<Self> {
        match v {
            0 => Ok(Self::PreKey),
            1 => Ok(Self::Normal),
            2 => Ok(Self::Group),
            _ => Err(CryptoError::Malformed("olm_message_type")),
        }
    }
}

fn config() -> SessionConfig {
    SessionConfig::version_1()
}

fn curve(bytes: &[u8]) -> Result<Curve25519PublicKey> {
    Curve25519PublicKey::from_slice(bytes).map_err(|_| CryptoError::InvalidKey)
}

fn olm_message(kind: MessageType, ciphertext: &[u8]) -> Result<OlmMessage> {
    if kind == MessageType::Group {
        return Err(CryptoError::Malformed("not an Olm message"));
    }
    OlmMessage::from_parts(kind as usize, ciphertext)
        .map_err(|_| CryptoError::Malformed("olm message"))
}

/// Unauthenticated header fields of a pre-key message, readable before any
/// session exists. Used to pick the matching session, or to learn a new
/// contact's Olm key before its `ContactIntro` is decrypted (§4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreKeyInfo {
    /// Sender's Olm Curve25519 identity key, as claimed by the message.
    pub sender_curve25519: [u8; 32],
    /// ID of the session this message belongs to.
    pub session_id: String,
}

/// Read the header of a pre-key message without decrypting it.
pub fn prekey_info(prekey_ciphertext: &[u8]) -> Result<PreKeyInfo> {
    let OlmMessage::PreKey(msg) = olm_message(MessageType::PreKey, prekey_ciphertext)? else {
        unreachable!("from_parts(0, ..) always yields a pre-key message")
    };
    Ok(PreKeyInfo { sender_curve25519: msg.identity_key().to_bytes(), session_id: msg.session_id() })
}

/// The device's Olm account: Curve25519 + Ed25519 identity keys, one-time
/// keys and the fallback key.
pub struct OlmAccount {
    inner: Account,
    /// The identity Curve25519 secret, read out of the account once and
    /// kept (it never changes for an account) so opening an envelope
    /// doesn't serialise every account secret again. x25519-dalek wipes it
    /// on drop.
    sealing_secret: OnceLock<Curve25519SecretKey>,
}

impl Default for OlmAccount {
    fn default() -> Self {
        Self::new()
    }
}

impl OlmAccount {
    /// New account with random identity keys. Call
    /// [`rotate_fallback_key`](Self::rotate_fallback_key) before building a card.
    pub fn new() -> Self {
        Self { inner: Account::new(), sealing_secret: OnceLock::new() }
    }

    /// Olm Curve25519 identity key (`ContactCard.olm_curve25519`).
    pub fn curve25519(&self) -> [u8; 32] {
        self.inner.curve25519_key().to_bytes()
    }

    /// Olm Ed25519 identity key (`ContactCard.olm_ed25519`).
    pub fn ed25519(&self) -> [u8; 32] {
        self.inner.ed25519_key().as_bytes().to_owned()
    }

    /// Generate a new fallback key and return its public half. The account
    /// keeps the previous one too, so in-flight first messages still decrypt.
    pub fn rotate_fallback_key(&mut self) -> [u8; 32] {
        self.inner.generate_fallback_key();
        let key = self
            .inner
            .fallback_key()
            .into_values()
            .next()
            .expect("fallback key was just generated");
        self.inner.mark_keys_as_published();
        key.to_bytes()
    }

    /// Forget the previous fallback key (call once the new one has been
    /// announced long enough, §5.2).
    pub fn forget_previous_fallback_key(&mut self) -> bool {
        self.inner.forget_fallback_key()
    }

    /// Generate `count` one-time keys for a key bundle (§7.4).
    pub fn generate_one_time_keys(&mut self, count: usize) -> Vec<[u8; 32]> {
        self.inner.generate_one_time_keys(count);
        let keys = self.inner.one_time_keys().into_values().map(|k| k.to_bytes()).collect();
        self.inner.mark_keys_as_published();
        keys
    }

    /// Start a session to a contact using their Olm Curve25519 key and either a
    /// claimed one-time key or the fallback key from their card.
    pub fn create_outbound(&self, their_curve25519: &[u8], their_one_time_key: &[u8]) -> Result<OlmSession> {
        let session = self
            .inner
            .create_outbound_session(config(), curve(their_curve25519)?, curve(their_one_time_key)?)
            .map_err(|e| CryptoError::Olm(e.to_string()))?;
        Ok(OlmSession { inner: session })
    }

    /// Create a session from an incoming pre-key message. Returns the session
    /// and the decrypted first plaintext.
    pub fn create_inbound(&mut self, their_curve25519: &[u8], prekey_ciphertext: &[u8]) -> Result<(OlmSession, Vec<u8>)> {
        let OlmMessage::PreKey(msg) = olm_message(MessageType::PreKey, prekey_ciphertext)? else {
            unreachable!("from_parts(0, ..) always yields a pre-key message")
        };
        let result = self
            .inner
            .create_inbound_session(config(), curve(their_curve25519)?, &msg)
            .map_err(|e| CryptoError::Olm(e.to_string()))?;
        Ok((OlmSession { inner: result.session }, result.plaintext))
    }

    /// Ed25519 signature by the Olm account key.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.inner.sign(message).to_bytes()
    }

    /// Encrypted pickle for storage (§9).
    pub fn pickle(&self, pickle_key: &[u8; 32]) -> String {
        self.inner.pickle().encrypt(pickle_key)
    }

    /// Restore from [`pickle`](Self::pickle).
    pub fn from_pickle(pickle: &str, pickle_key: &[u8; 32]) -> Result<Self> {
        let p = AccountPickle::from_encrypted(pickle, pickle_key)
            .map_err(|e| CryptoError::Pickle(e.to_string()))?;
        Ok(Self { inner: Account::from_pickle(p), sealing_secret: OnceLock::new() })
    }

    /// The Curve25519 secret behind [`curve25519`](Self::curve25519), used to
    /// open sealed-sender envelopes (§5.4).
    ///
    /// vodozemac has no public accessor, so this reads the (unencrypted,
    /// in-memory) serde form of the pickle. vodozemac is pinned to an exact
    /// version and the result is checked against the public key, so a format
    /// change fails here instead of producing a wrong key.
    pub(crate) fn curve25519_secret(&self) -> Result<&Curve25519SecretKey> {
        if let Some(secret) = self.sealing_secret.get() {
            return Ok(secret);
        }
        let secret = self.read_curve25519_secret()?;
        Ok(self.sealing_secret.get_or_init(|| secret))
    }

    fn read_curve25519_secret(&self) -> Result<Curve25519SecretKey> {
        let pickle_error = || CryptoError::Pickle("cannot read Olm Curve25519 secret".into());
        let mut value = serde_json::to_value(self.inner.pickle()).map_err(|_| pickle_error())?;
        let field = value.get_mut("diffie_hellman_key").map(serde_json::Value::take);
        // The JSON copy holds every account secret (identity, one-time and
        // fallback keys): overwrite it in place before it is freed.
        scrub(&mut value);
        let mut field = field.ok_or_else(pickle_error)?;
        // Read the 32 bytes by hand rather than through `from_value`, which
        // would consume (and free unscrubbed) a copy of the tree.
        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        let ok = match &field {
            serde_json::Value::Array(items) if items.len() == 32 => {
                items.iter().zip(bytes.iter_mut()).all(|(v, b)| match v.as_u64().and_then(|n| u8::try_from(n).ok()) {
                    Some(n) => {
                        *b = n;
                        true
                    }
                    None => false,
                })
            }
            _ => false,
        };
        scrub(&mut field);
        if !ok {
            return Err(pickle_error());
        }
        let secret = Curve25519SecretKey::from_slice(&bytes);
        if Curve25519PublicKey::from(&secret) != self.inner.curve25519_key() {
            return Err(pickle_error());
        }
        Ok(secret)
    }
}

/// Best-effort wipe of a JSON tree that held secrets: every leaf is
/// overwritten in place (numbers and bools inline, strings zeroised)
/// before the allocations are freed.
fn scrub(v: &mut serde_json::Value) {
    use serde_json::Value;
    use zeroize::Zeroize;
    match v {
        Value::Array(items) => items.iter_mut().for_each(scrub),
        Value::Object(map) => map.values_mut().for_each(scrub),
        Value::String(s) => s.zeroize(),
        _ => {}
    }
    *v = Value::Null;
}

/// One Olm (Double Ratchet) session with one contact.
pub struct OlmSession {
    inner: Session,
}

impl OlmSession {
    /// Encrypt one plaintext (already padded, §5.3).
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<(MessageType, Vec<u8>)> {
        let msg = self.inner.encrypt(plaintext).map_err(|e| CryptoError::Olm(e.to_string()))?;
        let (kind, bytes) = msg.to_parts();
        let kind = if kind == 0 { MessageType::PreKey } else { MessageType::Normal };
        Ok((kind, bytes))
    }

    /// Decrypt one message.
    pub fn decrypt(&mut self, kind: MessageType, ciphertext: &[u8]) -> Result<Vec<u8>> {
        let msg = olm_message(kind, ciphertext)?;
        self.inner.decrypt(&msg).map_err(|_| CryptoError::Decrypt)
    }

    /// Stable session identifier.
    pub fn session_id(&self) -> String {
        self.inner.session_id()
    }

    /// Encrypted pickle for storage.
    pub fn pickle(&self, pickle_key: &[u8; 32]) -> String {
        self.inner.pickle().encrypt(pickle_key)
    }

    /// Restore from [`pickle`](Self::pickle).
    pub fn from_pickle(pickle: &str, pickle_key: &[u8; 32]) -> Result<Self> {
        let p = SessionPickle::from_encrypted(pickle, pickle_key)
            .map_err(|e| CryptoError::Pickle(e.to_string()))?;
        Ok(Self { inner: Session::from_pickle(p) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PK: [u8; 32] = [0x42; 32];

    fn pair() -> (OlmAccount, OlmAccount, [u8; 32]) {
        let alice = OlmAccount::new();
        let mut bob = OlmAccount::new();
        let bob_fallback = bob.rotate_fallback_key();
        (alice, bob, bob_fallback)
    }

    #[test]
    fn session_round_trip_via_fallback_key() {
        let (alice, mut bob, fbk) = pair();
        let mut a = alice.create_outbound(&bob.curve25519(), &fbk).unwrap();
        let (kind, ct) = a.encrypt(b"hello bob").unwrap();
        assert_eq!(kind, MessageType::PreKey);

        let info = prekey_info(&ct).unwrap();
        assert_eq!(info.sender_curve25519, alice.curve25519());
        assert_eq!(info.session_id, a.session_id());
        assert!(prekey_info(b"garbage").is_err());

        let (mut b, pt) = bob.create_inbound(&alice.curve25519(), &ct).unwrap();
        assert_eq!(pt, b"hello bob");
        assert_eq!(a.session_id(), b.session_id());

        // Bob replies → normal message; Alice's next is normal too.
        let (kind, ct) = b.encrypt(b"hi alice").unwrap();
        assert_eq!(kind, MessageType::Normal);
        assert_eq!(a.decrypt(kind, &ct).unwrap(), b"hi alice");
        let (kind, ct) = a.encrypt(b"second").unwrap();
        assert_eq!(kind, MessageType::Normal);
        assert_eq!(b.decrypt(kind, &ct).unwrap(), b"second");
    }

    #[test]
    fn session_round_trip_via_one_time_key_consumes_it() {
        let alice = OlmAccount::new();
        let mut bob = OlmAccount::new();
        let otks = bob.generate_one_time_keys(5);
        assert_eq!(otks.len(), 5);
        let mut a = alice.create_outbound(&bob.curve25519(), &otks[0]).unwrap();
        let (_, ct) = a.encrypt(b"first").unwrap();
        let (_, pt) = bob.create_inbound(&alice.curve25519(), &ct).unwrap();
        assert_eq!(pt, b"first");
        // Replaying the same pre-key message must fail: the OTK is gone.
        assert!(bob.create_inbound(&alice.curve25519(), &ct).is_err());
    }

    #[test]
    fn tampered_messages_fail() {
        let (alice, mut bob, fbk) = pair();
        let mut a = alice.create_outbound(&bob.curve25519(), &fbk).unwrap();
        let (_, ct) = a.encrypt(b"hello").unwrap();
        let mut bad = ct.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert!(bob.create_inbound(&alice.curve25519(), &bad).is_err());
        // Wrong claimed sender identity.
        let mallory = OlmAccount::new();
        assert!(bob.create_inbound(&mallory.curve25519(), &ct).is_err());

        let (mut b, _) = bob.create_inbound(&alice.curve25519(), &ct).unwrap();
        let (kind, ct2) = b.encrypt(b"reply").unwrap();
        for i in [0, ct2.len() / 2, ct2.len() - 1] {
            let mut bad = ct2.clone();
            bad[i] ^= 0x01;
            assert!(a.decrypt(kind, &bad).is_err(), "flip at {i} accepted");
        }
        assert_eq!(a.decrypt(kind, &ct2).unwrap(), b"reply");
    }

    #[test]
    fn bad_keys_and_message_types() {
        let (alice, _, _) = pair();
        assert!(matches!(alice.create_outbound(&[1; 31], &[2; 32]), Err(CryptoError::InvalidKey)));
        assert!(MessageType::from_wire(3).is_err());
        assert_eq!(MessageType::from_wire(2).unwrap(), MessageType::Group);
        assert_eq!(MessageType::from_wire(0).unwrap(), MessageType::PreKey);
        assert_eq!(MessageType::from_wire(1).unwrap(), MessageType::Normal);
        let mut bob = OlmAccount::new();
        assert!(bob.create_inbound(&alice.curve25519(), b"garbage").is_err());
    }

    #[test]
    fn pickles_round_trip_and_wrong_key_fails() {
        let (alice, bob, fbk) = pair();
        let mut a = alice.create_outbound(&bob.curve25519(), &fbk).unwrap();
        let (_, ct) = a.encrypt(b"one").unwrap();

        // Bob's account survives a pickle round trip and can still use the fallback key.
        let bob_pickle = bob.pickle(&PK);
        let mut bob2 = OlmAccount::from_pickle(&bob_pickle, &PK).unwrap();
        assert_eq!(bob2.curve25519(), bob.curve25519());
        assert_eq!(bob2.ed25519(), bob.ed25519());
        assert!(OlmAccount::from_pickle(&bob_pickle, &[0; 32]).is_err());

        let (b, _) = bob2.create_inbound(&alice.curve25519(), &ct).unwrap();
        let mut b = OlmSession::from_pickle(&b.pickle(&PK), &PK).unwrap();
        assert!(OlmSession::from_pickle(&b.pickle(&PK), &[1; 32]).is_err());
        let (kind, ct) = b.encrypt(b"two").unwrap();
        let mut a = OlmSession::from_pickle(&a.pickle(&PK), &PK).unwrap();
        assert_eq!(a.decrypt(kind, &ct).unwrap(), b"two");
    }

    #[test]
    fn curve25519_secret_matches_public_key() {
        // Guards the pickle-introspection in curve25519_secret (vodozemac pin).
        let acct = OlmAccount::default();
        let secret = acct.curve25519_secret().unwrap();
        assert_eq!(Curve25519PublicKey::from(secret).to_bytes(), acct.curve25519());
        // Cached: the same key object on every call, read out only once.
        assert!(std::ptr::eq(secret, acct.curve25519_secret().unwrap()));
        let mut v = serde_json::json!({"a": [1, 2, {"b": "secret"}], "c": true});
        scrub(&mut v);
        assert!(v.is_null());
    }

    #[test]
    fn fallback_rotation_keeps_previous_key_until_forgotten() {
        let alice = OlmAccount::new();
        let mut bob = OlmAccount::new();
        let old = bob.rotate_fallback_key();
        let new = bob.rotate_fallback_key();
        assert_ne!(old, new);
        let mut a = alice.create_outbound(&bob.curve25519(), &old).unwrap();
        let (_, ct) = a.encrypt(b"late").unwrap();
        assert!(bob.create_inbound(&alice.curve25519(), &ct).is_ok());
        assert!(bob.forget_previous_fallback_key());
        let mut a = alice.create_outbound(&bob.curve25519(), &old).unwrap();
        let (_, ct) = a.encrypt(b"too late").unwrap();
        assert!(bob.create_inbound(&alice.curve25519(), &ct).is_err());
        let sig = bob.sign(b"x");
        assert_eq!(sig.len(), 64);
    }
}
