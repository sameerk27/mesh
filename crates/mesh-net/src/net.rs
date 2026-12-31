//! The swarm driver: one task owns the libp2p `Swarm`; everything else talks
//! to it through a [`NetHandle`] (commands with oneshot replies) and receives
//! [`NetEvent`]s (inbound requests carrying a [`Responder`]).

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use libp2p::core::ConnectedPoint;
use libp2p::core::transport::ListenerId;
use libp2p::multiaddr::Protocol;
use libp2p::request_response::{self, OutboundRequestId, ResponseChannel};
use libp2p::swarm::dial_opts::{DialOpts, PeerCondition};
use libp2p::swarm::{self, ConnectionId, SwarmEvent};
use libp2p::{Multiaddr, PeerId, Swarm, autonat, identify, identity, kad, mdns, relay, upnp};
use mesh_crypto::LOCATOR_TTL_SECS;
use mesh_proto::{
    AdminRequest, AdminResponse, ChunkRequest, ChunkResponse, Envelope, KeysRequest, KeysResponse, MailboxRequest, MailboxResponse, MsgAck,
    protocols,
};
use tokio::sync::{mpsc, oneshot};

use crate::behaviour::{Behaviour, BehaviourEvent};
use crate::caller::{InboundCaps, is_onion};
use crate::guest::{Errand, Guests};
use crate::letterbox::{LetterAnswer, Pass};
use crate::config::{NetConfig, Reachability, RelayGate};
use crate::{NetError, Result};

/// Answer to an inbound request. Dropping it without answering closes the
/// stream, which the peer sees as a failed request.
#[derive(Debug)]
pub struct Responder<T>(oneshot::Sender<T>);

impl<T> Responder<T> {
    pub fn send(self, response: T) {
        let _ = self.0.send(response);
    }
}

/// Something the network wants the application to handle.
#[derive(Debug)]
pub enum NetEvent {
    /// `/mesh/msg`: a contact delivered an envelope directly.
    Envelope { peer: PeerId, envelope: Envelope, reply: Responder<MsgAck> },
    /// `/mesh/chunk`: someone asks for a media chunk.
    Chunk { peer: PeerId, request: ChunkRequest, reply: Responder<ChunkResponse> },
    /// `/mesh/mailbox` (nodes). `remote` is the connection's address, for per-IP limits.
    Mailbox { peer: PeerId, remote: Option<Multiaddr>, request: MailboxRequest, reply: Responder<MailboxResponse> },
    /// `/mesh/keys` (nodes).
    Keys { peer: PeerId, remote: Option<Multiaddr>, request: KeysRequest, reply: Responder<KeysResponse> },
    /// `/mesh/admin` (phone nodes, §7.6.5).
    Admin { peer: PeerId, request: AdminRequest, reply: Responder<AdminResponse> },
    /// We became reachable or stopped being reachable (§7.6.3).
    ReachabilityChanged(Reachability),
    /// Our listen, external or relay addresses changed: republish the locator.
    AddressesChanged,
    /// A relay accepted our reservation.
    ReservationAccepted { relay: PeerId },
    ConnectionEstablished { peer: PeerId, relayed: bool },
    ConnectionClosed { peer: PeerId },
    /// mDNS found a peer on this network. Dialling it without addresses works
    /// from now on.
    LocalPeer { peer: PeerId },
}

/// One open connection to a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnInfo {
    pub remote: Multiaddr,
    pub relayed: bool,
}

impl ConnInfo {
    /// Through Tor, dialled or accepted.
    pub fn tor(&self) -> bool {
        is_onion(&self.remote)
    }
}

/// Our addresses as the swarm sees them.
#[derive(Debug, Clone, Default)]
pub struct Addresses {
    pub listen: Vec<Multiaddr>,
    pub external: Vec<Multiaddr>,
    /// `<relay>/p2p-circuit` listeners with an accepted reservation.
    pub relayed: Vec<Multiaddr>,
    /// Our onion service, while Tor hosts one (docs/TOR_PLAN.md). Not in
    /// `listen`: it is for contact cards only, never for discovery.
    pub onion: Option<Multiaddr>,
    /// How that service is doing. Set whenever [`crate::TorConfig::onion_port`]
    /// is, also when the service failed and `onion` is `None`.
    pub tor: Option<crate::TorStatus>,
    /// Another device dialled one of our public addresses back (AutoNAT).
    /// `external` alone doesn't say so: the helper node on this same phone
    /// can confirm an address that nobody outside can reach.
    pub direct: bool,
    pub reachability: Reachability,
}

pub(crate) enum Outbound {
    Msg(Envelope),
    Chunk(ChunkRequest),
    Mailbox(MailboxRequest),
    Keys(KeysRequest),
    Admin(AdminRequest),
}

impl Outbound {
    /// Whether this asks something of somebody else's mailbox. What concerns
    /// our own we sign with its key (§7.3, §7.4).
    fn as_a_stranger(&self) -> bool {
        match self {
            Self::Mailbox(r) => r.auth.is_none(),
            Self::Keys(r) => r.auth.is_none(),
            Self::Msg(_) | Self::Chunk(_) | Self::Admin(_) => false,
        }
    }
}

pub(crate) enum Inbound {
    Msg(MsgAck),
    Chunk(ChunkResponse),
    Mailbox(MailboxResponse),
    Keys(KeysResponse),
    Admin(AdminResponse),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Msg,
    Chunk,
    Mailbox,
    Keys,
    Admin,
}

enum Command {
    Request { peer: PeerId, addrs: Vec<Multiaddr>, req: Outbound, reply: oneshot::Sender<Result<Inbound>> },
    Dial { opts: DialOpts, reply: oneshot::Sender<Result<PeerId>> },
    Connections { peer: PeerId, reply: oneshot::Sender<Vec<ConnInfo>> },
    PutRecord { key: Vec<u8>, value: Vec<u8>, reply: oneshot::Sender<Result<()>> },
    GetRecord { key: Vec<u8>, reply: oneshot::Sender<Result<Vec<Vec<u8>>>> },
    ListenOn { addr: Multiaddr, reply: oneshot::Sender<Result<()>> },
    Addresses { reply: oneshot::Sender<Addresses> },
    AddPeerAddress { peer: PeerId, addr: Multiaddr },
}

/// Cheap, cloneable handle to the swarm task. All calls fail with
/// [`NetError::Closed`] once the task has stopped.
#[derive(Clone)]
pub struct NetHandle {
    tx: mpsc::Sender<Command>,
    peer_id: PeerId,
    /// Set if we have Tor.
    letters: Option<crate::tor::Letters>,
}

impl std::fmt::Debug for NetHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetHandle").field("peer_id", &self.peer_id).finish()
    }
}

macro_rules! typed_request {
    ($name:ident, $req:ty, $variant:ident, $resp:ty, $doc:literal) => {
        #[doc = $doc]
        pub async fn $name(&self, peer: PeerId, addrs: Vec<Multiaddr>, req: $req) -> Result<$resp> {
            match self.request(peer, addrs, Outbound::$variant(req)).await? {
                Inbound::$variant(r) => Ok(r),
                _ => Err(NetError::Protocol("mismatched response kind")),
            }
        }
    };
}

impl NetHandle {
    /// Our PeerId (the device key, §4.1).
    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    async fn call<T>(&self, make: impl FnOnce(oneshot::Sender<T>) -> Command) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(make(tx)).await.map_err(|_| NetError::Closed)?;
        rx.await.map_err(|_| NetError::Closed)
    }

    async fn request(&self, peer: PeerId, addrs: Vec<Multiaddr>, req: Outbound) -> Result<Inbound> {
        self.call(|reply| Command::Request { peer, addrs, req, reply }).await?
    }

    typed_request!(send_envelope, Envelope, Msg, MsgAck, "`/mesh/msg`: deliver one envelope.");
    typed_request!(fetch_chunk, ChunkRequest, Chunk, ChunkResponse, "`/mesh/chunk`: fetch one chunk.");
    typed_request!(mailbox, MailboxRequest, Mailbox, MailboxResponse, "`/mesh/mailbox` request. Without `auth` the node doesn't learn that it is from us.");
    typed_request!(keys, KeysRequest, Keys, KeysResponse, "`/mesh/keys` request. Without `auth` the node doesn't learn that it is from us.");
    typed_request!(admin, AdminRequest, Admin, AdminResponse, "`/mesh/admin` request (§7.6.5).");

    /// Open a connection to `peer` using exactly `addrs`, or, without any,
    /// wherever we know it to be, such as on this Wi-Fi (mDNS). Resolves when
    /// it is up; wrap in a timeout (§6.4 uses 3 s for direct addresses).
    pub async fn dial(&self, peer: PeerId, addrs: Vec<Multiaddr>) -> Result<()> {
        let opts = DialOpts::peer_id(peer).condition(PeerCondition::Always);
        let opts = if addrs.is_empty() { opts.build() } else { opts.addresses(addrs).build() };
        self.call(|reply| Command::Dial { opts, reply }).await?.map(drop)
    }

    /// Open a connection to whoever is at `addr`, and return who that is.
    /// Only for an address that vouches for its owner by itself, as an onion
    /// address does.
    pub async fn dial_owner(&self, addr: Multiaddr) -> Result<PeerId> {
        let opts = DialOpts::unknown_peer_id().address(addr).build();
        self.call(|reply| Command::Dial { opts, reply }).await?
    }

    /// Leave `letter` in the letterbox of the onion service at `addr` (§6.7).
    /// This can take minutes; wrap in a timeout.
    pub async fn post_letter(&self, addr: &Multiaddr, pass: Pass, letter: Vec<u8>) -> Result<LetterAnswer> {
        let Some(letters) = &self.letters else { return Err(NetError::Dial("no Tor".into())) };
        letters(addr, pass, letter).await
    }

    /// Open connections to `peer`.
    pub async fn connections(&self, peer: PeerId) -> Result<Vec<ConnInfo>> {
        self.call(|reply| Command::Connections { peer, reply }).await
    }

    /// Store a DHT record (expires after the locator TTL).
    pub async fn put_record(&self, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        self.call(|reply| Command::PutRecord { key, value, reply }).await?
    }

    /// All values found for a DHT key. Values are unauthenticated.
    pub async fn get_record(&self, key: Vec<u8>) -> Result<Vec<Vec<u8>>> {
        self.call(|reply| Command::GetRecord { key, reply }).await?
    }

    /// Start listening, e.g. on `<relay>/p2p-circuit` for a reservation.
    pub async fn listen_on(&self, addr: Multiaddr) -> Result<()> {
        self.call(|reply| Command::ListenOn { addr, reply }).await?
    }

    pub async fn addresses(&self) -> Result<Addresses> {
        self.call(|reply| Command::Addresses { reply }).await
    }

    /// Teach the swarm (and Kademlia, for nodes) an address for a peer.
    pub async fn add_peer_address(&self, peer: PeerId, addr: Multiaddr) -> Result<()> {
        self.tx.send(Command::AddPeerAddress { peer, addr }).await.map_err(|_| NetError::Closed)
    }
}

/// The PeerId in a multiaddr's trailing `/p2p/…`, if any.
pub fn peer_of(addr: &Multiaddr) -> Option<PeerId> {
    match addr.iter().last() {
        Some(Protocol::P2p(p)) => Some(p),
        _ => None,
    }
}

/// The IP address in a multiaddr, if it has one.
pub fn ip_of(addr: &Multiaddr) -> Option<IpAddr> {
    addr.iter().find_map(|p| match p {
        Protocol::Ip4(ip) => Some(IpAddr::V4(ip)),
        Protocol::Ip6(ip) => Some(IpAddr::V6(ip)),
        _ => None,
    })
}

/// Whether `addr` goes through a relay circuit.
pub fn is_relayed(addr: &Multiaddr) -> bool {
    addr.iter().any(|p| matches!(p, Protocol::P2pCircuit))
}

/// Whether `ip` is a public unicast address (std's `is_global` is unstable).
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_v4(v4);
            }
            let s = v6.segments();
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
                || (s[0] & 0xffc0) == 0xfe80 // link local fe80::/10
                || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                || (s[0] == 0x0064 && s[1] == 0xff9b) // NAT64 can reach v4 private space
                || s[..6] == [0; 6]) // v4-compatible and other ::/96 forms
        }
    }
}

fn is_public_v4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_unspecified()
        || ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // shared address space 100.64/10
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments, incl. Android's 464XLAT 192.0.0.0/29
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // benchmarking 198.18/15
        || o[0] >= 240) // reserved
}

/// An address that starts with an IPv6 host, such as `/ip6/::/tcp/0`.
fn is_ip6(addr: &Multiaddr) -> bool {
    matches!(addr.iter().next(), Some(Protocol::Ip6(_)))
}

/// A direct (not relayed) address with a public IP: one that peers on
/// other networks can dial (§7.6.3).
pub fn is_public_addr(addr: &Multiaddr) -> bool {
    !is_relayed(addr) && ip_of(addr).is_some_and(is_public_ip)
}

/// An address other devices on the same network might dial: not loopback,
/// unspecified, link-local, or Android's 464XLAT shim (192.0.0.0/29, which
/// sits on the mobile link even while Wi-Fi is the default network).
pub fn is_lan_dialable(addr: &Multiaddr) -> bool {
    match ip_of(addr) {
        Some(IpAddr::V4(v4)) => {
            let o = v4.octets();
            !(v4.is_unspecified() || v4.is_loopback() || v4.is_link_local() || (o[0] == 192 && o[1] == 0 && o[2] == 0))
        }
        Some(IpAddr::V6(v6)) => {
            !(v6.is_unspecified() || v6.is_loopback() || (v6.segments()[0] & 0xffc0) == 0xfe80)
        }
        None => false,
    }
}

/// Whether a peer connected at `remote` runs on another device: its IP is
/// neither loopback nor one of the addresses we listen on.
fn is_other_device<'a>(remote: &Multiaddr, listen: impl IntoIterator<Item = &'a Multiaddr>) -> bool {
    let Some(ip) = ip_of(remote) else { return true }; // a DNS name or an onion service
    !ip.is_loopback() && !listen.into_iter().any(|a| ip_of(a) == Some(ip))
}

/// The libp2p PeerId for a 32-byte Ed25519 device key.
pub fn peer_id_from_device_key(dk: &[u8]) -> Result<PeerId> {
    let pk = identity::ed25519::PublicKey::try_from_bytes(dk).map_err(|_| NetError::InvalidKey)?;
    Ok(identity::PublicKey::from(pk).to_peer_id())
}

/// Start the swarm. `device_secret` is the DK seed: its public half is the PeerId.
pub fn spawn(device_secret: &[u8; 32], config: NetConfig) -> Result<(NetHandle, mpsc::Receiver<NetEvent>)> {
    let mut seed = *device_secret;
    let keypair = identity::Keypair::ed25519_from_bytes(&mut seed).map_err(|_| NetError::InvalidKey)?;
    let peer_id = keypair.public().to_peer_id();
    let build_err = |e: &dyn std::fmt::Display| NetError::Transport(e.to_string());
    let tor = crate::tor::transport(&keypair, config.tor.as_ref(), config.letterbox.clone()).map_err(|e| build_err(&e))?;
    let (transport, relay_client) = crate::transport::build(&keypair, tor.transport).map_err(|e| build_err(&e))?;
    let behaviour = Behaviour::new(&keypair, relay_client, &config).map_err(|e| build_err(&e))?;
    let swarm_config = swarm::Config::with_tokio_executor().with_idle_connection_timeout(config.idle_timeout);
    let swarm = Swarm::new(transport, behaviour, peer_id, swarm_config);

    let (cmd_tx, cmd_rx) = mpsc::channel(256);
    let static_public = config.role == crate::Role::Node && !config.dynamic_kad;
    let (ev_tx, ev_rx) = mpsc::channel(1024);
    let mut driver = Driver {
        swarm,
        advertise_listen: config.advertise_listen_addrs,
        events: ev_tx,
        pending: HashMap::new(),
        dials: HashMap::new(),
        puts: HashMap::new(),
        gets: HashMap::new(),
        replies: FuturesUnordered::new(),
        conns: HashMap::new(),
        confirmed_outside: HashSet::new(),
        inbound: InboundCaps::new(&config.limits),
        onion: None,
        tor: tor.monitor,
        guests: Guests::new(config.clone(), tor.guests),
        relay_listeners: HashSet::new(),
        reservations: HashMap::new(),
        reachability: Reachability::Unknown,
        static_public,
        dynamic_kad: config.dynamic_kad,
        relay_gate: config.relay_gate.clone(),
        grace_until: tokio::time::Instant::now() + config.reachability_grace,
        upnp_failed: false,
    };
    // IPv6 is best-effort (P12-b): a phone or host without it (no IPv6
    // stack, or IPv6 turned off) can't even open an IPv6 socket, and must
    // still come up on IPv4. Any other listen failure is an error, and so is
    // ending up with no listener at all.
    let mut listening = 0;
    for addr in &config.listen {
        match driver.swarm.listen_on(addr.clone()) {
            Ok(_) => listening += 1,
            Err(e) if is_ip6(addr) => tracing::info!(%addr, error = %e, "no IPv6 here; listening on IPv4 only"),
            Err(e) => return Err(build_err(&e)),
        }
    }
    if listening == 0 && !config.listen.is_empty() {
        return Err(NetError::Transport("could not listen on any address".into()));
    }
    if let Some(addr) = tor.onion {
        match driver.swarm.listen_on(addr.clone()) {
            Ok(id) => {
                tracing::info!(addr = %addr.clone().with(Protocol::P2p(peer_id)), "listening on our onion service");
                driver.onion = Some((id, addr));
            }
            Err(e) => tracing::warn!(error = %e, "can't listen on our onion service; running without it"),
        }
    }
    for addr in &config.external {
        driver.swarm.add_external_address(addr.clone());
    }
    for addr in &config.bootstrap {
        let peer = peer_of(addr).ok_or(NetError::Protocol("bootstrap address needs /p2p/<PeerId>"))?;
        driver.add_peer_address(peer, addr.clone());
        if let Err(e) = driver.swarm.dial(addr.clone()) {
            tracing::warn!(%addr, error = %e, "bootstrap dial failed");
        }
    }
    tokio::spawn(driver.run(cmd_rx));
    Ok((NetHandle { tx: cmd_tx, peer_id, letters: tor.letters }, ev_rx))
}

enum ReplyReady {
    Msg(ResponseChannel<MsgAck>, MsgAck),
    Chunk(ResponseChannel<ChunkResponse>, ChunkResponse),
    Mailbox(ResponseChannel<MailboxResponse>, MailboxResponse),
    Keys(ResponseChannel<KeysResponse>, KeysResponse),
    Admin(ResponseChannel<AdminResponse>, AdminResponse),
}

/// Values found so far for a DHT lookup, and who is waiting for them.
type PendingGet = (Vec<Vec<u8>>, oneshot::Sender<Result<Vec<Vec<u8>>>>);

struct Driver {
    swarm: Swarm<Behaviour>,
    advertise_listen: bool,
    events: mpsc::Sender<NetEvent>,
    pending: HashMap<(Kind, OutboundRequestId), oneshot::Sender<Result<Inbound>>>,
    dials: HashMap<ConnectionId, oneshot::Sender<Result<PeerId>>>,
    puts: HashMap<kad::QueryId, oneshot::Sender<Result<()>>>,
    gets: HashMap<kad::QueryId, PendingGet>,
    replies: FuturesUnordered<BoxFuture<'static, Option<ReplyReady>>>,
    conns: HashMap<PeerId, HashMap<ConnectionId, ConnInfo>>,
    /// External addresses that a server on another device confirmed.
    confirmed_outside: HashSet<Multiaddr>,
    /// Caps on direct inbound connections per IP address, and through Tor.
    inbound: InboundCaps,
    /// Our onion service's listener and address.
    onion: Option<(ListenerId, Multiaddr)>,
    tor: Option<crate::tor::Monitor>,
    guests: Guests,
    relay_listeners: HashSet<ListenerId>,
    reservations: HashMap<PeerId, Multiaddr>,
    reachability: Reachability,
    /// A server node with configured addresses: public by fiat.
    static_public: bool,
    dynamic_kad: bool,
    relay_gate: Option<RelayGate>,
    /// Still `Unknown` at this point means `Unreachable`.
    grace_until: tokio::time::Instant,
    /// The router has no UPnP, or sits behind another NAT.
    upnp_failed: bool,
}

impl Driver {
    async fn run(mut self, mut commands: mpsc::Receiver<Command>) {
        self.update_reachability(false);
        loop {
            tokio::select! {
                cmd = commands.recv() => match cmd {
                    Some(c) => self.command(c),
                    None => break, // every handle dropped
                },
                ev = self.swarm.select_next_some() => self.swarm_event(ev),
                Some(ready) = self.replies.next(), if !self.replies.is_empty() => {
                    if let Some(r) = ready { self.respond(r) }
                }
                _ = tokio::time::sleep_until(self.grace_until), if self.reachability == Reachability::Unknown => {
                    self.update_reachability(true);
                }
            }
        }
        tracing::debug!("swarm task stopped");
    }

    fn emit(&self, ev: NetEvent) {
        if self.events.try_send(ev).is_err() {
            tracing::warn!("net event dropped: receiver full or gone");
        }
    }

    fn add_peer_address(&mut self, peer: PeerId, addr: Multiaddr) {
        self.swarm.add_peer_address(peer, addr.clone());
        if !is_relayed(&addr) && !is_onion(&addr) {
            self.swarm.behaviour_mut().kad.add_address(&peer, addr);
        }
    }

    fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Request { peer, mut addrs, req, reply } if req.as_a_stranger() => {
                // The address in a contact's card may not work from here, as
                // for the node on this phone or in this house.
                for c in self.conns.get(&peer).into_iter().flat_map(|m| m.values()) {
                    if !addrs.contains(&c.remote) {
                        addrs.push(c.remote.clone());
                    }
                }
                self.guests.send(peer, Errand { addrs, req, reply });
            }
            Command::Request { peer, addrs, req, reply } => {
                let b = self.swarm.behaviour_mut();
                let (kind, id) = match req {
                    Outbound::Msg(r) => (Kind::Msg, b.msg.send_request_with_addresses(&peer, r, addrs)),
                    Outbound::Chunk(r) => (Kind::Chunk, b.chunk.send_request_with_addresses(&peer, r, addrs)),
                    Outbound::Mailbox(r) => (Kind::Mailbox, b.mailbox.send_request_with_addresses(&peer, r, addrs)),
                    Outbound::Keys(r) => (Kind::Keys, b.keys.send_request_with_addresses(&peer, r, addrs)),
                    Outbound::Admin(r) => (Kind::Admin, b.admin.send_request_with_addresses(&peer, r, addrs)),
                };
                self.pending.insert((kind, id), reply);
            }
            Command::Dial { opts, reply } => {
                let id = opts.connection_id();
                match self.swarm.dial(opts) {
                    Ok(()) => {
                        self.dials.insert(id, reply);
                    }
                    Err(e) => {
                        let _ = reply.send(Err(NetError::Dial(e.to_string())));
                    }
                }
            }
            Command::Connections { peer, reply } => {
                let list = self.conns.get(&peer).map(|m| m.values().cloned().collect()).unwrap_or_default();
                let _ = reply.send(list);
            }
            Command::PutRecord { key, value, reply } => {
                let mut record = kad::Record::new(key, value);
                record.expires = Some(Instant::now() + Duration::from_secs(LOCATOR_TTL_SECS));
                match self.swarm.behaviour_mut().kad.put_record(record, kad::Quorum::One) {
                    Ok(q) => {
                        self.puts.insert(q, reply);
                    }
                    Err(e) => {
                        let _ = reply.send(Err(NetError::Dht(e.to_string())));
                    }
                }
            }
            Command::GetRecord { key, reply } => {
                let q = self.swarm.behaviour_mut().kad.get_record(kad::RecordKey::new(&key));
                self.gets.insert(q, (Vec::new(), reply));
            }
            Command::ListenOn { addr, reply } => {
                let relayed = is_relayed(&addr);
                let r = self.swarm.listen_on(addr).map_err(|e| NetError::Transport(e.to_string()));
                if let (Ok(id), true) = (&r, relayed) {
                    self.relay_listeners.insert(*id);
                }
                let _ = reply.send(r.map(drop));
            }
            Command::Addresses { reply } => {
                let _ = reply.send(Addresses {
                    listen: self.swarm.listeners().filter(|&a| !is_relayed(a)).cloned().collect(),
                    external: self.swarm.external_addresses().cloned().collect(),
                    relayed: self.reservations.values().cloned().collect(),
                    onion: self.onion.as_ref().map(|(_, a)| a.clone()),
                    tor: self.tor.as_ref().map(|status| status()),
                    direct: self.confirmed_outside.iter().any(is_public_addr),
                    reachability: self.reachability,
                });
            }
            Command::AddPeerAddress { peer, addr } => self.add_peer_address(peer, addr),
        }
    }

    fn respond(&mut self, r: ReplyReady) {
        let b = self.swarm.behaviour_mut();
        let failed = match r {
            ReplyReady::Msg(ch, v) => b.msg.send_response(ch, v).is_err(),
            ReplyReady::Chunk(ch, v) => b.chunk.send_response(ch, v).is_err(),
            ReplyReady::Mailbox(ch, v) => b.mailbox.send_response(ch, v).is_err(),
            ReplyReady::Keys(ch, v) => b.keys.send_response(ch, v).is_err(),
            ReplyReady::Admin(ch, v) => b.admin.send_response(ch, v).is_err(),
        };
        if failed {
            tracing::debug!("response not sent: stream closed");
        }
    }

    fn remote_of(&self, peer: &PeerId, conn: ConnectionId) -> Option<Multiaddr> {
        self.conns.get(peer).and_then(|m| m.get(&conn)).map(|c| c.remote.clone())
    }

    fn finish(&mut self, kind: Kind, id: OutboundRequestId, r: Result<Inbound>) {
        if let Some(tx) = self.pending.remove(&(kind, id)) {
            let _ = tx.send(r);
        }
    }

    fn swarm_event(&mut self, ev: SwarmEvent<BehaviourEvent>) {
        match ev {
            SwarmEvent::Behaviour(b) => self.behaviour_event(b),
            SwarmEvent::ConnectionEstablished { peer_id, connection_id, endpoint, .. } => {
                let remote = match &endpoint {
                    ConnectedPoint::Dialer { address, .. } => address.clone(),
                    ConnectedPoint::Listener { send_back_addr, .. } => send_back_addr.clone(),
                };
                let relayed = endpoint.is_relayed();
                if endpoint.is_listener() && !relayed && !self.inbound.opened(connection_id, &remote) {
                    tracing::debug!(%remote, "too many connections from one caller; closing");
                    self.swarm.close_connection(connection_id);
                }
                self.conns.entry(peer_id).or_default().insert(connection_id, ConnInfo { remote, relayed });
                if let Some(tx) = self.dials.remove(&connection_id) {
                    let _ = tx.send(Ok(peer_id));
                }
                self.emit(NetEvent::ConnectionEstablished { peer: peer_id, relayed });
            }
            SwarmEvent::ConnectionClosed { peer_id, connection_id, num_established, .. } => {
                self.inbound.closed(connection_id);
                if let Some(m) = self.conns.get_mut(&peer_id) {
                    m.remove(&connection_id);
                    if m.is_empty() {
                        self.conns.remove(&peer_id);
                    }
                }
                if num_established == 0 {
                    self.emit(NetEvent::ConnectionClosed { peer: peer_id });
                }
            }
            SwarmEvent::OutgoingConnectionError { connection_id, error, .. } => {
                if let Some(tx) = self.dials.remove(&connection_id) {
                    let _ = tx.send(Err(NetError::Dial(error.to_string())));
                }
            }
            SwarmEvent::NewListenAddr { listener_id, address } => {
                tracing::info!(%address, "listening");
                if self.relay_listeners.contains(&listener_id) {
                    if let Some(relay) = relay_of_circuit(&address) {
                        self.reservations.insert(relay, address);
                    }
                } else if self.advertise_listen {
                    self.swarm.add_external_address(address);
                }
                self.emit(NetEvent::AddressesChanged);
            }
            SwarmEvent::ExpiredListenAddr { address, .. } => {
                self.reservations.retain(|_, a| *a != address);
                self.emit(NetEvent::AddressesChanged);
            }
            SwarmEvent::ListenerClosed { listener_id, .. } => {
                self.relay_listeners.remove(&listener_id);
                if self.onion.as_ref().is_some_and(|(id, _)| *id == listener_id) {
                    tracing::warn!("our onion service stopped");
                    self.onion = None;
                    self.emit(NetEvent::AddressesChanged);
                }
            }
            SwarmEvent::ExternalAddrConfirmed { address } => {
                tracing::info!(%address, "external address confirmed");
                self.update_reachability(false);
                self.emit(NetEvent::AddressesChanged);
            }
            SwarmEvent::ExternalAddrExpired { address } => {
                tracing::info!(%address, "external address expired");
                self.confirmed_outside.remove(&address);
                self.update_reachability(false);
                self.emit(NetEvent::AddressesChanged);
            }
            _ => {}
        }
    }

    fn behaviour_event(&mut self, ev: BehaviourEvent) {
        match ev {
            BehaviourEvent::Msg(e) => self.rr_event(Kind::Msg, e, |peer, _, request, ch, d| {
                let (tx, rx) = oneshot::channel();
                d.emit(NetEvent::Envelope { peer, envelope: request, reply: Responder(tx) });
                Box::pin(async move { rx.await.ok().map(|v| ReplyReady::Msg(ch, v)) })
            }, Inbound::Msg),
            BehaviourEvent::Chunk(e) => self.rr_event(Kind::Chunk, e, |peer, _, request, ch, d| {
                let (tx, rx) = oneshot::channel();
                d.emit(NetEvent::Chunk { peer, request, reply: Responder(tx) });
                Box::pin(async move { rx.await.ok().map(|v| ReplyReady::Chunk(ch, v)) })
            }, Inbound::Chunk),
            BehaviourEvent::Mailbox(e) => self.rr_event(Kind::Mailbox, e, |peer, remote, request, ch, d| {
                let (tx, rx) = oneshot::channel();
                d.emit(NetEvent::Mailbox { peer, remote, request, reply: Responder(tx) });
                Box::pin(async move { rx.await.ok().map(|v| ReplyReady::Mailbox(ch, v)) })
            }, Inbound::Mailbox),
            BehaviourEvent::Keys(e) => self.rr_event(Kind::Keys, e, |peer, remote, request, ch, d| {
                let (tx, rx) = oneshot::channel();
                d.emit(NetEvent::Keys { peer, remote, request, reply: Responder(tx) });
                Box::pin(async move { rx.await.ok().map(|v| ReplyReady::Keys(ch, v)) })
            }, Inbound::Keys),
            BehaviourEvent::Admin(e) => self.rr_event(Kind::Admin, e, |peer, _, request, ch, d| {
                let (tx, rx) = oneshot::channel();
                d.emit(NetEvent::Admin { peer, request, reply: Responder(tx) });
                Box::pin(async move { rx.await.ok().map(|v| ReplyReady::Admin(ch, v)) })
            }, Inbound::Admin),
            BehaviourEvent::Kad(e) => self.kad_event(e),
            BehaviourEvent::Upnp(e) => {
                match &e {
                    upnp::Event::NewExternalAddr { external_addr, .. } => {
                        tracing::info!(%external_addr, "router mapped our port");
                    }
                    upnp::Event::ExpiredExternalAddr { external_addr, .. } => {
                        tracing::info!(%external_addr, "router port mapping expired");
                    }
                    upnp::Event::GatewayNotFound => {
                        tracing::info!("no UPnP router found");
                        self.upnp_failed = true;
                    }
                    upnp::Event::NonRoutableGateway => {
                        tracing::info!("UPnP router is behind another NAT");
                        self.upnp_failed = true;
                    }
                }
                self.update_reachability(false);
            }
            BehaviourEvent::AutonatClient(autonat::v2::client::Event { tested_addr, server, result, .. }) => {
                tracing::debug!(%tested_addr, %server, ok = result.is_ok(), "AutoNAT probe");
                if result.is_ok() && self.on_other_device(&server) {
                    self.confirmed_outside.insert(tested_addr);
                }
            }
            BehaviourEvent::Identify(identify::Event::Received { peer_id, info, .. }) => {
                // Nodes serve the DHT; learn their addresses for routing.
                let kad_proto = libp2p::StreamProtocol::new(protocols::KAD);
                if info.protocols.contains(&kad_proto) {
                    for addr in info.listen_addrs.into_iter().filter(|a| !is_relayed(a) && !is_onion(a)) {
                        self.swarm.behaviour_mut().kad.add_address(&peer_id, addr);
                    }
                }
            }
            BehaviourEvent::Mdns(mdns::Event::Discovered(list)) => {
                let mut peers = HashSet::new();
                for (peer, addr) in list {
                    self.swarm.add_peer_address(peer, addr);
                    if peers.insert(peer) {
                        self.emit(NetEvent::LocalPeer { peer });
                    }
                }
            }
            BehaviourEvent::RelayClient(relay::client::Event::ReservationReqAccepted { relay_peer_id, .. }) => {
                tracing::info!(relay = %relay_peer_id, "relay reservation accepted");
                self.emit(NetEvent::ReservationAccepted { relay: relay_peer_id });
                self.emit(NetEvent::AddressesChanged);
            }
            BehaviourEvent::Dcutr(e) => tracing::info!(peer = %e.remote_peer_id, result = ?e.result.map(drop), "hole punch"),
            _ => {}
        }
    }

    fn rr_event<Req, Resp>(
        &mut self,
        kind: Kind,
        ev: request_response::Event<Req, Resp>,
        on_request: impl FnOnce(
            PeerId,
            Option<Multiaddr>,
            Req,
            ResponseChannel<Resp>,
            &Self,
        ) -> BoxFuture<'static, Option<ReplyReady>>,
        wrap: fn(Resp) -> Inbound,
    ) {
        use request_response::{Event, Message};
        match ev {
            Event::Message { peer, connection_id, message } => match message {
                Message::Request { request, channel, .. } => {
                    let remote = self.remote_of(&peer, connection_id);
                    let fut = on_request(peer, remote, request, channel, self);
                    self.replies.push(fut);
                }
                Message::Response { request_id, response } => self.finish(kind, request_id, Ok(wrap(response))),
            },
            Event::OutboundFailure { request_id, error, .. } => {
                self.finish(kind, request_id, Err(NetError::Request(error.to_string())));
            }
            Event::InboundFailure { peer, error, .. } => {
                tracing::debug!(%peer, %error, "inbound request failed");
            }
            Event::ResponseSent { .. } => {}
        }
    }

    fn kad_event(&mut self, ev: kad::Event) {
        let (id, result, step) = match ev {
            kad::Event::OutboundQueryProgressed { id, result, step, .. } => (id, result, step),
            // Kademlia adds the address of every node we dial, and would hand
            // an onion address on to others.
            kad::Event::RoutingUpdated { peer, addresses, .. } => {
                for a in addresses.iter().filter(|a| is_onion(a)) {
                    self.swarm.behaviour_mut().kad.remove_address(&peer, a);
                }
                return;
            }
            _ => return,
        };
        match result {
            kad::QueryResult::PutRecord(r) => {
                if let Some(tx) = self.puts.remove(&id) {
                    let _ = tx.send(r.map(drop).map_err(|e| NetError::Dht(e.to_string())));
                }
            }
            kad::QueryResult::GetRecord(r) => {
                if let Ok(kad::GetRecordOk::FoundRecord(rec)) = &r
                    && let Some((found, _)) = self.gets.get_mut(&id)
                {
                    found.push(rec.record.value.clone());
                }
                if step.last
                    && let Some((found, tx)) = self.gets.remove(&id)
                {
                    // NotFound is an empty answer, not an error.
                    let _ = tx.send(match r {
                        Err(e) if found.is_empty() && !matches!(e, kad::GetRecordError::NotFound { .. }) => {
                            Err(NetError::Dht(e.to_string()))
                        }
                        _ => Ok(found),
                    });
                }
            }
            _ => {}
        }
    }
}

impl Driver {
    /// Whether `peer` is connected, and surely not from this same device. A
    /// relayed connection shows the relay's address, so it can't tell.
    fn on_other_device(&self, peer: &PeerId) -> bool {
        self.conns.get(peer).is_some_and(|conns| {
            !conns.is_empty() && conns.values().all(|c| !c.relayed && is_other_device(&c.remote, self.swarm.listeners()))
        })
    }

    /// Work out reachability from the confirmed external addresses (§7.6.3):
    /// AutoNAT-confirmed ones (public IPv6, or a mapped port seen by peers)
    /// and UPnP mappings on a router with a global address. `deadline`: the
    /// grace period is over, so "nothing yet" now means unreachable.
    fn update_reachability(&mut self, deadline: bool) {
        // Only a public IP counts: a private address can be "confirmed" by a
        // peer on the same LAN or in the same app (the phone's own helper
        // node dialling back), which says nothing about the internet.
        let public = self.static_public || self.swarm.external_addresses().any(is_public_addr);
        let next = match self.reachability {
            _ if public => Reachability::Public,
            Reachability::Unknown if !deadline && !self.upnp_failed => Reachability::Unknown,
            _ => Reachability::Unreachable,
        };
        if next == self.reachability {
            return;
        }
        tracing::info!(?next, "reachability changed");
        self.reachability = next;
        let is_public = next == Reachability::Public;
        if self.dynamic_kad {
            self.swarm.behaviour_mut().kad.set_mode(Some(if is_public { kad::Mode::Server } else { kad::Mode::Client }));
        }
        if let Some(g) = &self.relay_gate {
            g.set_open(is_public);
        }
        self.emit(NetEvent::ReachabilityChanged(next));
    }
}

/// The relay's PeerId in `<relay addr>/p2p/<relay>/p2p-circuit[/p2p/<us>]`.
fn relay_of_circuit(addr: &Multiaddr) -> Option<PeerId> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_helpers() {
        let relay: PeerId = identity::Keypair::generate_ed25519().public().to_peer_id();
        let me: PeerId = identity::Keypair::generate_ed25519().public().to_peer_id();
        let direct: Multiaddr = format!("/ip4/1.2.3.4/udp/1/quic-v1/p2p/{relay}").parse().unwrap();
        let circuit: Multiaddr = format!("{direct}/p2p-circuit/p2p/{me}").parse().unwrap();
        assert_eq!(peer_of(&direct), Some(relay));
        assert_eq!(peer_of(&circuit), Some(me));
        assert_eq!(peer_of(&"/ip4/1.2.3.4/tcp/1".parse().unwrap()), None);
        assert!(is_relayed(&circuit) && !is_relayed(&direct));
        assert_eq!(relay_of_circuit(&circuit), Some(relay));
        assert_eq!(relay_of_circuit(&direct), None);
    }

    #[test]
    fn device_key_maps_to_the_swarm_peer_id() {
        let dk = mesh_crypto::DeviceKey::generate();
        let mut seed = *dk.secret_bytes();
        let kp = identity::Keypair::ed25519_from_bytes(&mut seed).unwrap();
        assert_eq!(peer_id_from_device_key(&dk.public()).unwrap(), kp.public().to_peer_id());
        assert!(peer_id_from_device_key(&[0u8; 5]).is_err());
    }

    /// Only public IPs make a node "public"; a helper's card never gets
    /// loopback or Android's 464XLAT shim (192.0.0.0/29).
    #[test]
    fn address_classes() {
        let a = |s: &str| s.parse::<Multiaddr>().unwrap();
        assert!(is_public_addr(&a("/ip4/8.8.8.8/udp/4001/quic-v1")));
        assert!(is_public_addr(&a("/ip6/2409:40c1:5a:bd00::1/tcp/4001")));
        for private in [
            "/ip4/192.0.0.8/udp/4001/quic-v1",
            "/ip4/172.16.2.102/tcp/4001",
            "/ip4/127.0.0.1/tcp/4001",
            "/ip4/100.64.1.1/tcp/4001",
            "/ip6/fe80::1/tcp/4001",
            "/ip6/fd00::1/tcp/4001",
            "/ip4/8.8.8.8/tcp/4001/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN/p2p-circuit",
        ] {
            assert!(!is_public_addr(&a(private)), "{private}");
        }
        assert!(is_lan_dialable(&a("/ip4/172.16.2.102/tcp/4001")));
        assert!(is_lan_dialable(&a("/ip6/2409:40c1:5a:bd00::1/tcp/4001")));
        for bad in ["/ip4/192.0.0.8/tcp/4001", "/ip4/127.0.0.1/tcp/4001", "/ip4/0.0.0.0/tcp/4001", "/ip6/fe80::1/tcp/4001", "/dns4/x.example/tcp/1"] {
            assert!(!is_lan_dialable(&a(bad)), "{bad}");
        }
    }

    /// §7.6.3: a phone node that nobody confirms is reported unreachable
    /// after the grace period, keeps its relay gate shut, and still answers
    /// requests; a server node with configured addresses is public at once.
    #[tokio::test(flavor = "multi_thread")]
    async fn phone_node_without_confirmed_address_is_unreachable() {
        let mut cfg = NetConfig::phone_node(0);
        cfg.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        cfg.upnp = false;
        cfg.reachability_grace = Duration::from_millis(300);
        let gate = cfg.relay_gate.clone().unwrap();
        let (h, mut ev) = spawn(&[9; 32], cfg).unwrap();
        assert_eq!(h.addresses().await.unwrap().reachability, Reachability::Unknown);
        let changed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(NetEvent::ReachabilityChanged(r)) = ev.recv().await {
                    return r;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(changed, Reachability::Unreachable);
        assert_eq!(h.addresses().await.unwrap().reachability, Reachability::Unreachable);
        assert!(!gate.is_open());

        let mut server = NetConfig::node(0);
        server.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        server.relay_server = false;
        let (s, _sev) = spawn(&[10; 32], server).unwrap();
        assert_eq!(s.addresses().await.unwrap().reachability, Reachability::Public);
    }

    /// Whether this host can open an IPv6 socket at all (some CI sandboxes can't).
    fn host_has_ipv6() -> bool {
        std::net::TcpListener::bind("[::1]:0").is_ok()
    }

    /// Listen addresses once the swarm has opened them.
    async fn listening(h: &NetHandle) -> Vec<Multiaddr> {
        for _ in 0..100 {
            let l = h.addresses().await.unwrap().listen;
            if !l.is_empty() {
                return l;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never listened");
    }

    /// P12-b: clients and nodes listen on IPv4 and IPv6, nodes on one port.
    #[test]
    fn default_listen_addresses_are_dual_stack() {
        let has = |cfg: &NetConfig, s: &str| cfg.listen.iter().any(|a| a.to_string() == s);
        let c = NetConfig::client();
        for s in ["/ip4/0.0.0.0/udp/0/quic-v1", "/ip4/0.0.0.0/tcp/0", "/ip6/::/udp/0/quic-v1", "/ip6/::/tcp/0"] {
            assert!(has(&c, s), "client {s}");
        }
        let n = NetConfig::phone_node(4001);
        for s in ["/ip4/0.0.0.0/udp/4001/quic-v1", "/ip4/0.0.0.0/tcp/4001", "/ip6/::/udp/4001/quic-v1", "/ip6/::/tcp/4001"] {
            assert!(has(&n, s), "node {s}");
        }
    }

    /// P12-b: a host without IPv6 still comes up, on IPv4; a host with it
    /// listens on both.
    #[tokio::test(flavor = "multi_thread")]
    async fn ipv6_is_best_effort() {
        let mut cfg = NetConfig::client();
        cfg.mdns = false;
        cfg.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap(), "/ip6/::1/tcp/0".parse().unwrap()];
        let (h, _ev) = spawn(&[31; 32], cfg).expect("starts with or without IPv6");
        let l = listening(&h).await;
        assert!(l.iter().any(|a| matches!(a.iter().next(), Some(Protocol::Ip4(_)))), "{l:?}");
        if host_has_ipv6() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let l = h.addresses().await.unwrap().listen;
            assert!(l.iter().any(is_ip6), "{l:?}");
        }

        // With nothing else to listen on, an unusable IPv6 is an error.
        let mut only6 = NetConfig::client();
        only6.mdns = false;
        only6.listen = vec!["/ip6/::1/tcp/0".parse().unwrap()];
        assert_eq!(spawn(&[32; 32], only6).is_ok(), host_has_ipv6());
    }

    /// Two phones on one Wi-Fi: mDNS finds the address, and a dial without
    /// addresses uses it. Fed by hand here, as CI has no multicast.
    #[tokio::test(flavor = "multi_thread")]
    async fn dials_a_peer_found_on_the_local_network() {
        let local = || {
            let mut c = NetConfig::client();
            c.mdns = false;
            c.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
            c
        };
        let (a, _aev) = spawn(&[35; 32], local()).unwrap();
        let (b, _bev) = spawn(&[36; 32], local()).unwrap();
        let addr = listening(&a).await.remove(0);
        assert!(b.dial(a.peer_id(), Vec::new()).await.is_err(), "not found yet");
        b.add_peer_address(a.peer_id(), addr).await.unwrap();
        b.dial(a.peer_id(), Vec::new()).await.unwrap();
        assert!(b.connections(a.peer_id()).await.unwrap().iter().all(|c| !c.relayed && !c.tor()));
        // Knowing only the address, we learn who is there.
        let (c, _cev) = spawn(&[37; 32], local()).unwrap();
        assert_eq!(c.dial_owner(listening(&a).await.remove(0)).await.unwrap(), a.peer_id());
    }

    /// P12-b: two peers reach each other directly over IPv6.
    #[tokio::test(flavor = "multi_thread")]
    async fn peers_connect_over_ipv6() {
        if !host_has_ipv6() {
            eprintln!("no IPv6 on this host: nothing to connect over");
            return;
        }
        let v6 = || {
            let mut c = NetConfig::client();
            c.mdns = false;
            c.listen = vec!["/ip6/::1/tcp/0".parse().unwrap()];
            c
        };
        let (a, _aev) = spawn(&[33; 32], v6()).unwrap();
        let (b, _bev) = spawn(&[34; 32], v6()).unwrap();
        let addr = listening(&a).await.into_iter().find(is_ip6).expect("an IPv6 listener");
        b.dial(a.peer_id(), vec![addr]).await.unwrap();
        let conns = b.connections(a.peer_id()).await.unwrap();
        assert!(conns.iter().any(|c| is_ip6(&c.remote) && !c.relayed), "{conns:?}");
    }

    /// The helper node on this phone answers AutoNAT too, at one of our own
    /// addresses. That is no proof that others can reach us.
    #[test]
    fn our_own_helper_is_not_another_device() {
        let m = |s: &str| s.parse::<Multiaddr>().unwrap();
        let listen = [m("/ip6/2409:40c1:2c:259a::1/tcp/46091"), m("/ip4/192.168.1.5/tcp/45595")];
        let other = |remote: &str| is_other_device(&m(remote), &listen);
        assert!(!other("/ip6/2409:40c1:2c:259a::1/tcp/4001"), "our IP, the helper's port");
        assert!(!other("/ip4/192.168.1.5/udp/4001/quic-v1"));
        assert!(!other("/ip4/127.0.0.1/tcp/4001"));
        assert!(!other("/ip6/::1/tcp/4001"));
        assert!(other("/ip4/203.0.113.9/tcp/4001"));
        assert!(other("/ip6/2409:40c1:2c:259a::2/tcp/4001"));
        assert!(other("/dns4/node.example.org/tcp/4001"));
    }

    /// §7.6.4: a `friends`-scoped relay takes reservations only from
    /// allowlisted device keys.
    #[tokio::test(flavor = "multi_thread")]
    async fn relay_reservations_only_for_allowlisted_peers() {
        let gate = RelayGate::friends();
        let mut node_cfg = NetConfig::node(0);
        node_cfg.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        node_cfg.advertise_listen_addrs = true;
        node_cfg.relay_gate = Some(gate.clone());
        let (node, _node_events) = spawn(&[21; 32], node_cfg).unwrap();
        let mut addr = None;
        for _ in 0..100 {
            if let Some(a) = node.addresses().await.unwrap().listen.into_iter().next() {
                addr = Some(a.with(Protocol::P2p(node.peer_id())));
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let addr = addr.expect("node is listening");
        assert!(gate.is_open(), "a server node is public, so the gate opens");

        let client = |seed: u8| {
            let mut c = NetConfig::client();
            c.listen = Vec::new();
            c.mdns = false;
            c.autonat = false;
            spawn(&[seed; 32], c).unwrap()
        };
        let (friend, _fe) = client(22);
        let (stranger, _se) = client(23);
        gate.set_allowlist(Some([friend.peer_id()].into()));
        for h in [&friend, &stranger] {
            tokio::time::timeout(Duration::from_secs(5), h.dial(node.peer_id(), vec![addr.clone()])).await.unwrap().unwrap();
            h.listen_on(addr.clone().with(Protocol::P2pCircuit)).await.unwrap();
        }
        let mut friend_ok = false;
        for _ in 0..100 {
            friend_ok = !friend.addresses().await.unwrap().relayed.is_empty();
            if friend_ok {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(friend_ok, "allowlisted peer holds a reservation");
        assert!(stranger.addresses().await.unwrap().relayed.is_empty(), "unlisted peer was refused");
    }

    /// P7: one address can't hold more than `max_per_ip` inbound connections
    /// to a node, however many PeerIds it mints.
    #[tokio::test(flavor = "multi_thread")]
    async fn node_caps_connections_per_ip() {
        let mut node_cfg = NetConfig::node(0);
        node_cfg.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        node_cfg.relay_server = false;
        node_cfg.limits.max_per_ip = Some(2);
        let (node, _node_events) = spawn(&[7; 32], node_cfg).unwrap();
        let mut addr = None;
        for _ in 0..100 {
            if let Some(a) = node.addresses().await.unwrap().listen.into_iter().next() {
                addr = Some(a);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let addr = addr.expect("node is listening");

        let mut clients = Vec::new();
        for i in 0..4u8 {
            let mut c = NetConfig::client();
            c.listen = Vec::new();
            c.mdns = false;
            c.autonat = false;
            let (h, ev) = spawn(&[100 + i; 32], c).unwrap();
            // A dial may resolve just before the node closes it again.
            let _ = tokio::time::timeout(Duration::from_secs(5), h.dial(node.peer_id(), vec![addr.clone()])).await;
            clients.push((h, ev));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let mut connected = 0;
        for (h, _) in &clients {
            if !h.connections(node.peer_id()).await.unwrap().is_empty() {
                connected += 1;
            }
        }
        assert_eq!(connected, 2);
    }
}
