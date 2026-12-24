//! Who may call our onion service. A phone lets only its contacts in
//! (docs/TOR_PLAN.md T7): its address is in codes and cards, and those get
//! passed on and photographed.

use std::collections::HashSet;
use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context, Poll};

use libp2p::core::Endpoint;
use libp2p::core::transport::PortUse;
use libp2p::swarm::{
    ConnectionDenied, ConnectionId, FromSwarm, ListenFailure, NetworkBehaviour, THandler, THandlerInEvent, THandlerOutEvent, ToSwarm,
    dummy,
};
use libp2p::{Multiaddr, PeerId};

use crate::caller::is_onion;

/// Decides which peers may call our onion service. Asked for every call, so
/// the answer may change while the swarm runs. It holds up the swarm: keep
/// it short.
#[derive(Clone)]
pub struct OnionGate(Arc<dyn Fn(&PeerId) -> bool + Send + Sync>);

impl OnionGate {
    pub fn new(allows: impl Fn(&PeerId) -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(allows))
    }
}

impl std::fmt::Debug for OnionGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OnionGate")
    }
}

/// Holds an [`OnionGate`] in the swarm. The handshake has proven who calls;
/// anyone the gate refuses is cut off there, before any protocol of ours
/// starts, so they can't ask or send us anything.
///
/// It also caps the callers still in the handshake. They count towards
/// `ConnLimits::max_pending_incoming` too, and are slower and cheaper to
/// stall than direct ones, so without a cap of their own they could take
/// every place there and keep direct callers out.
pub struct Doorkeeper {
    gate: Option<OnionGate>,
    max_pending: Option<u32>,
    /// Callers through Tor still in the handshake. Empty without a cap.
    pending: HashSet<ConnectionId>,
}

impl Doorkeeper {
    pub(crate) fn new(gate: Option<OnionGate>, max_pending: Option<u32>) -> Self {
        Self { gate, max_pending, pending: HashSet::new() }
    }
}

impl NetworkBehaviour for Doorkeeper {
    type ConnectionHandler = dummy::ConnectionHandler;
    type ToSwarm = Infallible;

    fn handle_pending_inbound_connection(
        &mut self,
        id: ConnectionId,
        _: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<(), ConnectionDenied> {
        let Some(max) = self.max_pending.filter(|_| is_onion(remote)) else { return Ok(()) };
        if self.pending.len() >= max as usize {
            return Err(ConnectionDenied::new("too many unfinished calls through Tor"));
        }
        self.pending.insert(id);
        Ok(())
    }

    fn handle_established_inbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        _: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.pending.remove(&id);
        // A caller's remote address is our own onion address (tor.rs).
        if is_onion(remote) && self.gate.as_ref().is_some_and(|gate| !(gate.0)(&peer)) {
            tracing::info!("refused a stranger who called through Tor");
            return Err(ConnectionDenied::new("not allowed to call through Tor"));
        }
        Ok(dummy::ConnectionHandler)
    }

    fn handle_established_outbound_connection(
        &mut self,
        _: ConnectionId,
        _: PeerId,
        _: &Multiaddr,
        _: Endpoint,
        _: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        Ok(dummy::ConnectionHandler)
    }

    fn on_swarm_event(&mut self, event: FromSwarm<'_>) {
        // The handshake failed or timed out, or another behaviour refused it.
        if let FromSwarm::ListenFailure(ListenFailure { connection_id, .. }) = event {
            self.pending.remove(&connection_id);
        }
    }

    fn on_connection_handler_event(&mut self, _: PeerId, _: ConnectionId, event: THandlerOutEvent<Self>) {
        match event {}
    }

    fn poll(&mut self, _: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use libp2p::swarm::ListenError;

    use super::*;

    const ONION: &str = "/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001";

    #[test]
    fn only_allowed_peers_call_through_tor() {
        let onion: Multiaddr = ONION.parse().unwrap();
        let ip: Multiaddr = "/ip4/192.168.1.7/tcp/4001".parse().unwrap();
        let (friend, stranger) = (PeerId::random(), PeerId::random());
        let id = ConnectionId::new_unchecked(1);
        let mut call = {
            let mut door = Doorkeeper::new(Some(OnionGate::new(move |p| *p == friend)), None);
            move |peer, addr: &Multiaddr| door.handle_established_inbound_connection(id, peer, addr, addr).is_ok()
        };
        assert!(call(friend, &onion));
        assert!(!call(stranger, &onion));
        assert!(call(stranger, &ip), "only Tor is gated");

        let mut open = Doorkeeper::new(None, None);
        assert!(open.handle_established_inbound_connection(id, stranger, &onion, &onion).is_ok(), "a node serves anyone");
    }

    /// Callers who stall in the handshake through Tor fill their own places,
    /// never those of direct callers.
    #[test]
    fn unfinished_tor_calls_have_their_own_cap() {
        let onion: Multiaddr = ONION.parse().unwrap();
        let ip: Multiaddr = "/ip4/192.168.1.7/tcp/4001".parse().unwrap();
        let id = ConnectionId::new_unchecked;
        let mut door = Doorkeeper::new(None, Some(2));
        let rings = |door: &mut Doorkeeper, n, addr: &Multiaddr| {
            door.handle_pending_inbound_connection(id(n), addr, addr).is_ok()
        };
        assert!(rings(&mut door, 1, &onion));
        assert!(rings(&mut door, 2, &onion));
        assert!(!rings(&mut door, 3, &onion), "both places are taken");
        assert!(rings(&mut door, 4, &ip), "a direct caller isn't held up");

        assert!(door.handle_established_inbound_connection(id(1), PeerId::random(), &onion, &onion).is_ok());
        assert!(rings(&mut door, 5, &onion), "a finished handshake frees its place");
        assert!(!rings(&mut door, 6, &onion));

        door.on_swarm_event(FromSwarm::ListenFailure(ListenFailure {
            local_addr: &onion,
            send_back_addr: &onion,
            error: &ListenError::Aborted,
            connection_id: id(2),
            peer_id: None,
        }));
        assert!(rings(&mut door, 7, &onion), "a failed one does too");

        let mut open = Doorkeeper::new(None, None);
        assert!((0..100).all(|n| rings(&mut open, n, &onion)), "no cap on phones");
        assert!(open.pending.is_empty());
    }
}
