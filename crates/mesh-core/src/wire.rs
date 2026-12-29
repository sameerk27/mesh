//! [`NetTransport`]: the sender side of the delivery algorithm (§6.4) over
//! libp2p.
//!
//! 1. A live connection to the contact's DK → `/mesh/msg`.
//! 2. Where mDNS found them on this network, else a locator lookup (cached
//!    ≤ 10 min) → dial direct addresses (3 s), then relay circuits (DCUtR
//!    upgrades in the background) → `/mesh/msg`. No locator for group peers,
//!    whose cards carry no locator secret (D10).
//! 3. Deposit at the first of the contact's mailboxes that accepts, always-on
//!    ones before intermittent ones (§7.6.6).
//! 4. Through Tor (docs/TOR_PLAN.md): the contact's phone at its own onion
//!    address → `/mesh/msg`, then their mailboxes' onion addresses.
//! 5. Otherwise `Unreachable`; the outbox retries with backoff.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mesh_crypto::{locator_epoch, locator_record_key, open_locator};
use mesh_net::{LetterAnswer, Multiaddr, NetHandle, Pass, PeerId, is_onion, is_relayed, peer_id_from_device_key, peer_of};
use mesh_proto::{Envelope, Locator, MailboxRef, MailboxRequest, MbxDeposit, MbxStatus, Message, availability, mailbox_request};
use tokio::time::timeout;

use crate::transport::{BoxFuture, Delivery, Route, SealFn, Transport, TransportError, UNREADABLE};

/// How an envelope actually travelled; finer than [`Delivery`], for the CLI
/// and tests (BUILD_PLAN P3 checks the first paths). Best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Path {
    Direct,
    /// Straight to their phone, through Tor.
    Tor,
    Relay,
    Mailbox,
}

impl Path {
    /// For an envelope their device acknowledged. No node limits what goes
    /// through Tor, so that counts as direct.
    fn delivery(self) -> Delivery {
        match self {
            Path::Direct | Path::Tor => Delivery::Direct,
            Path::Relay => Delivery::Relayed,
            Path::Mailbox => Delivery::Mailbox,
        }
    }
}

/// The contact's device took an envelope.
#[derive(Debug, Clone, Copy)]
struct Taken {
    path: Path,
    /// Whether it could read it.
    read: bool,
}

impl Taken {
    fn delivery(self) -> Delivery {
        if self.read { self.path.delivery() } else { Delivery::Unreadable }
    }
}

/// Which paths to use. All but `tor` are for testing each on its own.
#[derive(Debug, Clone, Copy, Default)]
pub struct Policy {
    /// Try onion addresses once every direct address failed. Off without a
    /// Tor transport to dial them with.
    pub tor: bool,
    /// Never dial the contact's device but through a relay (relay circuits
    /// and mailboxes only).
    pub force_relay: bool,
    /// Skip steps 1–2: always deposit at a mailbox.
    pub force_mailbox: bool,
}

const LOCATOR_CACHE: Duration = Duration::from_secs(600);
const DIRECT_DIAL: Duration = Duration::from_secs(3);
const RELAY_DIAL: Duration = Duration::from_secs(10);
const REQUEST: Duration = Duration::from_secs(15);
/// A request to an onion address. It may have to start Tor (10–30 s) and
/// then find the onion service. A dial that takes longer goes on without the
/// request that asked for it, and the next request uses its connection.
pub(crate) const ONION_REQUEST: Duration = Duration::from_secs(90);
/// After a failed dial, send straight to the mailbox for this long, so a
/// queue of envelopes to an offline contact doesn't pay the dial timeouts
/// once per envelope.
const DIRECT_BACKOFF: Duration = Duration::from_secs(30);
/// The same after dialling a phone's onion address, which takes longer to
/// fail. A phone that comes back online connects to us (agent.rs, `greet`).
const ONION_BACKOFF: Duration = Duration::from_secs(120);

/// How long to wait for an answer from a node at `addr`: `direct`, unless
/// the way there is through Tor.
pub(crate) fn request_timeout(addr: &Multiaddr, direct: Duration) -> Duration {
    if is_onion(addr) { ONION_REQUEST } else { direct }
}

/// The addresses of several mailboxes, each with its mailbox's index, in the
/// order to try them: as listed, but onion addresses only after every direct
/// one, because the first of them may have to start Tor. Leaves them out
/// without `tor`.
pub(crate) fn dial_order<'a>(
    mailboxes: impl IntoIterator<Item = &'a Vec<String>>,
    tor: bool,
) -> Vec<(usize, PeerId, Multiaddr)> {
    let mut order = Vec::new();
    for (i, addrs) in mailboxes.into_iter().enumerate() {
        for addr in addrs {
            let Ok(addr) = addr.parse::<Multiaddr>() else { continue };
            let Some(node) = peer_of(&addr) else { continue };
            if tor || !is_onion(&addr) {
                order.push((i, node, addr));
            }
        }
    }
    order.sort_by_key(|(_, _, addr)| is_onion(addr)); // stable
    order
}

/// A send under way that may still go through Tor.
struct TorSend<'a>(&'a AtomicUsize);

impl<'a> TorSend<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
}

impl Drop for TorSend<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Shared {
    net: NetHandle,
    policy: Policy,
    locators: Mutex<HashMap<[u8; 32], (Instant, Locator)>>,
    paths: Mutex<HashMap<[u8; 32], Path>>,
    unreachable: Failures,
    onion_unreachable: Failures,
    /// Counts [`NetTransport::clear_cache`]: a dial that began on the network
    /// before says nothing about this one.
    network: AtomicUsize,
    /// How many [`TorSend`]s there are.
    tor_sends: AtomicUsize,
}

/// The libp2p [`Transport`]. Cloning shares caches.
#[derive(Clone)]
pub struct NetTransport {
    shared: Arc<Shared>,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl NetTransport {
    pub fn new(net: NetHandle, policy: Policy) -> Self {
        Self {
            shared: Arc::new(Shared {
                net,
                policy,
                locators: Mutex::new(HashMap::new()),
                paths: Mutex::new(HashMap::new()),
                unreachable: Mutex::new(HashMap::new()),
                onion_unreachable: Mutex::new(HashMap::new()),
                network: AtomicUsize::new(0),
                tor_sends: AtomicUsize::new(0),
            }),
        }
    }

    /// Whether onion addresses can be dialled ([`Policy::tor`]).
    pub(crate) fn tor(&self) -> bool {
        self.shared.policy.tor
    }

    /// Wait up to `max` for the sends that may still go through Tor. False
    /// if there were none, or they took longer.
    pub(crate) async fn finish_tor_sends(&self, max: Duration) -> bool {
        let busy = || self.shared.tor_sends.load(Ordering::Relaxed) > 0;
        let done = async {
            while busy() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        busy() && timeout(max, done).await.is_ok()
    }

    /// How the last envelope to the contact with this IK went out.
    pub fn last_path(&self, identity_key: &[u8; 32]) -> Option<Path> {
        self.shared.paths.lock().expect("paths lock").get(identity_key).copied()
    }

    /// Connect to a contact's device for `/mesh/chunk` (§8.3 step 1).
    /// `None` under `force_mailbox`, or when they can't be reached.
    pub(crate) async fn connect(&self, route: &Route) -> Option<(PeerId, Path)> {
        if self.shared.policy.force_mailbox {
            return None;
        }
        match self.shared.connect(route).await {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::debug!(error = %e, "cannot reach contact for chunks");
                None
            }
        }
    }

    /// Changes with every [`Self::clear_cache`].
    pub(crate) fn network(&self) -> usize {
        self.shared.network.load(Ordering::Relaxed)
    }

    /// Forget cached locators (the network changed).
    pub fn clear_cache(&self) {
        self.shared.locators.lock().expect("locator lock").clear();
        self.shared.network.fetch_add(1, Ordering::Relaxed);
        self.shared.onion_unreachable.lock().expect("failures lock").clear();
        self.forget_failures();
    }

    /// Dial every contact again who has something waiting, however recently
    /// that failed: one of them just turned up on this network.
    pub(crate) fn forget_failures(&self) {
        self.shared.unreachable.lock().expect("failures lock").clear();
    }

    /// Connect to the phone of `route` through Tor, unless we are connected
    /// to it. Whatever waits on either side goes out over that connection.
    /// Returns whether there is one.
    pub(crate) async fn greet(&self, route: &Route) -> bool {
        let Ok(peer) = peer_id_from_device_key(&route.device_key) else { return false };
        if self.shared.connected(peer).await.is_some() {
            return true;
        }
        let _tor = TorSend::new(&self.shared.tor_sends);
        let addrs = self.shared.device_onions(route);
        !addrs.is_empty() && self.shared.dial_onion(route, addrs).await.is_ok()
    }
}

impl Transport for NetTransport {
    fn send(&self, route: Route, envelope: Vec<u8>) -> BoxFuture<Result<Delivery, TransportError>> {
        let s = self.shared.clone();
        Box::pin(async move {
            let ik = route.identity_key;
            let (delivery, path) = s.deliver(route, envelope).await?;
            s.paths.lock().expect("paths lock").insert(ik, path);
            Ok(delivery)
        })
    }

    fn send_live(&self, route: Route, seal: SealFn) -> BoxFuture<bool> {
        let s = self.shared.clone();
        Box::pin(async move {
            let Ok(peer) = peer_id_from_device_key(&route.device_key) else { return false };
            if s.policy.force_mailbox || s.connected(peer).await.is_none() {
                return false;
            }
            let Some(envelope) = seal().and_then(|b| Envelope::decode(b.as_slice()).ok()) else { return false };
            s.send_msg(peer, &envelope).await.is_some()
        })
    }
}

impl Shared {
    async fn deliver(&self, route: Route, bytes: Vec<u8>) -> Result<(Delivery, Path), TransportError> {
        let envelope = Envelope::decode(bytes.as_slice()).map_err(|_| TransportError::Rejected("bad envelope".into()))?;
        let mailboxes = if route.direct_only { Vec::new() } else { by_availability(&route.mailboxes) };
        let order = dial_order(mailboxes.iter().map(|m| &m.node_addrs), self.policy.tor);
        let (direct, through_tor) = order.split_at(order.partition_point(|(_, _, addr)| !is_onion(addr)));
        let device_onions = self.device_onions(&route);
        let _tor = (!through_tor.is_empty() || !device_onions.is_empty()).then(|| TorSend::new(&self.tor_sends));

        let mut why = Vec::new();
        let mut refused = HashSet::new();
        if !self.policy.force_mailbox {
            match self.direct(&route, &envelope).await {
                Ok(taken) => return Ok((taken.delivery(), taken.path)),
                Err(e) => why.push(e),
            }
        }
        if let Some(d) = self.deposit(&mailboxes, direct, &bytes, &mut refused, &mut why).await {
            return Ok((d, Path::Mailbox));
        }
        if !device_onions.is_empty() {
            let taken = match route.pass {
                Some(pass) => match self.leave_letter(&route, device_onions, pass, &bytes).await {
                    Ok(LetterAnswer::Taken) => Ok(Taken { path: Path::Tor, read: true }),
                    Ok(LetterAnswer::Later) => Err("letterbox: not now".into()),
                    Ok(LetterAnswer::No) => return Err(TransportError::PassRefused),
                    Err(e) => Err(e),
                },
                None => self.through_tor(&route, device_onions, &envelope).await,
            };
            match taken {
                Ok(taken) => return Ok((taken.delivery(), taken.path)),
                Err(e) => why.push(e),
            }
        }
        if let Some(d) = self.deposit(&mailboxes, through_tor, &bytes, &mut refused, &mut why).await {
            return Ok((d, Path::Mailbox));
        }
        // They may have connected to us while we tried all that.
        if !self.policy.force_mailbox
            && let Ok(peer) = peer_id_from_device_key(&route.device_key)
            && let Some(taken) = self.send_msg(peer, &envelope).await
        {
            return Ok((taken.delivery(), taken.path));
        }
        if !route.direct_only && order.is_empty() {
            why.push("no mailbox".into());
        }
        Err(TransportError::Unreachable(why.join("; ")))
    }

    /// The contact's own onion addresses, if we may dial them.
    fn device_onions(&self, route: &Route) -> Vec<Multiaddr> {
        if !self.policy.tor || self.policy.force_relay || self.policy.force_mailbox {
            return Vec::new();
        }
        route.device_addrs.iter().filter_map(|a| a.parse().ok()).filter(is_onion).collect()
    }

    /// Steps 1 and 2.
    async fn direct(&self, route: &Route, envelope: &Envelope) -> Result<Taken, String> {
        let ik = route.identity_key;
        let card_peer = peer_id_from_device_key(&route.device_key).map_err(|e| e.to_string())?;
        if self.connected(card_peer).await.is_some()
            && let Some(taken) = self.send_msg(card_peer, envelope).await {
                return Ok(taken);
            }
        if recently(&self.unreachable, &ik, DIRECT_BACKOFF) {
            return Err("recently unreachable".into());
        }
        let result = self.dial_and_send(route, card_peer, envelope).await;
        note(&self.unreachable, ik, result.is_ok());
        result
    }

    /// Step 2: dial the device, then send.
    async fn dial_and_send(&self, route: &Route, card_peer: PeerId, envelope: &Envelope) -> Result<Taken, String> {
        let peer = self.dial(route, card_peer).await?;
        self.send_msg(peer, envelope).await.ok_or_else(|| "no ACK".into())
    }

    /// Step 4: the contact's phone at its onion address. It lets us in once
    /// they have added us too.
    async fn through_tor(&self, route: &Route, addrs: Vec<Multiaddr>, envelope: &Envelope) -> Result<Taken, String> {
        let peer = self.dial_onion(route, addrs).await?;
        self.send_msg(peer, envelope).await.ok_or_else(|| "onion: no ACK".into())
    }

    /// Step 4 for our contact request (§6.7): their phone doesn't let us in
    /// yet, but the pass from their code opens the letterbox next to its door.
    async fn leave_letter(&self, route: &Route, addrs: Vec<Multiaddr>, pass: Pass, letter: &[u8]) -> Result<LetterAnswer, String> {
        let ik = route.identity_key;
        if recently(&self.onion_unreachable, &ik, ONION_BACKOFF) {
            return Err("letterbox: recently unreachable".into());
        }
        let network = self.network.load(Ordering::Relaxed);
        let post = async {
            let mut why = String::from("no address");
            for addr in addrs {
                match self.net.post_letter(&addr, pass, letter.to_vec()).await {
                    Ok(answer) => return Ok(answer),
                    Err(e) => why = e.to_string(),
                }
            }
            Err(why)
        };
        let result = match timeout(ONION_REQUEST, post).await {
            Ok(r) => r.map_err(|e| format!("letterbox: {e}")),
            Err(_) => Err("letterbox: timeout".into()),
        };
        if result.is_ok() || self.network.load(Ordering::Relaxed) == network {
            note(&self.onion_unreachable, ik, result.is_ok());
        }
        result
    }

    /// Connect to the contact's phone at its own onion addresses, and return
    /// its PeerId. That may be a new one: their signed card gives the
    /// address, and only their phone can answer there. Coming to them is how
    /// we get the card with their new device key, as we would refuse a
    /// caller with a key we don't know.
    async fn dial_onion(&self, route: &Route, addrs: Vec<Multiaddr>) -> Result<PeerId, String> {
        let ik = route.identity_key;
        let peer = peer_id_from_device_key(&route.device_key).map_err(|e| e.to_string())?;
        if recently(&self.onion_unreachable, &ik, ONION_BACKOFF) {
            return Err("onion: recently unreachable".into());
        }
        let network = self.network.load(Ordering::Relaxed);
        let dial = async {
            let mut why = String::from("no address");
            for addr in addrs {
                match self.net.dial_owner(addr).await {
                    Ok(owner) => return Ok(owner),
                    Err(e) => why = e.to_string(),
                }
            }
            Err(why)
        };
        // When both phones come online they dial each other, and either
        // connection will do.
        let they_came = async {
            while self.connected(peer).await.is_none() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        let result = tokio::select! {
            r = timeout(ONION_REQUEST, dial) => match r {
                Ok(r) => r.map_err(|e| format!("onion: {e}")),
                Err(_) => Err("onion: timeout".into()),
            },
            () = they_came => Ok(peer),
        };
        if result.is_ok() || self.network.load(Ordering::Relaxed) == network {
            note(&self.onion_unreachable, ik, result.is_ok());
        }
        result
    }

    /// A live connection to the contact's device: an existing one, or a new
    /// one. Returns the peer and how it is connected.
    async fn connect(&self, route: &Route) -> Result<(PeerId, Path), String> {
        let card_peer = peer_id_from_device_key(&route.device_key).map_err(|e| e.to_string())?;
        if let Some(path) = self.connected(card_peer).await {
            return Ok((card_peer, path));
        }
        let peer = match self.dial(route, card_peer).await {
            Ok(peer) => peer,
            Err(e) => {
                let onions = self.device_onions(route);
                if onions.is_empty() {
                    return Err(e);
                }
                self.dial_onion(route, onions).await.map_err(|onion| format!("{e}; {onion}"))?
            }
        };
        let path = self.connected(peer).await.ok_or("connection closed")?;
        Ok((peer, path))
    }

    /// Dial the contact's device: where it is on this network (mDNS), then
    /// at its locator's direct addresses, then through the relays in there.
    async fn dial(&self, route: &Route, card_peer: PeerId) -> Result<PeerId, String> {
        if !self.policy.force_relay {
            let _ = timeout(DIRECT_DIAL, self.net.dial(card_peer, Vec::new())).await;
            if self.connected(card_peer).await == Some(Path::Direct) {
                return Ok(card_peer);
            }
        }
        if route.locator_secret.is_none() {
            return Err("not connected, and no locator secret".into());
        }
        let loc = self.locate(route).await.ok_or("no locator")?;
        // The locator is IK-signed, so a rotated DK in it is trustworthy (§6.3).
        let peer = peer_id_from_device_key(&loc.device_key).map_err(|e| e.to_string())?;
        let addrs: Vec<Multiaddr> = loc.addrs.iter().filter_map(|a| a.parse().ok()).collect();
        let (relayed, direct): (Vec<_>, Vec<_>) = addrs.into_iter().partition(is_relayed);
        if !self.policy.force_relay && !direct.is_empty() && self.connected(peer).await != Some(Path::Direct) {
            let _ = timeout(DIRECT_DIAL, self.net.dial(peer, direct)).await;
        }
        if self.connected(peer).await.is_none() && !relayed.is_empty() {
            let _ = timeout(RELAY_DIAL, self.net.dial(peer, relayed)).await;
        }
        if self.connected(peer).await.is_none() {
            // A stale locator: look again next time.
            self.locators.lock().expect("locator lock").remove(&route.identity_key);
            return Err("could not connect".into());
        }
        Ok(peer)
    }

    /// The best way we are connected to `peer`, if at all.
    async fn connected(&self, peer: PeerId) -> Option<Path> {
        let conns = self.net.connections(peer).await.ok()?;
        conns.iter().map(|c| if c.relayed { Path::Relay } else if c.tor() { Path::Tor } else { Path::Direct }).min()
    }

    async fn send_msg(&self, peer: PeerId, envelope: &Envelope) -> Option<Taken> {
        let path = self.connected(peer).await?;
        // libp2p gives up on its own before this.
        let patience = if path == Path::Tor { ONION_REQUEST } else { REQUEST };
        match timeout(patience, self.net.send_envelope(peer, Vec::new(), envelope.clone())).await {
            Ok(Ok(ack)) if ack.ok => Some(Taken { path, read: ack.error != UNREADABLE }),
            Ok(Ok(ack)) => {
                tracing::info!(%peer, error = %ack.error, "peer refused envelope");
                None
            }
            Ok(Err(e)) => {
                tracing::debug!(%peer, error = %e, "direct send failed");
                None
            }
            Err(_) => None,
        }
    }

    /// Find and verify the contact's current locator (§6.3), cached ≤ 10 min.
    async fn locate(&self, route: &Route) -> Option<Locator> {
        let ls = route.locator_secret?;
        if let Some((at, loc)) = self.locators.lock().expect("locator lock").get(&route.identity_key)
            && at.elapsed() < LOCATOR_CACHE {
                return Some(loc.clone());
            }
        let epoch = locator_epoch(unix_now());
        let mut best: Option<Locator> = None;
        for e in [epoch, epoch.saturating_sub(1)] {
            let key = locator_record_key(&ls, e);
            let values = match timeout(REQUEST, self.net.get_record(key.to_vec())).await {
                Ok(Ok(v)) => v,
                _ => continue,
            };
            for v in values {
                match open_locator(&ls, e, &route.identity_key, &v) {
                    Ok(loc) if best.as_ref().is_none_or(|b| loc.published_at > b.published_at) => best = Some(loc),
                    Ok(_) => {}
                    Err(err) => tracing::debug!(error = %err, "ignoring bad locator record"),
                }
            }
            if best.is_some() {
                break;
            }
        }
        let loc = best?;
        self.locators.lock().expect("locator lock").insert(route.identity_key, (Instant::now(), loc.clone()));
        Some(loc)
    }

    /// Step 3: deposit at the first of `order` that accepts. Its indexes are
    /// into `mailboxes`; those that refused go into `refused`.
    async fn deposit(
        &self,
        mailboxes: &[&MailboxRef],
        order: &[(usize, PeerId, Multiaddr)],
        bytes: &[u8],
        refused: &mut HashSet<usize>,
        why: &mut Vec<String>,
    ) -> Option<Delivery> {
        for (i, node, addr) in order {
            // It would say the same at its other addresses.
            if refused.contains(i) {
                continue;
            }
            let mb = mailboxes[*i];
            let req = MailboxRequest {
                auth: None,
                op: Some(mailbox_request::Op::Deposit(MbxDeposit {
                    inbox_id: mb.inbox_id.clone(),
                    envelope: bytes.to_vec(),
                })),
            };
            let patience = request_timeout(addr, REQUEST);
            match timeout(patience, self.net.mailbox(*node, vec![addr.clone()], req)).await {
                Ok(Ok(r)) if r.status() == MbxStatus::MbxOk => {
                    return Some(if mb.availability == availability::INTERMITTENT {
                        Delivery::IntermittentMailbox
                    } else {
                        Delivery::Mailbox
                    });
                }
                Ok(Ok(r)) => {
                    refused.insert(*i);
                    why.push(format!("mailbox: {:?} {}", r.status(), r.error));
                }
                Ok(Err(e)) => why.push(format!("mailbox: {e}")),
                Err(_) => why.push("mailbox: timeout".into()),
            }
        }
        None
    }
}

/// Always-on mailboxes first, intermittent ones last (§7.6.6).
fn by_availability(mailboxes: &[MailboxRef]) -> Vec<&MailboxRef> {
    let mut order: Vec<&MailboxRef> = mailboxes.iter().collect();
    order.sort_by_key(|m| match m.availability {
        availability::ALWAYS_ON => 0,
        availability::INTERMITTENT => 2,
        _ => 1,
    });
    order
}

/// Contacts we failed to reach, and when.
type Failures = Mutex<HashMap<[u8; 32], Instant>>;

fn recently(failures: &Failures, ik: &[u8; 32], within: Duration) -> bool {
    failures.lock().expect("failures lock").get(ik).is_some_and(|t| t.elapsed() < within)
}

fn note(failures: &Failures, ik: [u8; 32], reached: bool) {
    let mut failures = failures.lock().expect("failures lock");
    if reached {
        failures.remove(&ik);
    } else {
        failures.insert(ik, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/TOR_PLAN.md T3: Tor is for when no direct address works.
    #[test]
    fn onion_addresses_come_after_every_direct_one() {
        const PEER: &str = "12D3KooWH7wFFqqbtsVnt6QVT4fDnwSAmowAmHW3NhZARLSKXaMa";
        const ONION: &str = "/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001";
        let at = |a: &str| format!("{a}/p2p/{PEER}");
        let first = vec![at("/ip4/192.0.2.1/tcp/1"), at(ONION)];
        let second = vec!["not an address".into(), ONION.into(), at("/ip4/192.0.2.2/tcp/1"), at("/ip6/2001:db8::2/tcp/1")];
        let order = |tor| -> Vec<(usize, String)> {
            dial_order([&first, &second], tor).into_iter().map(|(i, _, a)| (i, a.to_string())).collect()
        };
        let direct = [(0, first[0].clone()), (1, second[2].clone()), (1, second[3].clone())];
        assert_eq!(order(false), direct);
        assert_eq!(order(true), [&direct[..], &[(0, first[1].clone())]].concat());

        let onion: Multiaddr = first[1].parse().unwrap();
        let ip: Multiaddr = first[0].parse().unwrap();
        assert_eq!(request_timeout(&ip, REQUEST), REQUEST);
        assert!(request_timeout(&onion, REQUEST) > Duration::from_secs(30), "time to start Tor");
    }
}
