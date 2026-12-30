//! Payload padding buckets, PROTOCOL.md §5.3.
//!
//! The serialized `Payload` is padded (via its `padding` field) to exactly
//! 256 B, 1 KiB, 4 KiB or 16 KiB, and above that to 64 KiB, the maximum. Only
//! an envelope to pass on in a group (§5.5.7) may take 128 KiB, as the one
//! inside may be a full 64 KiB already.
//!
//! The padding field is appended by hand with its length as a fixed 3-byte
//! (overlong) varint, which protobuf decoders accept. With a minimal varint
//! some sizes have no exact fit (the prefix grows from 1→2 or 2→3 bytes).

use mesh_proto::{Message, Payload, payload::Body};

use crate::{CryptoError, Result};

/// Allowed serialized sizes of a padded `Payload`.
pub const BUCKETS: [usize; 5] = [256, 1024, 4096, 16 * 1024, 64 * 1024];
/// Largest serialized `Payload`; bigger content goes in a media manifest.
pub const MAX_PAYLOAD: usize = 64 * 1024;
/// The same for a `GroupForward`.
const MAX_FORWARD: usize = 128 * 1024;

/// Field 99, wire type 2: varint(99 << 3 | 2) = varint(794).
const PADDING_TAG: [u8; 2] = [0x9A, 0x06];
/// Tag (2) + fixed 3-byte length varint.
const PADDING_OVERHEAD: usize = 5;

fn is_forward(p: &Payload) -> bool {
    matches!(p.body, Some(Body::GroupForward(_)))
}

/// Serialize `payload` padded to the smallest bucket that fits.
pub fn pad_payload(mut payload: Payload) -> Result<Vec<u8>> {
    payload.padding.clear();
    let base = payload.encoded_len();
    let bucket = BUCKETS
        .into_iter()
        .chain(is_forward(&payload).then_some(MAX_FORWARD))
        .find(|&b| base + PADDING_OVERHEAD <= b)
        .ok_or(CryptoError::TooLarge)?;
    let n = bucket - base - PADDING_OVERHEAD; // < 2^21, fits 3 varint bytes
    let mut out = Vec::with_capacity(bucket);
    payload.encode(&mut out).expect("Vec has capacity");
    out.extend_from_slice(&PADDING_TAG);
    out.extend_from_slice(&[(n as u8 & 0x7f) | 0x80, ((n >> 7) as u8 & 0x7f) | 0x80, (n >> 14) as u8]);
    out.resize(bucket, 0);
    Ok(out)
}

/// Decode a padded payload. Enforces the size limit; padding is stripped.
pub fn unpad_payload(bytes: &[u8]) -> Result<Payload> {
    if bytes.len() > MAX_FORWARD {
        return Err(CryptoError::TooLarge);
    }
    let decoded = Payload::decode(bytes);
    if bytes.len() > MAX_PAYLOAD && !decoded.as_ref().is_ok_and(is_forward) {
        return Err(CryptoError::TooLarge);
    }
    let mut payload = decoded?;
    payload.padding = Vec::new();
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_proto::{GroupForward, Text};

    fn text(len: usize) -> Payload {
        Payload {
            message_id: vec![1; 16],
            sent_at_ms: 1_700_000_000_000,
            reply_to: None,
            group: None,
            expire_after_s: 0,
            mentions: None,
            body: Some(Body::Text(Text { body: "a".repeat(len) })),
            padding: vec![],
        }
    }

    #[test]
    fn every_size_lands_exactly_on_a_bucket() {
        // Sweep across every bucket boundary, including the awkward spots
        // where the varint length of the padding changes.
        for len in (0..17_000).chain(64 * 1024 - 200..64 * 1024) {
            let p = text(len);
            match pad_payload(p.clone()) {
                Ok(bytes) => {
                    assert!(BUCKETS.contains(&bytes.len()), "len {len} -> {}", bytes.len());
                    let smallest = BUCKETS.iter().find(|&&b| b >= p.encoded_len()).unwrap();
                    assert!(bytes.len() <= *smallest * 4, "wasteful bucket for {len}");
                    assert_eq!(unpad_payload(&bytes).unwrap(), p);
                }
                Err(CryptoError::TooLarge) => assert!(p.encoded_len() > MAX_PAYLOAD - 5, "len {len} rejected"),
                Err(e) => panic!("{e}"),
            }
        }
    }

    #[test]
    fn bucket_boundary_includes_padding_overhead() {
        // Natural size 251 still fits 256 (with zero padding bytes); 252 does not.
        let fits = (0..300).find(|&l| text(l).encoded_len() == 251).unwrap();
        let p = text(fits);
        let bytes = pad_payload(p.clone()).unwrap();
        assert_eq!(bytes.len(), 256);
        assert_eq!(unpad_payload(&bytes).unwrap(), p);
        let over = (0..300).find(|&l| text(l).encoded_len() == 252).unwrap();
        assert_eq!(pad_payload(text(over)).unwrap().len(), 1024);
    }

    #[test]
    fn too_large_is_rejected() {
        assert!(matches!(pad_payload(text(MAX_PAYLOAD)), Err(CryptoError::TooLarge)));
        assert!(matches!(unpad_payload(&vec![0; MAX_PAYLOAD + 1]), Err(CryptoError::TooLarge)));
        assert!(unpad_payload(&[0xff; 8]).is_err());
    }

    /// §5.5.7: the largest envelope anyone makes still fits when a member
    /// passes it on, and nothing else gets that much room.
    #[test]
    fn an_envelope_to_pass_on_may_be_larger() {
        let forward = |len: usize| Payload {
            body: Some(Body::GroupForward(GroupForward {
                group_id: vec![1; 16],
                to: vec![2; 32],
                envelope: vec![3; len],
                hops: 3,
            })),
            ..text(0)
        };
        let small = pad_payload(forward(600)).unwrap();
        assert_eq!(small.len(), 1024);
        let large = pad_payload(forward(MAX_PAYLOAD + 1000)).unwrap();
        assert_eq!(large.len(), MAX_FORWARD);
        assert_eq!(unpad_payload(&large).unwrap(), forward(MAX_PAYLOAD + 1000));
        assert!(matches!(pad_payload(forward(MAX_FORWARD)), Err(CryptoError::TooLarge)));
        assert!(matches!(unpad_payload(&vec![0; MAX_FORWARD + 1]), Err(CryptoError::TooLarge)));
        assert!(matches!(unpad_payload(&text(MAX_PAYLOAD + 1).encode_to_vec()), Err(CryptoError::TooLarge)));
    }
}
