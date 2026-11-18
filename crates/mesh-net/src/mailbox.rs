//! Building and checking signed `/mesh/mailbox` and `/mesh/keys` requests
//! (§7.3, §7.4). The op name and body that the MOK signs are derived from the
//! request itself, so client and node can't disagree about them.

use libp2p::PeerId;
use mesh_crypto::{MailboxKey, sign_mailbox_request, verify_mailbox_request};
use mesh_proto::{KeysRequest, MailboxRequest, Message, keys_request, mailbox_request};

/// The signed op name and body of a mailbox op.
pub fn mailbox_op_parts(op: &mailbox_request::Op) -> (&'static str, Vec<u8>) {
    use mailbox_request::Op;
    match op {
        Op::Register(m) => ("register", m.encode_to_vec()),
        Op::CreateInbox(m) => ("create_inbox", m.encode_to_vec()),
        Op::DeleteInbox(m) => ("delete_inbox", m.encode_to_vec()),
        Op::Deposit(m) => ("deposit", m.encode_to_vec()),
        Op::List(m) => ("list", m.encode_to_vec()),
        Op::Fetch(m) => ("fetch", m.encode_to_vec()),
        Op::Delete(m) => ("delete", m.encode_to_vec()),
        Op::PutChunk(m) => ("put_chunk", m.encode_to_vec()),
        Op::GetChunk(m) => ("get_chunk", m.encode_to_vec()),
        Op::DeleteChunks(m) => ("delete_chunks", m.encode_to_vec()),
    }
}

/// The signed op name and body of a key-bundle op.
pub fn keys_op_parts(op: &keys_request::Op) -> (&'static str, Vec<u8>) {
    use keys_request::Op;
    match op {
        Op::Upload(m) => ("keys_upload", m.encode_to_vec()),
        Op::Claim(m) => ("keys_claim", m.encode_to_vec()),
    }
}

/// A MOK-signed mailbox request for `node`.
pub fn signed_mailbox_request(mok: &MailboxKey, node: &PeerId, op: mailbox_request::Op, now: u64) -> MailboxRequest {
    let (name, body) = mailbox_op_parts(&op);
    let auth = sign_mailbox_request(mok, &node.to_bytes(), name, now, &body);
    MailboxRequest { auth: Some(auth), op: Some(op) }
}

/// A MOK-signed key-bundle request for `node`.
pub fn signed_keys_request(mok: &MailboxKey, node: &PeerId, op: keys_request::Op, now: u64) -> KeysRequest {
    let (name, body) = keys_op_parts(&op);
    let auth = sign_mailbox_request(mok, &node.to_bytes(), name, now, &body);
    KeysRequest { auth: Some(auth), op: Some(op) }
}

/// Node side: the MOK that signed `req`, if the signature and clock check out.
pub fn verify_mailbox(req: &MailboxRequest, node: &PeerId, now: u64) -> Option<[u8; 32]> {
    let (name, body) = mailbox_op_parts(req.op.as_ref()?);
    verify_mailbox_request(req.auth.as_ref()?, &node.to_bytes(), name, &body, now).ok()
}

/// Node side: as [`verify_mailbox`] for `/mesh/keys`.
pub fn verify_keys(req: &KeysRequest, node: &PeerId, now: u64) -> Option<[u8; 32]> {
    let (name, body) = keys_op_parts(req.op.as_ref()?);
    verify_mailbox_request(req.auth.as_ref()?, &node.to_bytes(), name, &body, now).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::identity::Keypair;
    use mesh_proto::{KeysClaim, MbxFetch, MbxList};

    #[test]
    fn signed_requests_verify_only_for_their_node_and_op() {
        let mok = MailboxKey::generate();
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let other = Keypair::generate_ed25519().public().to_peer_id();
        let req = signed_mailbox_request(&mok, &node, mailbox_request::Op::List(MbxList { since: 0, limit: 10 }), 100);
        assert_eq!(verify_mailbox(&req, &node, 100), Some(mok.public()));
        assert_eq!(verify_mailbox(&req, &other, 100), None);
        assert_eq!(verify_mailbox(&req, &node, 100_000), None);

        // Swapping the op under the same signature fails.
        let mut swapped = req.clone();
        swapped.op = Some(mailbox_request::Op::Fetch(MbxFetch { ids: vec![] }));
        assert_eq!(verify_mailbox(&swapped, &node, 100), None);
        let mut changed = req.clone();
        changed.op = Some(mailbox_request::Op::List(MbxList { since: 1, limit: 10 }));
        assert_eq!(verify_mailbox(&changed, &node, 100), None);
        assert_eq!(verify_mailbox(&MailboxRequest { auth: None, ..req }, &node, 100), None);

        let k = signed_keys_request(&mok, &node, keys_request::Op::Claim(KeysClaim { inbox_id: vec![1; 32] }), 5);
        assert_eq!(verify_keys(&k, &node, 5), Some(mok.public()));
        assert_eq!(verify_keys(&KeysRequest { op: None, ..k }, &node, 5), None);
    }
}
