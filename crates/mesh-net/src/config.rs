use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use libp2p::{Multiaddr, PeerId};

use crate::letterbox::Letterbox;
use crate::onion_gate::OnionGate;

/// Which side of the network this swarm is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A phone or laptop: Kademlia client, relay client, DCUtR, mDNS.
    Client,
    /// A community node: Kademlia server, relay server, AutoNAT server,
    /// mailbox and key-bundle service (§7.1).
    Node,
}

/// Whether others can dial this swarm (§7.6.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reachability {
    /// Not known yet: no confirmed address, still probing.
    #[default]
    Unknown,
    /// A confirmed external address: public IPv6 or a mapped port.
    Public,
    /// Nobody can dial us directly; serve through a relay circuit only.
    Unreachable,
}

/// Who may hold a relay reservation on this node (§7.6.4). Shared with the
/// swarm, so the node can change it while running. A phone node only relays
/// while it is publicly reachable.
#[derive(Debug, Clone, Default)]
pub struct RelayGate {
    inner: Arc<GateInner>,
}

#[derive(Debug, Default)]
struct GateInner {
    /// Off until the swarm reports `Reachability::Public`.
    open: AtomicBool,
    /// `None`: anyone (`open` scope). `Some`: these peers only (`friends`).
    allow: RwLock<Option<HashSet<PeerId>>>,
}

impl RelayGate {
    /// A gate for a `friends`-scoped node: closed, empty allowlist.
    pub fn friends() -> Self {
        let g = Self::default();
        g.set_allowlist(Some(HashSet::new()));
        g
    }

    /// Replace the allowlist; `None` lets anyone reserve.
    pub fn set_allowlist(&self, allow: Option<HashSet<PeerId>>) {
        *self.inner.allow.write().expect("relay gate lock") = allow;
    }

    pub(crate) fn set_open(&self, open: bool) {
        self.inner.open.store(open, Ordering::Relaxed);
    }

    pub fn is_open(&self) -> bool {
        self.inner.open.load(Ordering::Relaxed)
    }

    /// Whether `peer` may reserve a relay slot now.
    pub fn allows(&self, peer: &PeerId) -> bool {
        self.is_open() && self.inner.allow.read().expect("relay gate lock").as_ref().is_none_or(|a| a.contains(peer))
    }
}

impl libp2p::relay::RateLimiter for RelayGate {
    fn try_next(&mut self, peer: PeerId, _addr: &Multiaddr, _now: Instant) -> bool {
        self.allows(&peer)
    }
}

/// Circuit relay limits (§6.5).
#[derive(Debug, Clone)]
pub struct RelayLimits {
    pub max_circuit_duration: Duration,
    pub max_circuit_bytes: u64,
    pub max_reservations: usize,
    pub max_circuits: usize,
}

impl Default for RelayLimits {
    fn default() -> Self {
        Self {
            max_circuit_duration: Duration::from_secs(10 * 60),
            max_circuit_bytes: 8 * 1024 * 1024,
            max_reservations: 1024,
            max_circuits: 256,
        }
    }
}

/// Connection caps against resource exhaustion (P7). `None` means no limit.
#[derive(Debug, Clone)]
pub struct ConnLimits {
    /// Established inbound connections, all peers together.
    pub max_incoming: Option<u32>,
    /// Inbound connections still in the handshake.
    pub max_pending_incoming: Option<u32>,
    /// Established connections to or from one peer.
    pub max_per_peer: Option<u32>,
    /// Direct (non-relayed) inbound connections from one IP address. Nodes
    /// only: a PeerId costs nothing to mint, an address does. Kept loose,
    /// since carrier-grade NAT shares addresses.
    pub max_per_ip: Option<u32>,
    /// Inbound connections through our onion service, all callers together:
    /// Tor hides who they are, so there is no per-caller count.
    pub max_tor: Option<u32>,
    /// Callers through our onion service still in the handshake. They count
    /// towards `max_pending_incoming` as well.
    pub max_pending_tor: Option<u32>,
    /// Concurrent request streams per `/mesh/*` protocol per connection.
    pub max_streams: usize,
}

impl ConnLimits {
    /// Phones and laptops: no caps. They talk to a handful of peers, and a
    /// refused connection costs a redial, which on some systems fails while
    /// the reused local port is still in TIME_WAIT.
    pub fn client() -> Self {
        Self {
            max_incoming: None,
            max_pending_incoming: None,
            max_per_peer: None,
            max_per_ip: None,
            max_tor: None,
            max_pending_tor: None,
            max_streams: 64,
        }
    }

    /// Community nodes.
    pub fn node() -> Self {
        Self {
            max_incoming: Some(8192),
            max_pending_incoming: Some(512),
            // A client dials once per concurrent request until one connection
            // is up, so a burst at startup can briefly hold several.
            max_per_peer: Some(32),
            // Carrier-grade NAT puts many phones behind one address.
            max_per_ip: Some(512),
            // Far below max_incoming, so connections held open through Tor
            // can't crowd out direct ones.
            max_tor: Some(256),
            // A quarter of max_pending_incoming: the rest stays free for
            // direct callers however many stall through Tor.
            max_pending_tor: Some(128),
            max_streams: 64,
        }
    }
}

/// The usual [`TorConfig::onion_name`].
pub const ONION_NAME: &str = "mesh";

/// The Tor transport (docs/TOR_PLAN.md). Needs mesh-net's `tor` feature
/// ([`crate::TOR_SUPPORTED`]); without it, [`crate::spawn`] refuses a
/// config that sets one.
#[derive(Debug, Clone)]
pub struct TorConfig {
    /// Arti's state (its keys, the onion service's among them) and cache.
    pub dir: PathBuf,
    /// Host an onion service on this port. `None`: only dial onion addresses.
    /// Its address is in [`crate::Addresses::onion`], and nowhere else.
    pub onion_port: Option<u16>,
    /// The onion service's name in `dir` ([`ONION_NAME`] unless it changed).
    /// Its key is kept under this name: the same name keeps its address, a
    /// new one gets a new address. Lowercase letters, digits, `-` and `_`.
    pub onion_name: String,
    /// Connect to the Tor network at the first onion dial instead of at
    /// once, and pause after five minutes without a connection through it.
    /// For phones, which seldom need Tor. No effect with an onion service,
    /// which needs Tor all the time.
    pub on_demand: bool,
}

/// Swarm settings.
#[derive(Debug, Clone)]
pub struct NetConfig {
    pub role: Role,
    /// Addresses to listen on, e.g. `/ip4/0.0.0.0/udp/0/quic-v1`. IPv6
    /// addresses are best effort: a host without IPv6 just skips them.
    pub listen: Vec<Multiaddr>,
    /// Community nodes to bootstrap from; each must end in `/p2p/<PeerId>`.
    pub bootstrap: Vec<Multiaddr>,
    /// Addresses a node announces as reachable (its public IP).
    pub external: Vec<Multiaddr>,
    /// Announce concrete listen addresses as external. Nodes need at least
    /// one external address or the relay server stays disabled.
    pub advertise_listen_addrs: bool,
    /// LAN discovery (clients only).
    pub mdns: bool,
    /// Hole punching over relayed connections (clients only).
    pub dcutr: bool,
    /// AutoNAT v2 reachability probes (clients and phone nodes).
    pub autonat: bool,
    /// Map our port on the home router with UPnP-IGD (phone nodes, §7.6.3).
    pub upnp: bool,
    /// Kademlia follows [`Reachability`]: server mode only while public
    /// (phone nodes). Otherwise nodes are servers and clients are clients.
    pub dynamic_kad: bool,
    /// Run a circuit relay server (nodes only).
    pub relay_server: bool,
    /// Gate on relay reservations (phone nodes). `None`: always open to anyone.
    pub relay_gate: Option<RelayGate>,
    /// Report `Unreachable` if nothing is confirmed this long after start.
    pub reachability_grace: Duration,
    pub relay_limits: RelayLimits,
    pub request_timeout: Duration,
    pub idle_timeout: Duration,
    pub kad_replication: usize,
    pub kad_max_records: usize,
    pub limits: ConnLimits,
    /// Dial `/onion3` addresses through Tor, and host an onion service if
    /// it says so. Tor failing to start is logged, never fatal: the swarm
    /// runs on its direct addresses.
    pub tor: Option<TorConfig>,
    /// Who may call our onion service. `None`: whoever has its address, as
    /// for a node that keeps other people's mail.
    pub onion_gate: Option<OnionGate>,
    /// Takes contact requests from strangers at our onion service (§6.7).
    /// `None`: it has no letterbox, as a node's hasn't.
    pub letterbox: Option<Letterbox>,
}

impl NetConfig {
    /// Defaults for a phone or laptop listening on all interfaces.
    pub fn client() -> Self {
        Self {
            role: Role::Client,
            // Dual-stack (P12-b): mobile networks increasingly hand out IPv6, and
            // a public IPv6 address is how a phone node becomes reachable
            // (§7.6.3). IPv6 is best-effort: a device without it listens on IPv4.
            listen: vec![
                "/ip4/0.0.0.0/udp/0/quic-v1".parse().expect("valid multiaddr"),
                "/ip4/0.0.0.0/tcp/0".parse().expect("valid multiaddr"),
                "/ip6/::/udp/0/quic-v1".parse().expect("valid multiaddr"),
                "/ip6/::/tcp/0".parse().expect("valid multiaddr"),
            ],
            bootstrap: Vec::new(),
            external: Vec::new(),
            advertise_listen_addrs: false,
            mdns: true,
            dcutr: true,
            autonat: true,
            upnp: false,
            dynamic_kad: false,
            relay_server: false,
            relay_gate: None,
            reachability_grace: Duration::from_secs(90),
            relay_limits: RelayLimits::default(),
            request_timeout: Duration::from_secs(20),
            idle_timeout: Duration::from_secs(60),
            kad_replication: 3,
            kad_max_records: 1024,
            limits: ConnLimits::client(),
            tor: None,
            onion_gate: None,
            letterbox: None,
        }
    }

    /// Defaults for a community node on `port` (QUIC and TCP).
    pub fn node(port: u16) -> Self {
        Self {
            role: Role::Node,
            // Same port on IPv4 and IPv6; libp2p sets IPV6_V6ONLY, so they don't clash.
            listen: vec![
                format!("/ip4/0.0.0.0/udp/{port}/quic-v1").parse().expect("valid multiaddr"),
                format!("/ip4/0.0.0.0/tcp/{port}").parse().expect("valid multiaddr"),
                format!("/ip6/::/udp/{port}/quic-v1").parse().expect("valid multiaddr"),
                format!("/ip6/::/tcp/{port}").parse().expect("valid multiaddr"),
            ],
            mdns: false,
            dcutr: false,
            autonat: false,
            relay_server: true,
            kad_max_records: 200_000,
            limits: ConnLimits::node(),
            ..Self::client()
        }
    }
}

impl NetConfig {
    /// A node inside the Android app (§7.6): a node on `port` that probes its
    /// own reachability, maps its port with UPnP, and only serves the DHT and
    /// relays while public. The relay is `friends`-scoped until told otherwise.
    pub fn phone_node(port: u16) -> Self {
        Self {
            autonat: true,
            upnp: true,
            dynamic_kad: true,
            relay_gate: Some(RelayGate::friends()),
            ..Self::node(port)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_gate_needs_open_and_allowlisted() {
        let a = libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let b = libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let g = RelayGate::friends();
        assert!(!g.allows(&a), "closed until public");
        g.set_open(true);
        assert!(!g.allows(&a), "empty allowlist");
        g.set_allowlist(Some([a].into()));
        assert!(g.allows(&a) && !g.allows(&b));
        g.set_allowlist(None);
        assert!(g.allows(&b), "open scope");
        g.set_open(false);
        assert!(!g.allows(&a));
    }
}
