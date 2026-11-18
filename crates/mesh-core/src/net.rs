//! The libp2p side of the core (P3): a [`Transport`] that runs the sender's
//! delivery algorithm (PROTOCOL.md §6.4), and a [`Client`] that keeps a device
//! reachable: relay reservations on our nodes, locator records in the DHT
//! (§6.3), direct envelopes handed to [`MeshCore::receive`], and mailbox
//! sync (§7.2–7.3: register, create and delete inboxes, list, fetch, delete).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libp2p::multiaddr::Protocol;
use mesh_crypto::{MailboxKey, locator_epoch, locator_record_key, open_locator};
use mesh_net::mailbox::signed_mailbox_request;
use mesh_net::{Multiaddr, NetConfig, NetEvent, NetHandle, PeerId, is_relayed, peer_id_from_device_key, peer_of};
use mesh_proto::{
    ChunkResponse, Envelope, KeysResponse, Locator, MailboxRequest, MailboxResponse, MbxCreateInbox,
    MbxDelete, MbxDeleteInbox, MbxDeposit, MbxFetch, MbxList, MbxRegister, MbxStatus, Message, MsgAck,
    mailbox_request::Op,
};
use mesh_store::Store;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

use crate::core::{Config, MeshCore};
use crate::transport::{BoxFuture, Delivery, Route, Transport, TransportError};
use crate::{CoreError, Result};

/// §6.4 step 2a: timeout for direct addresses.
const DIRECT_DIAL_TIMEOUT: Duration = Duration::from_secs(3);
/// §6.4 step 2b: a relayed dial needs the relay hop plus the circuit.
const RELAY_DIAL_TIMEOUT: Duration = Duration::from_secs(15);
/// §6.4 step 2: locator records are cached for at most 10 minutes.
const LOCATOR_CACHE: Duration = Duration::from_secs(600);
/// §6.3: republish at least every 6 hours while running.
const REPUBLISH: Duration = Duration::from_secs(6 * 3600);
/// Wait this long after an address change before publishing, so a burst of
/// changes (listeners coming up, reservations accepted) yields one record.
const PUBLISH_DEBOUNCE: Duration = Duration::from_secs(2);
/// How often to check that each node still holds a relay reservation for us.
const RESERVATION_CHECK: Duration = Duration::from_secs(60);
/// Retry delay while a reservation is missing.
const RESERVATION_RETRY: Duration = Duration::from_secs(3);

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn net_err(e: impl std::fmt::Display) -> CoreError {
    CoreError::Net(e.to_string())
}

/// Switches for testing each delivery path on its own (BUILD_PLAN.md P3).
#[derive(Debug, Clone, Default)]
pub struct PathOptions {
    /// Never use or advertise a direct path: publish only relay circuit
    /// addresses, skip direct dials, and turn off mDNS and hole punching.
    pub force_relay: bool,
    /// Skip §6.4 steps 1–2 and always deposit at a mailbox.
    pub force_mailbox: bool,
}

/// Client settings.
#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub net: NetConfig,
    pub core: Config,
    pub paths: PathOptions,
    /// Keep a relay reservation on every enabled node, so contacts can reach
    /// us through it. Off for one-shot commands that only send.
    pub reserve_relays: bool,
    /// Publish our locator record whenever our addresses change.
    pub publish_locator: bool,
    /// How often to poll our mailboxes; `None` to poll only on demand.
    pub mailbox_poll: Option<Duration>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            net: NetConfig::client(),
            core: Config::default(),
            paths: PathOptions::default(),
            reserve_relays: true,
            publish_locator: true,
            mailbox_poll: Some(Duration::from_secs(30)),
        }
    }
}

// ───────────── transport: §6.4 ─────────────

struct TransportInner {
    net: NetHandle,
    paths: PathOptions,
    /// Verified locators by contact IK, with the time they were fetched.
    locators: Mutex<HashMap<[u8; 32], (Instant, Locator)>>,
    /// The path of the last successful send, by contact IK.
    last: Mutex<HashMap<[u8; 32], Delivery>>,
}

/// The libp2p [`Transport`].
#[derive(Clone)]
pub struct NetTransport(Arc<TransportInner>);

impl NetTransport {
    pub fn new(net: NetHandle, paths: PathOptions) -> Self {
        Self(Arc::new(TransportInner {
            net,
            paths,
            locators: Mutex::new(HashMap::new()),
            last: Mutex::new(HashMap::new()),
        }))
    }

    /// How the last envelope to this contact (by IK) left, if any did.
    pub fn last_delivery(&self, identity_key: &[u8; 32]) -> Option<Delivery> {
        self.0.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(identity_key).copied()
    }
}

impl Transport for NetTransport {
    fn send(&self, route: Route, envelope: Vec<u8>) -> BoxFuture<Result<Delivery, TransportError>> {
        let inner = self.0.clone();
        Box::pin(async move {
            let ik = route.identity_key;
            let r = inner.deliver(route, envelope).await;
            if let Ok(d) = r {
                inner.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(ik, d);
            }
            r
        })
    }
}

impl TransportInner {
    async fn deliver(&self, route: Route, bytes: Vec<u8>) -> Result<Delivery, TransportError> {
        let envelope =
            Envelope::decode(bytes.as_slice()).map_err(|_| TransportError::Rejected("not an envelope".into()))?;
        let mut why: Vec<String> = Vec::new();

        if !self.paths.force_mailbox
            && let Some(d) = self.direct_or_relay(&route, &envelope, &mut why).await { return Ok(d) }

        // Step 3: the first mailbox that accepts.
        for mbx in &route.mailboxes {
            for addr in &mbx.node_addrs {
                let Ok(addr) = addr.parse::<Multiaddr>() else {
                    why.push(format!("bad node address {addr}"));
                    continue;
                };
                let Some(node) = peer_of(&addr) else {
                    why.push(format!("node address without /p2p: {addr}"));
                    continue;
                };
                let req = MailboxRequest {
                    auth: None,
                    op: Some(Op::Deposit(MbxDeposit { inbox_id: mbx.inbox_id.clone(), envelope: bytes.clone() })),
                };
                match self.net.mailbox(node, vec![addr], req).await {
                    Ok(r) if r.status() == MbxStatus::MbxOk => {
                        tracing::info!(%node, "deposited at mailbox");
                        return Ok(Delivery::Mailbox);
                    }
                    // Includes NoSuchInbox: the recipient may simply not have
                    // synced the inbox yet, so this stays retryable.
                    Ok(r) => why.push(format!("mailbox {node}: {:?} {}", r.status(), r.error)),
                    Err(e) => why.push(format!("mailbox {node}: {e}")),
                }
            }
        }
        if route.mailboxes.is_empty() {
            why.push("contact has no mailboxes".into());
        }
        Err(TransportError::Unreachable(why.join("; ")))
    }

    /// §6.4 steps 1–2. `None` if neither path got an ACK.
    async fn direct_or_relay(&self, route: &Route, envelope: &Envelope, why: &mut Vec<String>) -> Option<Delivery> {
        let peer = match peer_id_from_device_key(&route.device_key) {
            Ok(p) => p,
            Err(e) => {
                why.push(format!("device key: {e}"));
                return None;
            }
        };

        // Step 1: a live connection.
        if let Some(d) = self.over_existing(peer, envelope, why).await {
            return Some(d);
        }

        // Step 2: locator record.
        let loc = match self.locate(route).await {
            Ok(Some(l)) => l,
            Ok(None) => {
                why.push("no locator record".into());
                return None;
            }
            Err(e) => {
                why.push(format!("locator lookup: {e}"));
                return None;
            }
        };
        // A newer DK in a record signed by IK means the contact rotated (§4.1).
        let peer = peer_id_from_device_key(&loc.device_key).unwrap_or(peer);
        if peer != peer_id_from_device_key(&route.device_key).unwrap_or(peer)
            && let Some(d) = self.over_existing(peer, envelope, why).await {
                return Some(d);
            }
        let (relayed, direct): (Vec<Multiaddr>, Vec<Multiaddr>) =
            loc.addrs.iter().filter_map(|a| a.parse::<Multiaddr>().ok()).partition(is_relayed);

        // 2a: direct addresses.
        if !self.paths.force_relay && !direct.is_empty() {
            match tokio::time::timeout(DIRECT_DIAL_TIMEOUT, self.net.dial(peer, direct)).await {
                Ok(Ok(())) => {
                    if let Some(d) = self.over_existing(peer, envelope, why).await {
                        return Some(d);
                    }
                }
                Ok(Err(e)) => why.push(format!("direct dial: {e}")),
                Err(_) => why.push("direct dial: timed out".into()),
            }
        }
        // 2b: relay circuits. DCUtR may upgrade the connection in the background.
        if !relayed.is_empty() {
            match tokio::time::timeout(RELAY_DIAL_TIMEOUT, self.net.dial(peer, relayed)).await {
                Ok(Ok(())) => {
                    if let Some(d) = self.over_existing(peer, envelope, why).await {
                        return Some(d);
                    }
                }
                Ok(Err(e)) => why.push(format!("relay dial: {e}")),
                Err(_) => why.push("relay dial: timed out".into()),
            }
        }
        // The record led nowhere; look it up afresh next time.
        self.forget(&route.identity_key);
        None
    }

    /// `/mesh/msg` over a connection we already have, if any.
    async fn over_existing(&self, peer: PeerId, envelope: &Envelope, why: &mut Vec<String>) -> Option<Delivery> {
        let conns = self.net.connections(peer).await.ok()?;
        if conns.is_empty() {
            return None;
        }
        let relayed = conns.iter().all(|c| c.relayed);
        if self.paths.force_relay && !relayed {
            why.push("only a direct connection is open and --force-relay is set".into());
            return None;
        }
        match self.net.send_envelope(peer, Vec::new(), envelope.clone()).await {
            Ok(ack) if ack.ok => {
                // Recheck: hole punching may have upgraded the connection meanwhile.
                let now_relayed = self
                    .net
                    .connections(peer)
                    .await
                    .map(|c| !c.is_empty() && c.iter().all(|c| c.relayed))
                    .unwrap_or(relayed);
                let d = if now_relayed { Delivery::Relay } else { Delivery::Direct };
                tracing::info!(%peer, path = ?d, "delivered to device");
                Some(d)
            }
            Ok(ack) => {
                why.push(format!("peer refused: {}", ack.error));
                None
            }
            Err(e) => {
                why.push(format!("/mesh/msg: {e}"));
                None
            }
        }
    }

    fn forget(&self, ik: &[u8; 32]) {
        self.locators.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(ik);
    }

    /// The contact's newest valid locator for today's epoch (§6.3).
    async fn locate(&self, route: &Route) -> Result<Option<Locator>> {
        {
            let cache = self.locators.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((at, loc)) = cache.get(&route.identity_key)
                && at.elapsed() < LOCATOR_CACHE {
                    return Ok(Some(loc.clone()));
                }
        }
        let epoch = locator_epoch(now_secs());
        let key = locator_record_key(&route.locator_secret, epoch);
        let values = self.net.get_record(key.to_vec()).await.map_err(net_err)?;
        // DHT nodes can return anything: keep only records signed by the contact's IK.
        let best = values
            .iter()
            .filter_map(|v| open_locator(&route.locator_secret, epoch, &route.identity_key, v).ok())
            .max_by_key(|l| l.published_at);
        if let Some(l) = &best {
            self.locators
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(route.identity_key, (Instant::now(), l.clone()));
        }
        Ok(best)
    }
}

// ───────────── client ─────────────

/// A running device: the core plus its network.
pub struct Client {
    core: Arc<MeshCore>,
    transport: NetTransport,
    net: NetHandle,
    nodes: Vec<Multiaddr>,
    paths: PathOptions,
    publish: Arc<Notify>,
    tasks: Vec<JoinHandle<()>>,
}

/// The enabled nodes in the store, parsed. Each must end in `/p2p/<PeerId>`.
fn enabled_nodes(store: &Store) -> Result<Vec<Multiaddr>> {
    let mut out = Vec::new();
    for n in store.db().nodes()?.into_iter().filter(|n| n.enabled) {
        match n.addr.parse::<Multiaddr>() {
            Ok(a) if peer_of(&a).is_some() => out.push(a),
            _ => tracing::warn!(addr = %n.addr, "skipping node: not a multiaddr ending in /p2p/<PeerId>"),
        }
    }
    Ok(out)
}

impl Client {
    /// Open the core on `store` (which must hold an identity) and bring up
    /// the network. Call inside a Tokio runtime.
    pub fn start(store: Store, mut opts: ClientOptions) -> Result<Self> {
        let identity = store.db().identity()?.ok_or(CoreError::NoIdentity)?;
        let nodes = enabled_nodes(&store)?;
        opts.net.bootstrap = nodes.clone();
        if opts.paths.force_relay {
            opts.net.mdns = false;
            opts.net.dcutr = false;
        }
        let (net, events) = mesh_net::spawn(&identity.dk_secret, opts.net.clone()).map_err(net_err)?;
        let transport = NetTransport::new(net.clone(), opts.paths.clone());
        let core = Arc::new(MeshCore::open(store, Arc::new(transport.clone()), opts.core.clone())?);
        let publish = Arc::new(Notify::new());

        let mut client = Self { core, transport, net, nodes, paths: opts.paths.clone(), publish, tasks: Vec::new() };
        client.tasks.push(tokio::spawn(event_loop(client.core.clone(), events, client.publish.clone())));
        if opts.reserve_relays {
            client.tasks.push(tokio::spawn(keep_reservations(client.net.clone(), client.nodes.clone())));
        }
        if opts.publish_locator {
            client.tasks.push(tokio::spawn(publisher(
                client.core.clone(),
                client.net.clone(),
                client.paths.clone(),
                client.publish.clone(),
            )));
        }
        if let Some(every) = opts.mailbox_poll {
            let (core, net) = (client.core.clone(), client.net.clone());
            client.tasks.push(tokio::spawn(async move {
                let mut tick = tokio::time::interval(every);
                loop {
                    tick.tick().await;
                    match sync_mailboxes(&core, &net).await {
                        Ok(0) => {}
                        Ok(n) => tracing::info!(received = n, "fetched from mailboxes"),
                        Err(e) => tracing::warn!(error = %e, "mailbox sync failed"),
                    }
                }
            }));
        }
        Ok(client)
    }

    pub fn core(&self) -> &Arc<MeshCore> {
        &self.core
    }

    /// How the last envelope to this contact (by IK) left, if any did.
    pub fn last_delivery(&self, identity_key: &[u8; 32]) -> Option<Delivery> {
        self.transport.last_delivery(identity_key)
    }

    pub fn net(&self) -> &NetHandle {
        &self.net
    }

    pub fn peer_id(&self) -> PeerId {
        self.net.peer_id()
    }

    /// One mailbox round: register, sync inboxes, fetch and process new
    /// envelopes. Returns how many envelopes were processed.
    pub async fn sync_mailboxes(&self) -> Result<usize> {
        sync_mailboxes(&self.core, &self.net).await
    }

    /// Publish our locator now. Returns the addresses published.
    pub async fn publish_locator(&self) -> Result<Vec<String>> {
        publish_locator(&self.core, &self.net, &self.paths).await
    }

    /// Wait until every enabled node holds a relay reservation for us, or
    /// `timeout` passes. Returns the circuit addresses we have.
    pub async fn wait_for_reservations(&self, timeout: Duration) -> Vec<Multiaddr> {
        let deadline = Instant::now() + timeout;
        loop {
            let relayed = self.net.addresses().await.map(|a| a.relayed).unwrap_or_default();
            if relayed.len() >= self.nodes.len() || Instant::now() >= deadline {
                return relayed;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Stop background work and the outbox worker. Queued envelopes stay in
    /// the store for the next run.
    pub async fn shutdown(self) {
        for t in &self.tasks {
            t.abort();
        }
        self.core.shutdown().await;
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// Inbound requests: envelopes go to the core; everything else is refused.
async fn event_loop(core: Arc<MeshCore>, mut events: mpsc::Receiver<NetEvent>, publish: Arc<Notify>) {
    while let Some(ev) = events.recv().await {
        match ev {
            NetEvent::Envelope { peer, envelope, reply } => {
                let ack = match core.receive(&envelope.encode_to_vec()) {
                    Ok(r) => {
                        tracing::debug!(%peer, outcome = ?r, "direct envelope");
                        MsgAck { ok: true, error: String::new() }
                    }
                    Err(e) => {
                        tracing::warn!(%peer, error = %e, "direct envelope rejected");
                        MsgAck { ok: false, error: e.to_string() }
                    }
                };
                reply.send(ack);
            }
            // Media arrives in P5.
            NetEvent::Chunk { reply, .. } => reply.send(ChunkResponse::default()),
            NetEvent::Mailbox { reply, .. } => reply.send(MailboxResponse {
                status: MbxStatus::MbxDisabled as i32,
                error: "not a node".into(),
                ..Default::default()
            }),
            NetEvent::Keys { reply, .. } => reply.send(KeysResponse {
                status: MbxStatus::MbxDisabled as i32,
                error: "not a node".into(),
                ..Default::default()
            }),
            NetEvent::AddressesChanged => publish.notify_one(),
            NetEvent::ReservationAccepted { relay } => tracing::info!(%relay, "relay reservation accepted"),
            NetEvent::ConnectionEstablished { peer, relayed } => tracing::debug!(%peer, relayed, "connected"),
            NetEvent::ConnectionClosed { peer } => tracing::debug!(%peer, "disconnected"),
        }
    }
}

/// Hold a reservation on each node (§6.1: phones keep one on 1–2 nodes).
/// Retries quickly until every node has one, then checks once a minute.
async fn keep_reservations(net: NetHandle, nodes: Vec<Multiaddr>) {
    loop {
        let have: Vec<PeerId> = match net.addresses().await {
            Ok(a) => a.relayed.iter().filter_map(relay_peer).collect(),
            Err(_) => return,
        };
        let mut missing = false;
        for node in &nodes {
            let Some(p) = peer_of(node) else { continue };
            if have.contains(&p) {
                continue;
            }
            missing = true;
            // Reserve over an established connection: asking while the
            // bootstrap dial is still in flight makes libp2p drop the request.
            let connected = net.connections(p).await.map(|c| c.iter().any(|c| !c.relayed)).unwrap_or(false);
            if !connected {
                match tokio::time::timeout(RELAY_DIAL_TIMEOUT, net.dial(p, vec![node.clone()])).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        tracing::warn!(%node, error = %e, "cannot reach node");
                        continue;
                    }
                    Err(_) => {
                        tracing::warn!(%node, "cannot reach node: timed out");
                        continue;
                    }
                }
            }
            if let Err(e) = net.listen_on(node.clone().with(Protocol::P2pCircuit)).await {
                tracing::warn!(%node, error = %e, "relay reservation request failed");
            }
        }
        tokio::time::sleep(if missing { RESERVATION_RETRY } else { RESERVATION_CHECK }).await;
    }
}

/// The relay's PeerId in a circuit address.
fn relay_peer(addr: &Multiaddr) -> Option<PeerId> {
    let mut last = None;
    for p in addr.iter() {
        match p {
            Protocol::P2p(id) => last = Some(id),
            Protocol::P2pCircuit => return last,
            _ => {}
        }
    }
    None
}

async fn publisher(core: Arc<MeshCore>, net: NetHandle, paths: PathOptions, publish: Arc<Notify>) {
    loop {
        tokio::select! {
            _ = publish.notified() => tokio::time::sleep(PUBLISH_DEBOUNCE).await,
            _ = tokio::time::sleep(REPUBLISH) => {}
        }
        match publish_locator(&core, &net, &paths).await {
            Ok(a) if a.is_empty() => {}
            Ok(a) => tracing::info!(addrs = a.len(), "locator published"),
            Err(e) => tracing::warn!(error = %e, "locator publish failed"),
        }
    }
}

/// Addresses that `addr`'s owner (us) can be dialled on, ending in `/p2p/<me>`.
fn with_peer(addr: Multiaddr, me: PeerId) -> Multiaddr {
    match addr.iter().last() {
        Some(Protocol::P2p(p)) if p == me => addr,
        _ => addr.with(Protocol::P2p(me)),
    }
}

/// Seal and put our locator for epochs `e` and `e+1` (§6.3).
async fn publish_locator(core: &MeshCore, net: &NetHandle, paths: &PathOptions) -> Result<Vec<String>> {
    let a = net.addresses().await.map_err(net_err)?;
    let me = net.peer_id();
    let mut addrs: Vec<Multiaddr> = Vec::new();
    if !paths.force_relay {
        let unspecified = |m: &Multiaddr| {
            m.iter().any(|p| match p {
                Protocol::Ip4(ip) => ip.is_unspecified(),
                Protocol::Ip6(ip) => ip.is_unspecified(),
                _ => false,
            })
        };
        addrs.extend(a.external.into_iter().chain(a.listen).filter(|m| !unspecified(m)));
    }
    addrs.extend(a.relayed);
    let mut list: Vec<String> = Vec::new();
    for m in addrs {
        let s = with_peer(m, me).to_string();
        if !list.contains(&s) {
            list.push(s);
        }
    }
    if list.is_empty() {
        return Ok(list);
    }
    let Some(records) = core.inner().locator_records(list.clone(), now_secs())? else { return Ok(Vec::new()) };
    for (key, value) in records {
        net.put_record(key, value).await.map_err(net_err)?;
    }
    Ok(list)
}

fn check(r: std::result::Result<MailboxResponse, mesh_net::NetError>, what: &str) -> Result<MailboxResponse> {
    let r = r.map_err(|e| CoreError::Net(format!("{what}: {e}")))?;
    if r.status() != MbxStatus::MbxOk {
        return Err(CoreError::Net(format!("{what}: {:?} {}", r.status(), r.error)));
    }
    Ok(r)
}

/// One pass over every enabled mailbox node (§7.2–7.3).
async fn sync_mailboxes(core: &MeshCore, net: &NetHandle) -> Result<usize> {
    let mut received = 0;
    let mut first_err = None;
    for plan in core.inner().mailbox_plan()? {
        match sync_one(core, net, &plan).await {
            Ok(n) => received += n,
            Err(e) => {
                tracing::warn!(node = %plan.account.addr, error = %e, "mailbox sync failed");
                first_err.get_or_insert(e);
            }
        }
    }
    match first_err {
        Some(e) if received == 0 => Err(e),
        _ => Ok(received),
    }
}

async fn sync_one(core: &MeshCore, net: &NetHandle, plan: &crate::core::MailboxPlan) -> Result<usize> {
    let addr: Multiaddr = plan.account.addr.parse().map_err(net_err)?;
    let node = peer_of(&addr).ok_or_else(|| CoreError::Net("node address needs /p2p/<PeerId>".into()))?;
    let mok = MailboxKey::from_secret_bytes(&plan.account.mok_secret);
    let addrs = vec![addr];
    let call = |op: Op| net.mailbox(node, addrs.clone(), signed_mailbox_request(&mok, &node, op, now_secs()));

    if !plan.account.registered {
        check(call(Op::Register(MbxRegister::default())).await, "register")?;
        core.inner().mailbox_registered(plan.account.node_id)?;
    }
    for id in &plan.create {
        check(call(Op::CreateInbox(MbxCreateInbox { inbox_id: id.to_vec() })).await, "create inbox")?;
        core.inner().inbox_created(id)?;
    }
    for id in &plan.delete {
        check(call(Op::DeleteInbox(MbxDeleteInbox { inbox_id: id.to_vec() })).await, "delete inbox")?;
        core.inner().inbox_deleted(id)?;
    }

    let mut received = 0;
    loop {
        // Everything we fetch is deleted, so the list always starts from 0.
        let list = check(call(Op::List(MbxList { since: 0, limit: 200 })).await, "list")?;
        if list.items.is_empty() {
            return Ok(received);
        }
        let mut pending: Vec<u64> = list.items.iter().map(|i| i.id).collect();
        while !pending.is_empty() {
            let got = check(call(Op::Fetch(MbxFetch { ids: pending.clone() })).await, "fetch")?;
            if got.items.is_empty() {
                break; // expired or deleted meanwhile
            }
            let mut done = Vec::new();
            for item in &got.items {
                match core.receive(&item.envelope) {
                    Ok(_) => {
                        received += 1;
                        done.push(item.id);
                    }
                    // Corrupt or undecryptable for good: drop it rather than refetch forever.
                    Err(e @ (CoreError::Rejected(_) | CoreError::Crypto(_) | CoreError::Decode(_))) => {
                        tracing::warn!(id = item.id, error = %e, "discarding mailbox envelope");
                        done.push(item.id);
                    }
                    // Local trouble (e.g. the store): keep it on the node for next time.
                    Err(e) => return Err(e),
                }
            }
            pending.retain(|id| !got.items.iter().any(|i| i.id == *id));
            if !done.is_empty() {
                check(call(Op::Delete(MbxDelete { ids: done })).await, "delete")?;
            }
        }
        if !list.more {
            return Ok(received);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circuit_and_peer_helpers() {
        let relay = libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let me = libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let base: Multiaddr = format!("/ip4/1.2.3.4/udp/1/quic-v1/p2p/{relay}/p2p-circuit").parse().unwrap();
        assert_eq!(relay_peer(&base), Some(relay));
        let full = with_peer(base.clone(), me);
        assert_eq!(peer_of(&full), Some(me));
        assert_eq!(with_peer(full.clone(), me), full, "not appended twice");
        assert_eq!(relay_peer(&"/ip4/1.2.3.4/tcp/1".parse().unwrap()), None);
    }
}
