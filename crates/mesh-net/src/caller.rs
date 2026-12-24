//! Who is behind an inbound connection, for limits that would otherwise go
//! by IP address (P7). Tor hides its callers, so all of them share one
//! bucket (docs/TOR_PLAN.md).

use std::collections::HashMap;
use std::net::IpAddr;

use libp2p::Multiaddr;
use libp2p::multiaddr::Protocol;
use libp2p::swarm::ConnectionId;

use crate::config::ConnLimits;
use crate::net::ip_of;

/// What a per-address limit counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Caller {
    Ip(IpAddr),
    /// Anyone who came in through our onion service.
    Tor,
}

impl Caller {
    /// The caller at a connection's remote address, if it can be told.
    pub fn of(addr: &Multiaddr) -> Option<Self> {
        if is_onion(addr) { Some(Self::Tor) } else { ip_of(addr).map(Self::Ip) }
    }
}

/// Whether `addr` starts with a Tor onion service (`/onion3/…`).
pub fn is_onion(addr: &Multiaddr) -> bool {
    matches!(addr.iter().next(), Some(Protocol::Onion3(_)))
}

/// Direct inbound connections, counted per [`Caller`].
#[derive(Debug, Default)]
pub(crate) struct InboundCaps {
    max_per_ip: Option<u32>,
    max_tor: Option<u32>,
    open: HashMap<ConnectionId, Caller>,
    counts: HashMap<Caller, u32>,
}

impl InboundCaps {
    pub(crate) fn new(limits: &ConnLimits) -> Self {
        Self { max_per_ip: limits.max_per_ip, max_tor: limits.max_tor, ..Self::default() }
    }

    /// Count a new connection. False if its caller now has too many, and the
    /// connection should be closed.
    pub(crate) fn opened(&mut self, id: ConnectionId, remote: &Multiaddr) -> bool {
        let Some(caller) = Caller::of(remote) else { return true };
        let max = match caller {
            Caller::Ip(_) => self.max_per_ip,
            Caller::Tor => self.max_tor,
        };
        let Some(max) = max else { return true };
        self.open.insert(id, caller);
        let n = self.counts.entry(caller).or_default();
        *n += 1;
        *n <= max
    }

    /// A connection closed, whether or not it was counted.
    pub(crate) fn closed(&mut self, id: ConnectionId) {
        if let Some(caller) = self.open.remove(&id)
            && let Some(n) = self.counts.get_mut(&caller)
        {
            *n -= 1;
            if *n == 0 {
                self.counts.remove(&caller);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONION: &str = "/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001";

    fn a(s: &str) -> Multiaddr {
        s.parse().unwrap()
    }

    #[test]
    fn callers() {
        assert_eq!(Caller::of(&a(ONION)), Some(Caller::Tor));
        assert_eq!(Caller::of(&a("/ip4/1.2.3.4/tcp/1")), Some(Caller::Ip("1.2.3.4".parse().unwrap())));
        assert_eq!(Caller::of(&a("/dns4/x.example/tcp/1")), None);
        assert!(!is_onion(&a("/ip4/1.2.3.4/tcp/1")));
    }

    /// Tor callers share one cap, apart from every IP address's own.
    #[test]
    fn tor_callers_share_one_bucket() {
        let mut caps = InboundCaps::new(&ConnLimits { max_per_ip: Some(1), max_tor: Some(2), ..ConnLimits::node() });
        let id = ConnectionId::new_unchecked;
        assert!(caps.opened(id(1), &a(ONION)));
        assert!(caps.opened(id(2), &a(ONION)));
        assert!(!caps.opened(id(3), &a(ONION)), "third Tor caller");
        assert!(caps.opened(id(4), &a("/ip4/1.2.3.4/tcp/1")), "an IP address has its own count");
        assert!(!caps.opened(id(5), &a("/ip4/1.2.3.4/tcp/2")));
        caps.closed(id(3));
        caps.closed(id(2));
        assert!(caps.opened(id(6), &a(ONION)), "a closed connection frees its place");
        for i in 1..=6 {
            caps.closed(id(i));
        }
        assert!(caps.open.is_empty() && caps.counts.is_empty());
    }

    #[test]
    fn no_cap_counts_nothing() {
        let mut caps = InboundCaps::new(&ConnLimits::client());
        for i in 0..100 {
            assert!(caps.opened(ConnectionId::new_unchecked(i), &a(ONION)));
        }
        assert!(caps.open.is_empty());
    }
}
