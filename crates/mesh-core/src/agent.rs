//! [`Agent`]: a whole Mesh client. It owns the libp2p swarm and a
//! [`MeshCore`], and runs the background jobs around them:
//!
//! - inbound `/mesh/msg` envelopes → [`MeshCore::receive`], ACK once stored;
//! - `/mesh/chunk` requests served from the store;
//! - relay reservations on 1–2 community nodes (§6.1);
//! - locator publishing whenever our addresses change and every 6 h (§6.3);
//! - mailbox sync: register, create/delete inboxes, top up one-time keys,
//!   then list → fetch → receive → delete (§7.3–7.4);
//! - media transfers: chunk downloads and mailbox uploads (§8.3, see
//!   [`crate::transfer`]);
//! - phone nodes (§7.6): pairing, allowlist pushes and admin requests to our
//!   dedicated node, and `FriendProof`s for `friends`-scoped mailboxes;
//! - app to app without any node (docs/TOR_PLAN.md T7): this phone's own
//!   onion address in our cards, which lets only contacts in, and connecting
//!   to contacts who may hold mail for us when we come online.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mesh_crypto::{decode_node_pairing, locator_epoch, locator_record_key, seal_locator, verify_one_time_key};
use mesh_net::mailbox::{signed_keys_request, signed_mailbox_request};
use mesh_net::{
    LetterAnswer, Letterbox, Multiaddr, NetConfig, NetEvent, NetHandle, OnionGate, PeerId, is_onion, peer_id_from_device_key, peer_of,
};
use mesh_proto::{
    AdmPair, AdmSetAllowlist, AdmSetScope, AdmStats, AdmUnpair, AdminResponse, AllowedContact, ChunkResponse,
    KeysClaim, KeysRequest, KeysUpload, MbxCreateInbox, MbxDelete, MbxDeleteInbox, MbxFetch, MbxList, MbxRegister,
    MbxStatus, NodeScope, NodeStats, admin_request, keys_request, mailbox_request,
};
use mesh_store::NodeKind;
use mesh_store::{ContactId, Store};
use tokio::sync::{Mutex, Notify};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::core::Inner;
use crate::transport::ack;
pub use crate::wire::Path;
use crate::wire::{NetTransport, ONION_REQUEST, Policy, dial_order};
use crate::{Config, CoreError, MailboxAccount, MeshCore, Result};

/// Agent settings.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub core: Config,
    /// Swarm settings; enabled nodes from the store are added to `bootstrap`.
    pub net: NetConfig,
    /// Test the relay path: no direct dials, no hole punching, no mDNS.
    pub force_relay: bool,
    /// Test the mailbox path: never try the contact's device.
    pub force_mailbox: bool,
    /// Put our listen addresses (not just AutoNAT-confirmed ones) in the
    /// locator. Useful on a LAN and in tests; it reveals private IPs to contacts.
    pub publish_listen_addrs: bool,
    /// How often to poll mailboxes while running.
    pub mailbox_poll: Duration,
    /// Locator refresh even without address changes (§6.3: 6 h).
    pub locator_refresh: Duration,
    /// How many nodes to keep relay reservations on (§6.1: 1–2).
    pub relays: usize,
    /// Keep this many one-time keys on each mailbox (§7.4: up to 50).
    pub one_time_keys: u32,
    /// Whether this phone's own helper node runs, if it has one. While it
    /// doesn't, we leave its mailbox alone: trying to reach it, last of all
    /// through Tor, would hold up the other nodes.
    pub own_node_runs: Arc<AtomicBool>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            core: Config::default(),
            net: NetConfig::client(),
            force_relay: false,
            force_mailbox: false,
            publish_listen_addrs: false,
            mailbox_poll: Duration::from_secs(60),
            locator_refresh: Duration::from_secs(6 * 3600),
            relays: 2,
            one_time_keys: 50,
            own_node_runs: Arc::new(AtomicBool::new(true)),
        }
    }
}

const REQUEST: Duration = Duration::from_secs(15);
/// How much longer a wake-up waits for sends that may go through Tor: every
/// direct address has to fail first, and then Tor to start.
const WAKE_TOR: Duration = Duration::from_secs(120);
/// How many contacts to connect to through Tor when we come online.
const GREET: usize = 8;
/// After a node's onion address didn't answer, leave it alone for this long:
/// each try can take [`ONION_REQUEST`], and starts Tor.
const ONION_NODE_BACKOFF: Duration = Duration::from_secs(5 * 60);
/// When Tor is back we try everything again, but at most this often: on a weak
/// network it comes and goes.
const TOR_BACK_GAP: Duration = Duration::from_secs(120);
/// Re-send the allowlist to our phone nodes this often, in case a push was lost.
const ALLOWLIST_REFRESH: Duration = Duration::from_secs(30 * 60);

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub(crate) struct Shared {
    pub(crate) core: MeshCore,
    pub(crate) net: NetHandle,
    pub(crate) transport: NetTransport,
    cfg: AgentConfig,
    addresses_changed: Notify,
    /// Run a mailbox sync now instead of waiting for the poll timer.
    sync_now: Notify,
    /// Serialises mailbox syncs (poll timer vs. explicit calls).
    sync_lock: Mutex<()>,
    /// Nodes we topped up with one-time keys since we started.
    keys_checked: std::sync::Mutex<HashSet<i64>>,
    /// Nodes whose onion address didn't answer, and when.
    onion_nodes_down: std::sync::Mutex<HashMap<PeerId, Instant>>,
    /// Connect to contacts now ([`Shared::greet`]).
    greet_now: Notify,
    /// One round of greetings at a time.
    greet_lock: Mutex<()>,
    /// Last admin request timestamp: they must strictly increase (§7.6.5).
    admin_ts: AtomicU64,
}

/// A running client.
pub struct Agent {
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
}

impl Agent {
    /// Start networking for the identity in `store`. Must run inside Tokio.
    pub async fn start(store: Store, mut cfg: AgentConfig) -> Result<Self> {
        let identity = store.db().identity()?.ok_or(CoreError::NoIdentity)?;
        // §7.6.7: nodes we reached before first, then always-on ones, then the
        // rest; contacts' nodes after our own; shipped defaults (whatever the
        // caller put in `bootstrap`) last.
        // Our own helper node runs on this phone: no use as a relay or bootstrap.
        let mut rows: Vec<_> = store.db().nodes()?.into_iter().filter(|n| n.enabled && n.kind != NodeKind::Own).collect();
        rows.sort_by(|a, b| {
            (b.last_ok > 0).cmp(&(a.last_ok > 0)).then(b.always_on().cmp(&a.always_on())).then(b.last_ok.cmp(&a.last_ok))
        });
        // Default nodes (P12-a) go last, after contacts' nodes: they are the
        // fallback, not the network.
        let (defaults, rows): (Vec<_>, Vec<_>) = rows.into_iter().partition(|n| n.kind == NodeKind::Default);
        let dialable = |rows: Vec<mesh_store::NodeRow>| -> Vec<Multiaddr> {
            rows.into_iter().filter_map(|n| n.addr.parse().ok()).filter(|a| peer_of(a).is_some()).collect()
        };
        let nodes = dialable(rows);
        let defaults = dialable(defaults);
        let from_contacts: Vec<Multiaddr> = crate::core::contact_node_addrs(&store.db())?
            .into_iter()
            .filter_map(|a| a.parse().ok())
            .filter(|a: &Multiaddr| peer_of(a).is_some() && !mesh_net::is_relayed(a))
            .collect();
        let shipped = std::mem::take(&mut cfg.net.bootstrap);
        for n in nodes.iter().chain(&from_contacts).chain(&defaults).chain(&shipped) {
            if !cfg.net.bootstrap.contains(n) && cfg.net.bootstrap.len() < 16 {
                cfg.net.bootstrap.push(n.clone());
            }
        }
        if cfg.force_relay {
            cfg.net.dcutr = false;
            cfg.net.mdns = false;
        }
        let mut hosting = false;
        if let Some(tor) = cfg.net.tor.as_mut().filter(|tor| tor.onion_port.is_some()) {
            hosting = true;
            tor.onion_name = crate::core::onion_name(&store.db())?;
        }
        // Our onion service is for accepted contacts only. The gate asks the
        // core, which isn't open yet; until it is, nobody gets in. Weak, as
        // the core holds the swarm.
        let gatekeeper: Arc<OnceLock<Weak<Inner>>> = Arc::default();
        let core = gatekeeper.clone();
        cfg.net.onion_gate = Some(OnionGate::new(move |caller| {
            core.get().and_then(Weak::upgrade).is_some_and(|core| core.is_contacts_device(|dk| is_peer(dk, caller)))
        }));
        // Next to that door, the letterbox for contact requests (§6.7).
        let desk: Arc<OnceLock<Weak<Shared>>> = Arc::default();
        let (known, taken) = (desk.clone(), desk.clone());
        cfg.net.letterbox = Some(Letterbox::new(
            move |pass| known.get().and_then(Weak::upgrade)?.core.knows_pass(pass),
            move |pass, letter| {
                taken.get().and_then(Weak::upgrade).map_or(LetterAnswer::Later, |s| s.core.receive_letter(pass, letter))
            },
        ));
        let (net, events) = mesh_net::spawn(&identity.dk_secret, cfg.net.clone())?;
        let policy =
            Policy { tor: cfg.net.tor.is_some(), force_relay: cfg.force_relay, force_mailbox: cfg.force_mailbox };
        let transport = NetTransport::new(net.clone(), policy);
        let core = MeshCore::open(store, Arc::new(transport.clone()), cfg.core.clone())?;
        let _ = gatekeeper.set(Arc::downgrade(&core.inner));
        let onion = net.addresses().await?.onion.map(|a| a.to_string());
        // Asked for, but Tor didn't start: our cards keep the address. It is
        // still ours once Tor works again.
        if onion.is_some() || !hosting {
            core.set_device_onion(onion.as_deref())?;
        }

        let shared = Arc::new(Shared {
            core,
            net,
            transport,
            cfg,
            addresses_changed: Notify::new(),
            sync_now: Notify::new(),
            sync_lock: Mutex::new(()),
            keys_checked: Default::default(),
            onion_nodes_down: Default::default(),
            greet_now: Notify::new(),
            greet_lock: Mutex::new(()),
            admin_ts: AtomicU64::new(0),
        });
        let _ = desk.set(Arc::downgrade(&shared));
        let tasks = vec![
            tokio::spawn(event_loop(shared.clone(), events)),
            tokio::spawn(locator_loop(shared.clone())),
            tokio::spawn(mailbox_loop(shared.clone())),
            tokio::spawn(relay_loop(shared.clone(), nodes)),
            tokio::spawn(crate::transfer::run(shared.clone())),
            tokio::spawn(greet_loop(shared.clone())),
            tokio::spawn(tor_loop(shared.clone())),
        ];
        Ok(Self { shared, tasks })
    }

    pub fn core(&self) -> &MeshCore {
        &self.shared.core
    }

    pub fn net(&self) -> &NetHandle {
        &self.shared.net
    }

    /// Our PeerId (the device key).
    pub fn peer_id(&self) -> PeerId {
        self.shared.net.peer_id()
    }

    /// How the last envelope to this contact travelled.
    pub fn last_path(&self, contact: ContactId) -> Option<Path> {
        let ik = self.shared.core.contact(contact).ok()?.identity_key;
        self.shared.transport.last_path(&ik)
    }

    /// Add a contact from a QR/link and open the session right away, with a
    /// one-time key from their mailbox if one can be claimed (§5.2, §7.4).
    pub async fn add_contact(&self, qr: &str) -> Result<ContactId> {
        let id = self.shared.core.add_contact(qr)?;
        let otk = self.shared.claim_one_time_key(id).await;
        if otk.is_none() {
            tracing::info!("no one-time key claimed; using the card's fallback key");
        }
        match self.shared.core.establish_session(id, otk) {
            // They are added. Our request follows once we have an address.
            Ok(_) | Err(CoreError::NoMailboxNode) => {}
            Err(e) => return Err(e),
        }
        self.allowlist_changed();
        // The card may have brought a contact's node to keep a mailbox on.
        self.shared.sync_now.notify_one();
        Ok(id)
    }

    // ───────────── phone nodes (§7.6) ─────────────

    /// Pair a dedicated phone node from its `MESHNODE2:` code (§7.6.5): we
    /// become its admin, it joins our node list as always-on, and it gets
    /// our allowlist. Returns the node's id in our list.
    pub async fn pair_node(&self, code: &str) -> Result<i64> {
        let p = decode_node_pairing(code)?;
        let node = PeerId::from_bytes(&p.node_peer_id).map_err(|_| CoreError::Rejected("node peer id"))?;
        let addrs: Vec<Multiaddr> = p
            .addrs
            .iter()
            .filter_map(|a| a.parse().ok())
            .map(|a| with_peer(a, node))
            .filter(|a| peer_of(a) == Some(node))
            .collect();
        let Some(first) = addrs.first().cloned() else { return Err(CoreError::Rejected("node addresses")) };
        let r = self.shared.admin_call(node, addrs, admin_request::Op::Pair(AdmPair {}), Some(&p.pair_secret)).await?;
        tracing::info!(%node, admins = r.stats.map(|s| s.admins), "paired with a phone node");
        let id = self.shared.core.add_paired_node(&first.to_string())?;
        if let Err(e) = self.shared.push_allowlist(node, first).await {
            tracing::info!(error = %e, "first allowlist push failed; retrying later");
        }
        self.shared.sync_now.notify_one();
        Ok(id)
    }

    /// Our contacts changed (added, accepted, blocked): tell our phone nodes
    /// in the background.
    pub fn allowlist_changed(&self) {
        let s = self.shared.clone();
        tokio::spawn(async move { s.push_allowlists().await });
    }

    /// Stats of a node we administer: reachability, accounts, storage, uptime.
    pub async fn node_stats(&self, node_id: i64) -> Result<NodeStats> {
        let (node, addr) = self.shared.paired(node_id)?;
        let r = self.shared.admin_call(node, vec![addr], admin_request::Op::Stats(AdmStats {}), None).await?;
        r.stats.ok_or_else(|| CoreError::Config("node sent no stats".into()))
    }

    /// Switch a node we administer between `friends` and `open` (§7.6.4).
    pub async fn set_node_scope(&self, node_id: i64, scope: NodeScope) -> Result<()> {
        let (node, addr) = self.shared.paired(node_id)?;
        let op = admin_request::Op::Scope(AdmSetScope { scope: scope as i32 });
        self.shared.admin_call(node, vec![addr], op, None).await.map(drop)
    }

    /// Give up administering a node and forget it. With no admin left, the
    /// node shows a fresh pairing QR.
    pub async fn unpair_node(&self, node_id: i64) -> Result<()> {
        let (node, addr) = self.shared.paired(node_id)?;
        if let Err(e) = self.shared.admin_call(node, vec![addr], admin_request::Op::Unpair(AdmUnpair {}), None).await {
            tracing::info!(error = %e, "node did not confirm unpairing; forgetting it anyway");
        }
        self.shared.core.remove_node(node_id)
    }

    /// Run a mailbox sync now. Returns how many envelopes were processed.
    pub async fn sync_mailboxes(&self) -> Result<usize> {
        self.shared.sync_mailboxes().await
    }

    /// Start a mailbox sync, without waiting for it.
    pub fn sync_soon(&self) {
        self.shared.sync_now.notify_one();
    }

    /// Set or clear the UnifiedPush endpoint our mailboxes wake (§7.5). If it
    /// changed, every node is told on a mailbox sync that starts right away.
    pub fn set_push_endpoint(&self, endpoint: Option<&str>) -> Result<()> {
        if self.shared.core.set_push_endpoint(endpoint)? {
            self.shared.sync_now.notify_one();
        }
        Ok(())
    }

    /// Woken by a push or the periodic job (§7.5, §10.1 `on_wake`): fetch
    /// from every mailbox and connect to contacts who may hold mail for us,
    /// then give the outbox (receipts, replies) up to `drain` to get out, or
    /// longer while one may still go through Tor. Waits for a sync already
    /// running, so everything on the nodes is stored when this returns.
    /// Returns how many envelopes this call fetched from them (a concurrent
    /// sync may have taken the rest).
    pub async fn wake(&self, drain: Duration) -> Result<usize> {
        let (n, met) = tokio::join!(self.shared.sync_mailboxes(), timeout(WAKE_TOR, self.shared.greet()));
        let n = n?;
        if met.is_ok_and(|met| met) {
            // They learn from the connection that we are here, and send.
            tokio::time::sleep(drain).await;
        }
        if !self.wait_outbox_empty(drain).await && self.shared.transport.finish_tor_sends(WAKE_TOR).await {
            // The rest of that contact's queue has a connection now.
            self.wait_outbox_empty(drain).await;
        }
        Ok(n)
    }

    /// Publish our locator now (§6.3).
    pub async fn publish_locator(&self) -> Result<()> {
        self.shared.publish_locator().await
    }

    /// The network changed (§6.4 step 4): drop cached locators, retry the
    /// outbox, republish, and connect to contacts again.
    pub fn on_network_changed(&self) -> Result<()> {
        self.shared.addresses_changed.notify_one();
        self.shared.retry_all()
    }

    /// Wait until the outbox is empty, up to `max`. Returns whether it is.
    pub async fn wait_outbox_empty(&self, max: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + max;
        loop {
            if self.shared.core.outbox_len().unwrap_or(1) == 0 {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Stop background work and the outbox worker. Queued envelopes stay stored.
    pub async fn shutdown(self) {
        for t in &self.tasks {
            t.abort();
        }
        self.shared.core.shutdown().await;
    }
}

async fn event_loop(s: Arc<Shared>, mut events: tokio::sync::mpsc::Receiver<NetEvent>) {
    while let Some(ev) = events.recv().await {
        match ev {
            NetEvent::Envelope { peer, envelope, reply } => {
                use mesh_proto::Message;
                let received = s.core.receive(&envelope.encode_to_vec());
                if let Err(e) = &received {
                    tracing::info!(%peer, error = %e, "could not take a direct envelope");
                }
                reply.send(ack(&received));
            }
            NetEvent::Chunk { request, reply, .. } => {
                let data = request
                    .chunk_id
                    .as_slice()
                    .try_into()
                    .ok()
                    .and_then(|id: [u8; 32]| s.core.chunk(&id).ok().flatten());
                reply.send(ChunkResponse { found: data.is_some(), data: data.unwrap_or_default() });
            }
            NetEvent::AddressesChanged => s.addresses_changed.notify_one(),
            NetEvent::Mailbox { reply, .. } => reply.send(Default::default()),
            NetEvent::Keys { reply, .. } => reply.send(Default::default()),
            NetEvent::ConnectionEstablished { peer, relayed } => {
                tracing::debug!(%peer, relayed, "connected");
                s.send_waiting(peer);
            }
            NetEvent::LocalPeer { peer } => {
                s.transport.forget_failures();
                s.send_waiting(peer);
            }
            _ => {}
        }
    }
}

/// Keep relay reservations on the first `relays` nodes so contacts can reach
/// us behind NAT (§6.1). Connect first: asking the relay client to listen
/// while a dial to the relay is still in flight makes it give up silently.
async fn relay_loop(s: Arc<Shared>, nodes: Vec<Multiaddr>) {
    let nodes: Vec<(PeerId, Multiaddr)> =
        nodes.into_iter().filter_map(|a| peer_of(&a).map(|p| (p, a))).take(s.cfg.relays).collect();
    if nodes.is_empty() {
        return; // a change of nodes restarts the agent
    }
    let mut last_try: std::collections::HashMap<PeerId, tokio::time::Instant> = Default::default();
    loop {
        let reserved = s.net.addresses().await.map(|a| a.relayed).unwrap_or_default();
        for (relay, addr) in &nodes {
            let has = reserved.iter().any(|r| r.iter().any(|p| p == mesh_net::Protocol::P2p(*relay)));
            let recent = last_try.get(relay).is_some_and(|t| t.elapsed() < Duration::from_secs(15));
            if has || recent {
                continue;
            }
            last_try.insert(*relay, tokio::time::Instant::now());
            if s.net.connections(*relay).await.map(|c| c.is_empty()).unwrap_or(true) {
                match timeout(REQUEST, s.net.dial(*relay, vec![addr.clone()])).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        tracing::info!(%relay, error = %e, "cannot reach relay");
                        continue;
                    }
                    Err(_) => continue,
                }
            }
            if let Err(e) = s.net.listen_on(addr.clone().with(mesh_net::Protocol::P2pCircuit)).await {
                tracing::warn!(%relay, error = %e, "relay listen failed");
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Meet contacts through Tor whenever we come online.
async fn greet_loop(s: Arc<Shared>) {
    loop {
        s.greet().await;
        s.greet_now.notified().await;
    }
}

/// What failed while Tor was away waits for a retry that can be minutes off,
/// and contacts were greeted in vain: do both again once Tor is back, as after
/// a network change.
async fn tor_loop(s: Arc<Shared>) {
    if !s.transport.tor() {
        return;
    }
    let mut up = false;
    let mut due = false;
    let mut last: Option<Instant> = None;
    loop {
        let tor = s.net.addresses().await.ok().and_then(|a| a.tor);
        let was = std::mem::replace(&mut up, tor.is_some_and(|t| t.state.is_up()));
        due |= up && !was;
        if due && up && last.is_none_or(|t| t.elapsed() >= TOR_BACK_GAP) {
            due = false;
            last = Some(Instant::now());
            // Our nodes may only be reachable through Tor too.
            s.sync_now.notify_one();
            if let Err(e) = s.retry_all() {
                tracing::warn!(error = %e, "cannot retry now that Tor is back");
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn locator_loop(s: Arc<Shared>) {
    loop {
        tokio::select! {
            _ = s.addresses_changed.notified() => {
                // Addresses arrive in bursts at startup; let them settle.
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            _ = s.core.inner.locator_wake.notified() => {}
            _ = tokio::time::sleep(s.cfg.locator_refresh) => {}
        }
        s.hide_retired_locators().await;
        if let Err(e) = s.publish_locator().await {
            tracing::debug!(error = %e, "locator publish failed");
        }
    }
}

async fn mailbox_loop(s: Arc<Shared>) {
    let mut last_push: Option<tokio::time::Instant> = None;
    loop {
        if last_push.is_none_or(|t| t.elapsed() >= ALLOWLIST_REFRESH) {
            s.push_allowlists().await;
            last_push = Some(tokio::time::Instant::now());
        }
        match s.sync_mailboxes().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(envelopes = n, "fetched from mailboxes"),
            Err(e) => tracing::debug!(error = %e, "mailbox sync failed"),
        }
        tokio::select! {
            _ = tokio::time::sleep(s.cfg.mailbox_poll) => {}
            _ = s.sync_now.notified() => {}
        }
    }
}

fn is_peer(device_key: &[u8; 32], peer: &PeerId) -> bool {
    peer_id_from_device_key(device_key).is_ok_and(|p| p == *peer)
}

fn with_peer(addr: Multiaddr, peer: PeerId) -> Multiaddr {
    if peer_of(&addr).is_some() { addr } else { addr.with(mesh_net::Protocol::P2p(peer)) }
}

impl Shared {
    /// §6.3: overwrite the records under locator secrets we rotated away
    /// from (a contact was blocked) with an empty, newer locator, so the
    /// blocked contact can't read our last address for the rest of the TTL.
    /// Readers look at epochs `e` and `e - 1`; we published `e` and `e + 1`.
    async fn hide_retired_locators(&self) {
        let retired = match self.core.retired_locator_secrets() {
            Ok(r) if !r.is_empty() => r,
            _ => return,
        };
        let Ok(tombstone) = self.core.tombstone_locator() else { return };
        let epoch = locator_epoch(unix_now());
        for ls in retired {
            let mut stored = false;
            for e in [epoch.saturating_sub(1), epoch, epoch + 1] {
                let Ok(value) = seal_locator(&ls, e, &tombstone) else { continue };
                let key = locator_record_key(&ls, e);
                if let Ok(Ok(())) = timeout(REQUEST, self.net.put_record(key.to_vec(), value)).await {
                    stored = true;
                }
            }
            if stored {
                tracing::info!("hid locator records under a retired secret");
                if let Err(e) = self.core.locator_secret_hidden(&ls) {
                    tracing::warn!(error = %e, "could not forget a retired locator secret");
                }
            } else {
                tracing::debug!("could not hide a retired locator yet; will retry");
            }
        }
    }

    async fn publish_locator(&self) -> Result<()> {
        let me = self.net.peer_id();
        let a = self.net.addresses().await?;
        let mut addrs: Vec<Multiaddr> = a.external;
        if self.cfg.publish_listen_addrs {
            addrs.extend(a.listen.into_iter().filter(|m| {
                !m.iter().any(|p| match p {
                    mesh_net::Protocol::Ip4(ip) => ip.is_unspecified(),
                    mesh_net::Protocol::Ip6(ip) => ip.is_unspecified(),
                    _ => false,
                })
            }));
        }
        addrs.extend(a.relayed);
        let mut list: Vec<String> = addrs.into_iter().map(|m| with_peer(m, me).to_string()).collect();
        list.sort();
        list.dedup();
        if list.is_empty() {
            return Err(CoreError::Config("no addresses to publish yet".into()));
        }
        let (loc, ls) = self.core.signed_locator(list)?;
        let epoch = locator_epoch(unix_now());
        let mut stored = false;
        for e in [epoch, epoch + 1] {
            let value = seal_locator(&ls, e, &loc)?;
            let key = locator_record_key(&ls, e);
            match timeout(REQUEST, self.net.put_record(key.to_vec(), value)).await {
                Ok(Ok(())) => stored = true,
                Ok(Err(err)) => tracing::debug!(error = %err, epoch = e, "locator put failed"),
                Err(_) => tracing::debug!(epoch = e, "locator put timed out"),
            }
        }
        if stored {
            tracing::info!(addrs = loc.addrs.len(), "published locator");
            Ok(())
        } else {
            Err(CoreError::Config("no DHT node stored our locator".into()))
        }
    }

    async fn claim_one_time_key(&self, contact: ContactId) -> Option<[u8; 32]> {
        let route = self.core.contact_route(contact).ok()?;
        // Not through Tor: someone is waiting for the contact to be added, and
        // the card has a fallback key for nodes that can't be reached.
        for (i, node, addr) in dial_order(route.mailboxes.iter().map(|m| &m.node_addrs), false) {
            let inbox_id = route.mailboxes[i].inbox_id.clone();
            let req = KeysRequest { auth: None, op: Some(keys_request::Op::Claim(KeysClaim { inbox_id })) };
            let Ok(Ok(r)) = timeout(REQUEST, self.net.keys(node, vec![addr], req)).await else { continue };
            if let Some(otk) = r.one_time_key {
                // The node could hand out anything; only take IK-signed keys.
                if let Ok(k) = verify_one_time_key(&route.identity_key, &otk) {
                    return Some(k);
                }
            }
        }
        None
    }

    /// `peer` is there: send what waits for them, if they are a contact.
    fn send_waiting(&self, peer: PeerId) {
        if let Err(e) = self.core.device_connected(|dk| is_peer(dk, &peer)) {
            tracing::debug!(error = %e, "cannot look up what waits for a peer");
        }
    }

    /// Without a node in between, contacts who wrote while we were offline
    /// still hold their messages and don't know that we are back. Connecting
    /// to them tells them. Returns whether we are connected to any of them.
    async fn greet(&self) -> bool {
        let _one = self.greet_lock.lock().await;
        if !self.transport.tor() {
            return false;
        }
        let routes = self.core.contacts_to_greet(GREET).unwrap_or_else(|e| {
            tracing::debug!(error = %e, "cannot read whom to connect to");
            Vec::new()
        });
        let mut set = JoinSet::new();
        for route in routes {
            let transport = self.transport.clone();
            set.spawn(async move { transport.greet(&route).await });
        }
        let mut met = false;
        while let Some(r) = set.join_next().await {
            met |= r.unwrap_or(false);
        }
        met
    }

    /// Sync with every node we have an account on, all at once: one that
    /// takes long to reach through Tor doesn't hold up the others.
    async fn sync_mailboxes(self: &Arc<Self>) -> Result<usize> {
        let _one = self.sync_lock.lock().await;
        let mut set = JoinSet::new();
        for acct in self.core.mailbox_accounts()? {
            if acct.kind == NodeKind::Own && !self.cfg.own_node_runs.load(Ordering::Relaxed) {
                continue;
            }
            let s = self.clone();
            set.spawn(async move {
                let r = s.sync_one(&acct).await;
                if let Err(e) = s.core.record_node_result(acct.node_id, r.is_ok()) {
                    tracing::debug!(error = %e, "cannot record node uptime");
                }
                r.unwrap_or_else(|e| {
                    tracing::info!(node = ?acct.addrs, error = %e, "mailbox sync failed");
                    0
                })
            });
        }
        let mut total = 0;
        while let Some(r) = set.join_next().await {
            match r {
                Ok(n) => total += n,
                Err(e) => tracing::warn!(error = %e, "mailbox sync task failed"),
            }
        }
        Ok(total)
    }

    /// Forget what failed: retry the outbox and connect to contacts again.
    fn retry_all(&self) -> Result<()> {
        self.transport.clear_cache();
        self.onion_nodes_down.lock().expect("nodes lock").clear();
        self.greet_now.notify_one();
        self.core.on_network_changed()
    }

    /// Connect to a node of ours: at its direct addresses, then through Tor.
    /// Returns its PeerId, the address that works, and how long a request
    /// may take there.
    async fn reach(&self, addrs: &[String]) -> Result<(PeerId, Multiaddr, Duration)> {
        let addrs = addrs.to_vec();
        let order = dial_order([&addrs], self.transport.tor());
        let Some((_, node, first)) = order.first().cloned() else {
            return Err(CoreError::Config(format!("no address to dial in {addrs:?}")));
        };
        let conns = self.net.connections(node).await?;
        if !conns.is_empty() {
            let patience = if conns.iter().any(|c| c.tor()) { ONION_REQUEST } else { REQUEST };
            return Ok((node, first, patience));
        }
        let mut why = Vec::new();
        for (_, _, addr) in order.into_iter().filter(|(_, n, _)| *n == node) {
            let onion = is_onion(&addr);
            if onion {
                let down = self.onion_nodes_down.lock().expect("nodes lock");
                if down.get(&node).is_some_and(|t| t.elapsed() < ONION_NODE_BACKOFF) {
                    why.push("onion address recently unreachable".into());
                    continue;
                }
            }
            let patience = if onion { ONION_REQUEST } else { REQUEST };
            let network = self.transport.network();
            match timeout(patience, self.net.dial(node, vec![addr.clone()])).await {
                Ok(Ok(())) => {
                    self.onion_nodes_down.lock().expect("nodes lock").remove(&node);
                    return Ok((node, addr, patience));
                }
                Ok(Err(e)) => why.push(e.to_string()),
                Err(_) => why.push("dial timed out".into()),
            }
            // A try that began before the network changed says nothing now.
            if onion && self.transport.network() == network {
                self.onion_nodes_down.lock().expect("nodes lock").insert(node, Instant::now());
            }
        }
        Err(CoreError::Config(why.join("; ")))
    }

    async fn sync_one(&self, acct: &MailboxAccount) -> Result<usize> {
        let (node, addr, patience) = self.reach(&acct.addrs).await?;
        let call = |op: mailbox_request::Op| {
            let req = signed_mailbox_request(&acct.mok, &node, op, unix_now());
            let addr = addr.clone();
            async move {
                match timeout(patience, self.net.mailbox(node, vec![addr], req)).await {
                    Ok(r) => Ok(r?),
                    Err(_) => Err(CoreError::Config("mailbox request timed out".into())),
                }
            }
        };
        let expect_ok = |r: &mesh_proto::MailboxResponse, what: &str| {
            if r.status() == MbxStatus::MbxOk {
                Ok(())
            } else {
                Err(CoreError::Config(format!("{what}: {:?} {}", r.status(), r.error)))
            }
        };

        if !acct.registered {
            let push_endpoint = self.core.push_endpoint()?.unwrap_or_default();
            // §7.6.4: a proof reveals our IK to the node, so it goes only to
            // our own nodes, or to a contact's node that asks for it.
            let proof = || self.core.friend_proof(&node.to_bytes(), &acct.mok.public()).map(Some);
            let mut friend = if matches!(acct.kind, NodeKind::Paired | NodeKind::Own) { proof()? } else { None };
            let register = |push_endpoint: String, friend| {
                call(mailbox_request::Op::Register(MbxRegister { push_endpoint, friend }))
            };
            let mut r = register(push_endpoint.clone(), friend.clone()).await?;
            if r.status() == MbxStatus::MbxFriendsOnly && friend.is_none() && acct.kind == NodeKind::Contact {
                friend = proof()?;
                r = register(push_endpoint.clone(), friend.clone()).await?;
            }
            if r.status() == MbxStatus::MbxBadRequest && !push_endpoint.is_empty() {
                // The node won't take this endpoint (e.g. plain HTTP); mail
                // must still work, so register without push.
                tracing::info!(node = %addr, error = %r.error, "node refused our push endpoint");
                r = register(String::new(), friend).await?;
            }
            expect_ok(&r, "register")?;
            if !self.core.set_mailbox_push(acct.node_id, r.push, &push_endpoint)? {
                // The endpoint changed meanwhile: the sync it triggered
                // (or the next one) registers the new one.
                tracing::info!(node = %addr, "push endpoint changed during register; registering again");
                self.sync_now.notify_one();
            }
        }
        for inbox in &acct.to_create {
            let r = call(mailbox_request::Op::CreateInbox(MbxCreateInbox { inbox_id: inbox.to_vec() })).await?;
            if matches!(r.status(), MbxStatus::MbxNotRegistered | MbxStatus::MbxFriendsOnly) {
                // The node lost our account (e.g. a wiped disk): register again next time.
                self.core.set_mailbox_registered(acct.node_id, false)?;
            }
            expect_ok(&r, "create inbox")?;
            self.core.inbox_synced(inbox, false)?;
        }
        for inbox in &acct.to_delete {
            let r = call(mailbox_request::Op::DeleteInbox(MbxDeleteInbox { inbox_id: inbox.to_vec() })).await?;
            expect_ok(&r, "delete inbox")?;
            self.core.inbox_synced(inbox, true)?;
        }

        let first = self.keys_checked.lock().expect("keys lock").insert(acct.node_id);
        if first && let Err(e) = self.top_up_keys(acct, node, &addr, patience).await {
            self.keys_checked.lock().expect("keys lock").remove(&acct.node_id);
            tracing::info!(error = %e, "one-time key upload failed");
        }

        // Every round has to bring something new: a faulty node that ignores
        // our deletes, or says "more" without giving any, isn't asked forever.
        let mut handled = HashSet::new();
        loop {
            let list = call(mailbox_request::Op::List(MbxList { since: 0, limit: 100 })).await?;
            if list.status() == MbxStatus::MbxFriendsOnly {
                // The node switched to `friends` scope after we registered
                // without a proof: register again next time.
                self.core.set_mailbox_registered(acct.node_id, false)?;
            }
            expect_ok(&list, "list")?;
            if list.items.is_empty() {
                break;
            }
            let ids: Vec<u64> = list.items.iter().map(|i| i.id).collect();
            let fetched = call(mailbox_request::Op::Fetch(MbxFetch { ids })).await?;
            expect_ok(&fetched, "fetch")?;
            let mut done = Vec::new();
            let mut stalled = false;
            for item in fetched.items {
                match self.core.receive(&item.envelope) {
                    Ok(_) => {}
                    // A local failure (disk, database): the envelope is fine,
                    // so leave it on the node and try again on the next sync.
                    Err(e) if e.is_local() => {
                        tracing::warn!(id = item.id, error = %e, "keeping mailbox envelope for a retry");
                        stalled = true;
                        break;
                    }
                    // Undecryptable now means undecryptable forever; don't loop on it.
                    Err(e) => tracing::info!(id = item.id, error = %e, "discarding mailbox envelope"),
                }
                done.push(item.id);
            }
            let news = done.iter().filter(|id| handled.insert(**id)).count();
            if !done.is_empty() {
                expect_ok(&call(mailbox_request::Op::Delete(MbxDelete { ids: done })).await?, "delete")?;
            }
            if stalled || news == 0 || (!list.more && !fetched.more) {
                break;
            }
        }
        Ok(handled.len())
    }

    fn next_admin_ts(&self) -> u64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let prev = self.admin_ts.fetch_max(now, Ordering::SeqCst);
        if prev >= now { self.admin_ts.fetch_add(1, Ordering::SeqCst) + 1 } else { now }
    }

    /// One signed `/mesh/admin` request; an error unless the node says OK.
    async fn admin_call(
        &self,
        node: PeerId,
        addrs: Vec<Multiaddr>,
        op: admin_request::Op,
        pair_secret: Option<&[u8]>,
    ) -> Result<AdminResponse> {
        let req = self.core.admin_request(&node.to_bytes(), op, self.next_admin_ts(), pair_secret)?;
        let r = match timeout(REQUEST, self.net.admin(node, addrs, req)).await {
            Ok(r) => r?,
            Err(_) => return Err(CoreError::Config("node did not answer".into())),
        };
        if r.status() != MbxStatus::MbxOk {
            return Err(CoreError::Config(format!("node: {:?} {}", r.status(), r.error)));
        }
        Ok(r)
    }

    /// A node we administer: its PeerId and address.
    fn paired(&self, node_id: i64) -> Result<(PeerId, Multiaddr)> {
        let n = self
            .core
            .nodes()?
            .into_iter()
            .find(|n| n.id == node_id && n.kind == NodeKind::Paired)
            .ok_or_else(|| CoreError::Config("not a node we paired".into()))?;
        let addr: Multiaddr = n.addr.parse().map_err(|_| CoreError::Config(format!("bad node address {}", n.addr)))?;
        let peer = peer_of(&addr).ok_or_else(|| CoreError::Config("node address lacks /p2p/".into()))?;
        Ok((peer, addr))
    }

    async fn push_allowlist(&self, node: PeerId, addr: Multiaddr) -> Result<()> {
        let contacts = self
            .core
            .allowlist()?
            .into_iter()
            .map(|(ik, dk)| AllowedContact { identity_key: ik.to_vec(), device_key: dk.map(|d| d.to_vec()).unwrap_or_default() })
            .collect();
        let op = admin_request::Op::Allowlist(AdmSetAllowlist { contacts });
        self.admin_call(node, vec![addr], op, None).await.map(drop)
    }

    /// Send our allowlist to every node we administer (§7.6.4).
    async fn push_allowlists(&self) {
        let Ok(nodes) = self.core.nodes() else { return };
        for n in nodes.into_iter().filter(|n| n.enabled && n.kind == NodeKind::Paired) {
            let Ok((node, addr)) = self.paired(n.id) else { continue };
            if let Err(e) = self.push_allowlist(node, addr).await {
                tracing::info!(node = %n.addr, error = %e, "allowlist push failed");
            }
        }
    }

    async fn top_up_keys(&self, acct: &MailboxAccount, node: PeerId, addr: &Multiaddr, patience: Duration) -> Result<()> {
        let send = |upload: KeysUpload| {
            let req = signed_keys_request(&acct.mok, &node, keys_request::Op::Upload(upload), unix_now());
            let addr = addr.clone();
            async move {
                match timeout(patience, self.net.keys(node, vec![addr], req)).await {
                    Ok(r) => Ok::<_, CoreError>(r?),
                    Err(_) => Err(CoreError::Config("keys request timed out".into())),
                }
            }
        };
        // An empty upload refreshes the fallback key and tells us what is left.
        let (_, fallback) = self.core.one_time_keys_for_upload(0)?;
        let r = send(KeysUpload { one_time_keys: Vec::new(), fallback: Some(fallback) }).await?;
        if r.status() != MbxStatus::MbxOk {
            return Err(CoreError::Config(format!("keys: {:?} {}", r.status(), r.error)));
        }
        let want = self.cfg.one_time_keys.saturating_sub(r.remaining);
        if want >= self.cfg.one_time_keys / 4 && want > 0 {
            let (keys, fallback) = self.core.one_time_keys_for_upload(want as usize)?;
            let r = send(KeysUpload { one_time_keys: keys, fallback: Some(fallback) }).await?;
            tracing::info!(held = r.remaining, "uploaded one-time keys");
        }
        Ok(())
    }
}
