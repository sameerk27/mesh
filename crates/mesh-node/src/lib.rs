//! `mesh-node`: a community node (PROTOCOL.md §7). One binary; DHT server,
//! circuit relay and mailbox roles are each switched in the config. It only
//! ever handles ciphertext.

pub mod service;

use std::net::IpAddr;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use libp2p::multiaddr::Protocol;
use mesh_net::{Multiaddr, NetConfig, NetEvent, NetHandle, PeerId};
use mesh_proto::{ChunkResponse, MsgAck};
use tokio::task::JoinHandle;

pub use service::{Quotas, Service};

/// Node settings.
#[derive(Debug, Clone)]
pub struct NodeConfig {
    /// Where `node.key` and `mailbox.db` live.
    pub data_dir: PathBuf,
    pub net: NetConfig,
    pub mailbox: bool,
    pub quotas: Quotas,
}

/// Errors starting a node.
#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("node key file is corrupt")]
    BadKey,
    #[error("mailbox database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Net(#[from] mesh_net::NetError),
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Load the node's Ed25519 seed from `node.key`, creating it on first run.
pub fn load_or_create_key(dir: &std::path::Path) -> Result<[u8; 32], NodeError> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("node.key");
    match std::fs::read(&path) {
        Ok(bytes) => bytes.try_into().map_err(|_| NodeError::BadKey),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut seed = [0u8; 32];
            getrandom::fill(&mut seed).expect("OS random number generator failed");
            std::fs::write(&path, seed)?;
            Ok(seed)
        }
        Err(e) => Err(e.into()),
    }
}

/// A running node.
pub struct RunningNode {
    pub peer_id: PeerId,
    pub net: NetHandle,
    task: JoinHandle<()>,
}

impl RunningNode {
    /// Dialable addresses: confirmed external ones, else concrete listen
    /// addresses, each ending in `/p2p/<PeerId>`. Waits until listening.
    pub async fn addrs(&self) -> Vec<Multiaddr> {
        for _ in 0..100 {
            if let Ok(a) = self.net.addresses().await {
                let base = if a.external.is_empty() { a.listen } else { a.external };
                let concrete: Vec<Multiaddr> = base
                    .into_iter()
                    .filter(|m| !m.iter().any(|p| matches!(p, Protocol::Ip4(ip) if ip.is_unspecified())))
                    .collect();
                // Loopback is no use to clients elsewhere; keep it only if it is all there is.
                let only_loopback = concrete.iter().all(is_loopback);
                let list: Vec<Multiaddr> = concrete
                    .into_iter()
                    .filter(|m| only_loopback || !is_loopback(m))
                    .map(|m| m.with(Protocol::P2p(self.peer_id)))
                    .collect();
                if !list.is_empty() {
                    return list;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Vec::new()
    }

    pub fn abort(&self) {
        self.task.abort();
    }
}

impl Drop for RunningNode {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn ip_of(addr: &Multiaddr) -> Option<IpAddr> {
    addr.iter().find_map(|p| match p {
        Protocol::Ip4(ip) => Some(IpAddr::V4(ip)),
        Protocol::Ip6(ip) => Some(IpAddr::V6(ip)),
        _ => None,
    })
}

fn is_loopback(m: &Multiaddr) -> bool {
    m.iter().any(|p| match p {
        Protocol::Ip4(ip) => ip.is_loopback(),
        Protocol::Ip6(ip) => ip.is_loopback(),
        _ => false,
    })
}

/// With no `--external`, treat our concrete listen addresses as public (a
/// VPS with its public IP on an interface). Loopback is left out unless it
/// is all there is (tests). Behind NAT, pass `--external` instead.
async fn announce_listen_addrs(net: &NetHandle) {
    let Ok(a) = net.addresses().await else { return };
    let concrete: Vec<Multiaddr> = a
        .listen
        .into_iter()
        .filter(|m| !m.iter().any(|p| matches!(p, Protocol::Ip4(ip) if ip.is_unspecified())))
        .filter(|m| !m.iter().any(|p| matches!(p, Protocol::Ip6(ip) if ip.is_unspecified())))
        .collect();
    let only_loopback = concrete.iter().all(is_loopback);
    for addr in concrete {
        if (only_loopback || !is_loopback(&addr)) && !a.external.contains(&addr) {
            tracing::info!(%addr, "announcing listen address as external (set --external if behind NAT)");
            let _ = net.add_external_address(addr).await;
        }
    }
}

/// Start the node. Must be called inside a Tokio runtime.
pub fn start(cfg: NodeConfig) -> Result<RunningNode, NodeError> {
    let seed = load_or_create_key(&cfg.data_dir)?;
    let (net, mut events) = mesh_net::spawn(&seed, cfg.net.clone())?;
    let peer_id = net.peer_id();
    let mut service = Service::open(&cfg.data_dir.join("mailbox.db"), peer_id, cfg.quotas.clone(), cfg.mailbox)?;
    let announce = cfg.net.external.is_empty().then(|| net.clone());
    let task = tokio::spawn(async move {
        let mut sweep = tokio::time::interval(Duration::from_secs(600));
        loop {
            tokio::select! {
                ev = events.recv() => {
                    let Some(ev) = ev else { break };
                    match ev {
                        NetEvent::Mailbox { remote, request, reply, .. } => {
                            reply.send(service.mailbox(request, remote.as_ref().and_then(ip_of), now()));
                        }
                        NetEvent::Keys { request, reply, .. } => reply.send(service.keys(request, now())),
                        // Nodes don't take direct messages or serve chunks.
                        NetEvent::Envelope { reply, .. } => {
                            reply.send(MsgAck { ok: false, error: "this is a community node".into() });
                        }
                        NetEvent::Chunk { reply, .. } => reply.send(ChunkResponse::default()),
                        NetEvent::ConnectionEstablished { peer, relayed } => {
                            tracing::debug!(%peer, relayed, "connected");
                        }
                        NetEvent::AddressesChanged => {
                            if let Some(net) = &announce {
                                announce_listen_addrs(net).await;
                            }
                        }
                        _ => {}
                    }
                }
                _ = sweep.tick() => match service.expire(now()) {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(expired = n, "expired mailbox envelopes"),
                    Err(e) => tracing::warn!(error = %e, "expiry sweep failed"),
                },
            }
        }
    });
    Ok(RunningNode { peer_id, net, task })
}
