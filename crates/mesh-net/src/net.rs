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
use libp2p::multiaddr::Protocol;
use libp2p::request_response::{self, OutboundRequestId, ResponseChannel};
use libp2p::swarm::dial_opts::{DialOpts, PeerCondition};
use libp2p::swarm::{ConnectionId, SwarmEvent};
use libp2p::{Multiaddr, PeerId, Swarm, identify, identity, kad, mdns, noise, relay, tcp, yamux};
use mesh_crypto::LOCATOR_TTL_SECS;
use mesh_proto::{
    ChunkRequest, ChunkResponse, Envelope, KeysRequest, KeysResponse, MailboxRequest, MailboxResponse, MsgAck,
    protocols,
};
use tokio::sync::{mpsc, oneshot};

use crate::behaviour::{Behaviour, BehaviourEvent};
use crate::config::NetConfig;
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
    /// Our listen, external or relay addresses changed: republish the locator.
    AddressesChanged,
    /// A relay accepted our reservation.
    ReservationAccepted { relay: PeerId },
    ConnectionEstablished { peer: PeerId, relayed: bool },
    ConnectionClosed { peer: PeerId },
}

/// One open connection to a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnInfo {
    pub remote: Multiaddr,
    pub relayed: bool,
}

/// Our addresses as the swarm sees them.
#[derive(Debug, Clone, Default)]
pub struct Addresses {
    pub listen: Vec<Multiaddr>,
    pub external: Vec<Multiaddr>,
    /// `<relay>/p2p-circuit` listeners with an accepted reservation.
    pub relayed: Vec<Multiaddr>,
}

enum Outbound {
    Msg(Envelope),
    Chunk(ChunkRequest),
    Mailbox(MailboxRequest),
    Keys(KeysRequest),
}

enum Inbound {
    Msg(MsgAck),
    Chunk(ChunkResponse),
    Mailbox(MailboxResponse),
    Keys(KeysResponse),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Msg,
    Chunk,
    Mailbox,
    Keys,
}

enum Command {
    Request { peer: PeerId, addrs: Vec<Multiaddr>, req: Outbound, reply: oneshot::Sender<Result<Inbound>> },
    Dial { peer: PeerId, addrs: Vec<Multiaddr>, reply: oneshot::Sender<Result<()>> },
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
    typed_request!(mailbox, MailboxRequest, Mailbox, MailboxResponse, "`/mesh/mailbox` request.");
    typed_request!(keys, KeysRequest, Keys, KeysResponse, "`/mesh/keys` request.");

    /// Open a connection to `peer` using exactly `addrs`. Resolves when it is
    /// up; wrap in a timeout (§6.4 uses 3 s for direct addresses).
    pub async fn dial(&self, peer: PeerId, addrs: Vec<Multiaddr>) -> Result<()> {
        self.call(|reply| Command::Dial { peer, addrs, reply }).await?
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
    let swarm = libp2p::SwarmBuilder::with_existing_identity(keypair)
        .with_tokio()
        .with_tcp(tcp::Config::default().nodelay(true), noise::Config::new, yamux::Config::default)
        .map_err(|e| build_err(&e))?
        .with_quic()
        .with_dns()
        .map_err(|e| build_err(&e))?
        .with_relay_client(noise::Config::new, yamux::Config::default)
        .map_err(|e| build_err(&e))?
        .with_behaviour(|key, relay_client| Behaviour::new(key, relay_client, &config))
        .map_err(|e| build_err(&e))?
        .with_swarm_config(|c| c.with_idle_connection_timeout(config.idle_timeout))
        .build();

    let (cmd_tx, cmd_rx) = mpsc::channel(256);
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
        max_per_ip: config.limits.max_per_ip,
        inbound_ips: HashMap::new(),
        per_ip: HashMap::new(),
        relay_listeners: HashSet::new(),
        reservations: HashMap::new(),
    };
    for addr in &config.listen {
        driver.swarm.listen_on(addr.clone()).map_err(|e| build_err(&e))?;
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
    Ok((NetHandle { tx: cmd_tx, peer_id }, ev_rx))
}

enum ReplyReady {
    Msg(ResponseChannel<MsgAck>, MsgAck),
    Chunk(ResponseChannel<ChunkResponse>, ChunkResponse),
    Mailbox(ResponseChannel<MailboxResponse>, MailboxResponse),
    Keys(ResponseChannel<KeysResponse>, KeysResponse),
}

/// Values found so far for a DHT lookup, and who is waiting for them.
type PendingGet = (Vec<Vec<u8>>, oneshot::Sender<Result<Vec<Vec<u8>>>>);

struct Driver {
    swarm: Swarm<Behaviour>,
    advertise_listen: bool,
    events: mpsc::Sender<NetEvent>,
    pending: HashMap<(Kind, OutboundRequestId), oneshot::Sender<Result<Inbound>>>,
    dials: HashMap<ConnectionId, oneshot::Sender<Result<()>>>,
    puts: HashMap<kad::QueryId, oneshot::Sender<Result<()>>>,
    gets: HashMap<kad::QueryId, PendingGet>,
    replies: FuturesUnordered<BoxFuture<'static, Option<ReplyReady>>>,
    conns: HashMap<PeerId, HashMap<ConnectionId, ConnInfo>>,
    /// Per-IP cap on direct inbound connections, and the counts behind it.
    max_per_ip: Option<u32>,
    inbound_ips: HashMap<ConnectionId, IpAddr>,
    per_ip: HashMap<IpAddr, u32>,
    relay_listeners: HashSet<libp2p::core::transport::ListenerId>,
    reservations: HashMap<PeerId, Multiaddr>,
}

impl Driver {
    async fn run(mut self, mut commands: mpsc::Receiver<Command>) {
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
        if !is_relayed(&addr) {
            self.swarm.behaviour_mut().kad.add_address(&peer, addr);
        }
    }

    fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Request { peer, addrs, req, reply } => {
                let b = self.swarm.behaviour_mut();
                let (kind, id) = match req {
                    Outbound::Msg(r) => (Kind::Msg, b.msg.send_request_with_addresses(&peer, r, addrs)),
                    Outbound::Chunk(r) => (Kind::Chunk, b.chunk.send_request_with_addresses(&peer, r, addrs)),
                    Outbound::Mailbox(r) => (Kind::Mailbox, b.mailbox.send_request_with_addresses(&peer, r, addrs)),
                    Outbound::Keys(r) => (Kind::Keys, b.keys.send_request_with_addresses(&peer, r, addrs)),
                };
                self.pending.insert((kind, id), reply);
            }
            Command::Dial { peer, addrs, reply } => {
                if addrs.is_empty() {
                    let _ = reply.send(Err(NetError::Dial("no addresses".into())));
                    return;
                }
                let opts = DialOpts::peer_id(peer).addresses(addrs).condition(PeerCondition::Always).build();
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
                if let (Some(max), false, ConnectedPoint::Listener { .. }) = (self.max_per_ip, relayed, &endpoint)
                    && let Some(ip) = ip_of(&remote)
                {
                    self.inbound_ips.insert(connection_id, ip);
                    let n = self.per_ip.entry(ip).or_default();
                    *n += 1;
                    if *n > max {
                        tracing::debug!(%ip, "too many connections from one address; closing");
                        self.swarm.close_connection(connection_id);
                    }
                }
                self.conns.entry(peer_id).or_default().insert(connection_id, ConnInfo { remote, relayed });
                if let Some(tx) = self.dials.remove(&connection_id) {
                    let _ = tx.send(Ok(()));
                }
                self.emit(NetEvent::ConnectionEstablished { peer: peer_id, relayed });
            }
            SwarmEvent::ConnectionClosed { peer_id, connection_id, num_established, .. } => {
                if let Some(ip) = self.inbound_ips.remove(&connection_id)
                    && let Some(n) = self.per_ip.get_mut(&ip)
                {
                    *n -= 1;
                    if *n == 0 {
                        self.per_ip.remove(&ip);
                    }
                }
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
            }
            SwarmEvent::ExternalAddrConfirmed { address } => {
                tracing::info!(%address, "external address confirmed");
                self.emit(NetEvent::AddressesChanged);
            }
            SwarmEvent::ExternalAddrExpired { .. } => self.emit(NetEvent::AddressesChanged),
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
            BehaviourEvent::Kad(e) => self.kad_event(e),
            BehaviourEvent::Identify(identify::Event::Received { peer_id, info, .. }) => {
                // Nodes serve the DHT; learn their addresses for routing.
                let kad_proto = libp2p::StreamProtocol::new(protocols::KAD);
                if info.protocols.contains(&kad_proto) {
                    for addr in info.listen_addrs.into_iter().filter(|a| !is_relayed(a)) {
                        self.swarm.behaviour_mut().kad.add_address(&peer_id, addr);
                    }
                }
            }
            BehaviourEvent::Mdns(mdns::Event::Discovered(list)) => {
                for (peer, addr) in list {
                    self.swarm.add_peer_address(peer, addr);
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
        let kad::Event::OutboundQueryProgressed { id, result, step, .. } = ev else { return };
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
