//! Who may call our onion service. A phone lets only its contacts in
//! (docs/TOR_PLAN.md T7): its address is in codes and cards, and those get
//! passed on and photographed.

use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context, Poll};

use libp2p::core::Endpoint;
use libp2p::core::transport::PortUse;
use libp2p::swarm::{
    ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent, THandlerOutEvent, ToSwarm,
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
pub struct Doorkeeper(pub(crate) Option<OnionGate>);

impl NetworkBehaviour for Doorkeeper {
    type ConnectionHandler = dummy::ConnectionHandler;
    type ToSwarm = Infallible;

    fn handle_established_inbound_connection(
        &mut self,
        _: ConnectionId,
        peer: PeerId,
        _: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        // A caller's remote address is our own onion address (tor.rs).
        if is_onion(remote) && self.0.as_ref().is_some_and(|gate| !(gate.0)(&peer)) {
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

    fn on_swarm_event(&mut self, _: FromSwarm<'_>) {}

    fn on_connection_handler_event(&mut self, _: PeerId, _: ConnectionId, event: THandlerOutEvent<Self>) {
        match event {}
    }

    fn poll(&mut self, _: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_allowed_peers_call_through_tor() {
        let onion: Multiaddr =
            "/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001".parse().unwrap();
        let ip: Multiaddr = "/ip4/192.168.1.7/tcp/4001".parse().unwrap();
        let (friend, stranger) = (PeerId::random(), PeerId::random());
        let id = ConnectionId::new_unchecked(1);
        let mut call = {
            let mut door = Doorkeeper(Some(OnionGate::new(move |p| *p == friend)));
            move |peer, addr: &Multiaddr| door.handle_established_inbound_connection(id, peer, addr, addr).is_ok()
        };
        assert!(call(friend, &onion));
        assert!(!call(stranger, &onion));
        assert!(call(stranger, &ip), "only Tor is gated");

        let mut open = Doorkeeper(None);
        assert!(open.handle_established_inbound_connection(id, stranger, &onion, &onion).is_ok(), "a node serves anyone");
    }
}
