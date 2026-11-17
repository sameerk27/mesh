//! Mesh cryptography: identity, contact cards, Olm sessions, sealed-sender
//! envelopes, payload padding, media chunk encryption and safety numbers.
//!
//! Everything here follows docs/PROTOCOL.md v0.1. The ratchet itself is
//! vodozemac's Olm; this crate only adds the Mesh-specific framing around it.
//! None of it has been externally reviewed yet (§11, weakness 5).

mod card;
mod error;
mod identity;
mod media;
mod olm;
mod padding;
mod safety;
mod seal;
mod util;

pub use card::{
    CARD_CONTEXT, MAX_DISPLAY_NAME, MAX_QR_LEN, QR_PREFIX, decode_qr, encode_qr, sign_card,
    verify_card,
};
pub use error::{CryptoError, Result};
pub use identity::{
    DEVICE_CERT_CONTEXT, DeviceKey, FALLBACK_KEY_CONTEXT, IdentityKey, certify_device,
    sign_key_update, verify, verify_device_certificate, verify_key_update,
};
pub use media::{
    CHUNK_SIZE, EncryptedMedia, chunk_count, chunk_id, decrypt_chunk, decrypt_media,
    encrypt_media, encrypt_stream,
};
pub use olm::{MessageType, OlmAccount, OlmSession, PreKeyInfo, prekey_info};
pub use padding::{BUCKETS, MAX_PAYLOAD, pad_payload, unpad_payload};
pub use safety::safety_number;
pub use seal::{SEAL_CONTEXT, open_envelope, seal_envelope};
