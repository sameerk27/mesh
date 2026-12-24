//! `mesh-node`: a community node (PROTOCOL.md §7). One binary; DHT server,
//! circuit relay and mailbox roles are each switched in the config. It only
//! ever handles ciphertext.
//!
//! The same node also runs inside the Android app (§7.6): [`start`] spawns it
//! on the caller's Tokio runtime with its own `node.key`, and
//! [`RunningNode::stop`] takes it down again. [`NodeConfig::phone`] gives the
//! helper and dedicated profiles.

pub mod push;
pub mod service;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libp2p::multiaddr::Protocol;
use mesh_net::{Addresses, Caller, Multiaddr, NetConfig, NetError, NetEvent, NetHandle, PeerId, Reachability, RelayGate, TorStatus, peer_of};
use mesh_proto::{ChunkResponse, MbxStatus, MsgAck, NodePairing, NodeScope, NodeStats};
use tokio::task::JoinHandle;
use tokio::time::timeout;

pub use push::PushPolicy;
pub use service::{LOCAL_SOURCE, Quotas, Service};

/// How a phone runs its node (§7.6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneMode {
    /// The owner's everyday phone, while plugged in on Wi-Fi.
    Helper,
    /// A spare phone that is only a node. `storage_bytes`: its disk budget.
    Dedicated { storage_bytes: u64 },
}

/// Node settings.
#[derive(Debug, Clone)]
pub struct NodeConfig {
    /// Where `node.key` and `mailbox.db` live.
    pub data_dir: PathBuf,
    pub net: NetConfig,
    pub mailbox: bool,
    pub quotas: Quotas,
    /// UnifiedPush wake sender (§7.5); off by default.
    pub push: PushPolicy,
    /// Scope until an admin changes it (§7.6.4).
    pub scope: NodeScope,
    /// With no `--external` address, announce the listen addresses. Right
    /// for a server with a public IP; wrong for a phone behind a router,
    /// which waits for AutoNAT or UPnP to confirm one instead.
    pub announce_listen: bool,
}

impl NodeConfig {
    /// A server node: `open` scope, server quotas.
    pub fn new(data_dir: impl Into<PathBuf>, net: NetConfig) -> Self {
        Self {
            data_dir: data_dir.into(),
            net,
            mailbox: true,
            quotas: Quotas::default(),
            push: PushPolicy::default(),
            scope: NodeScope::Open,
            announce_listen: true,
        }
    }

    /// A node inside the app (§7.6): `friends` scope, phone quotas, UPnP,
    /// reachability-driven DHT and relay roles, port 4001 (or a random one).
    /// `bootstrap`: nodes to join the DHT through and to hold a relay
    /// reservation on while unreachable.
    pub fn phone(data_dir: impl Into<PathBuf>, mode: PhoneMode, bootstrap: Vec<Multiaddr>) -> Self {
        let mut net = NetConfig::phone_node(4001);
        net.bootstrap = bootstrap;
        let quotas = match mode {
            PhoneMode::Helper => Quotas::helper(),
            PhoneMode::Dedicated { storage_bytes } => Quotas::dedicated(storage_bytes),
        };
        Self { quotas, scope: NodeScope::Friends, announce_listen: false, ..Self::new(data_dir, net) }
    }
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
    #[error("push client: {0}")]
    Push(#[from] reqwest::Error),
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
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
            // Write then rename, so a kill mid-write can't leave half a key.
            let tmp = dir.join("node.key.tmp");
            std::fs::write(&tmp, seed)?;
            std::fs::rename(&tmp, &path)?;
            Ok(seed)
        }
        Err(e) => Err(e.into()),
    }
}

fn to_proto(r: Reachability) -> mesh_proto::Reachability {
    match r {
        Reachability::Unknown => mesh_proto::Reachability::Unknown,
        Reachability::Public => mesh_proto::Reachability::Public,
        Reachability::Unreachable => mesh_proto::Reachability::Unreachable,
    }
}

fn is_unspecified(m: &Multiaddr) -> bool {
    m.iter().any(|p| match p {
        Protocol::Ip4(ip) => ip.is_unspecified(),
        Protocol::Ip6(ip) => ip.is_unspecified(),
        _ => false,
    })
}

/// The address a helper lists in our cards, best first:
/// 1. a confirmed public address;
/// 2. a relay circuit (how an unreachable node serves mail, §7.6.3), which
///    works even when a home router blocks incoming connections;
/// 3. a public address it listens on directly, such as the global IPv6
///    address a phone gets on mobile data, before AutoNAT confirms it: with
///    no server there may be no peer to confirm it, and contacts on other
///    networks can still try it;
/// 4. a LAN address, for contacts on the same network.
///
/// Never loopback, unspecified, or Android's 464XLAT shim, which no other
/// device can dial.
fn pick_card_addr(external: &[Multiaddr], relayed: &[Multiaddr], listen: &[Multiaddr]) -> Option<Multiaddr> {
    external
        .iter()
        .find(|m| mesh_net::is_public_addr(m))
        .or_else(|| relayed.first())
        .or_else(|| listen.iter().find(|m| mesh_net::is_public_addr(m)))
        .or_else(|| listen.iter().find(|m| mesh_net::is_lan_dialable(m) && !is_unspecified(m)))
        .cloned()
}

/// What a helper lists in our cards (§7.6.1): its best direct address, then
/// its onion service, which contacts dial only when the direct one fails
/// (docs/TOR_PLAN.md).
///
/// Nothing without a direct address, onion service or not: the phone is
/// offline then. On any network it has one, even behind carrier NAT, and our
/// own app reaches the helper on it.
fn card_addrs(a: &Addresses) -> Vec<Multiaddr> {
    let Some(direct) = pick_card_addr(&a.external, &a.relayed, &a.listen) else { return Vec::new() };
    std::iter::once(direct).chain(a.onion.clone()).collect()
}

/// The same addresses with every TCP/UDP port set to 0 (any free port).
fn any_port(addrs: &[Multiaddr]) -> Vec<Multiaddr> {
    addrs
        .iter()
        .map(|a| {
            a.iter()
                .map(|p| match p {
                    Protocol::Tcp(_) => Protocol::Tcp(0),
                    Protocol::Udp(_) => Protocol::Udp(0),
                    p => p,
                })
                .collect()
        })
        .collect()
}

/// State shared between the node task and [`RunningNode`].
struct Shared {
    service: Mutex<Service>,
    gate: Option<RelayGate>,
    started: Instant,
}

impl Shared {
    fn service(&self) -> std::sync::MutexGuard<'_, Service> {
        self.service.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Point the relay gate at the allowlist's device keys (§7.6.4).
    fn refresh_gate(&self) {
        let Some(gate) = &self.gate else { return };
        match self.service().relay_allowlist() {
            Ok(None) => gate.set_allowlist(None),
            Ok(Some(dks)) => {
                let peers: HashSet<PeerId> =
                    dks.iter().filter_map(|dk| mesh_net::peer_id_from_device_key(dk).ok()).collect();
                gate.set_allowlist(Some(peers));
            }
            Err(e) => tracing::warn!(error = %e, "cannot read the allowlist"),
        }
    }
}

/// A running node.
pub struct RunningNode {
    pub peer_id: PeerId,
    pub net: NetHandle,
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
}

impl RunningNode {
    /// Dialable addresses, each ending in `/p2p/<PeerId>`: confirmed external
    /// ones and relay circuits, else concrete listen addresses (a LAN, or a
    /// server without `--external`). Waits until listening.
    pub async fn addrs(&self) -> Vec<Multiaddr> {
        for _ in 0..100 {
            if let Ok(a) = self.net.addresses().await {
                let mut list: Vec<Multiaddr> = a.external.into_iter().chain(a.relayed).collect();
                if list.is_empty() {
                    list = a.listen.into_iter().filter(|m| !is_unspecified(m)).collect();
                }
                let list: Vec<Multiaddr> = list
                    .into_iter()
                    .map(|m| if peer_of(&m).is_some() { m } else { m.with(Protocol::P2p(self.peer_id)) })
                    .collect();
                if !list.is_empty() {
                    return list;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Vec::new()
    }

    /// The addresses to put in our contact cards for a helper node, in the
    /// order to try them (§7.6.1, §7.6.9); see [`card_addrs`]. Empty until
    /// the node listens on something usable.
    pub async fn card_addrs(&self) -> Vec<Multiaddr> {
        let Ok(a) = self.net.addresses().await else { return Vec::new() };
        let with_peer = |m: Multiaddr| if peer_of(&m).is_some() { m } else { m.with(Protocol::P2p(self.peer_id)) };
        card_addrs(&a).into_iter().map(with_peer).collect()
    }

    /// How this node's onion service is doing; `None` if it wasn't asked to
    /// host one.
    pub async fn tor(&self) -> Option<TorStatus> {
        self.net.addresses().await.ok()?.tor
    }

    /// Whether others can dial this node (§7.6.3).
    pub async fn reachability(&self) -> Reachability {
        self.net.addresses().await.map(|a| a.reachability).unwrap_or_default()
    }

    /// Whether devices on other networks can leave mail here: at a public
    /// address, through a relay, or through Tor.
    pub async fn reachable_from_outside(&self) -> bool {
        let Ok(a) = self.net.addresses().await else { return false };
        a.reachability == Reachability::Public
            || !a.relayed.is_empty()
            || a.tor.is_some_and(|t| t.state == mesh_net::TorState::Reachable)
    }

    /// Reachability, accounts, storage, uptime, scope and addresses.
    pub async fn stats(&self) -> NodeStats {
        let base = self.shared.service().stats().unwrap_or_default();
        self.complete(base).await
    }

    async fn complete(&self, stats: NodeStats) -> NodeStats {
        complete_stats(&self.net, self.peer_id, &self.shared, stats).await
    }

    /// Helper mode (§7.6.4): the owner's contacts, read from the core, as
    /// `(IK, DK)`. Replaces the previous local list.
    pub fn set_local_allowlist(&self, entries: &[([u8; 32], Option<[u8; 32]>)]) -> Result<(), NodeError> {
        self.shared.service().set_allowlist(LOCAL_SOURCE, entries)?;
        self.shared.refresh_gate();
        Ok(())
    }

    /// The pairing QR payload while the node has no admin (§7.6.5).
    pub async fn pairing(&self) -> Result<Option<NodePairing>, NodeError> {
        let Some(secret) = self.shared.service().pair_secret()? else { return Ok(None) };
        let addrs = self.addrs().await.iter().map(ToString::to_string).collect();
        Ok(Some(NodePairing { addrs, node_peer_id: self.peer_id.to_bytes(), pair_secret: secret.to_vec() }))
    }

    pub fn abort(&self) {
        for t in &self.tasks {
            t.abort();
        }
    }

    /// Stop the node and release its port. Everything that matters is in
    /// `mailbox.db` already (WAL), so a hard kill instead loses nothing.
    pub async fn stop(mut self) {
        self.abort();
        for t in std::mem::take(&mut self.tasks) {
            let _ = t.await;
        }
        // The swarm task ends once the last handle is gone.
        drop(self);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Drop for RunningNode {
    fn drop(&mut self) {
        self.abort();
    }
}

async fn complete_stats(net: &NetHandle, peer_id: PeerId, shared: &Shared, mut stats: NodeStats) -> NodeStats {
    let a = net.addresses().await.unwrap_or_default();
    stats.reachability = to_proto(a.reachability) as i32;
    stats.uptime_secs = shared.started.elapsed().as_secs();
    let mut list: Vec<Multiaddr> = a.external.into_iter().chain(a.relayed).collect();
    if list.is_empty() {
        list = a.listen.into_iter().filter(|m| !is_unspecified(m)).collect();
    }
    stats.addrs = list
        .into_iter()
        .map(|m| if peer_of(&m).is_some() { m } else { m.with(Protocol::P2p(peer_id)) }.to_string())
        .collect();
    stats
}

/// Start the node on the current Tokio runtime. If the configured port is
/// taken (another app, or a node that hasn't let go yet), a random one is used.
pub fn start(cfg: NodeConfig) -> Result<RunningNode, NodeError> {
    let seed = load_or_create_key(&cfg.data_dir)?;
    let mut net_cfg = cfg.net.clone();
    if net_cfg.external.is_empty() && cfg.announce_listen {
        tracing::warn!("no --external address given; announcing listen addresses (wrong behind NAT)");
        net_cfg.advertise_listen_addrs = true;
    }
    let (net, events) = match mesh_net::spawn(&seed, net_cfg.clone()) {
        Ok(v) => v,
        Err(NetError::Transport(e)) if net_cfg.listen != any_port(&net_cfg.listen) => {
            tracing::info!(error = %e, "port taken; listening on a random port");
            net_cfg.listen = any_port(&net_cfg.listen);
            mesh_net::spawn(&seed, net_cfg.clone())?
        }
        Err(e) => return Err(e.into()),
    };
    let peer_id = net.peer_id();
    let service = Service::open(&cfg.data_dir.join("mailbox.db"), peer_id, cfg.quotas.clone(), cfg.mailbox)?
        .with_push(cfg.push)
        .with_default_scope(cfg.scope)?;
    let shared = Arc::new(Shared { service: Mutex::new(service), gate: cfg.net.relay_gate.clone(), started: Instant::now() });
    shared.refresh_gate();
    let pusher = if cfg.push.enabled {
        let post = push::HttpPost::new(cfg.push.allow_local)?;
        Some(push::Pusher::spawn(Arc::new(post), cfg.push.min_interval))
    } else {
        None
    };
    let mut tasks = vec![tokio::spawn(event_loop(net.clone(), peer_id, shared.clone(), events, pusher))];
    if cfg.net.dynamic_kad {
        tasks.push(tokio::spawn(relay_when_unreachable(net.clone(), cfg.net.bootstrap.clone())));
    }
    Ok(RunningNode { peer_id, net, shared, tasks })
}

/// Requests whose database work may run at once (they queue on the service
/// mutex). Past this the event loop waits: back-pressure instead of an
/// unbounded pile of blocked threads.
const MAX_IN_FLIGHT: usize = 32;

/// The node's event loop. Mailbox, keys and admin requests do synchronous
/// SQLite work, so each runs on the blocking pool (R9): a slow query holds
/// up only the requests that need the database, never the event loop or the
/// tokio workers driving the swarm. Database access stays serialised behind
/// the service mutex, as a single SQLite writer wants. Each client waits for
/// one reply before its next request, so per-client order is unchanged.
async fn event_loop(
    net: NetHandle,
    peer_id: PeerId,
    shared: Arc<Shared>,
    mut events: tokio::sync::mpsc::Receiver<NetEvent>,
    pusher: Option<push::Pusher>,
) {
    let mut sweep = tokio::time::interval(Duration::from_secs(600));
    let permits = Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT));
    loop {
        tokio::select! {
            ev = events.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    NetEvent::Mailbox { remote, request, reply, .. } => {
                        let Ok(permit) = permits.clone().acquire_owned().await else { break };
                        let (shared, pusher) = (shared.clone(), pusher.clone());
                        tokio::task::spawn_blocking(move || {
                            let _permit = permit;
                            let (r, wakes) = {
                                let mut s = shared.service();
                                let r = s.mailbox(request, remote.as_ref().and_then(Caller::of), now());
                                (r, s.take_wakes())
                            };
                            reply.send(r);
                            for w in wakes {
                                if let Some(p) = &pusher {
                                    p.wake(w);
                                }
                            }
                        });
                    }
                    NetEvent::Keys { remote, request, reply, .. } => {
                        let Ok(permit) = permits.clone().acquire_owned().await else { break };
                        let shared = shared.clone();
                        tokio::task::spawn_blocking(move || {
                            let _permit = permit;
                            let r = shared.service().keys(request, remote.as_ref().and_then(Caller::of), now());
                            reply.send(r);
                        });
                    }
                    NetEvent::Admin { request, reply, .. } => {
                        let Ok(permit) = permits.clone().acquire_owned().await else { break };
                        let (shared, net) = (shared.clone(), net.clone());
                        tokio::spawn(async move {
                            let _permit = permit;
                            let worker = shared.clone();
                            let r = tokio::task::spawn_blocking(move || {
                                let r = worker.service().admin(request, now_ms());
                                if r.status() == MbxStatus::MbxOk {
                                    worker.refresh_gate();
                                }
                                r
                            })
                            .await;
                            let Ok(mut r) = r else { return };
                            if r.status() == MbxStatus::MbxOk
                                && let Some(stats) = r.stats.take()
                            {
                                r.stats = Some(complete_stats(&net, peer_id, &shared, stats).await);
                            }
                            reply.send(r);
                        });
                    }
                    // Nodes don't take direct messages or serve chunks.
                    NetEvent::Envelope { reply, .. } => {
                        reply.send(MsgAck { ok: false, error: "this is a community node".into() });
                    }
                    NetEvent::Chunk { reply, .. } => reply.send(ChunkResponse::default()),
                    NetEvent::ConnectionEstablished { peer, relayed } => {
                        tracing::debug!(%peer, relayed, "connected");
                    }
                    NetEvent::ReachabilityChanged(r) => tracing::info!(reachability = ?r, "node reachability"),
                    _ => {}
                }
            }
            _ = sweep.tick() => {
                let shared = shared.clone();
                tokio::task::spawn_blocking(move || match shared.service().expire(now()) {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(expired = n, "expired mailbox envelopes"),
                    Err(e) => tracing::warn!(error = %e, "expiry sweep failed"),
                });
            }
        }
    }
}

/// An unreachable phone node serves its mailbox through a relay circuit
/// (§7.6.3): keep a reservation on up to two bootstrap nodes while nobody
/// can dial us directly.
async fn relay_when_unreachable(net: NetHandle, nodes: Vec<Multiaddr>) {
    let nodes: Vec<(PeerId, Multiaddr)> = nodes.into_iter().filter_map(|a| peer_of(&a).map(|p| (p, a))).take(2).collect();
    if nodes.is_empty() {
        return;
    }
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let Ok(a) = net.addresses().await else { return };
        if a.reachability != Reachability::Unreachable {
            continue;
        }
        for (relay, addr) in &nodes {
            if a.relayed.iter().any(|r| r.iter().any(|p| p == Protocol::P2p(*relay))) {
                continue;
            }
            if net.connections(*relay).await.map(|c| c.is_empty()).unwrap_or(true)
                && !matches!(timeout(Duration::from_secs(15), net.dial(*relay, vec![addr.clone()])).await, Ok(Ok(())))
            {
                continue;
            }
            if let Err(e) = net.listen_on(addr.clone().with(Protocol::P2pCircuit)).await {
                tracing::info!(%relay, error = %e, "relay reservation failed");
            }
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_phone(dir: &std::path::Path, port: u16) -> NodeConfig {
        let mut cfg = NodeConfig::phone(dir, PhoneMode::Helper, Vec::new());
        cfg.net.listen = vec![format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap()];
        cfg.net.upnp = false;
        cfg
    }

    /// R9: while the database is busy (here: its mutex held, as during a
    /// slow query), a mailbox request waits but the runtime keeps running.
    /// Before, the event loop blocked a tokio worker on the mutex; on a
    /// one-thread runtime that froze everything: timers, the swarm, other
    /// requests. The request completes once the database is free.
    #[tokio::test(flavor = "current_thread")]
    async fn a_busy_database_does_not_stall_the_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let mut net = mesh_net::NetConfig::node(0);
        net.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        let node = start(NodeConfig { quotas: Quotas::default(), ..NodeConfig::new(dir.path(), net) }).unwrap();
        let addrs = node.addrs().await;
        let mut cfg = mesh_net::NetConfig::client();
        cfg.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        cfg.mdns = false;
        cfg.autonat = false;
        let (client, _events) = mesh_net::spawn(&[7; 32], cfg).unwrap();
        client.dial(node.peer_id, addrs.clone()).await.unwrap();

        // Hold the database for 3 s on another thread.
        let shared = node.shared.clone();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _guard = shared.service();
            held_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(3));
        });
        held_rx.recv().unwrap();

        let started = Instant::now();
        let busy = {
            let (client, peer, addrs) = (client.clone(), node.peer_id, addrs.clone());
            tokio::spawn(async move { client.mailbox(peer, addrs, mesh_proto::MailboxRequest::default()).await })
        };
        // Let the request reach the node's event loop, then use the runtime.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!node.addrs().await.is_empty());
        assert!(!client.connections(node.peer_id).await.unwrap().is_empty());
        let probe = started.elapsed();
        assert!(probe < Duration::from_millis(1500), "the runtime stalled for {probe:?}");
        // And the mailbox request completes once the database is free.
        let r = timeout(Duration::from_secs(10), busy).await.unwrap().unwrap().unwrap();
        assert!(started.elapsed() >= Duration::from_millis(2500), "it did wait for the database");
        assert_eq!(r.status(), MbxStatus::MbxBadRequest, "no op");
        holder.join().unwrap();
        node.stop().await;
    }

    #[test]
    fn card_addr_prefers_public_ipv6_over_lan() {
        let m = |s: &str| s.parse::<Multiaddr>().unwrap();
        let lan = m("/ip4/192.168.31.45/udp/4001/quic-v1");
        let shim = m("/ip4/192.0.0.8/tcp/4001");
        let v6 = m("/ip6/2409:40c1:5463:6d49:b0f5:5bff:fe26:c9a7/udp/4001/quic-v1");
        let relay = m("/ip4/203.0.113.9/tcp/4001/p2p/12D3KooWHKQdssMksNUVLEYeuEJhppu1sAs3RWikM2tebWLtJAef/p2p-circuit");
        let confirmed = m("/ip4/8.8.4.4/tcp/4001");

        // On mobile data with no server: the public IPv6 listen address, never the shim.
        let listen = [shim.clone(), v6.clone()];
        assert_eq!(pick_card_addr(&[], &[], &listen), Some(v6.clone()));
        // A relay beats an address nobody has confirmed is reachable.
        assert_eq!(pick_card_addr(&[], std::slice::from_ref(&relay), &listen), Some(relay.clone()));
        // On Wi-Fi with public IPv6 too: never the home LAN address first.
        let listen = [lan.clone(), v6.clone()];
        assert_eq!(pick_card_addr(&[], &[], &listen), Some(v6.clone()));
        // A confirmed address still wins.
        assert_eq!(pick_card_addr(std::slice::from_ref(&confirmed), &[], &listen), Some(confirmed));
        // No public address: relay, then LAN; never the 464XLAT shim.
        assert_eq!(pick_card_addr(&[], std::slice::from_ref(&relay), std::slice::from_ref(&lan)), Some(relay));
        assert_eq!(pick_card_addr(&[], &[], &[shim.clone(), lan.clone()]), Some(lan));
        assert_eq!(pick_card_addr(&[], &[], &[shim]), None);
    }

    /// docs/TOR_PLAN.md T2: contacts try the direct address first.
    #[test]
    fn card_lists_the_onion_address_after_the_direct_one() {
        let m = |s: &str| s.parse::<Multiaddr>().unwrap();
        let lan = m("/ip4/192.168.31.45/udp/4001/quic-v1");
        let onion = m("/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001");
        let mut a = Addresses { listen: vec![lan.clone()], ..Default::default() };
        assert_eq!(card_addrs(&a), std::slice::from_ref(&lan));
        a.onion = Some(onion.clone());
        assert_eq!(card_addrs(&a), [lan, onion]);
        a.listen.clear();
        assert!(card_addrs(&a).is_empty(), "offline: no news for contacts");
    }

    #[test]
    fn any_port_zeroes_ports() {
        let a: Multiaddr = "/ip4/0.0.0.0/udp/4001/quic-v1".parse().unwrap();
        assert_eq!(any_port(&[a]), vec!["/ip4/0.0.0.0/udp/0/quic-v1".parse::<Multiaddr>().unwrap()]);
    }

    /// An embedded node starts and stops on the caller's runtime, keeps its
    /// own key and data across restarts, and moves to a free port when its
    /// port is taken.
    #[tokio::test(flavor = "multi_thread")]
    async fn embedded_node_restarts_and_falls_back_to_a_free_port() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let taken = holder.local_addr().unwrap().port();

        let node = start(local_phone(dir.path(), taken)).unwrap();
        let id = node.peer_id;
        let addrs = node.addrs().await;
        assert!(!addrs.is_empty());
        assert!(!addrs[0].to_string().contains(&format!("/tcp/{taken}/")), "moved off the taken port");
        let stats = node.stats().await;
        assert_eq!(stats.scope(), NodeScope::Friends);
        assert_eq!(stats.storage_total, 512 * 1024 * 1024);
        assert!(node.pairing().await.unwrap().is_some());
        node.set_local_allowlist(&[([1; 32], Some([2; 32]))]).unwrap();
        node.stop().await;

        let again = start(local_phone(dir.path(), 0)).unwrap();
        assert_eq!(again.peer_id, id, "same node.key");
        assert_eq!(again.stats().await.allowlisted, 1, "allowlist survived");
        let separate = start(local_phone(other.path(), 0)).unwrap();
        assert_ne!(separate.peer_id, id);
        again.stop().await;
        separate.stop().await;
    }
}
