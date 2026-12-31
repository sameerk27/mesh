//! Mesh networking: the libp2p stack of PROTOCOL.md §6.1 (QUIC, TCP+Noise+
//! Yamux, identify, ping, mDNS, Kademlia on `/mesh/kad/1.0.0`, AutoNAT v2,
//! circuit relay v2, DCUtR, UPnP) and the `/mesh/*` request-response protocols of
//! §6.2. It moves bytes and nothing more: sealing, sessions and mailbox
//! policy live in mesh-core (clients) and mesh-node (servers).

mod behaviour;
mod caller;
pub mod codec;
mod config;
mod guest;
mod letterbox;
pub mod mailbox;
mod net;
mod onion_gate;
mod tor;
mod transport;
mod unadvertised;

pub use caller::{Caller, is_onion};
pub use config::{ConnLimits, NetConfig, ONION_NAME, Reachability, RelayGate, RelayLimits, Role, TorConfig};
pub use letterbox::{LETTERBOX_PORT, LetterAnswer, Letterbox, MAX_LETTER, Pass};
pub use onion_gate::OnionGate;
pub use tor::{TorState, TorStatus};

/// Whether this build can use [`TorConfig`] (mesh-net's `tor` feature).
pub const TOR_SUPPORTED: bool = cfg!(feature = "tor");
pub use libp2p::multiaddr::Protocol;
pub use libp2p::{Multiaddr, PeerId};
pub use net::{
    Addresses, ConnInfo, NetEvent, NetHandle, Responder, ip_of, is_lan_dialable, is_public_addr, is_public_ip, is_relayed,
    peer_id_from_device_key, peer_of, spawn,
};

/// Errors from the network layer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    #[error("network task has stopped")]
    Closed,
    #[error("invalid key")]
    InvalidKey,
    #[error("transport setup failed: {0}")]
    Transport(String),
    #[error("dial failed: {0}")]
    Dial(String),
    #[error("request failed: {0}")]
    Request(String),
    #[error("DHT: {0}")]
    Dht(String),
    #[error("protocol violation: {0}")]
    Protocol(&'static str),
}

pub type Result<T, E = NetError> = std::result::Result<T, E>;
