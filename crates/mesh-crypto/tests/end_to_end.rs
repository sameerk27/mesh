//! Full M1 pipeline between two users, as the core will run it in P2/P3:
//! card exchange by QR → Olm session → padded Payload → sealed Envelope.

use mesh_crypto::*;
use mesh_proto::{
    ContactCard, ContactIntro, Envelope, MailboxRef, Message, PROTOCOL_VERSION, Payload, Text,
    payload::Body,
};

struct User {
    ik: IdentityKey,
    dk: DeviceKey,
    olm: OlmAccount,
    card_qr: String,
}

impl User {
    fn new(name: &str) -> Self {
        let ik = IdentityKey::generate();
        let dk = DeviceKey::generate();
        let mut olm = OlmAccount::new();
        let fallback = olm.rotate_fallback_key();
        let card = ContactCard {
            version: PROTOCOL_VERSION,
            identity_key: ik.public().to_vec(),
            display_name: name.into(),
            device_key: dk.public().to_vec(),
            olm_curve25519: olm.curve25519().to_vec(),
            olm_ed25519: olm.ed25519().to_vec(),
            fallback_key: fallback.to_vec(),
            locator_secret: vec![0xAB; 32],
            mailboxes: vec![MailboxRef {
                node_addrs: vec!["/ip4/203.0.113.7/udp/4001/quic-v1".into()],
                inbox_id: vec![0xCD; 32],
                availability: 0,
            }],
            issued_at: 1_763_337_600,
            features: 0,
            device_addrs: vec![],
            invite_pass: vec![],
        };
        let card_qr = encode_qr(&sign_card(&ik, &card).unwrap());
        Self { ik, dk, olm, card_qr }
    }
}

fn payload(body: Body) -> Payload {
    Payload { message_id: vec![9; 16], sent_at_ms: 1, reply_to: None, group: None, expire_after_s: 0, body: Some(body), padding: vec![] }
}

fn send(from: &User, session: &mut OlmSession, to_curve: &[u8], body: Body) -> Vec<u8> {
    let padded = pad_payload(payload(body)).unwrap();
    let (kind, ct) = session.encrypt(&padded).unwrap();
    seal_envelope(to_curve, &from.ik.public(), kind, &ct).unwrap().encode_to_vec()
}

#[test]
fn alice_and_bob_exchange_text_and_media() {
    let alice = User::new("Alice");
    let mut bob = User::new("Bob");

    // In person: each scans the other's QR.
    let (_, bob_card) = decode_qr(&bob.card_qr).unwrap();
    let (alice_signed, alice_card) = decode_qr(&alice.card_qr).unwrap();
    assert_eq!(safety_number(&alice.ik.public(), &bob.ik.public()),
               safety_number(&bob_card.identity_key.clone().try_into().unwrap(),
                             &alice_card.identity_key.clone().try_into().unwrap()));
    assert_eq!(bob_card.device_key, bob.dk.public());

    // Alice → Bob, first message uses Bob's card fallback key and carries her card.
    let mut a2b = alice.olm.create_outbound(&bob_card.olm_curve25519, &bob_card.fallback_key).unwrap();
    let wire = send(&alice, &mut a2b, &bob_card.olm_curve25519,
                    Body::Intro(ContactIntro { card: Some(alice_signed) }));
    assert!(BUCKETS.iter().any(|b| wire.len() < b + 200), "envelope size leaks: {}", wire.len());

    // Bob: open → sender IK → inbound session → payload.
    let env = Envelope::decode(wire.as_slice()).unwrap();
    let (sender_ik, kind, ct) = open_envelope(&bob.olm, &env).unwrap();
    assert_eq!(sender_ik, alice.ik.public());
    assert_eq!(kind, MessageType::PreKey);
    let (mut b2a, padded) = bob.olm.create_inbound(&alice_card.olm_curve25519, &ct).unwrap();
    let p = unpad_payload(&padded).unwrap();
    let Some(Body::Intro(intro)) = p.body else { panic!("expected intro") };
    assert_eq!(verify_card(&intro.card.unwrap()).unwrap(), alice_card);

    // Bob → Alice: media manifest inside the ratchet.
    let photo: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    let media = encrypt_media(&photo, "image/webp").unwrap();
    let wire = send(&bob, &mut b2a, &alice_card.olm_curve25519, Body::Media(media.manifest.clone()));
    let env = Envelope::decode(wire.as_slice()).unwrap();
    let (sender_ik, kind, ct) = open_envelope(&alice.olm, &env).unwrap();
    assert_eq!(sender_ik, bob.ik.public());
    assert_eq!(kind, MessageType::Normal);
    let p = unpad_payload(&a2b.decrypt(kind, &ct).unwrap()).unwrap();
    let Some(Body::Media(manifest)) = p.body else { panic!("expected media") };
    assert_eq!(decrypt_media(&manifest, &media.chunks).unwrap(), photo);

    // Alice → Bob: plain text over the established ratchet.
    let wire = send(&alice, &mut a2b, &bob_card.olm_curve25519, Body::Text(Text { body: "👋".into() }));
    let env = Envelope::decode(wire.as_slice()).unwrap();
    let (_, kind, ct) = open_envelope(&bob.olm, &env).unwrap();
    let p = unpad_payload(&b2a.decrypt(kind, &ct).unwrap()).unwrap();
    assert_eq!(p.body, Some(Body::Text(Text { body: "👋".into() })));
}

#[test]
fn relabelled_sender_is_caught_by_olm() {
    // A mailbox can't open envelopes, but a malicious *recipient-side* bug that
    // trusted the claimed sender IK must still fail: Olm binds the real sender.
    let alice = User::new("Alice");
    let mut bob = User::new("Bob");
    let mallory = User::new("Mallory");
    let (_, bob_card) = decode_qr(&bob.card_qr).unwrap();
    let (_, mallory_card) = decode_qr(&mallory.card_qr).unwrap();

    let mut s = alice.olm.create_outbound(&bob_card.olm_curve25519, &bob_card.fallback_key).unwrap();
    let wire = send(&alice, &mut s, &bob_card.olm_curve25519, Body::Text(Text { body: "hi".into() }));
    let (_, _, ct) = open_envelope(&bob.olm, &Envelope::decode(wire.as_slice()).unwrap()).unwrap();
    // Bob looks up the wrong contact (Mallory) for this message: Olm refuses.
    assert!(bob.olm.create_inbound(&mallory_card.olm_curve25519, &ct).is_err());
}
