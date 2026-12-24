//! The seam between the pipeline and the network. P3's libp2p implementation
//! runs the delivery algorithm of §6.4 behind this trait; tests use
//! [`crate::fake`].

use std::future::Future;
use std::pin::Pin;

use mesh_proto::MailboxRef;

/// A boxed, sendable future.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Makes the envelope for [`Transport::send_live`]. Called only once there is
/// a connection to send it on: each envelope made and not sent leaves a gap
/// in the ratchet. `None` if there turns out to be nothing to send.
pub type SealFn = Box<dyn FnOnce() -> Option<Vec<u8>> + Send>;

/// Everything the transport needs to reach a contact, taken from their card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub identity_key: [u8; 32],
    pub device_key: [u8; 32],
    /// The contact's LS: finds and opens their locator records (§6.3).
    /// `None` for a group peer (D10): then only an existing connection or a
    /// mailbox reaches them.
    pub locator_secret: Option<[u8; 32]>,
    pub mailboxes: Vec<MailboxRef>,
    /// Onion addresses of the contact's device itself, without `/p2p/`
    /// (docs/TOR_PLAN.md T7).
    pub device_addrs: Vec<String>,
    /// Skip mailboxes: this envelope already sits in an intermittent one and
    /// we keep trying the contact directly (§7.6.6).
    pub direct_only: bool,
}

/// How an envelope left this device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// `/mesh/msg` ACK from the recipient's device over a direct connection.
    Direct,
    /// `/mesh/msg` ACK from the recipient's device over a relay circuit.
    /// Relays cap circuits at 8 MiB (§6.5), so media also goes to the mailbox.
    Relayed,
    /// Deposit ACK from one of the recipient's mailboxes.
    Mailbox,
    /// Deposit ACK, but only from a helper phone that may be unplugged
    /// before the recipient fetches it (§7.6.6): keep trying directly.
    IntermittentMailbox,
}

/// Why a send didn't complete.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    /// Nothing reachable right now; the outbox retries with backoff.
    #[error("unreachable: {0}")]
    Unreachable(String),
    /// Refused for good (e.g. every mailbox deleted our inbox); the message fails.
    #[error("rejected: {0}")]
    Rejected(String),
}

/// Sends one sealed envelope to one contact.
pub trait Transport: Send + Sync + 'static {
    /// Try every path once (§6.4 steps 1–3). Return `Ok` only on an ACK.
    fn send(&self, route: Route, envelope: Vec<u8>) -> BoxFuture<Result<Delivery, TransportError>>;

    /// Send something that is only worth anything now (typing) if we are
    /// connected to the contact's phone already: no dialling, no mailbox and
    /// no second try. Returns whether they took it.
    fn send_live(&self, _: Route, _: SealFn) -> BoxFuture<bool> {
        Box::pin(async { false })
    }
}

/// A transport with no network: everything stays queued. For commands that
/// only touch local state (creating an identity, printing a card).
#[derive(Debug, Default, Clone, Copy)]
pub struct Offline;

impl Transport for Offline {
    fn send(&self, _: Route, _: Vec<u8>) -> BoxFuture<Result<Delivery, TransportError>> {
        Box::pin(async { Err(TransportError::Unreachable("offline".into())) })
    }
}
