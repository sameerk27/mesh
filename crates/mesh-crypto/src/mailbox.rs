//! Mailbox authentication and key bundles (PROTOCOL.md §7.3, §7.4).
//!
//! Every MOK-authenticated request carries
//! `Ed25519(MOK, "mesh/mbx/v1" || lp(node_peer_id) || lp(op) || u64_be(timestamp) || BLAKE3(body))`,
//! where `lp(x)` is `u32_be(len(x)) || x` and `body` is the encoded op message.
//! Binding the node's PeerId stops a request being replayed at another node;
//! the timestamp window limits replay at the same node.

use hmac::{Hmac, KeyInit, Mac};
use mesh_proto::{MailboxAuth, SignedOneTimeKey};
use sha2::Sha256;

use crate::identity::{IdentityKey, MailboxKey, verify};
use crate::util::array;
use crate::{CryptoError, Result};

/// Signature context for mailbox requests.
pub const MAILBOX_CONTEXT: &[u8] = b"mesh/mbx/v1";
/// Signature context for one-time keys in a key bundle.
pub const ONE_TIME_KEY_CONTEXT: &[u8] = b"mesh/otk/v1";
/// Largest accepted clock difference for a mailbox request (±5 min).
pub const MAILBOX_SKEW_SECS: u64 = 300;

fn auth_message(node_peer_id: &[u8], op: &str, timestamp: u64, body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(node_peer_id.len() + op.len() + 48);
    m.extend_from_slice(&(node_peer_id.len() as u32).to_be_bytes());
    m.extend_from_slice(node_peer_id);
    m.extend_from_slice(&(op.len() as u32).to_be_bytes());
    m.extend_from_slice(op.as_bytes());
    m.extend_from_slice(&timestamp.to_be_bytes());
    m.extend_from_slice(blake3::hash(body).as_bytes());
    m
}

/// Sign a mailbox request for the node whose PeerId bytes are `node_peer_id`.
pub fn sign_mailbox_request(mok: &MailboxKey, node_peer_id: &[u8], op: &str, timestamp: u64, body: &[u8]) -> MailboxAuth {
    let sig = mok.sign(MAILBOX_CONTEXT, &auth_message(node_peer_id, op, timestamp, body));
    MailboxAuth { mok: mok.public().to_vec(), timestamp, signature: sig.to_vec() }
}

/// Check a request's MOK signature and timestamp; returns the MOK public key.
pub fn verify_mailbox_request(
    auth: &MailboxAuth,
    node_peer_id: &[u8],
    op: &str,
    body: &[u8],
    now: u64,
) -> Result<[u8; 32]> {
    let mok: [u8; 32] = array(&auth.mok, "mailbox key length")?;
    if auth.timestamp.abs_diff(now) > MAILBOX_SKEW_SECS {
        return Err(CryptoError::Malformed("mailbox request timestamp out of window"));
    }
    verify(&mok, MAILBOX_CONTEXT, &auth_message(node_peer_id, op, auth.timestamp, body), &auth.signature)?;
    Ok(mok)
}

/// Sign one Olm one-time key with IK for a key bundle.
pub fn sign_one_time_key(ik: &IdentityKey, key: &[u8; 32]) -> SignedOneTimeKey {
    SignedOneTimeKey { key: key.to_vec(), signature: ik.sign(ONE_TIME_KEY_CONTEXT, key).to_vec() }
}

/// Check a claimed one-time key against the contact's IK.
pub fn verify_one_time_key(ik_public: &[u8], otk: &SignedOneTimeKey) -> Result<[u8; 32]> {
    let key: [u8; 32] = array(&otk.key, "one-time key length")?;
    verify(ik_public, ONE_TIME_KEY_CONTEXT, &key, &otk.signature)?;
    Ok(key)
}

/// Deposit token for a `PutChunk` into an inbox (§8.3):
/// `HMAC-SHA256(inbox_id, "mesh/chunk" || chunk_id)`. Anyone who holds the
/// inbox ID can compute it; it ties each upload to one chunk and one inbox.
pub fn chunk_deposit_token(inbox_id: &[u8], chunk_id: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(inbox_id).expect("HMAC takes any key length");
    mac.update(b"mesh/chunk");
    mac.update(chunk_id);
    mac.finalize().into_bytes().into()
}

/// Node side: check a deposit token in constant time.
pub fn verify_chunk_deposit_token(inbox_id: &[u8], chunk_id: &[u8], token: &[u8]) -> bool {
    let mut mac = Hmac::<Sha256>::new_from_slice(inbox_id).expect("HMAC takes any key length");
    mac.update(b"mesh/chunk");
    mac.update(chunk_id);
    mac.verify_slice(token).is_ok()
}

/// HMAC context for a chunk read token (§5.5.8).
pub const CHUNK_READ_CONTEXT: &[u8] = b"mesh/chunk-read";

/// Read token for a `GetChunk` without MOK auth (§5.5.8):
/// `HMAC-SHA256(inbox_id, "mesh/chunk-read" || chunk_id)`. Group members hold
/// the sender's group inbox ID and so can compute it; the node serves the chunk
/// only if it was put under that inbox.
pub fn chunk_read_token(inbox_id: &[u8], chunk_id: &[u8; 32]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(inbox_id).expect("HMAC takes any key length");
    mac.update(CHUNK_READ_CONTEXT);
    mac.update(chunk_id);
    mac.finalize().into_bytes().into()
}

/// Node side: check a read token in constant time.
pub fn verify_chunk_read_token(inbox_id: &[u8], chunk_id: &[u8], token: &[u8]) -> bool {
    let mut mac = Hmac::<Sha256>::new_from_slice(inbox_id).expect("HMAC takes any key length");
    mac.update(CHUNK_READ_CONTEXT);
    mac.update(chunk_id);
    mac.verify_slice(token).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_auth_round_trip_and_binding() {
        let mok = MailboxKey::generate();
        let auth = sign_mailbox_request(&mok, b"node-a", "list", 1000, b"body");
        assert_eq!(verify_mailbox_request(&auth, b"node-a", "list", b"body", 1000).unwrap(), mok.public());
        assert!(verify_mailbox_request(&auth, b"node-a", "list", b"body", 1000 + MAILBOX_SKEW_SECS).is_ok());
        // Another node, op or body, or a stale clock: rejected.
        assert!(verify_mailbox_request(&auth, b"node-b", "list", b"body", 1000).is_err());
        assert!(verify_mailbox_request(&auth, b"node-a", "delete", b"body", 1000).is_err());
        assert!(verify_mailbox_request(&auth, b"node-a", "list", b"bodx", 1000).is_err());
        assert!(verify_mailbox_request(&auth, b"node-a", "list", b"body", 1000 + MAILBOX_SKEW_SECS + 1).is_err());
        assert!(verify_mailbox_request(&auth, b"node-a", "list", b"body", 0).is_err());
        let mut bad = auth.clone();
        bad.timestamp += 1;
        assert!(verify_mailbox_request(&bad, b"node-a", "list", b"body", 1000).is_err());
        let mut bad = auth.clone();
        bad.signature[3] ^= 1;
        assert!(verify_mailbox_request(&bad, b"node-a", "list", b"body", 1000).is_err());
        let mut bad = auth;
        bad.mok.pop();
        assert!(verify_mailbox_request(&bad, b"node-a", "list", b"body", 1000).is_err());
    }

    #[test]
    fn length_prefixes_prevent_field_shifting() {
        let mok = MailboxKey::generate();
        let auth = sign_mailbox_request(&mok, b"ab", "c", 1, b"");
        assert!(verify_mailbox_request(&auth, b"a", "bc", b"", 1).is_err());
        assert_eq!(format!("{mok:?}"), "MailboxKey(\"<redacted>\")");
    }

    #[test]
    fn one_time_key_signature() {
        let ik = IdentityKey::generate();
        let otk = sign_one_time_key(&ik, &[5; 32]);
        assert_eq!(verify_one_time_key(&ik.public(), &otk).unwrap(), [5; 32]);
        assert!(verify_one_time_key(&IdentityKey::generate().public(), &otk).is_err());
        let mut bad = otk.clone();
        bad.key[0] ^= 1;
        assert!(verify_one_time_key(&ik.public(), &bad).is_err());
        let mut bad = otk;
        bad.key.push(0);
        assert!(verify_one_time_key(&ik.public(), &bad).is_err());
    }

    #[test]
    fn chunk_deposit_token_binds_inbox_and_chunk() {
        let t = chunk_deposit_token(&[1; 32], &[2; 32]);
        assert!(verify_chunk_deposit_token(&[1; 32], &[2; 32], &t));
        assert!(!verify_chunk_deposit_token(&[9; 32], &[2; 32], &t));
        assert!(!verify_chunk_deposit_token(&[1; 32], &[3; 32], &t));
        assert!(!verify_chunk_deposit_token(&[1; 32], &[2; 32], &t[..31]));
        assert_ne!(t, chunk_deposit_token(&[1; 32], &[3; 32]));
    }

    #[test]
    fn chunk_read_token_binds_inbox_and_chunk() {
        let t = chunk_read_token(&[1; 32], &[2; 32]);
        assert!(verify_chunk_read_token(&[1; 32], &[2; 32], &t));
        assert!(!verify_chunk_read_token(&[9; 32], &[2; 32], &t));
        assert!(!verify_chunk_read_token(&[1; 32], &[3; 32], &t));
        assert!(!verify_chunk_read_token(&[1; 32], &[2; 32], &t[..31]));
        let mut flipped = t;
        flipped[7] ^= 1;
        assert!(!verify_chunk_read_token(&[1; 32], &[2; 32], &flipped));
        // A deposit token never doubles as a read token, or the reverse.
        let deposit = chunk_deposit_token(&[1; 32], &[2; 32]);
        assert_ne!(t, deposit);
        assert!(!verify_chunk_read_token(&[1; 32], &[2; 32], &deposit));
        assert!(!verify_chunk_deposit_token(&[1; 32], &[2; 32], &t));
    }
}
