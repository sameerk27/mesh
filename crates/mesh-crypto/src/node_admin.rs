//! Phone nodes (PROTOCOL.md §7.6): the `FriendProof` a `friends`-scoped node
//! checks on Register, the signatures on `/mesh/admin` requests, and the
//! `MESHNODE2:` pairing code.
//!
//! Every signed message binds the node's PeerId, so a proof or an admin
//! request made for one node can't be replayed at another.

use hmac::{Hmac, KeyInit, Mac};
use mesh_proto::{AdminRequest, FriendProof, Message, NodePairing};
use sha2::Sha256;

use crate::identity::{IdentityKey, verify};
use crate::mailbox::MAILBOX_SKEW_SECS;
use crate::util::array;
use crate::{CryptoError, Result};

/// Signature context of a [`FriendProof`].
pub const FRIEND_PROOF_CONTEXT: &[u8] = b"mesh/mbx/friend/v1";
/// Signature context of an admin request.
pub const ADMIN_CONTEXT: &[u8] = b"mesh/admin/v1";
/// Prefix of a dedicated node's pairing QR.
pub const NODE_PAIRING_PREFIX: &str = "MESHNODE2:";
/// Prefix of the older node QR: comma-separated multiaddrs (§7.1).
pub const NODE_QR_PREFIX: &str = "MESHNODE1:";

const MAX_PAIRING_ADDRS: usize = 8;
const MAX_ADDR_LEN: usize = 512;

fn lp(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn friend_message(node_peer_id: &[u8], mok_public: &[u8; 32], timestamp: u64) -> Vec<u8> {
    let mut m = Vec::with_capacity(node_peer_id.len() + 48);
    lp(&mut m, node_peer_id);
    m.extend_from_slice(mok_public);
    m.extend_from_slice(&timestamp.to_be_bytes());
    m
}

/// Prove to the node `node_peer_id` that the account `mok_public` belongs to `ik`.
pub fn sign_friend_proof(ik: &IdentityKey, node_peer_id: &[u8], mok_public: &[u8; 32], now: u64) -> FriendProof {
    let sig = ik.sign(FRIEND_PROOF_CONTEXT, &friend_message(node_peer_id, mok_public, now));
    FriendProof { identity_key: ik.public().to_vec(), timestamp: now, signature: sig.to_vec() }
}

/// Node side: the IK a proof speaks for, if it is fresh and signed for this
/// node and this MOK. The caller still checks the IK against its allowlist.
pub fn verify_friend_proof(proof: &FriendProof, node_peer_id: &[u8], mok_public: &[u8; 32], now: u64) -> Result<[u8; 32]> {
    let ik: [u8; 32] = array(&proof.identity_key, "identity key length")?;
    if proof.timestamp.abs_diff(now) > MAILBOX_SKEW_SECS {
        return Err(CryptoError::Malformed("friend proof timestamp out of window"));
    }
    verify(&ik, FRIEND_PROOF_CONTEXT, &friend_message(node_peer_id, mok_public, proof.timestamp), &proof.signature)?;
    Ok(ik)
}

/// The signed op name and body of an admin op.
pub fn admin_op_parts(op: &mesh_proto::admin_request::Op) -> (&'static str, Vec<u8>) {
    use mesh_proto::admin_request::Op;
    match op {
        Op::Pair(m) => ("pair", m.encode_to_vec()),
        Op::Allowlist(m) => ("allowlist", m.encode_to_vec()),
        Op::Stats(m) => ("stats", m.encode_to_vec()),
        Op::Scope(m) => ("scope", m.encode_to_vec()),
        Op::Unpair(m) => ("unpair", m.encode_to_vec()),
        Op::AddAdmin(m) => ("add_admin", m.encode_to_vec()),
    }
}

fn admin_message(node_peer_id: &[u8], op: &str, timestamp_ms: u64, body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(node_peer_id.len() + op.len() + 48);
    lp(&mut m, node_peer_id);
    lp(&mut m, op.as_bytes());
    m.extend_from_slice(&timestamp_ms.to_be_bytes());
    m.extend_from_slice(blake3::hash(body).as_bytes());
    m
}

fn pair_mac(pair_secret: &[u8], message: &[u8]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(pair_secret).expect("HMAC takes any key length");
    mac.update(ADMIN_CONTEXT);
    mac.update(message);
    mac
}

/// An admin request for `node_peer_id`, signed by `ik`. Pass the pair secret
/// from the node's QR for the first request (`Pair`), `None` afterwards.
pub fn sign_admin_request(
    ik: &IdentityKey,
    node_peer_id: &[u8],
    op: mesh_proto::admin_request::Op,
    timestamp_ms: u64,
    pair_secret: Option<&[u8]>,
) -> AdminRequest {
    let (name, body) = admin_op_parts(&op);
    let msg = admin_message(node_peer_id, name, timestamp_ms, &body);
    let signature = ik.sign(ADMIN_CONTEXT, &msg).to_vec();
    let pair_mac = pair_secret.map(|s| pair_mac(s, &msg).finalize().into_bytes().to_vec()).unwrap_or_default();
    AdminRequest { admin_key: ik.public().to_vec(), timestamp_ms, signature, pair_mac, op: Some(op) }
}

/// Node side: the admin IK that signed `req`, if the signature and clock
/// (±5 min) check out. With `pair_secret`, the pairing MAC must match too.
/// Replay protection (strictly increasing `timestamp_ms`) is the caller's.
pub fn verify_admin_request(
    req: &AdminRequest,
    node_peer_id: &[u8],
    now_ms: u64,
    pair_secret: Option<&[u8]>,
) -> Result<[u8; 32]> {
    let ik: [u8; 32] = array(&req.admin_key, "admin key length")?;
    if req.timestamp_ms.abs_diff(now_ms) > MAILBOX_SKEW_SECS * 1000 {
        return Err(CryptoError::Malformed("admin request timestamp out of window"));
    }
    let (name, body) = admin_op_parts(req.op.as_ref().ok_or(CryptoError::Malformed("no admin op"))?);
    let msg = admin_message(node_peer_id, name, req.timestamp_ms, &body);
    verify(&ik, ADMIN_CONTEXT, &msg, &req.signature)?;
    if let Some(secret) = pair_secret {
        pair_mac(secret, &msg).verify_slice(&req.pair_mac).map_err(|_| CryptoError::BadSignature)?;
    }
    Ok(ik)
}

/// `MESHNODE2:` + Base45(NodePairing).
pub fn encode_node_pairing(p: &NodePairing) -> String {
    format!("{NODE_PAIRING_PREFIX}{}", base45::encode(p.encode_to_vec()))
}

/// Parse a `MESHNODE2:` code. Checks shapes only; the addresses are dialled
/// and the node proves its PeerId in the Noise handshake.
pub fn decode_node_pairing(qr: &str) -> Result<NodePairing> {
    let qr = qr.trim();
    if qr.len() > crate::MAX_QR_LEN {
        return Err(CryptoError::TooLarge);
    }
    let body = qr.strip_prefix(NODE_PAIRING_PREFIX).ok_or(CryptoError::Malformed("not a MESHNODE2 code"))?;
    let bytes = base45::decode(body).map_err(|_| CryptoError::Malformed("base45"))?;
    let p = NodePairing::decode(bytes.as_slice())?;
    if p.pair_secret.len() != 32 {
        return Err(CryptoError::Malformed("pair secret length"));
    }
    if p.node_peer_id.is_empty() || p.node_peer_id.len() > 64 {
        return Err(CryptoError::Malformed("node peer id"));
    }
    if p.addrs.is_empty() || p.addrs.len() > MAX_PAIRING_ADDRS || p.addrs.iter().any(|a| a.len() > MAX_ADDR_LEN) {
        return Err(CryptoError::Malformed("node addresses"));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MailboxKey;
    use mesh_proto::admin_request::Op;
    use mesh_proto::{AdmPair, AdmStats};

    #[test]
    fn friend_proof_binds_node_mok_and_time() {
        let ik = IdentityKey::generate();
        let mok = MailboxKey::generate().public();
        let p = sign_friend_proof(&ik, b"node-a", &mok, 1000);
        assert_eq!(verify_friend_proof(&p, b"node-a", &mok, 1100).unwrap(), ik.public());
        assert!(verify_friend_proof(&p, b"node-b", &mok, 1100).is_err(), "other node");
        assert!(verify_friend_proof(&p, b"node-a", &[1; 32], 1100).is_err(), "other account");
        assert!(verify_friend_proof(&p, b"node-a", &mok, 1000 + 301).is_err(), "stale");
        let mut forged = p.clone();
        forged.identity_key = IdentityKey::generate().public().to_vec();
        assert!(verify_friend_proof(&forged, b"node-a", &mok, 1000).is_err(), "IK swapped");
    }

    #[test]
    fn admin_requests_need_signature_and_pair_mac() {
        let ik = IdentityKey::generate();
        let secret = [7u8; 32];
        let pair = sign_admin_request(&ik, b"n", Op::Pair(AdmPair {}), 5_000, Some(&secret));
        assert_eq!(verify_admin_request(&pair, b"n", 5_000, Some(&secret)).unwrap(), ik.public());
        assert!(verify_admin_request(&pair, b"n", 5_000, Some(&[8; 32])).is_err(), "wrong secret");
        assert!(verify_admin_request(&pair, b"m", 5_000, Some(&secret)).is_err(), "other node");

        let unpaired = sign_admin_request(&ik, b"n", Op::Pair(AdmPair {}), 5_000, None);
        assert!(verify_admin_request(&unpaired, b"n", 5_000, Some(&secret)).is_err(), "no MAC");

        let stats = sign_admin_request(&ik, b"n", Op::Stats(AdmStats {}), 5_000, None);
        assert!(verify_admin_request(&stats, b"n", 5_000 + 299_000, None).is_ok());
        assert!(verify_admin_request(&stats, b"n", 5_000 + 301_000, None).is_err(), "stale");
        let mut swapped = stats.clone();
        swapped.op = Some(Op::Pair(AdmPair {}));
        assert!(verify_admin_request(&swapped, b"n", 5_000, None).is_err(), "op swapped");
    }

    #[test]
    fn pairing_code_round_trip_and_checks() {
        let p = NodePairing {
            addrs: vec!["/ip4/1.2.3.4/udp/4001/quic-v1/p2p/12D3KooW".into()],
            node_peer_id: vec![1; 38],
            pair_secret: vec![2; 32],
        };
        let code = encode_node_pairing(&p);
        assert!(code.starts_with(NODE_PAIRING_PREFIX));
        assert_eq!(decode_node_pairing(&code).unwrap(), p);
        assert!(decode_node_pairing("MESH1:abc").is_err());
        let short = NodePairing { pair_secret: vec![2; 5], ..p.clone() };
        assert!(decode_node_pairing(&encode_node_pairing(&short)).is_err());
        let no_addrs = NodePairing { addrs: vec![], ..p };
        assert!(decode_node_pairing(&encode_node_pairing(&no_addrs)).is_err());
    }
}
