//! In-memory network for tests: peers keyed by identity key, a mailbox per
//! peer while it is offline, and seeded fault injection.
//!
//! Faults model what a real network does to the outbox: a send that never
//! arrives (retry), a send that arrives but whose ACK is lost (retry, so
//! the receiver sees a duplicate envelope), and a send that is ACKed at once
//! but arrives a little later, so envelopes from different senders (and a
//! sender's own ones) arrive shuffled, as through mailboxes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use mesh_net::{LetterAnswer, Pass};
use mesh_proto::MsgAck;
use tokio::sync::mpsc;

use crate::transport::{BoxFuture, Delivery, Route, SealFn, Transport, TransportError, UNREADABLE};

/// Fault probabilities, each in `0.0..=1.0`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Faults {
    /// Send fails before reaching the peer.
    pub drop: f64,
    /// Envelope reaches the peer but the sender gets an error.
    pub lost_ack: f64,
    /// Envelope is ACKed but delivered after a random delay of up to 20 ms.
    pub reorder: f64,
}

/// Counters, for asserting that faults really happened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub attempts: u64,
    pub direct: u64,
    pub mailbox: u64,
    pub dropped: u64,
    pub lost_acks: u64,
    pub reordered: u64,
}

/// What a peer's device answers to an envelope, as `/mesh/msg` does.
type Device = Arc<dyn Fn(&[u8]) -> MsgAck + Send + Sync>;

/// Whom a phone without a node lets in, by identity key.
type Door = Arc<dyn Fn(&[u8; 32]) -> bool + Send + Sync>;
/// Its letterbox (§6.7).
type Letters = Arc<dyn Fn(&Pass, &[u8]) -> LetterAnswer + Send + Sync>;

struct Peer {
    inbox: mpsc::UnboundedSender<Vec<u8>>,
    /// Asked before a send counts as delivered, instead of using `inbox`.
    device: Option<Device>,
    online: bool,
    /// Its onion address: without that in the route, no send gets through.
    address: Option<String>,
    door: Option<(Door, Letters)>,
    has_mailbox: bool,
    /// The mailbox is a helper phone (§7.6.6).
    intermittent: bool,
    mailbox: Vec<Vec<u8>>,
    /// Hold deliveries (ACKed) until [`FakeNet::release`].
    hold: bool,
    held: Vec<Vec<u8>>,
    /// Keep a copy of everything delivered, for [`FakeNet::captured`].
    capture: bool,
    captured: Vec<Vec<u8>>,
}

struct Net {
    peers: HashMap<[u8; 32], Peer>,
    faults: Faults,
    rng: u64,
    stats: Stats,
}

impl Net {
    /// xorshift64*: deterministic for a seed, good enough for fault rolls.
    fn roll(&mut self, p: f64) -> bool {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        let x = self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11;
        (x as f64 / (1u64 << 53) as f64) < p
    }

    fn next(&mut self) -> u64 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// A shared fake network. Cloning shares it.
#[derive(Clone)]
pub struct FakeNet {
    net: Arc<Mutex<Net>>,
}

impl FakeNet {
    pub fn new(seed: u64, faults: Faults) -> Self {
        let net = Net { peers: HashMap::new(), faults, rng: seed | 1, stats: Stats::default() };
        Self { net: Arc::new(Mutex::new(net)) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Net> {
        self.net.lock().expect("fake net lock poisoned")
    }

    /// A transport that sends into this network.
    pub fn transport(&self) -> Arc<dyn Transport> {
        self.transport_of(Arc::default())
    }

    /// The same for the peer with the identity key `from`, once that is known:
    /// phones with a door only open to some.
    pub fn transport_of(&self, from: Arc<OnceLock<[u8; 32]>>) -> Arc<dyn Transport> {
        Arc::new(FakeTransport { net: self.clone(), from })
    }

    /// Register a peer; envelopes for it arrive on the returned receiver.
    /// With `has_mailbox`, sends while it is offline are held and handed over
    /// when it comes back online.
    pub fn register(&self, identity_key: [u8; 32], has_mailbox: bool) -> mpsc::UnboundedReceiver<Vec<u8>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let peer = Peer {
            inbox: tx,
            device: None,
            online: true,
            address: None,
            door: None,
            has_mailbox,
            intermittent: false,
            mailbox: Vec::new(),
            hold: false,
            held: Vec::new(),
            capture: false,
            captured: Vec::new(),
        };
        self.lock().peers.insert(identity_key, peer);
        rx
    }

    /// Make a peer's mailbox a helper phone: deposits report
    /// `IntermittentMailbox`.
    pub fn set_intermittent(&self, identity_key: &[u8; 32], intermittent: bool) {
        if let Some(peer) = self.lock().peers.get_mut(identity_key) {
            peer.intermittent = intermittent;
        }
    }

    /// Let a peer answer each envelope itself while it is online. Otherwise
    /// everything counts as delivered, whether or not the peer can read it.
    pub fn set_device(&self, identity_key: &[u8; 32], device: impl Fn(&[u8]) -> MsgAck + Send + Sync + 'static) {
        if let Some(peer) = self.lock().peers.get_mut(identity_key) {
            peer.device = Some(Arc::new(device));
        }
    }

    /// Make a peer a phone without a node: only who knows its onion address
    /// reaches it. Contacts do, from its card.
    pub fn set_address(&self, identity_key: &[u8; 32], address: &str) {
        if let Some(peer) = self.lock().peers.get_mut(identity_key) {
            peer.address = Some(address.to_owned());
        }
    }

    /// Give a peer's phone a door that only opens to some, and a letterbox
    /// next to it for whoever comes with an invite pass.
    pub fn set_door(
        &self,
        identity_key: &[u8; 32],
        door: impl Fn(&[u8; 32]) -> bool + Send + Sync + 'static,
        letters: impl Fn(&Pass, &[u8]) -> LetterAnswer + Send + Sync + 'static,
    ) {
        if let Some(peer) = self.lock().peers.get_mut(identity_key) {
            peer.door = Some((Arc::new(door), Arc::new(letters)));
        }
    }

    /// Give a peer a mailbox, or take it away. With [`Self::set_address`], it
    /// also takes what comes from those who don't know the address.
    pub fn set_mailbox(&self, identity_key: &[u8; 32], has_mailbox: bool) {
        if let Some(peer) = self.lock().peers.get_mut(identity_key) {
            peer.has_mailbox = has_mailbox;
        }
    }

    /// The helper phone holding a peer's mailbox went away for good.
    pub fn lose_mailbox(&self, identity_key: &[u8; 32]) {
        if let Some(peer) = self.lock().peers.get_mut(identity_key) {
            peer.mailbox.clear();
        }
    }

    /// Take a peer off the network, or bring it back (draining its mailbox).
    pub fn set_online(&self, identity_key: &[u8; 32], online: bool) {
        let mut net = self.lock();
        if let Some(peer) = net.peers.get_mut(identity_key) {
            peer.online = online;
            if online {
                for env in peer.mailbox.drain(..) {
                    let _ = peer.inbox.send(env);
                }
            }
        }
    }

    /// Hold everything sent to a peer (still ACKed as delivered) until
    /// [`FakeNet::release`].
    pub fn hold(&self, identity_key: &[u8; 32]) {
        if let Some(peer) = self.lock().peers.get_mut(identity_key) {
            peer.hold = true;
        }
    }

    /// How many envelopes are held for a peer.
    pub fn held(&self, identity_key: &[u8; 32]) -> usize {
        self.lock().peers.get(identity_key).map_or(0, |p| p.held.len())
    }

    /// Stop holding and deliver what was held, newest first when `reversed`.
    pub fn release(&self, identity_key: &[u8; 32], reversed: bool) {
        if let Some(peer) = self.lock().peers.get_mut(identity_key) {
            peer.hold = false;
            let mut held = std::mem::take(&mut peer.held);
            if reversed {
                held.reverse();
            }
            for env in held {
                let _ = peer.inbox.send(env);
            }
        }
    }

    /// Start or stop keeping copies of what a peer is sent.
    pub fn set_capture(&self, identity_key: &[u8; 32], on: bool) {
        if let Some(peer) = self.lock().peers.get_mut(identity_key) {
            peer.capture = on;
        }
    }

    /// The copies kept for a peer since the last call.
    pub fn captured(&self, identity_key: &[u8; 32]) -> Vec<Vec<u8>> {
        self.lock().peers.get_mut(identity_key).map(|p| std::mem::take(&mut p.captured)).unwrap_or_default()
    }

    pub fn set_faults(&self, faults: Faults) {
        self.lock().faults = faults;
    }

    pub fn stats(&self) -> Stats {
        self.lock().stats
    }
}

struct FakeTransport {
    net: FakeNet,
    from: Arc<OnceLock<[u8; 32]>>,
}

/// Post a letter, with the same faults as any other send.
fn post(net: &FakeNet, letters: &Letters, pass: &Pass, letter: &[u8]) -> Result<Delivery, TransportError> {
    let lost_ack = {
        let mut n = net.lock();
        n.stats.attempts += 1;
        let faults = n.faults;
        if n.roll(faults.drop) {
            n.stats.dropped += 1;
            return Err(TransportError::Unreachable("injected drop".into()));
        }
        n.roll(faults.lost_ack)
    };
    let answer = letters(pass, letter); // takes the lock of the phone's core
    let mut n = net.lock();
    if lost_ack {
        n.stats.lost_acks += 1;
        return Err(TransportError::Unreachable("injected lost answer".into()));
    }
    match answer {
        LetterAnswer::Taken => {
            n.stats.direct += 1;
            Ok(Delivery::Direct)
        }
        LetterAnswer::Later => Err(TransportError::Unreachable("not now".into())),
        LetterAnswer::No => Err(TransportError::PassRefused),
    }
}

impl Transport for FakeTransport {
    fn send(&self, route: Route, envelope: Vec<u8>) -> BoxFuture<Result<Delivery, TransportError>> {
        let (net, from) = (self.net.clone(), self.from.get().copied());
        Box::pin(async move {
            // Let other tasks run between attempts, like a real network would.
            tokio::task::yield_now().await;
            let door = net.lock().peers.get(&route.identity_key).filter(|p| p.online).and_then(|p| p.door.clone());
            if let Some((door, letters)) = door {
                match route.pass {
                    Some(pass) => return post(&net, &letters, &pass, &envelope),
                    None if !from.is_some_and(|ik| door(&ik)) => {
                        net.lock().stats.attempts += 1;
                        return Err(TransportError::Unreachable("not let in".into()));
                    }
                    None => {}
                }
            }
            let mut guard = net.lock();
            let n = &mut *guard;
            n.stats.attempts += 1;
            let faults = n.faults;
            if n.roll(faults.drop) {
                n.stats.dropped += 1;
                return Err(TransportError::Unreachable("injected drop".into()));
            }
            let lost_ack = n.roll(faults.lost_ack);
            let delay = if n.roll(faults.reorder) { Some(n.next() % 20) } else { None };
            let Some(peer) = n.peers.get_mut(&route.identity_key) else {
                return Err(TransportError::Unreachable("unknown peer".into()));
            };
            if peer.address.as_ref().is_some_and(|a| !route.device_addrs.contains(a)) {
                if peer.has_mailbox && !route.direct_only && !route.mailboxes.is_empty() {
                    n.stats.mailbox += 1;
                    if !peer.online || peer.inbox.send(envelope.clone()).is_err() {
                        peer.mailbox.push(envelope);
                    }
                    return Ok(Delivery::Mailbox);
                }
                return Err(TransportError::Unreachable("no way to this peer".into()));
            }
            if peer.capture {
                peer.captured.push(envelope.clone());
            }
            if peer.online
                && let Some(device) = peer.device.clone()
            {
                n.stats.direct += 1;
                drop(guard); // the device takes its core's lock
                let ack = device(&envelope);
                return match (ack.ok, ack.error.as_str()) {
                    (false, e) => Err(TransportError::Unreachable(e.into())),
                    (true, UNREADABLE) => Ok(Delivery::Unreadable),
                    (true, _) => Ok(Delivery::Direct),
                };
            }
            let delivery = if peer.online {
                if peer.inbox.is_closed() {
                    return Err(TransportError::Unreachable("peer stopped".into()));
                }
                if peer.hold {
                    peer.held.push(envelope);
                } else if let Some(ms) = delay {
                    let inbox = peer.inbox.clone();
                    n.stats.reordered += 1;
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                        let _ = inbox.send(envelope);
                    });
                } else if peer.inbox.send(envelope).is_err() {
                    return Err(TransportError::Unreachable("peer stopped".into()));
                }
                Delivery::Direct
            } else if peer.has_mailbox && !route.direct_only {
                peer.mailbox.push(envelope);
                if peer.intermittent { Delivery::IntermittentMailbox } else { Delivery::Mailbox }
            } else {
                return Err(TransportError::Unreachable("peer offline".into()));
            };
            match delivery {
                Delivery::Direct | Delivery::Relayed => n.stats.direct += 1,
                Delivery::Mailbox | Delivery::IntermittentMailbox => n.stats.mailbox += 1,
                Delivery::Unreadable => unreachable!("only a device says that"),
            }
            if lost_ack {
                n.stats.lost_acks += 1;
                return Err(TransportError::Unreachable("injected lost ACK".into()));
            }
            Ok(delivery)
        })
    }

    fn send_live(&self, route: Route, seal: SealFn) -> BoxFuture<bool> {
        let net = self.net.clone();
        Box::pin(async move {
            tokio::task::yield_now().await;
            let ik = route.identity_key;
            // The seal takes the core's lock, so not while holding this one.
            let online = net.lock().peers.get(&ik).is_some_and(|p| p.online && !p.inbox.is_closed());
            let Some(envelope) = online.then(seal).flatten() else { return false };
            net.lock().peers.get(&ik).is_some_and(|p| p.inbox.send(envelope).is_ok())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(ik: u8) -> Route {
        Route { identity_key: [ik; 32], device_key: [0; 32], locator_secret: None, mailboxes: vec![], device_addrs: vec![], direct_only: false, pass: None }
    }

    #[tokio::test]
    async fn delivers_direct_then_via_mailbox() {
        let net = FakeNet::new(1, Faults::default());
        let t = net.transport();
        let mut rx = net.register([1; 32], true);
        assert_eq!(t.send(route(1), b"a".to_vec()).await, Ok(Delivery::Direct));
        assert_eq!(rx.recv().await.unwrap(), b"a");

        net.set_online(&[1; 32], false);
        assert_eq!(t.send(route(1), b"b".to_vec()).await, Ok(Delivery::Mailbox));
        assert!(rx.try_recv().is_err());
        net.set_online(&[1; 32], true);
        assert_eq!(rx.recv().await.unwrap(), b"b");

        assert!(t.send(route(9), b"x".to_vec()).await.is_err());
        let _rx2 = net.register([2; 32], false);
        net.set_online(&[2; 32], false);
        assert!(t.send(route(2), b"x".to_vec()).await.is_err());
        let s = net.stats();
        assert_eq!((s.attempts, s.direct, s.mailbox), (4, 1, 1));
    }

    #[tokio::test]
    async fn faults_are_injected_at_roughly_the_given_rate() {
        let net = FakeNet::new(7, Faults { drop: 0.25, lost_ack: 0.5, reorder: 0.0 });
        let t = net.transport();
        let mut rx = net.register([1; 32], false);
        let mut ok = 0;
        for _ in 0..2000 {
            if t.send(route(1), vec![0]).await.is_ok() {
                ok += 1;
            }
        }
        let s = net.stats();
        assert!((400..600).contains(&s.dropped), "{s:?}");
        assert!((650..850).contains(&s.lost_acks), "{s:?}");
        assert_eq!(s.direct, 2000 - s.dropped);
        assert_eq!(ok, s.direct - s.lost_acks);
        let mut got = 0;
        while rx.try_recv().is_ok() {
            got += 1;
        }
        assert_eq!(got, s.direct);
        drop(rx);
        net.set_faults(Faults::default());
        assert!(t.send(route(1), vec![0]).await.is_err(), "receiver gone");
    }
}
