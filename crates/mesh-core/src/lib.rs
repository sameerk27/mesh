//! Mesh core: the send/receive pipeline over an encrypted store, the outbox
//! state machine, and the event bus the FFI layer forwards to Kotlin.
//!
//! See docs/PROTOCOL.md §5.3–5.4 (payloads, envelopes), §6.4 (delivery and
//! retry), §9 (storage) and §10.1 (API). The network is behind [`Transport`]:
//! [`NetTransport`] runs §6.4 over libp2p (mesh-net) and [`Agent`] wires the
//! whole client together; tests can use [`fake::FakeNet`] instead. Group
//! chats (§5.5) live in `groups`.

mod agent;
mod backup;
mod changes;
mod core;
mod error;
mod event;
pub mod fake;
mod groups;
mod media;
mod mentions;
mod outbox;
mod pass_on;
mod transfer;
mod transport;
mod wire;

pub use crate::agent::{Agent, AgentConfig, Path};
pub use crate::backup::restore_backup;
pub use crate::changes::{CHANGE_WINDOW_MS, MAX_PHOTO, MAX_TIMER_S};
pub use crate::core::{AllowEntry, Config, Inbound, MailboxAccount, MeshCore, OfferedNode};
pub use error::{CoreError, Result};
pub use event::{Event, MediaStatus, MessageBody, MessageView, ReactionView};
pub use groups::{GroupMemberView, GroupView, Reach};
pub use media::{MAX_MEDIA_BYTES, MAX_THUMBNAIL, MediaMeta, clean_file_name};
pub use mentions::{MentionView, NewMention};
pub use mesh_proto::GroupRole;
pub use mesh_store::{
    ContactId, ContactRow, ContactState, DeliveryStatus, GroupId, GroupRef, GroupState, InviteState, MessageId, NodeKind, NodeRow,
    Store, TransferState,
};
pub use outbox::backoff;
pub use transport::{BoxFuture, Delivery, Offline, Route, SealFn, Transport, TransportError};
pub use wire::NetTransport;
