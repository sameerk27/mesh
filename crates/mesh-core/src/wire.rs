//! [`NetTransport`]: the sender side of the delivery algorithm (§6.4) over
//! libp2p.
//!
//! 1. A live connection to the contact's DK → `/mesh/msg`.
//! 2. Locator lookup (cached ≤ 10 min) → dial direct addresses (3 s), then
//!    relay circuits (DCUtR upgrades in the background) → `/mesh/msg`.
//!    Skipped for group peers, whose cards carry no locator secret (D10).
//! 3. Deposit at the first of the contact's mailboxes that accepts, always-on
//!    ones before intermittent ones (§7.6.6).
//! 4. Otherwise `Unreachable`; the outbox retries with backoff.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mesh_crypto::{locator_epoch, locator_record_key, open_locator};
use mesh_net::{Multiaddr, NetHandle, PeerId, is_relayed, peer_id_from_device_key, peer_of};
use mesh_proto::{Envelope, Locator, MailboxRef, MailboxRequest, MbxDeposit, MbxStatus, Message, availability, mailbox_request};
use tokio::time::timeout;

use crate::transport::{BoxFuture, Delivery, Route, Transport, TransportError};

/// How an envelope actually travelled; finer than [`Delivery`], for the CLI
/// and tests (BUILD_PLAN P3 checks all three paths).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    Direct,
    Relay,
    Mailbox,
}

/// Knobs for testing each path on its own.
#[derive(Debug, Clone, Copy, Default)]
pub struct Policy {
    /// Never dial direct addresses (relay circuits and mailboxes only).
    pub force_relay: bool,
    /// Skip steps 1–2: always deposit at a mailbox.
    pub force_mailbox: bool,
}

const LOCATOR_CACHE: Duration = Duration::from_secs(600);
const DIRECT_DIAL: Duration = Duration::from_secs(3);
const RELAY_DIAL: Duration = Duration::from_secs(10);
const REQUEST: Duration = Duration::from_secs(15);
/// After a failed dial, send straight to the mailbox for this long, so a
/// queue of envelopes to an offline contact doesn't pay the dial timeouts
/// once per envelope.
const DIRECT_BACKOFF: Duration = Duration::from_secs(30);

struct Shared {
    net: NetHandle,
    policy: Policy,
    locators: Mutex<HashMap<[u8; 32], (Instant, Locator)>>,
    paths: Mutex<HashMap<[u8; 32], Path>>,
    unreachable: Mutex<HashMap<[u8; 32], Instant>>,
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
            }),
        }
    }

    /// How the last envelope to the contact with this IK went out.
    pub fn last_path(&self, identity_key: &[u8; 32]) -> Option<Path> {
        self.shared.paths.lock().expect("paths lock").get(identity_key).copied()
    }

    /// Connect to a contact's device for `/mesh/chunk` (§8.3 step 1).
    /// `None` under `force_mailbox`, or when they can't be reached.
    pub(crate) async fn connect(&self, route: &Route) -> Option<(PeerId, bool)> {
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

    /// Forget cached locators (the network changed).
    pub fn clear_cache(&self) {
        self.shared.locators.lock().expect("locator lock").clear();
        self.shared.unreachable.lock().expect("unreachable lock").clear();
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
}

impl Shared {
    async fn deliver(&self, route: Route, bytes: Vec<u8>) -> Result<(Delivery, Path), TransportError> {
        let envelope = Envelope::decode(bytes.as_slice()).map_err(|_| TransportError::Rejected("bad envelope".into()))?;
        let mut why = Vec::new();
        if !self.policy.force_mailbox {
            match self.direct(&route, &envelope).await {
                Ok(Path::Relay) => return Ok((Delivery::Relayed, Path::Relay)),
                Ok(path) => return Ok((Delivery::Direct, path)),
                Err(e) => why.push(e),
            }
        }
        if route.direct_only {
            return Err(TransportError::Unreachable(why.join("; ")));
        }
        match self.mailbox(&route, bytes).await {
            Ok(false) => Ok((Delivery::Mailbox, Path::Mailbox)),
            Ok(true) => Ok((Delivery::IntermittentMailbox, Path::Mailbox)),
            Err(e) => {
                why.push(e);
                Err(TransportError::Unreachable(why.join("; ")))
            }
        }
    }

    /// Steps 1 and 2.
    async fn direct(&self, route: &Route, envelope: &Envelope) -> Result<Path, String> {
        let ik = route.identity_key;
        let card_peer = peer_id_from_device_key(&route.device_key).map_err(|e| e.to_string())?;
        if self.connected(card_peer).await.is_some()
            && let Some(path) = self.send_msg(card_peer, envelope).await {
                return Ok(path);
            }
        if route.locator_secret.is_none() {
            return Err("not connected, and no locator secret".into());
        }
        let backing_off = self
            .unreachable
            .lock()
            .expect("unreachable lock")
            .get(&ik)
            .is_some_and(|t| t.elapsed() < DIRECT_BACKOFF);
        if backing_off {
            return Err("recently unreachable".into());
        }
        let result = self.dial_and_send(route, envelope).await;
        let mut unreachable = self.unreachable.lock().expect("unreachable lock");
        match &result {
            Ok(_) => unreachable.remove(&ik),
            Err(_) => unreachable.insert(ik, Instant::now()),
        };
        result
    }

    /// Step 2: locator lookup, then dial direct and relay addresses.
    async fn dial_and_send(&self, route: &Route, envelope: &Envelope) -> Result<Path, String> {
        let peer = self.dial(route).await?;
        self.send_msg(peer, envelope).await.ok_or_else(|| "no ACK".into())
    }

    /// A live connection to the contact's device: an existing one, or one
    /// dialled from their locator. Returns the peer and whether every
    /// connection to it is relayed.
    async fn connect(&self, route: &Route) -> Result<(PeerId, bool), String> {
        let card_peer = peer_id_from_device_key(&route.device_key).map_err(|e| e.to_string())?;
        if let Some(relayed) = self.connected(card_peer).await {
            return Ok((card_peer, relayed));
        }
        let peer = self.dial(route).await?;
        let relayed = self.connected(peer).await.ok_or("connection closed")?;
        Ok((peer, relayed))
    }

    /// Look up the locator and dial its direct, then relay, addresses.
    async fn dial(&self, route: &Route) -> Result<PeerId, String> {
        let loc = self.locate(route).await.ok_or("no locator")?;
        // The locator is IK-signed, so a rotated DK in it is trustworthy (§6.3).
        let peer = peer_id_from_device_key(&loc.device_key).map_err(|e| e.to_string())?;
        let addrs: Vec<Multiaddr> = loc.addrs.iter().filter_map(|a| a.parse().ok()).collect();
        let (relayed, direct): (Vec<_>, Vec<_>) = addrs.into_iter().partition(is_relayed);
        if !self.policy.force_relay && !direct.is_empty() && self.connected(peer).await.is_none() {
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

    /// Some(relayed?) if there is an open connection to `peer`.
    async fn connected(&self, peer: PeerId) -> Option<bool> {
        let conns = self.net.connections(peer).await.ok()?;
        if conns.is_empty() {
            return None;
        }
        Some(conns.iter().all(|c| c.relayed))
    }

    async fn send_msg(&self, peer: PeerId, envelope: &Envelope) -> Option<Path> {
        let relayed = self.connected(peer).await?;
        match timeout(REQUEST, self.net.send_envelope(peer, Vec::new(), envelope.clone())).await {
            Ok(Ok(ack)) if ack.ok => Some(if relayed { Path::Relay } else { Path::Direct }),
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

    /// Step 3: deposit at the first mailbox that accepts, trying always-on
    /// mailboxes first. Returns whether the one that took it is intermittent.
    async fn mailbox(&self, route: &Route, bytes: Vec<u8>) -> Result<bool, String> {
        let mut why = Vec::new();
        let mut order: Vec<&MailboxRef> = route.mailboxes.iter().collect();
        order.sort_by_key(|m| match m.availability {
            availability::ALWAYS_ON => 0,
            availability::INTERMITTENT => 2,
            _ => 1,
        });
        for mb in order {
            for addr in &mb.node_addrs {
                let Ok(addr) = addr.parse::<Multiaddr>() else { continue };
                let Some(node) = peer_of(&addr) else { continue };
                let req = MailboxRequest {
                    auth: None,
                    op: Some(mailbox_request::Op::Deposit(MbxDeposit {
                        inbox_id: mb.inbox_id.clone(),
                        envelope: bytes.clone(),
                    })),
                };
                match timeout(REQUEST, self.net.mailbox(node, vec![addr], req)).await {
                    Ok(Ok(r)) if r.status() == MbxStatus::MbxOk => {
                        return Ok(mb.availability == availability::INTERMITTENT);
                    }
                    Ok(Ok(r)) => why.push(format!("mailbox: {:?} {}", r.status(), r.error)),
                    Ok(Err(e)) => why.push(format!("mailbox: {e}")),
                    Err(_) => why.push("mailbox: timeout".into()),
                }
            }
        }
        if why.is_empty() {
            why.push("no mailbox".into());
        }
        Err(why.join("; "))
    }
}
