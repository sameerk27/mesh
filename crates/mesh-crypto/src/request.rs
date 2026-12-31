//! A contact request in an envelope from somebody unknown (PROTOCOL.md §6.7).

use mesh_proto::payload::Body;
use mesh_proto::{ContactCard, ContactIntro, Envelope, Message, Payload, SignedContactCard};

use crate::{CryptoError, MessageType, OlmAccount, Result, open_envelope, prekey_info, unpad_payload, verify_card};

/// Check that `letter` is a contact request to us and nothing else: a first
/// message on a new session, sealed by whoever its card is about. Returns
/// that card. Opening a session can use up a one-time key, so pass a copy
/// of the account.
pub fn open_request(copy: &mut OlmAccount, letter: &[u8]) -> Result<(SignedContactCard, ContactCard)> {
    let (sender, kind, ciphertext) = open_envelope(copy, &Envelope::decode(letter)?)?;
    if kind != MessageType::PreKey {
        return Err(CryptoError::Malformed("not a first message"));
    }
    let from = prekey_info(&ciphertext)?.sender_curve25519;
    let (_, plaintext) = copy.create_inbound(&from, &ciphertext)?;
    request_in(unpad_payload(&plaintext)?, &sender, &from)
}

/// The card in `payload` if that is a contact request: from `sender`, on a
/// session of the Olm key `from`.
pub fn request_in(payload: Payload, sender: &[u8; 32], from: &[u8; 32]) -> Result<(SignedContactCard, ContactCard)> {
    let Some(Body::Intro(ContactIntro { card: Some(signed) })) = payload.body else {
        return Err(CryptoError::Malformed("not a contact request"));
    };
    if payload.reply_to.is_some() {
        return Err(CryptoError::Malformed("a contact request answers nothing"));
    }
    let card = verify_card(&signed)?;
    if card.identity_key != *sender || card.olm_curve25519 != *from {
        return Err(CryptoError::Malformed("the card is not the sender's"));
    }
    Ok((signed, card))
}

#[cfg(test)]
mod tests {
    use mesh_proto::{PROTOCOL_VERSION, Text};

    use super::*;
    use crate::{IdentityKey, OlmSession, pad_payload, seal_envelope, sign_card};

    struct Person {
        ik: IdentityKey,
        olm: OlmAccount,
        fallback: [u8; 32],
    }

    fn person() -> Person {
        let mut olm = OlmAccount::new();
        let fallback = olm.rotate_fallback_key();
        Person { ik: IdentityKey::generate(), olm, fallback }
    }

    fn card(p: &Person) -> SignedContactCard {
        let card = ContactCard {
            version: PROTOCOL_VERSION,
            identity_key: p.ik.public().to_vec(),
            display_name: "Bob".into(),
            device_key: vec![1; 32],
            olm_curve25519: p.olm.curve25519().to_vec(),
            olm_ed25519: p.olm.ed25519().to_vec(),
            fallback_key: p.fallback.to_vec(),
            locator_secret: vec![5; 32],
            device_addrs: vec!["/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001".into()],
            issued_at: 1,
            ..Default::default()
        };
        sign_card(&p.ik, &card).unwrap()
    }

    fn intro(card: SignedContactCard) -> Body {
        Body::Intro(ContactIntro { card: Some(card) })
    }

    fn seal(session: &mut OlmSession, ik: &IdentityKey, to: &Person, body: Body) -> Vec<u8> {
        seal_payload(session, ik, to, Payload { body: Some(body), ..Default::default() })
    }

    fn seal_payload(session: &mut OlmSession, ik: &IdentityKey, to: &Person, p: Payload) -> Vec<u8> {
        let p = Payload { message_id: vec![1; 16], sent_at_ms: 1, ..p };
        let (kind, ct) = session.encrypt(&pad_payload(p).unwrap()).unwrap();
        seal_envelope(&to.olm.curve25519(), &ik.public(), kind, &ct).unwrap().encode_to_vec()
    }

    #[test]
    fn only_a_contact_request_counts() {
        let (mut alice, bob, carol) = (person(), person(), person());
        let session = |from: &Person, to: &Person| from.olm.create_outbound(&to.olm.curve25519(), &to.fallback).unwrap();

        let good = seal(&mut session(&bob, &alice), &bob.ik, &alice, intro(card(&bob)));
        let (signed, opened) = open_request(&mut alice.olm, &good).unwrap();
        assert_eq!((signed, opened.identity_key.as_slice()), (card(&bob), bob.ik.public().as_slice()));

        let text = Body::Text(Text { body: "hi".into() });
        let answer = Payload { reply_to: Some(vec![2; 16]), body: Some(intro(card(&bob))), ..Default::default() };
        let not_requests = [
            ("junk", vec![7; 300]),
            ("nothing", Vec::new()),
            ("for somebody else", seal(&mut session(&bob, &carol), &bob.ik, &carol, intro(card(&bob)))),
            ("a message", seal(&mut session(&bob, &alice), &bob.ik, &alice, text)),
            ("no card", seal(&mut session(&bob, &alice), &bob.ik, &alice, Body::Intro(ContactIntro { card: None }))),
            ("an answer", seal_payload(&mut session(&bob, &alice), &bob.ik, &alice, answer)),
            // Bob names Carol as the sender, or sends her card as his.
            ("another sender", seal(&mut session(&bob, &alice), &carol.ik, &alice, intro(card(&carol)))),
            ("another's card", seal(&mut session(&bob, &alice), &bob.ik, &alice, intro(card(&carol)))),
        ];
        for (what, letter) in not_requests {
            assert!(open_request(&mut alice.olm, &letter).is_err(), "{what}");
        }

        // Nor does one on a session that both already use, or for a group.
        let mut bobs = session(&bob, &alice);
        let first = seal(&mut bobs, &bob.ik, &alice, intro(card(&bob)));
        let (_, kind, ct) = open_envelope(&alice.olm, &Envelope::decode(first.as_slice()).unwrap()).unwrap();
        assert_eq!(kind, MessageType::PreKey);
        let (mut alices, _) = alice.olm.create_inbound(&bob.olm.curve25519(), &ct).unwrap();
        let (kind, ct) = alices.encrypt(b"hello").unwrap();
        bobs.decrypt(kind, &ct).unwrap();
        let later = seal(&mut bobs, &bob.ik, &alice, intro(card(&bob)));
        assert!(open_request(&mut alice.olm, &later).is_err(), "a later message");
        let group = seal_envelope(&alice.olm.curve25519(), &bob.ik.public(), MessageType::Group, &ct).unwrap();
        assert!(open_request(&mut alice.olm, &group.encode_to_vec()).is_err(), "a group message");
    }
}
