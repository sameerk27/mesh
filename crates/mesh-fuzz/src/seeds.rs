//! Valid inputs for each target. The fuzzers start from these (a random byte
//! string almost never gets past an AEAD tag or a protobuf tag), and the
//! smoke test mutates them.

use mesh_crypto::{MessageType, OlmAccount, OlmSession};
use mesh_proto::*;

use crate::{PICKLE_KEY, fixture};

fn tagged(tag: u8, m: &impl Message) -> Vec<u8> {
    let mut v = vec![tag];
    v.extend(m.encode_to_vec());
    v
}

fn payload() -> Payload {
    Payload {
        message_id: vec![1; 16],
        sent_at_ms: 1_700_000_000_000,
        reply_to: None,
        group: None,
        expire_after_s: 0,
        mentions: Some(Mentions { members: vec![Mention { identity_key: vec![2; 32], start: 7, length: 7 }] }),
        body: Some(payload::Body::Text(Text { body: "hello, @fuzzer".into() })),
        padding: vec![],
    }
}

fn manifest() -> (MediaManifest, Vec<Vec<u8>>) {
    let m = mesh_crypto::encrypt_media(&[0x42; 3000], "image/webp").expect("encrypt media");
    (m.manifest, m.chunks)
}

fn card() -> SignedContactCard {
    let f = fixture();
    let c = ContactCard {
        version: PROTOCOL_VERSION,
        identity_key: f.ik.public().to_vec(),
        device_key: vec![4; 32],
        olm_curve25519: f.bob_curve25519.to_vec(),
        olm_ed25519: vec![5; 32],
        fallback_key: vec![6; 32],
        locator_secret: vec![7; 32],
        issued_at: 1_700_000_000,
        mailboxes: vec![MailboxRef {
            node_addrs: vec!["/ip4/203.0.113.7/udp/4001/quic-v1".into()],
            inbox_id: vec![8; 32],
            availability: 1,
        }],
        display_name: "Alice".into(),
        features: 0,
        device_addrs: vec![],
        invite_pass: vec![],
    };
    mesh_crypto::sign_card(&f.ik, &c).expect("sign card")
}

/// Seeds for the target called `name`.
pub fn for_target(name: &str) -> Vec<Vec<u8>> {
    let f = fixture();
    match name {
        "proto_decode" => {
            let (m, _) = manifest();
            let sc = card();
            let otk = mesh_crypto::sign_one_time_key(&f.ik, &[1; 32]);
            let ku = mesh_crypto::sign_key_update(&f.ik, &[2; 32], 5);
            let mbx = MailboxRequest {
                auth: Some(MailboxAuth { mok: vec![1; 32], timestamp: 5, signature: vec![2; 64] }),
                op: Some(mailbox_request::Op::Fetch(MbxFetch { ids: vec![1, 2, 3] })),
            };
            let item = MailboxItem { id: 1, inbox_id: vec![1; 32], size: 9, deposited_at: 4, envelope: vec![5; 9] };
            vec![
                tagged(0, &Envelope { version: 1, sealed: vec![9; 80] }),
                tagged(1, &Inner { sender_identity_key: vec![1; 32], olm_message_type: 0, olm_ciphertext: vec![2; 40] }),
                tagged(2, &payload()),
                tagged(3, &sc),
                tagged(4, &ContactCard::decode(sc.card.as_slice()).expect("card")),
                tagged(5, &mesh_crypto::certify_device(&f.ik, &[4; 32], 9)),
                tagged(6, &mesh_crypto::sign_locator(&f.ik, &[4; 32], vec!["/ip4/1.2.3.4/tcp/1".into()], 9)),
                tagged(7, &m),
                tagged(8, &MsgAck { ok: true, error: String::new() }),
                tagged(9, &ChunkRequest { chunk_id: vec![3; 32] }),
                tagged(10, &ChunkResponse { found: true, data: vec![4; 100] }),
                tagged(11, &mbx),
                tagged(12, &MailboxResponse { status: 0, items: vec![item], more: true, features: 1, ..Default::default() }),
                tagged(13, &KeysRequest { auth: None, op: Some(keys_request::Op::Claim(KeysClaim { inbox_id: vec![1; 32] })) }),
                tagged(14, &KeysResponse { one_time_key: Some(otk.clone()), fallback: Some(ku.clone()), ..Default::default() }),
                tagged(15, &ku),
                tagged(16, &otk),
                tagged(17, &Receipt::default()),
                tagged(
                    18,
                    &mesh_crypto::sign_admin_request(
                        &f.ik,
                        b"node",
                        admin_request::Op::Allowlist(AdmSetAllowlist {
                            contacts: vec![AllowedContact { identity_key: vec![1; 32], device_key: vec![2; 32] }],
                        }),
                        5,
                        Some(&[3; 32]),
                    ),
                ),
                tagged(19, &AdminResponse { status: 1, stats: Some(NodeStats { accounts: 3, addrs: vec!["/ip4/1.2.3.4/tcp/1".into()], ..Default::default() }), ..Default::default() }),
                tagged(20, &NodePairing { addrs: vec!["/ip4/1.2.3.4/tcp/1".into()], node_peer_id: vec![1; 38], pair_secret: vec![2; 32] }),
            ]
        }
        "envelope_open" => {
            let padded = mesh_crypto::pad_payload(payload()).expect("pad");
            let mut a = OlmSession::from_pickle(&f.alice_session, &PICKLE_KEY).expect("pickle");
            let (kind, normal) = a.encrypt(&padded).expect("encrypt");
            assert_eq!(kind, MessageType::Normal);
            let seal = |kind, ct: &[u8]| {
                mesh_crypto::seal_envelope(&f.bob_curve25519, &f.ik.public(), kind, ct).expect("seal").encode_to_vec()
            };
            vec![seal(MessageType::PreKey, &f.prekey_ct), seal(MessageType::Normal, &normal)]
        }
        "olm_decrypt" => {
            let mut a = OlmSession::from_pickle(&f.alice_session, &PICKLE_KEY).expect("pickle");
            let (_, normal) = a.encrypt(b"normal").expect("encrypt");
            let mut pre = vec![0];
            pre.extend(&f.prekey_ct);
            let mut norm = vec![1];
            norm.extend(normal);
            vec![pre, norm]
        }
        "payload_unpad" => vec![mesh_crypto::pad_payload(payload()).expect("pad"), payload().encode_to_vec()],
        "contact_card_qr" => vec![
            mesh_crypto::encode_qr(&card()).into_bytes(),
            format!("Add me: {}", mesh_crypto::encode_text(&card())).into_bytes(),
            mesh_crypto::encode_node_pairing(&NodePairing {
                addrs: vec!["/ip4/1.2.3.4/udp/4001/quic-v1".into()],
                node_peer_id: vec![1; 38],
                pair_secret: vec![2; 32],
            })
            .into_bytes(),
        ],
        "locator_open" => {
            let loc = mesh_crypto::sign_locator(&f.ik, &[4; 32], vec!["/ip4/1.2.3.4/udp/1/quic-v1".into()], 9);
            vec![mesh_crypto::seal_locator(&[3; 32], 42, &loc).expect("seal locator"), loc.encode_to_vec()]
        }
        "media_chunk" => {
            let (m, chunks) = manifest();
            let mb = m.encode_to_vec();
            let mut v = (mb.len() as u16).to_le_bytes().to_vec();
            v.extend(&mb);
            v.extend(&chunks[0]);
            vec![v]
        }
        "mailbox_auth" => {
            let mok = mesh_crypto::MailboxKey::generate();
            let op = mailbox_request::Op::List(MbxList { since: 0, limit: 10 });
            let mut body = Vec::new();
            op.encode(&mut body);
            let auth = mesh_crypto::sign_mailbox_request(&mok, &[9; 38], "fuzz", 1_800_000_000, &body);
            vec![
                MailboxRequest { auth: Some(auth), op: Some(op) }.encode_to_vec(),
                mesh_crypto::sign_one_time_key(&f.ik, &[1; 32]).encode_to_vec(),
                mesh_crypto::sign_key_update(&f.ik, &[2; 32], 5).encode_to_vec(),
                mesh_crypto::certify_device(&f.ik, &[4; 32], 9).encode_to_vec(),
            ]
        }
        "contact_request" => {
            let sender = OlmAccount::new();
            let mut card = ContactCard::decode(card().card.as_slice()).expect("card");
            card.olm_curve25519 = sender.curve25519().to_vec();
            card.olm_ed25519 = sender.ed25519().to_vec();
            card.device_addrs = vec!["/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001".into()];
            let signed = mesh_crypto::sign_card(&f.ik, &card).expect("sign card");
            let letter = |p: Payload| {
                let mut s = sender.create_outbound(&f.bob_curve25519, &f.bob_fallback_key).expect("outbound session");
                let (kind, ct) = s.encrypt(&mesh_crypto::pad_payload(p).expect("pad")).expect("encrypt");
                mesh_crypto::seal_envelope(&f.bob_curve25519, &f.ik.public(), kind, &ct).expect("seal").encode_to_vec()
            };
            let intro = payload::Body::Intro(ContactIntro { card: Some(signed) });
            vec![letter(Payload { body: Some(intro), ..payload() }), letter(payload())]
        }
        _ => Vec::new(),
    }
}
