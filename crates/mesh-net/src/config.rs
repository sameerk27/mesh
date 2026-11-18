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
            ..Self::client()
        }
    }
}
