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
//!   dedicated node, and `FriendProof`s for `friends`-scoped mailboxes.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mesh_crypto::{decode_node_pairing, locator_epoch, locator_record_key, seal_locator, verify_one_time_key};
use mesh_net::mailbox::{signed_keys_request, signed_mailbox_request};
use mesh_net::{Multiaddr, NetConfig, NetEvent, NetHandle, PeerId, peer_of};
use mesh_proto::{
    AdmPair, AdmSetAllowlist, AdmSetScope, AdmStats, AdmUnpair, AdminResponse, AllowedContact, ChunkResponse,
    KeysClaim, KeysRequest, KeysUpload, MbxCreateInbox, MbxDelete, MbxDeleteInbox, MbxFetch, MbxList, MbxRegister,
    MbxStatus, MsgAck, NodeScope, NodeStats, admin_request, keys_request, mailbox_request,
};
use mesh_store::NodeKind;
use mesh_store::{ContactId, Store};
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;
use tokio::time::timeout;

pub use crate::wire::Path;
use crate::wire::{NetTransport, Policy, dial_order};
use crate::{Config, CoreError, Inbound, MailboxAccount, MeshCore, Result};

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
        }
    }
}

const REQUEST: Duration = Duration::from_secs(15);
/// How much longer a wake-up waits for sends that may go through Tor: every
/// direct address has to fail first, and then Tor to start.
const WAKE_TOR: Duration = Duration::from_secs(120);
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
    sync_lock: Mutex<HashSet<i64>>,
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
        let (net, events) = mesh_net::spawn(&identity.dk_secret, cfg.net.clone())?;
        let policy =
            Policy { tor: cfg.net.tor.is_some(), force_relay: cfg.force_relay, force_mailbox: cfg.force_mailbox };
        let transport = NetTransport::new(net.clone(), policy);
        let core = MeshCore::open(store, Arc::new(transport.clone()), cfg.core.clone())?;

        let shared = Arc::new(Shared {
            core,
            net,
            transport,
            cfg,
            addresses_changed: Notify::new(),
            sync_now: Notify::new(),
            sync_lock: Mutex::new(HashSet::new()),
            admin_ts: AtomicU64::new(0),
        });
        let tasks = vec![
            tokio::spawn(event_loop(shared.clone(), events)),
            tokio::spawn(locator_loop(shared.clone())),
            tokio::spawn(mailbox_loop(shared.clone())),
            tokio::spawn(relay_loop(shared.clone(), nodes)),
            tokio::spawn(crate::transfer::run(shared.clone())),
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
        self.shared.core.establish_session(id, otk)?;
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

    /// Set or clear the UnifiedPush endpoint our mailboxes wake (§7.5). If it
    /// changed, every node is told on a mailbox sync that starts right away.
    pub fn set_push_endpoint(&self, endpoint: Option<&str>) -> Result<()> {
        if self.shared.core.set_push_endpoint(endpoint)? {
            self.shared.sync_now.notify_one();
        }
        Ok(())
    }

    /// Woken by a push or the periodic job (§7.5, §10.1 `on_wake`): fetch
    /// from every mailbox, then give the outbox (receipts, replies) up to
    /// `drain` to get out, or longer while one may still go through Tor.
    /// Waits for a sync already running, so everything
    /// on the nodes is stored when this returns. Returns how many envelopes
    /// this call fetched (a concurrent sync may have taken the rest).
    pub async fn wake(&self, drain: Duration) -> Result<usize> {
        let n = self.shared.sync_mailboxes().await?;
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
    /// outbox and republish.
    pub fn on_network_changed(&self) -> Result<()> {
        self.shared.transport.clear_cache();
        self.shared.addresses_changed.notify_one();
        self.shared.core.on_network_changed()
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
                let ack = match s.core.receive(&envelope.encode_to_vec()) {
                    Ok(Inbound::Accepted | Inbound::Duplicate | Inbound::Dropped | Inbound::Held) => MsgAck { ok: true, error: String::new() },
                    Err(e) => {
                        tracing::info!(%peer, error = %e, "rejected direct envelope");
                        MsgAck { ok: false, error: "rejected".into() }
                    }
                };
                reply.send(ack);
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

    async fn sync_mailboxes(&self) -> Result<usize> {
        let mut keys_checked = self.sync_lock.lock().await;
        let mut total = 0;
        for acct in self.core.mailbox_accounts()? {
            let r = self.sync_one(&acct, &mut keys_checked).await;
            if let Err(e) = self.core.record_node_result(acct.node_id, r.is_ok()) {
                tracing::debug!(error = %e, "cannot record node uptime");
            }
            match r {
                Ok(n) => total += n,
                Err(e) => tracing::info!(node = %acct.addr, error = %e, "mailbox sync failed"),
            }
        }
        Ok(total)
    }

    async fn sync_one(&self, acct: &MailboxAccount, keys_checked: &mut HashSet<i64>) -> Result<usize> {
        let addr: Multiaddr = acct.addr.parse().map_err(|_| CoreError::Config(format!("bad node address {}", acct.addr)))?;
        let node = peer_of(&addr).ok_or_else(|| CoreError::Config(format!("node address lacks /p2p/: {}", acct.addr)))?;
        let call = |op: mailbox_request::Op| {
            let req = signed_mailbox_request(&acct.mok, &node, op, unix_now());
            let addr = addr.clone();
            async move {
                match timeout(REQUEST, self.net.mailbox(node, vec![addr], req)).await {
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
                tracing::info!(node = %acct.addr, error = %r.error, "node refused our push endpoint");
                r = register(String::new(), friend).await?;
            }
            expect_ok(&r, "register")?;
            if !self.core.set_mailbox_push(acct.node_id, r.push, &push_endpoint)? {
                // The endpoint changed meanwhile: the sync it triggered
                // (or the next one) registers the new one.
                tracing::info!(node = %acct.addr, "push endpoint changed during register; registering again");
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

        if keys_checked.insert(acct.node_id)
            && let Err(e) = self.top_up_keys(acct, node, &addr).await {
                keys_checked.remove(&acct.node_id);
                tracing::info!(error = %e, "one-time key upload failed");
            }

        let mut processed = 0;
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
            if !done.is_empty() {
                processed += done.len();
                expect_ok(&call(mailbox_request::Op::Delete(MbxDelete { ids: done })).await?, "delete")?;
            }
            if stalled || (!list.more && !fetched.more) {
                break;
            }
        }
        Ok(processed)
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

    async fn top_up_keys(&self, acct: &MailboxAccount, node: PeerId, addr: &Multiaddr) -> Result<()> {
        let send = |upload: KeysUpload| {
            let req = signed_keys_request(&acct.mok, &node, keys_request::Op::Upload(upload), unix_now());
            let addr = addr.clone();
            async move {
                match timeout(REQUEST, self.net.keys(node, vec![addr], req)).await {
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
