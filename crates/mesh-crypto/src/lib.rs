//! Mesh cryptography: identity, contact cards, Olm sessions, sealed-sender
//! envelopes, payload padding, media chunk encryption and safety numbers.
//!
//! Everything here follows docs/PROTOCOL.md v0.1. The ratchet itself is
//! vodozemac's Olm; this crate only adds the Mesh-specific framing around it.
//! None of it has been externally reviewed yet (§11, weakness 5).

mod backup;
mod card;
mod error;
mod group;
mod identity;
mod locator;
mod mailbox;
mod media;
mod node_admin;
mod olm;
mod padding;
mod request;
mod safety;
mod seal;
mod util;

pub use backup::{
    BACKUP_HEADER_LEN, BACKUP_MAGIC, BackupSecrets, KdfParams, MIN_BACKUP_PASSPHRASE, is_backup, new_backup_key,
    open_backup_header, seal_backup_header,
};
pub use card::{
    CARD_CONTEXT, MAX_DISPLAY_NAME, MAX_QR_LEN, PASS_LEN, QR_PREFIX, TEXT_PREFIX, decode_qr, decode_text, encode_qr,
    encode_text, new_invite_pass, pass_id, sign_card, verify_card,
};
pub use error::{CryptoError, Result};
pub use group::{
    GROUP_CARD_CONTEXT, GROUP_COMMIT_CONTEXT, GROUP_ID_LEN, GROUP_STATE_CONTEXT, MAX_GROUP_NAME, MegolmInbound,
    MegolmOutbound, commit_hash, group_id_of, new_group_id, sign_commit, sign_group_card, state_hash, verify_commit,
    verify_group_card,
};
pub use identity::{
    DEVICE_CERT_CONTEXT, DeviceKey, FALLBACK_KEY_CONTEXT, IdentityKey, MailboxKey, certify_device,
    sign_key_update, verify, verify_device_certificate, verify_key_update,
};
pub use locator::{
    LOCATOR_CONTEXT, LOCATOR_EPOCH_SECS, LOCATOR_TTL_SECS, MAX_LOCATOR_RECORD, locator_epoch,
    locator_record_key, open_locator, seal_locator, sign_locator, verify_locator,
};
pub use mailbox::{
    CHUNK_READ_CONTEXT, MAILBOX_CONTEXT, MAILBOX_SKEW_SECS, ONE_TIME_KEY_CONTEXT, chunk_deposit_token,
    chunk_read_token, sign_mailbox_request, sign_one_time_key, verify_chunk_deposit_token, verify_chunk_read_token,
    verify_mailbox_request, verify_one_time_key,
};
pub use media::{
    CHUNK_SIZE, EncryptedMedia, chunk_count, chunk_id, decrypt_chunk, decrypt_media,
    encrypt_media, encrypt_stream,
};
pub use node_admin::{
    ADMIN_CONTEXT, FRIEND_PROOF_CONTEXT, NODE_PAIRING_PREFIX, NODE_QR_PREFIX, admin_op_parts, decode_node_pairing,
    encode_node_pairing, sign_admin_request, sign_friend_proof, verify_admin_request, verify_friend_proof,
};
pub use olm::{MessageType, OlmAccount, OlmSession, PreKeyInfo, prekey_info};
pub use padding::{BUCKETS, MAX_PAYLOAD, pad_payload, unpad_payload};
pub use request::{open_request, request_in};
pub use safety::safety_number;
pub use seal::{SEAL_CONTEXT, open_envelope, seal_envelope};
