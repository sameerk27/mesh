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
//!   [`crate::transfer`]).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mesh_crypto::{locator_epoch, locator_record_key, seal_locator, verify_one_time_key};
use mesh_net::mailbox::{signed_keys_request, signed_mailbox_request};
use mesh_net::{Multiaddr, NetConfig, NetEvent, NetHandle, PeerId, peer_of};
use mesh_proto::{
    ChunkResponse, KeysClaim, KeysRequest, KeysUpload, MbxCreateInbox, MbxDelete, MbxDeleteInbox, MbxFetch, MbxList,
    MbxRegister, MbxStatus, MsgAck, keys_request, mailbox_request,
};
use mesh_store::{ContactId, Store};
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;
use tokio::time::timeout;

pub use crate::wire::Path;
use crate::wire::{NetTransport, Policy};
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
        let nodes: Vec<Multiaddr> = store
            .db()
            .nodes()?
            .into_iter()
            .filter(|n| n.enabled)
            .filter_map(|n| n.addr.parse().ok())
            .filter(|a| peer_of(a).is_some())
            .collect();
        for n in &nodes {
            if !cfg.net.bootstrap.contains(n) {
                cfg.net.bootstrap.push(n.clone());
            }
        }
        if cfg.force_relay {
            cfg.net.dcutr = false;
            cfg.net.mdns = false;
        }
        let (net, events) = mesh_net::spawn(&identity.dk_secret, cfg.net.clone())?;
        let policy = Policy { force_relay: cfg.force_relay, force_mailbox: cfg.force_mailbox };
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
        Ok(id)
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
    /// `drain` to get out. Waits for a sync already running, so everything
    /// on the nodes is stored when this returns. Returns how many envelopes
    /// this call fetched (a concurrent sync may have taken the rest).
    pub async fn wake(&self, drain: Duration) -> Result<usize> {
        let n = self.shared.sync_mailboxes().await?;
        self.wait_outbox_empty(drain).await;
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
                    Ok(Inbound::Accepted | Inbound::Duplicate | Inbound::Dropped) => MsgAck { ok: true, error: String::new() },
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
            _ = tokio::time::sleep(s.cfg.locator_refresh) => {}
        }
        if let Err(e) = s.publish_locator().await {
            tracing::debug!(error = %e, "locator publish failed");
        }
    }
}

async fn mailbox_loop(s: Arc<Shared>) {
    loop {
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
        for mb in &route.mailboxes {
            for addr in &mb.node_addrs {
                let Ok(addr) = addr.parse::<Multiaddr>() else { continue };
                let Some(node) = peer_of(&addr) else { continue };
                let req = KeysRequest {
                    auth: None,
                    op: Some(keys_request::Op::Claim(KeysClaim { inbox_id: mb.inbox_id.clone() })),
                };
                let Ok(Ok(r)) = timeout(REQUEST, self.net.keys(node, vec![addr], req)).await else { continue };
                if let Some(otk) = r.one_time_key {
                    // The node could hand out anything; only take IK-signed keys.
                    if let Ok(k) = verify_one_time_key(&route.identity_key, &otk) {
                        return Some(k);
                    }
                }
            }
        }
        None
    }

    async fn sync_mailboxes(&self) -> Result<usize> {
        let mut keys_checked = self.sync_lock.lock().await;
        let mut total = 0;
        for acct in self.core.mailbox_accounts()? {
            match self.sync_one(&acct, &mut keys_checked).await {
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
            let mut r = call(mailbox_request::Op::Register(MbxRegister { push_endpoint: push_endpoint.clone() })).await?;
            if r.status() == MbxStatus::MbxBadRequest && !push_endpoint.is_empty() {
                // The node won't take this endpoint (e.g. plain HTTP); mail
                // must still work, so register without push.
                tracing::info!(node = %acct.addr, error = %r.error, "node refused our push endpoint");
                r = call(mailbox_request::Op::Register(MbxRegister::default())).await?;
            }
            expect_ok(&r, "register")?;
            self.core.set_mailbox_push(acct.node_id, r.push)?;
        }
        for inbox in &acct.to_create {
            let r = call(mailbox_request::Op::CreateInbox(MbxCreateInbox { inbox_id: inbox.to_vec() })).await?;
            if r.status() == MbxStatus::MbxNotRegistered {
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
            expect_ok(&list, "list")?;
            if list.items.is_empty() {
                break;
            }
            let ids: Vec<u64> = list.items.iter().map(|i| i.id).collect();
            let fetched = call(mailbox_request::Op::Fetch(MbxFetch { ids })).await?;
            expect_ok(&fetched, "fetch")?;
            let mut done = Vec::new();
            for item in fetched.items {
                match self.core.receive(&item.envelope) {
                    Ok(_) => {}
                    // Undecryptable now means undecryptable forever; don't loop on it.
                    Err(e) => tracing::info!(id = item.id, error = %e, "discarding mailbox envelope"),
                }
                done.push(item.id);
            }
            if done.is_empty() {
                break;
            }
            processed += done.len();
            expect_ok(&call(mailbox_request::Op::Delete(MbxDelete { ids: done })).await?, "delete")?;
            if !list.more && !fetched.more {
                break;
            }
        }
        Ok(processed)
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
