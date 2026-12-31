//! The combined libp2p behaviour (§6.1) shared by phones/laptops and
//! community nodes. Roles differ only in which parts are switched on.

// The derive matches on sub-behaviour events, some of which are `Infallible`.
#![allow(unreachable_code)]

use std::num::NonZeroUsize;
use std::time::Duration;

use libp2p::swarm::NetworkBehaviour;
use libp2p::swarm::behaviour::toggle::Toggle;
use libp2p::{
    StreamProtocol, autonat, connection_limits, dcutr, identify, identity, kad, mdns, ping, relay, request_response, upnp,
};
use mesh_crypto::LOCATOR_TTL_SECS;
use mesh_proto::{
    AdminRequest, AdminResponse, ChunkRequest, ChunkResponse, Envelope, KeysRequest, KeysResponse, MailboxRequest, MailboxResponse, MsgAck,
    protocols,
};

use crate::codec::ProtoCodec;
use crate::config::{NetConfig, Role};
use crate::onion_gate::Doorkeeper;
use crate::unadvertised::Unadvertised;

pub type MsgBehaviour = request_response::Behaviour<ProtoCodec<Envelope, MsgAck>>;
pub type ChunkBehaviour = request_response::Behaviour<ProtoCodec<ChunkRequest, ChunkResponse>>;
pub type MailboxBehaviour = request_response::Behaviour<ProtoCodec<MailboxRequest, MailboxResponse>>;
pub type KeysBehaviour = request_response::Behaviour<ProtoCodec<KeysRequest, KeysResponse>>;
pub type AdminBehaviour = request_response::Behaviour<ProtoCodec<AdminRequest, AdminResponse>>;

#[derive(NetworkBehaviour)]
pub struct Behaviour {
    // First, so it can deny a connection before any other behaviour sets one up.
    pub limits: connection_limits::Behaviour,
    // Next, for the same reason.
    pub onion_gate: Doorkeeper,
    pub relay_client: relay::client::Behaviour,
    pub relay: Toggle<relay::Behaviour>,
    pub autonat_client: Toggle<autonat::v2::client::Behaviour>,
    pub autonat_server: Toggle<autonat::v2::server::Behaviour>,
    pub dcutr: Toggle<dcutr::Behaviour>,
    pub mdns: Toggle<mdns::tokio::Behaviour>,
    pub upnp: Toggle<upnp::tokio::Behaviour>,
    pub identify: Unadvertised<identify::Behaviour>,
    pub ping: ping::Behaviour,
    pub kad: kad::Behaviour<kad::store::MemoryStore>,
    pub msg: MsgBehaviour,
    pub chunk: ChunkBehaviour,
    pub mailbox: MailboxBehaviour,
    pub keys: KeysBehaviour,
    pub admin: AdminBehaviour,
}

/// What [`crate::guest`] needs to ask something of a node, and no more.
#[derive(NetworkBehaviour)]
pub struct GuestBehaviour {
    pub relay_client: relay::client::Behaviour,
    pub mailbox: MailboxBehaviour,
    pub keys: KeysBehaviour,
}

impl GuestBehaviour {
    pub(crate) fn new(relay_client: relay::client::Behaviour, cfg: &NetConfig) -> Self {
        use request_response::ProtocolSupport::Outbound;
        Self { relay_client, mailbox: rr(protocols::MAILBOX, Outbound, cfg), keys: rr(protocols::KEYS, Outbound, cfg) }
    }
}

fn rr<C: request_response::Codec<Protocol = StreamProtocol> + Default + Clone + Send + 'static>(
    name: &'static str,
    support: request_response::ProtocolSupport,
    cfg: &NetConfig,
) -> request_response::Behaviour<C> {
    request_response::Behaviour::new(
        [(StreamProtocol::new(name), support)],
        request_response::Config::default()
            .with_request_timeout(cfg.request_timeout)
            .with_max_concurrent_streams(cfg.limits.max_streams),
    )
}

impl Behaviour {
    pub(crate) fn new(
        key: &identity::Keypair,
        relay_client: relay::client::Behaviour,
        cfg: &NetConfig,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        use request_response::ProtocolSupport::{Full, Inbound, Outbound};
        let peer_id = key.public().to_peer_id();
        let node = cfg.role == Role::Node;

        let mut kad_cfg = kad::Config::new(StreamProtocol::new(protocols::KAD));
        kad_cfg
            .set_record_ttl(Some(Duration::from_secs(LOCATOR_TTL_SECS)))
            // Phones republish their own locators (§6.3); nodes don't re-put others'.
            .set_publication_interval(None)
            .set_query_timeout(cfg.request_timeout * 3);
        kad_cfg.set_replication_factor(NonZeroUsize::new(cfg.kad_replication.max(1)).expect("non-zero"));
        let store_cfg = kad::store::MemoryStoreConfig {
            max_records: cfg.kad_max_records,
            max_value_bytes: mesh_crypto::MAX_LOCATOR_RECORD,
            ..Default::default()
        };
        let mut kad =
            kad::Behaviour::with_config(peer_id, kad::store::MemoryStore::with_config(peer_id, store_cfg), kad_cfg);
        // A phone node starts as a client and switches once it knows it is public.
        kad.set_mode(Some(if node && !cfg.dynamic_kad { kad::Mode::Server } else { kad::Mode::Client }));

        let relay = (node && cfg.relay_server).then(|| {
            let mut rc = relay::Config {
                max_circuit_duration: cfg.relay_limits.max_circuit_duration,
                max_circuit_bytes: cfg.relay_limits.max_circuit_bytes,
                max_reservations: cfg.relay_limits.max_reservations,
                max_circuits: cfg.relay_limits.max_circuits,
                ..Default::default()
            };
            rc.max_circuits_per_peer = rc.max_circuits_per_peer.max(4);
            if let Some(gate) = &cfg.relay_gate {
                rc.reservation_rate_limiters.push(Box::new(gate.clone()));
            }
            relay::Behaviour::new(peer_id, rc)
        });

        let mdns = if cfg.mdns && !node {
            Some(mdns::tokio::Behaviour::new(mdns::Config::default(), peer_id)?)
        } else {
            None
        };

        let identify = identify::Behaviour::new(
            identify::Config::new(protocols::IDENTIFY.to_owned(), key.public())
                .with_agent_version(format!("mesh/{}", env!("CARGO_PKG_VERSION"))),
        );

        let (client_side, node_side) = if node { (Outbound, Inbound) } else { (Full, Outbound) };
        let l = &cfg.limits;
        let limits = connection_limits::ConnectionLimits::default()
            .with_max_established_incoming(l.max_incoming)
            .with_max_pending_incoming(l.max_pending_incoming)
            .with_max_established_per_peer(l.max_per_peer);
        Ok(Self {
            limits: connection_limits::Behaviour::new(limits),
            onion_gate: Doorkeeper::new(cfg.onion_gate.clone(), l.max_pending_tor),
            relay_client,
            relay: relay.into(),
            autonat_client: cfg.autonat.then(autonat::v2::client::Behaviour::default).into(),
            autonat_server: node.then(autonat::v2::server::Behaviour::default).into(),
            dcutr: (cfg.dcutr && !node).then(|| dcutr::Behaviour::new(peer_id)).into(),
            mdns: mdns.into(),
            upnp: cfg.upnp.then(upnp::tokio::Behaviour::default).into(),
            identify: Unadvertised::new(identify),
            ping: ping::Behaviour::new(ping::Config::new().with_interval(Duration::from_secs(30))),
            kad,
            msg: rr(protocols::MSG, client_side.clone(), cfg),
            chunk: rr(protocols::CHUNK, client_side, cfg),
            mailbox: rr(protocols::MAILBOX, node_side.clone(), cfg),
            keys: rr(protocols::KEYS, node_side.clone(), cfg),
            admin: rr(protocols::ADMIN, node_side, cfg),
        })
    }
}
