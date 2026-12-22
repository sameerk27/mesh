//! Keeps our onion address and our other addresses apart
//! (docs/TOR_PLAN.md): someone who has one must not learn the other from us.

use std::collections::{HashMap, HashSet};
use std::task::{Context, Poll};

use libp2p::core::transport::PortUse;
use libp2p::core::{ConnectedPoint, Endpoint};
use libp2p::swarm::behaviour::toggle::Toggle;
use libp2p::swarm::behaviour::{ConnectionClosed, ConnectionEstablished};
use libp2p::swarm::{
    ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, NotifyHandler, THandler, THandlerInEvent,
    THandlerOutEvent, ToSwarm,
};
use libp2p::{Multiaddr, PeerId};

use crate::caller::is_onion;

/// Identify, which must not run on a connection through Tor, nor offer an
/// onion address as our external one.
///
/// Identify sends every peer all our listen and external addresses. Through
/// Tor that would tell the caller the IP address Tor is there to hide, so on
/// those connections neither side offers the protocol.
///
/// A peer that dialled our onion service would report that address back as
/// the one it sees us at. AutoNAT would then ask servers to dial it, and
/// DCUtR would send it to peers.
pub struct Unadvertised<B: NetworkBehaviour> {
    on: Toggle<B>,
    /// Switched off: where a connection through Tor gets its handler.
    off: Toggle<B>,
    /// The connections `on` knows about.
    direct: HashMap<PeerId, HashSet<ConnectionId>>,
}

impl<B: NetworkBehaviour> Unadvertised<B> {
    pub(crate) fn new(behaviour: B) -> Self {
        Self { on: Some(behaviour).into(), off: None.into(), direct: HashMap::new() }
    }

    fn for_addr(&mut self, remote: &Multiaddr) -> &mut Toggle<B> {
        if is_onion(remote) { &mut self.off } else { &mut self.on }
    }
}

/// Whether a connection goes through Tor. A caller's remote address is our
/// own onion address (tor.rs).
fn through_tor(endpoint: &ConnectedPoint) -> bool {
    is_onion(endpoint.get_remote_address())
}

impl<B: NetworkBehaviour> NetworkBehaviour for Unadvertised<B> {
    type ConnectionHandler = <Toggle<B> as NetworkBehaviour>::ConnectionHandler;
    type ToSwarm = B::ToSwarm;

    fn handle_pending_inbound_connection(
        &mut self,
        id: ConnectionId,
        local: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<(), ConnectionDenied> {
        self.on.handle_pending_inbound_connection(id, local, remote)
    }

    fn handle_established_inbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        local: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.for_addr(remote).handle_established_inbound_connection(id, peer, local, remote)
    }

    fn handle_pending_outbound_connection(
        &mut self,
        id: ConnectionId,
        peer: Option<PeerId>,
        addrs: &[Multiaddr],
        role: Endpoint,
    ) -> Result<Vec<Multiaddr>, ConnectionDenied> {
        self.on.handle_pending_outbound_connection(id, peer, addrs, role)
    }

    fn handle_established_outbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        addr: &Multiaddr,
        role: Endpoint,
        port_use: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.for_addr(addr).handle_established_outbound_connection(id, peer, addr, role, port_use)
    }

    /// Hides connections through Tor from identify: it would send address
    /// updates to their handlers, which are switched off.
    fn on_swarm_event(&mut self, event: FromSwarm<'_>) {
        let event = match event {
            FromSwarm::ConnectionEstablished(c) => {
                if through_tor(c.endpoint) {
                    return;
                }
                let known = self.direct.entry(c.peer_id).or_default();
                let other_established = known.len();
                known.insert(c.connection_id);
                FromSwarm::ConnectionEstablished(ConnectionEstablished { other_established, ..c })
            }
            FromSwarm::ConnectionClosed(c) => {
                if through_tor(c.endpoint) {
                    return;
                }
                let mut remaining_established = 0;
                if let Some(known) = self.direct.get_mut(&c.peer_id) {
                    known.remove(&c.connection_id);
                    remaining_established = known.len();
                    if known.is_empty() {
                        self.direct.remove(&c.peer_id);
                    }
                }
                FromSwarm::ConnectionClosed(ConnectionClosed { remaining_established, ..c })
            }
            other => other,
        };
        self.on.on_swarm_event(event);
    }

    fn on_connection_handler_event(&mut self, peer: PeerId, id: ConnectionId, event: THandlerOutEvent<Self>) {
        self.on.on_connection_handler_event(peer, id, event);
    }

    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        loop {
            match self.on.poll(cx) {
                Poll::Ready(ToSwarm::NewExternalAddrCandidate(a)) if is_onion(&a) => {}
                // The swarm could pick a connection through Tor for this.
                Poll::Ready(ToSwarm::NotifyHandler { peer_id, handler: NotifyHandler::Any, event }) => {
                    if let Some(&id) = self.direct.get(&peer_id).and_then(|known| known.iter().next()) {
                        return Poll::Ready(ToSwarm::NotifyHandler { peer_id, handler: NotifyHandler::One(id), event });
                    }
                }
                other => return other,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use libp2p::swarm::dummy;

    use super::*;

    const ONION: &str = "/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001";

    /// Offers each address as an external candidate, last one first, and
    /// remembers the connections it is told about.
    #[derive(Default)]
    struct Fake {
        candidates: Vec<Multiaddr>,
        /// Connections it made a handler for.
        handlers: Vec<ConnectionId>,
        /// `other_established` of each opened one, `remaining_established`
        /// of each closed one.
        opened: Vec<usize>,
        closed: Vec<usize>,
    }

    impl NetworkBehaviour for Fake {
        type ConnectionHandler = dummy::ConnectionHandler;
        type ToSwarm = std::convert::Infallible;

        fn handle_established_inbound_connection(
            &mut self,
            id: ConnectionId,
            _: PeerId,
            _: &Multiaddr,
            _: &Multiaddr,
        ) -> Result<THandler<Self>, ConnectionDenied> {
            self.handlers.push(id);
            Ok(dummy::ConnectionHandler)
        }

        fn handle_established_outbound_connection(
            &mut self,
            id: ConnectionId,
            _: PeerId,
            _: &Multiaddr,
            _: Endpoint,
            _: PortUse,
        ) -> Result<THandler<Self>, ConnectionDenied> {
            self.handlers.push(id);
            Ok(dummy::ConnectionHandler)
        }

        fn on_swarm_event(&mut self, event: FromSwarm<'_>) {
            match event {
                FromSwarm::ConnectionEstablished(c) => self.opened.push(c.other_established),
                FromSwarm::ConnectionClosed(c) => self.closed.push(c.remaining_established),
                _ => {}
            }
        }

        fn on_connection_handler_event(&mut self, _: PeerId, _: ConnectionId, _: THandlerOutEvent<Self>) {}

        fn poll(&mut self, _: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
            self.candidates.pop().map_or(Poll::Pending, |a| Poll::Ready(ToSwarm::NewExternalAddrCandidate(a)))
        }
    }

    #[test]
    fn onion_addresses_are_not_offered() {
        let onion: Multiaddr = ONION.parse().unwrap();
        let ip: Multiaddr = "/ip4/8.8.8.8/tcp/4001".parse().unwrap();
        let mut b = Unadvertised::new(Fake { candidates: vec![onion.clone(), ip.clone(), onion], ..Fake::default() });
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(matches!(b.poll(&mut cx), Poll::Ready(ToSwarm::NewExternalAddrCandidate(a)) if a == ip));
        assert!(b.poll(&mut cx).is_pending());
    }

    /// A caller through Tor gets no identify, so none of our IP addresses,
    /// and identify doesn't count that connection either.
    #[test]
    fn connections_through_tor_are_left_alone() {
        let onion: Multiaddr = ONION.parse().unwrap();
        let ip: Multiaddr = "/ip4/8.8.8.8/tcp/4001".parse().unwrap();
        let peer = PeerId::random();
        let at = |remote: &Multiaddr| ConnectedPoint::Listener { local_addr: remote.clone(), send_back_addr: remote.clone() };
        let (tor, direct) = (ConnectionId::new_unchecked(1), ConnectionId::new_unchecked(2));
        let mut b = Unadvertised::new(Fake::default());

        for (id, addr) in [(tor, &onion), (direct, &ip)] {
            b.handle_established_inbound_connection(id, peer, addr, addr).unwrap();
            b.on_swarm_event(FromSwarm::ConnectionEstablished(ConnectionEstablished {
                peer_id: peer,
                connection_id: id,
                endpoint: &at(addr),
                failed_addresses: &[],
                other_established: usize::from(id == direct),
            }));
        }
        b.handle_established_outbound_connection(tor, peer, &onion, Endpoint::Dialer, PortUse::Reuse).unwrap();
        // The connection through Tor outlives the direct one.
        for (id, addr) in [(direct, &ip), (tor, &onion)] {
            b.on_swarm_event(FromSwarm::ConnectionClosed(ConnectionClosed {
                peer_id: peer,
                connection_id: id,
                endpoint: &at(addr),
                cause: None,
                remaining_established: usize::from(id == direct),
            }));
        }
        let seen = b.on.as_ref().unwrap();
        assert_eq!(seen.handlers, [direct]);
        assert_eq!((seen.opened.as_slice(), seen.closed.as_slice()), (&[0][..], &[0][..]), "one connection, then none");
        assert!(b.direct.is_empty());
    }
}
