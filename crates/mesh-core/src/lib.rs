//! Mesh core: the send/receive pipeline over an encrypted store, the outbox
//! state machine, and the event bus the FFI layer forwards to Kotlin.
//!
//! See docs/PROTOCOL.md §5.3–5.4 (payloads, envelopes), §6.4 (delivery and
//! retry), §9 (storage) and §10.1 (API). The network is behind [`Transport`];
//! P3 plugs in libp2p, tests use [`fake::FakeNet`].

mod core;
mod error;
mod event;
pub mod fake;
pub mod net;
mod outbox;
mod transport;

pub use crate::core::{Config, Inbound, MeshCore, create_identity};
pub use error::{CoreError, Result};
pub use event::{Event, MessageBody, MessageView};
pub use mesh_store::{ContactId, ContactRow, ContactState, DeliveryStatus, MessageId, Store};
pub use outbox::backoff;
pub use transport::{BoxFuture, Delivery, Route, Transport, TransportError};
