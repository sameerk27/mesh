//! Contact cards and their `MESH1:` QR encoding, PROTOCOL.md §4.2.

use mesh_proto::{ContactCard, Message, PROTOCOL_VERSION, SignedContactCard};

use crate::identity::{IdentityKey, verify};
use crate::{CryptoError, Result};

/// Signature context: `Ed25519(IK, "mesh/card/v1" || card)`.
pub const CARD_CONTEXT: &[u8] = b"mesh/card/v1";
/// Prefix of a QR / link payload.
pub const QR_PREFIX: &str = "MESH1:";
/// Display names are at most 64 bytes of UTF-8.
pub const MAX_DISPLAY_NAME: usize = 64;
/// Longest QR string we will try to parse (a v40 QR holds 4,296 alphanumerics).
pub const MAX_QR_LEN: usize = 4296;

const KEY_LEN: usize = 32;
const MAX_MAILBOXES: usize = 3;
const MAX_NODE_ADDRS: usize = 8;
const MAX_DEVICE_ADDRS: usize = 2;
/// `/onion3/<56 characters>:<port>` is at most 70.
const MAX_DEVICE_ADDR_LEN: usize = 128;

fn check_len(bytes: &[u8], what: &'static str) -> Result<()> {
    if bytes.len() == KEY_LEN { Ok(()) } else { Err(CryptoError::Malformed(what)) }
}

/// Structural checks that apply to every card, signed or not.
fn validate(card: &ContactCard) -> Result<()> {
    validate_fields(card)?;
    check_len(&card.locator_secret, "locator_secret")
}

/// A group card (§5.5.2): a contact card with no locator secret.
pub(crate) fn validate_group_card(card: &ContactCard) -> Result<()> {
    validate_fields(card)?;
    if !card.locator_secret.is_empty() {
        return Err(CryptoError::Malformed("group card carries a locator secret"));
    }
    // That address is for contacts, which not every member is.
    if !card.device_addrs.is_empty() {
        return Err(CryptoError::Malformed("group card carries a device address"));
    }
    Ok(())
}

fn validate_fields(card: &ContactCard) -> Result<()> {
    if card.version != PROTOCOL_VERSION {
        return Err(CryptoError::UnsupportedVersion(card.version));
    }
    check_len(&card.identity_key, "identity_key")?;
    check_len(&card.device_key, "device_key")?;
    check_len(&card.olm_curve25519, "olm_curve25519")?;
    check_len(&card.olm_ed25519, "olm_ed25519")?;
    check_len(&card.fallback_key, "fallback_key")?;
    if card.display_name.len() > MAX_DISPLAY_NAME {
        return Err(CryptoError::Malformed("display_name too long"));
    }
    if card.mailboxes.len() > MAX_MAILBOXES {
        return Err(CryptoError::Malformed("more than 3 mailboxes"));
    }
    // Onion addresses only: an IP address in a card would outlive the
    // locator, which is how contacts find those (§6.3).
    if card.device_addrs.len() > MAX_DEVICE_ADDRS
        || card.device_addrs.iter().any(|a| !a.starts_with("/onion3/") || a.len() > MAX_DEVICE_ADDR_LEN)
    {
        return Err(CryptoError::Malformed("device_addrs"));
    }
    if card.mailboxes.is_empty() && card.device_addrs.is_empty() {
        return Err(CryptoError::Malformed("neither a mailbox nor a device address"));
    }
    for mbx in &card.mailboxes {
        check_len(&mbx.inbox_id, "inbox_id")?;
        if mbx.node_addrs.is_empty() || mbx.node_addrs.len() > MAX_NODE_ADDRS {
            return Err(CryptoError::Malformed("mailbox node_addrs"));
        }
    }
    Ok(())
}

/// Validate `card` and sign it with `ik`. The card's `identity_key` must be `ik`.
pub fn sign_card(ik: &IdentityKey, card: &ContactCard) -> Result<SignedContactCard> {
    validate(card)?;
    if card.identity_key != ik.public() {
        return Err(CryptoError::InvalidKey);
    }
    let bytes = card.encode_to_vec();
    let signature = ik.sign(CARD_CONTEXT, &bytes).to_vec();
    Ok(SignedContactCard { card: bytes, signature })
}

/// Decode, verify the IK signature and validate a signed card.
pub fn verify_card(signed: &SignedContactCard) -> Result<ContactCard> {
    let card = ContactCard::decode(signed.card.as_slice())?;
    check_len(&card.identity_key, "identity_key")?;
    verify(&card.identity_key, CARD_CONTEXT, &signed.card, &signed.signature)?;
    validate(&card)?;
    Ok(card)
}

/// `MESH1:` + Base45(SignedContactCard), for a QR code in alphanumeric mode.
pub fn encode_qr(signed: &SignedContactCard) -> String {
    format!("{QR_PREFIX}{}", base45::encode(signed.encode_to_vec()))
}

/// Parse a `MESH1:` string and verify the card inside it.
pub fn decode_qr(qr: &str) -> Result<(SignedContactCard, ContactCard)> {
    let qr = qr.trim();
    if qr.len() > MAX_QR_LEN {
        return Err(CryptoError::TooLarge);
    }
    let body = qr.strip_prefix(QR_PREFIX).ok_or(CryptoError::Malformed("missing MESH1: prefix"))?;
    let bytes = base45::decode(body).map_err(|_| CryptoError::Malformed("base45"))?;
    let signed = SignedContactCard::decode(bytes.as_slice())?;
    let card = verify_card(&signed)?;
    Ok((signed, card))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_proto::MailboxRef;

    const ONION: &str = "/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001";

    fn card_for(ik: &IdentityKey) -> ContactCard {
        ContactCard {
            version: PROTOCOL_VERSION,
            identity_key: ik.public().to_vec(),
            display_name: "Alice".into(),
            device_key: vec![1; 32],
            olm_curve25519: vec![2; 32],
            olm_ed25519: vec![3; 32],
            fallback_key: vec![4; 32],
            locator_secret: vec![5; 32],
            mailboxes: vec![MailboxRef {
                node_addrs: vec!["/dns4/node1.example/udp/4001/quic-v1/p2p/12D3KooWExample".into()],
                inbox_id: vec![6; 32],
                availability: 0,
            }],
            issued_at: 1_700_000_000,
            features: 0,
            device_addrs: vec![],
        }
    }

    #[test]
    fn sign_verify_round_trip() {
        let ik = IdentityKey::generate();
        let card = card_for(&ik);
        let signed = sign_card(&ik, &card).unwrap();
        assert_eq!(verify_card(&signed).unwrap(), card);
    }

    #[test]
    fn qr_round_trip_is_alphanumeric_and_small() {
        let ik = IdentityKey::generate();
        let card = card_for(&ik);
        let qr = encode_qr(&sign_card(&ik, &card).unwrap());
        assert!(qr.starts_with("MESH1:"));
        // QR alphanumeric mode charset.
        assert!(qr.chars().all(|c| "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:".contains(c)));
        assert!(qr.len() < 800, "QR too long: {}", qr.len());
        let (_, decoded) = decode_qr(&format!("  {qr}\n")).unwrap();
        assert_eq!(decoded, card);
    }

    #[test]
    fn every_flipped_byte_is_rejected() {
        let ik = IdentityKey::generate();
        let signed = sign_card(&ik, &card_for(&ik)).unwrap();
        for i in 0..signed.card.len() {
            let mut bad = signed.clone();
            bad.card[i] ^= 0x01;
            assert!(verify_card(&bad).is_err(), "flip at card byte {i} accepted");
        }
        for i in 0..signed.signature.len() {
            let mut bad = signed.clone();
            bad.signature[i] ^= 0x01;
            assert!(verify_card(&bad).is_err(), "flip at sig byte {i} accepted");
        }
    }

    #[test]
    fn card_signed_by_someone_else_is_rejected() {
        let alice = IdentityKey::generate();
        let mallory = IdentityKey::generate();
        let card = card_for(&alice);
        // Mallory can't sign Alice's card…
        assert!(matches!(sign_card(&mallory, &card), Err(CryptoError::InvalidKey)));
        // …and a signature swapped in from another card fails.
        let mut signed = sign_card(&alice, &card).unwrap();
        signed.signature = mallory.sign(CARD_CONTEXT, &signed.card).to_vec();
        assert!(matches!(verify_card(&signed), Err(CryptoError::BadSignature)));
    }

    #[test]
    fn validation_rules() {
        let ik = IdentityKey::generate();
        let base = card_for(&ik);
        type Mutation = Box<dyn Fn(&mut ContactCard)>;
        let cases: Vec<(&str, Mutation)> = vec![
            ("version", Box::new(|c| c.version = 2)),
            ("name", Box::new(|c| c.display_name = "x".repeat(65))),
            ("dk", Box::new(|c| c.device_key.pop().map(|_| ()).unwrap())),
            ("olm", Box::new(|c| c.olm_curve25519.clear())),
            ("olm_ed", Box::new(|c| c.olm_ed25519.push(0))),
            ("fbk", Box::new(|c| c.fallback_key.clear())),
            ("ls", Box::new(|c| c.locator_secret.clear())),
            ("no mailbox", Box::new(|c| c.mailboxes.clear())),
            ("4 mailboxes", Box::new(|c| {
                let m = c.mailboxes[0].clone();
                c.mailboxes = vec![m; 4];
            })),
            ("inbox", Box::new(|c| c.mailboxes[0].inbox_id.clear())),
            ("addrs", Box::new(|c| c.mailboxes[0].node_addrs.clear())),
            ("device IP", Box::new(|c| c.device_addrs = vec!["/ip4/203.0.113.7/tcp/4001".into()])),
            ("long device addr", Box::new(|c| c.device_addrs = vec![format!("/onion3/{}:4001", "a".repeat(200))])),
            ("3 device addrs", Box::new(|c| c.device_addrs = vec![ONION.into(); 3])),
        ];
        for (name, mutate) in cases {
            let mut c = base.clone();
            mutate(&mut c);
            assert!(sign_card(&ik, &c).is_err(), "{name} accepted by sign_card");
            // A validly-signed but invalid card must also fail verification.
            let bytes = c.encode_to_vec();
            let signed = SignedContactCard {
                signature: ik.sign(CARD_CONTEXT, &bytes).to_vec(),
                card: bytes,
            };
            assert!(verify_card(&signed).is_err(), "{name} accepted by verify_card");
        }
        let mut ok = base;
        ok.display_name = "é".repeat(32); // 64 bytes exactly
        assert!(sign_card(&ik, &ok).is_ok());
    }

    /// docs/TOR_PLAN.md T7: a phone with an onion address of its own needs
    /// no mailbox, and its code is no longer than one with a mailbox.
    #[test]
    fn a_device_address_replaces_the_mailbox() {
        let ik = IdentityKey::generate();
        let mut card = card_for(&ik);
        card.mailboxes.clear();
        card.device_addrs = vec![ONION.into()];
        let qr = encode_qr(&sign_card(&ik, &card).unwrap());
        assert!(qr.len() < 800, "QR too long: {}", qr.len());
        assert_eq!(decode_qr(&qr).unwrap().1, card);

        card.locator_secret.clear();
        assert!(validate_group_card(&card).is_err(), "never in a group");
    }

    #[test]
    fn qr_parse_errors() {
        assert!(matches!(decode_qr("MESH2:ABC"), Err(CryptoError::Malformed(_))));
        assert!(matches!(decode_qr("MESH1:!!"), Err(CryptoError::Malformed(_))));
        assert!(matches!(decode_qr(&"A".repeat(MAX_QR_LEN + 1)), Err(CryptoError::TooLarge)));
        // Valid base45, not a protobuf card.
        let junk = format!("MESH1:{}", base45::encode([0xffu8; 10]));
        assert!(decode_qr(&junk).is_err());
    }
}
