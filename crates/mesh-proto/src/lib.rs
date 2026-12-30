//! Mesh wire types, generated from `proto/mesh.proto` with prost.
//!
//! See docs/PROTOCOL.md §4.2, §5.3, §5.4, §6.3, §7.6 and §8.2.

#![allow(clippy::doc_lazy_continuation, clippy::large_enum_variant)]

/// Generated protobuf types for package `mesh.v1`.
pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/mesh.v1.rs"));
}

pub use prost::Message;
pub use v1::*;

/// Current protocol version carried in every top-level message (§12).
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum length-prefixed frame on any `/mesh/*` protocol (§6.2).
pub const MAX_FRAME: usize = 1024 * 1024;

/// Largest envelope a mailbox accepts in one deposit (§7.3).
pub const MAX_ENVELOPE: usize = 256 * 1024;

/// `MailboxRef.availability` values (§7.6.6).
pub mod availability {
    pub const UNKNOWN: u32 = 0;
    /// A server or a dedicated phone node.
    pub const ALWAYS_ON: u32 = 1;
    /// A helper phone: only while charging on Wi-Fi.
    pub const INTERMITTENT: u32 = 2;
}

/// `ContactCard.features` bits (§5.5.2).
pub mod card_features {
    /// The app understands group chats (§5.5).
    pub const GROUPS: u32 = 1;
    /// The app understands what comes after a message (§5.6): reactions,
    /// edits, deleting for everyone, timers; and captions and photos.
    pub const CHANGES: u32 = 2;
    /// The app knows groups without a node (§5.5.7): it takes a group card
    /// that names no mailbox, and passes envelopes on for other members.
    pub const PASS_ON: u32 = 4;
}

/// `MailboxResponse.features` bits a node announces on Register.
pub mod node_features {
    /// `GetChunk` by read token over an inbox ID (§5.5.8).
    pub const TOKEN_CHUNK_READ: u32 = 1;
}

/// Largest group, members included (D9).
pub const MAX_GROUP_MEMBERS: usize = 50;

/// libp2p protocol IDs (§6.1, §6.2).
pub mod protocols {
    pub const KAD: &str = "/mesh/kad/1.0.0";
    pub const IDENTIFY: &str = "/mesh/id/1.0.0";
    pub const MSG: &str = "/mesh/msg/1.0.0";
    pub const CHUNK: &str = "/mesh/chunk/1.0.0";
    pub const MAILBOX: &str = "/mesh/mailbox/1.0.0";
    pub const KEYS: &str = "/mesh/keys/1.0.0";
    pub const ADMIN: &str = "/mesh/admin/1.0.0";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_text_round_trip() {
        let p = Payload {
            message_id: vec![7; 16],
            sent_at_ms: 1_700_000_000_000,
            reply_to: None,
            group: None,
            expire_after_s: 0,
            mentions: None,
            body: Some(payload::Body::Text(Text { body: "hi".into() })),
            padding: vec![],
        };
        let bytes = p.encode_to_vec();
        assert_eq!(Payload::decode(bytes.as_slice()).unwrap(), p);
    }

    #[test]
    fn envelope_round_trip_and_garbage_rejected() {
        let e = Envelope { version: PROTOCOL_VERSION, sealed: vec![1, 2, 3] };
        let bytes = e.encode_to_vec();
        assert_eq!(Envelope::decode(bytes.as_slice()).unwrap(), e);
        assert!(Envelope::decode(&[0xff, 0xff, 0xff][..]).is_err());
    }
}
