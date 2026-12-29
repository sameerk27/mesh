//! The seam between the pipeline and the network. P3's libp2p implementation
//! runs the delivery algorithm of §6.4 behind this trait; tests use
//! [`crate::fake`].

use std::future::Future;
use std::pin::Pin;

use mesh_net::Pass;
use mesh_proto::{MailboxRef, MsgAck};

use crate::{Inbound, Result as CoreResult};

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
    /// The envelope is our contact request, and this lets it into the
    /// letterbox at their onion address (§6.7).
    pub pass: Option<Pass>,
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
    /// The recipient's device got it and can't read it, now or later (§6.4):
    /// it was sealed for a session their restored phone doesn't have. The
    /// same envelope again is no use.
    Unreadable,
}

/// `MsgAck.error` for [`Delivery::Unreadable`]. It comes with `ok`, so that a
/// sender who doesn't know it goes on with what is queued behind.
pub(crate) const UNREADABLE: &str = "unreadable";

/// Our answer to an envelope that came straight to us.
pub(crate) fn ack(received: &CoreResult<Inbound>) -> MsgAck {
    match received {
        Ok(Inbound::Accepted | Inbound::Duplicate | Inbound::Dropped | Inbound::Held) => MsgAck { ok: true, error: String::new() },
        // This phone's fault (disk, database): the envelope is fine, so they
        // had better try again.
        Err(e) if e.is_local() => MsgAck { ok: false, error: "try again later".into() },
        // Unreadable now means unreadable forever. Refusing it would hold up
        // everything they write after it, for weeks.
        Err(_) => MsgAck { ok: true, error: UNREADABLE.into() },
    }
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
    /// Their phone doesn't take [`Route::pass`], or no longer (§6.7).
    #[error("the invite pass was refused")]
    PassRefused,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CoreError;

    #[test]
    fn only_a_fault_of_this_phone_asks_for_another_try() {
        let answer = |r: CoreResult<Inbound>| {
            let a = ack(&r);
            (a.ok, a.error == UNREADABLE)
        };
        assert_eq!(answer(Ok(Inbound::Accepted)), (true, false));
        assert_eq!(answer(Ok(Inbound::Dropped)), (true, false), "nobody learns that they are blocked");
        assert_eq!(answer(Err(CoreError::Rejected("x"))), (true, true));
        assert_eq!(answer(Err(mesh_crypto::CryptoError::Decrypt.into())), (true, true));
        assert_eq!(answer(Err(CoreError::NoIdentity)), (false, false));
    }
}
