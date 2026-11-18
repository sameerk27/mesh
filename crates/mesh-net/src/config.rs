use std::time::Duration;

use libp2p::Multiaddr;

/// Which side of the network this swarm is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A phone or laptop: Kademlia client, relay client, DCUtR, mDNS.
    Client,
    /// A community node: Kademlia server, relay server, AutoNAT server,
    /// mailbox and key-bundle service (§7.1).
    Node,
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
    /// Concurrent request streams per `/mesh/*` protocol per connection.
    pub max_streams: usize,
}

impl ConnLimits {
    /// Phones and laptops: no caps. They talk to a handful of peers, and a
    /// refused connection costs a redial, which on some systems fails while
    /// the reused local port is still in TIME_WAIT.
    pub fn client() -> Self {
        Self { max_incoming: None, max_pending_incoming: None, max_per_peer: None, max_per_ip: None, max_streams: 64 }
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
            max_streams: 64,
        }
    }
}

/// Swarm settings.
#[derive(Debug, Clone)]
pub struct NetConfig {
    pub role: Role,
    /// Addresses to listen on, e.g. `/ip4/0.0.0.0/udp/0/quic-v1`.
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
    /// AutoNAT v2 reachability probes (clients only).
    pub autonat: bool,
    /// Run a circuit relay server (nodes only).
    pub relay_server: bool,
    pub relay_limits: RelayLimits,
    pub request_timeout: Duration,
    pub idle_timeout: Duration,
    pub kad_replication: usize,
    pub kad_max_records: usize,
    pub limits: ConnLimits,
}

impl NetConfig {
    /// Defaults for a phone or laptop listening on all interfaces.
    pub fn client() -> Self {
        Self {
            role: Role::Client,
            listen: vec![
                "/ip4/0.0.0.0/udp/0/quic-v1".parse().expect("valid multiaddr"),
                "/ip4/0.0.0.0/tcp/0".parse().expect("valid multiaddr"),
            ],
            bootstrap: Vec::new(),
            external: Vec::new(),
            advertise_listen_addrs: false,
            mdns: true,
            dcutr: true,
            autonat: true,
            relay_server: false,
            relay_limits: RelayLimits::default(),
            request_timeout: Duration::from_secs(20),
            idle_timeout: Duration::from_secs(60),
            kad_replication: 3,
            kad_max_records: 1024,
            limits: ConnLimits::client(),
        }
    }

    /// Defaults for a community node on `port` (QUIC and TCP).
    pub fn node(port: u16) -> Self {
        Self {
            role: Role::Node,
            listen: vec![
                format!("/ip4/0.0.0.0/udp/{port}/quic-v1").parse().expect("valid multiaddr"),
                format!("/ip4/0.0.0.0/tcp/{port}").parse().expect("valid multiaddr"),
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
