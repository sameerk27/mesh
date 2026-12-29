//! Fuzz target bodies (BUILD_PLAN P7): every protobuf decoder that sees bytes
//! from the network, a QR code or a DHT record, and the receive path from a
//! sealed envelope down to a decrypted payload.
//!
//! Each function takes arbitrary bytes and must never panic, hang or allocate
//! without bound. Two drivers call them:
//! - `fuzz/` (cargo-fuzz, libFuzzer, nightly): the long coverage-guided runs.
//! - `tests/smoke.rs` (stable, in CI): valid seeds plus random mutations, so a
//!   regression shows up in `cargo test` without a fuzzer.

use std::sync::OnceLock;

use mesh_crypto::{IdentityKey, MessageType, OlmAccount, OlmSession};
use mesh_proto::*;

/// Decode `data` as `T`. When it decodes, re-encoding and decoding again must
/// give the same value (prost must not accept something it can't reproduce).
fn round_trip<T: Message + Default + PartialEq + std::fmt::Debug>(data: &[u8]) {
    if let Ok(v) = T::decode(data) {
        let again = T::decode(v.encode_to_vec().as_slice()).expect("re-encoded message decodes");
        assert_eq!(v, again, "decode → encode → decode changed the value");
    }
}

/// Every protobuf message that is decoded from untrusted bytes, chosen by the
/// first byte so one target covers them all.
pub const PROTO_TYPES: u8 = 21;

pub fn proto_decode(data: &[u8]) {
    let Some((&which, rest)) = data.split_first() else { return };
    match which % PROTO_TYPES {
        0 => round_trip::<Envelope>(rest),
        1 => round_trip::<Inner>(rest),
        2 => round_trip::<Payload>(rest),
        3 => round_trip::<SignedContactCard>(rest),
        4 => round_trip::<ContactCard>(rest),
        5 => round_trip::<DeviceCertificate>(rest),
        6 => round_trip::<Locator>(rest),
        7 => round_trip::<MediaManifest>(rest),
        8 => round_trip::<MsgAck>(rest),
        9 => round_trip::<ChunkRequest>(rest),
        10 => round_trip::<ChunkResponse>(rest),
        11 => round_trip::<MailboxRequest>(rest),
        12 => round_trip::<MailboxResponse>(rest),
        13 => round_trip::<KeysRequest>(rest),
        14 => round_trip::<KeysResponse>(rest),
        15 => round_trip::<KeyUpdate>(rest),
        16 => round_trip::<SignedOneTimeKey>(rest),
        17 => round_trip::<Receipt>(rest),
        18 => round_trip::<AdminRequest>(rest),
        19 => round_trip::<AdminResponse>(rest),
        _ => round_trip::<NodePairing>(rest),
    }
}

/// Fixed key material, so a crash found once reproduces every time.
struct Fixture {
    /// Bob's Olm account before his first session (pickled: each run
    /// unpickles a fresh copy, so one input can't change the next).
    bob_account: String,
    /// Bob's half of an established session with Alice.
    bob_session: String,
    /// Alice's half, after Bob replied: her next messages are normal ones.
    alice_session: String,
    alice_curve25519: [u8; 32],
    bob_curve25519: [u8; 32],
    /// What a contact card has for a first message to him.
    bob_fallback_key: [u8; 32],
    /// Alice's first (pre-key) message to Bob.
    prekey_ct: Vec<u8>,
    ik: IdentityKey,
}

const PICKLE_KEY: [u8; 32] = [0x5A; 32];

fn fixture() -> &'static Fixture {
    static F: OnceLock<Fixture> = OnceLock::new();
    F.get_or_init(|| {
        let mut bob = OlmAccount::new();
        let otk = bob.generate_one_time_keys(1)[0];
        let bob_fallback_key = bob.rotate_fallback_key();
        let alice = OlmAccount::new();
        let mut a = alice.create_outbound(&bob.curve25519(), &otk).expect("outbound session");
        let bob_account = bob.pickle(&PICKLE_KEY);
        let (kind, prekey_ct) = a.encrypt(b"hello").expect("encrypt");
        assert_eq!(kind, MessageType::PreKey);
        let (mut b, _) = bob.create_inbound(&alice.curve25519(), &prekey_ct).expect("inbound session");
        let (kind, reply) = b.encrypt(b"hi").expect("encrypt");
        a.decrypt(kind, &reply).expect("reply decrypts");
        Fixture {
            bob_account,
            bob_session: b.pickle(&PICKLE_KEY),
            alice_session: a.pickle(&PICKLE_KEY),
            alice_curve25519: alice.curve25519(),
            bob_curve25519: bob.curve25519(),
            bob_fallback_key,
            prekey_ct,
            ik: IdentityKey::generate(),
        }
    })
}

/// Bob's account, for checking that seeds reach the deep paths.
pub fn fixture_account() -> OlmAccount {
    OlmAccount::from_pickle(&fixture().bob_account, &PICKLE_KEY).expect("fixture pickle")
}

/// The receive path for an envelope off the wire or out of a mailbox:
/// decode → open (sealed sender) → Olm decrypt → unpad the payload.
pub fn envelope_open(data: &[u8]) {
    let Ok(envelope) = Envelope::decode(data) else { return };
    let f = fixture();
    let mut account = OlmAccount::from_pickle(&f.bob_account, &PICKLE_KEY).expect("fixture pickle");
    let Ok((_sender, kind, ct)) = mesh_crypto::open_envelope(&account, &envelope) else { return };
    let plaintext = match kind {
        MessageType::PreKey => {
            let _ = mesh_crypto::prekey_info(&ct);
            account.create_inbound(&f.alice_curve25519, &ct).ok().map(|(_, p)| p)
        }
        MessageType::Normal => {
            let mut s = OlmSession::from_pickle(&f.bob_session, &PICKLE_KEY).expect("fixture pickle");
            s.decrypt(kind, &ct).ok()
        }
        // A Megolm group message (§5.5.6): only the GroupCiphertext framing is parsed here.
        MessageType::Group => {
            let _ = <mesh_proto::GroupCiphertext as mesh_proto::Message>::decode(ct.as_slice());
            None
        }
    };
    if let Some(p) = plaintext {
        let _ = mesh_crypto::unpad_payload(&p);
    }
}

/// A letter from the letterbox (§6.7), by anybody who has a code. What passes
/// is a contact request with a card that its sender signed.
pub fn contact_request(data: &[u8]) {
    let mut account = OlmAccount::from_pickle(&fixture().bob_account, &PICKLE_KEY).expect("fixture pickle");
    if let Ok((signed, card)) = mesh_crypto::open_request(&mut account, data) {
        assert_eq!(mesh_crypto::verify_card(&signed).expect("its card verifies"), card);
        let sender = Envelope::decode(data).ok().and_then(|e| mesh_crypto::open_envelope(&account, &e).ok());
        assert!(sender.is_some_and(|(ik, kind, _)| ik.as_slice() == card.identity_key && kind == MessageType::PreKey));
    }
}

/// Olm ciphertexts straight into the ratchet (the envelope's AEAD would
/// otherwise stop almost every mutation before it gets here). First byte picks
/// the message type.
pub fn olm_decrypt(data: &[u8]) {
    let Some((&which, ct)) = data.split_first() else { return };
    let f = fixture();
    if which & 1 == 0 {
        let _ = mesh_crypto::prekey_info(ct);
        let mut account = OlmAccount::from_pickle(&f.bob_account, &PICKLE_KEY).expect("fixture pickle");
        let _ = account.create_inbound(&f.alice_curve25519, ct);
    } else {
        let mut s = OlmSession::from_pickle(&f.bob_session, &PICKLE_KEY).expect("fixture pickle");
        let _ = s.decrypt(MessageType::Normal, ct);
    }
}

/// A decrypted payload (after the ratchet, before the core acts on it).
pub fn payload_unpad(data: &[u8]) {
    if let Ok(p) = mesh_crypto::unpad_payload(data) {
        assert!(p.padding.is_empty());
    }
}

/// A scanned QR code or a pasted message with a code in it (§4.2).
pub fn contact_card_qr(data: &[u8]) {
    let Ok(s) = std::str::from_utf8(data) else { return };
    let _ = mesh_crypto::decode_qr(s);
    // Also without the prefix check getting in the way.
    let _ = mesh_crypto::decode_qr(&format!("{}{s}", mesh_crypto::QR_PREFIX));
    let _ = mesh_crypto::decode_text(s);
    let _ = mesh_crypto::decode_text(&format!("{}{s}", mesh_crypto::TEXT_PREFIX));
    // Node pairing codes (§7.6.5) are scanned the same way.
    let _ = mesh_crypto::decode_node_pairing(s);
    let _ = mesh_crypto::decode_node_pairing(&format!("{}{s}", mesh_crypto::NODE_PAIRING_PREFIX));
}

/// A DHT record value (§6.3): anyone can put any bytes under any key.
pub fn locator_open(data: &[u8]) {
    let f = fixture();
    let _ = mesh_crypto::open_locator(&[3; 32], 42, &f.ik.public(), data);
    if let Ok(loc) = Locator::decode(data) {
        let _ = mesh_crypto::verify_locator(&f.ik.public(), &loc);
    }
}

/// A media manifest from a contact plus a chunk from anyone (§8.2): the first
/// two bytes give the manifest length, the rest is manifest then chunk.
pub fn media_chunk(data: &[u8]) {
    if data.len() < 2 {
        return;
    }
    let n = usize::from(u16::from_le_bytes([data[0], data[1]])).min(data.len() - 2);
    let (m, chunk) = data[2..].split_at(n);
    let Ok(manifest) = MediaManifest::decode(m) else { return };
    let count = manifest.chunk_ids.len() as u64;
    for index in [0, 1, count.saturating_sub(1), count, u64::MAX] {
        let _ = mesh_crypto::decrypt_chunk(&manifest, index, chunk);
    }
    if manifest.chunk_ids.len() <= 4 {
        let _ = mesh_crypto::decrypt_media(&manifest, &vec![chunk.to_vec(); manifest.chunk_ids.len()]);
    }
}

/// A signed node request or key bundle (§7.3, §7.4), as a node checks it.
pub fn mailbox_auth(data: &[u8]) {
    let ik = fixture().ik.public();
    if let Ok(req) = MailboxRequest::decode(data)
        && let Some(auth) = &req.auth
    {
        let body = req.op.as_ref().map(|op| {
            let mut v = Vec::new();
            op.encode(&mut v);
            v
        });
        let _ = mesh_crypto::verify_mailbox_request(auth, &[9; 38], "fuzz", &body.unwrap_or_default(), 1_800_000_000);
    }
    if let Ok(k) = SignedOneTimeKey::decode(data) {
        let _ = mesh_crypto::verify_one_time_key(&ik, &k);
    }
    if let Ok(k) = KeyUpdate::decode(data) {
        let _ = mesh_crypto::verify_key_update(&ik, &k);
    }
    if let Ok(c) = DeviceCertificate::decode(data) {
        let _ = mesh_crypto::verify_device_certificate(&ik, &c);
    }
}

/// All targets by name, for the smoke test and the corpus generator.
/// A fuzz target body.
pub type Target = fn(&[u8]);

pub const TARGETS: &[(&str, Target)] = &[
    ("proto_decode", proto_decode),
    ("envelope_open", envelope_open),
    ("olm_decrypt", olm_decrypt),
    ("payload_unpad", payload_unpad),
    ("contact_card_qr", contact_card_qr),
    ("locator_open", locator_open),
    ("media_chunk", media_chunk),
    ("mailbox_auth", mailbox_auth),
    ("contact_request", contact_request),
];

pub mod seeds;
