//! Tor transport (docs/TOR_PLAN.md): dial `/onion3` addresses and host one
//! onion service, through Arti. Tor carries onion addresses only: IP and DNS
//! addresses keep using QUIC and TCP directly.
//!
//! Adapted from libp2p-community-tor (MIT, © 2022 Hannes Furmans), cut down
//! to onion addresses and moved to Arti 0.49: that crate pins Arti 0.47,
//! whose rusqlite cannot share a build with ours.

use libp2p::core::muxing::StreamMuxerBox;
use libp2p::core::transport::{Boxed, OptionalTransport};
use libp2p::{Multiaddr, PeerId};
#[cfg(not(feature = "tor"))]
use {crate::TorConfig, crate::Letterbox, libp2p::identity};

use crate::letterbox::{LetterAnswer, Pass};

/// The Tor side of the transport stack (transport.rs): nothing without a
/// [`crate::TorConfig`].
pub(crate) type Optional = OptionalTransport<Boxed<(PeerId, StreamMuxerBox)>>;
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Whether contacts can come in through our onion service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TorState {
    /// Connecting to the Tor network, or publishing the service there.
    Starting,
    Reachable,
    /// It was reachable and is publishing the service anew, which Tor does
    /// every hour or two and when it changes its entry points. What it
    /// published before holds for hours, so callers most likely still get in.
    Renewing,
    /// Tor runs but gets nowhere: the network most likely blocks it.
    Unavailable,
    /// Tor could not start on this device, or the service stopped.
    Failed,
}

impl TorState {
    /// Whether callers get in, as far as we know.
    pub fn is_up(self) -> bool {
        matches!(self, Self::Reachable | Self::Renewing)
    }
}

/// Our onion service, for the owner's status screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TorStatus {
    pub state: TorState,
    /// Sent and received on the connections to the Tor network since it
    /// started, Tor's own upkeep included.
    pub bytes: u64,
}

/// Reads the current [`TorStatus`].
pub(crate) type Monitor = Box<dyn Fn() -> TorStatus + Send>;

/// Leaves a letter in the letterbox of an onion service (§6.7).
pub(crate) type Letters = std::sync::Arc<
    dyn Fn(&Multiaddr, Pass, Vec<u8>) -> futures::future::BoxFuture<'static, crate::Result<LetterAnswer>> + Send + Sync,
>;

/// Makes a transport for a [`crate::guest`] with this key: it dials through
/// the same Tor client, on circuits that nothing else uses.
pub(crate) type Guests =
    Box<dyn Fn(&libp2p::identity::Keypair) -> Result<Optional, BoxError> + Send + Sync>;

/// Tor, as the swarm needs it.
pub(crate) struct Tor {
    /// None without a [`crate::TorConfig`], or when Tor failed to start.
    pub transport: Optional,
    /// The address of the onion service we host, if any, to listen on.
    pub onion: Option<Multiaddr>,
    /// Set when an onion service was asked for, even if it failed.
    pub monitor: Option<Monitor>,
    /// Set if Tor started.
    pub letters: Option<Letters>,
    /// Set if Tor started.
    pub guests: Option<Guests>,
}

impl Tor {
    fn none() -> Self {
        Self { transport: OptionalTransport::none(), onion: None, monitor: None, letters: None, guests: None }
    }
}

/// The Tor transport and onion service `cfg` asks for.
#[cfg(not(feature = "tor"))]
pub(crate) fn transport(_: &identity::Keypair, cfg: Option<&TorConfig>, _: Option<Letterbox>) -> Result<Tor, BoxError> {
    match cfg {
        Some(_) => Err("this build has no Tor support (mesh-net feature `tor`)".into()),
        None => Ok(Tor::none()),
    }
}

#[cfg(feature = "tor")]
pub(crate) use imp::transport;

/// `/onion3/<56 chars>:<port>` for an onion domain (`<56 chars>.onion`).
#[cfg(any(feature = "tor", test))]
fn onion_multiaddr(domain: &str, port: u16) -> Option<Multiaddr> {
    let name = domain.strip_suffix(".onion")?;
    format!("/onion3/{name}:{port}").parse().ok()
}

/// The onion domain and port an address starts with, for Arti to dial.
/// Anything else is not ours to dial.
#[cfg(any(feature = "tor", test))]
fn onion_target(addr: &Multiaddr) -> Option<(String, u16)> {
    use libp2p::multiaddr::Protocol;
    let mut it = addr.iter();
    let first = it.next()?;
    let Protocol::Onion3(onion) = &first else { return None };
    // A relay circuit through an onion node is the relay transport's job.
    if it.any(|p| matches!(p, Protocol::P2pCircuit)) {
        return None;
    }
    // Displays as `/onion3/<lowercase base32>:<port>`.
    let shown = first.to_string();
    let name = shown.strip_prefix("/onion3/")?.split(':').next()?;
    Some((format!("{name}.onion"), onion.port()))
}

/// Dials and connections through Tor.
#[cfg(any(feature = "tor", test))]
#[derive(Debug, Default, Clone, Copy)]
struct Uses {
    /// So far, over and open ones alike.
    started: u64,
    open: usize,
}

/// One dial, and the connection it becomes; over when dropped.
#[cfg(any(feature = "tor", test))]
#[derive(Debug)]
struct InUse(tokio::sync::watch::Sender<Uses>);

#[cfg(any(feature = "tor", test))]
impl InUse {
    fn new(uses: &tokio::sync::watch::Sender<Uses>) -> Self {
        uses.send_modify(|u| {
            u.started += 1;
            u.open += 1;
        });
        Self(uses.clone())
    }
}

#[cfg(any(feature = "tor", test))]
impl Drop for InUse {
    fn drop(&mut self) {
        self.0.send_modify(|u| u.open -= 1);
    }
}

/// Call `doze` each time Tor was used and then not again for `after`.
#[cfg(any(feature = "tor", test))]
async fn doze_when_idle(
    mut uses: tokio::sync::watch::Receiver<Uses>,
    after: std::time::Duration,
    doze: impl Fn(),
) {
    let mut seen = 0;
    loop {
        if uses.wait_for(|u| u.started > seen).await.is_err() {
            return; // the transport is gone
        }
        loop {
            let Ok(u) = uses.wait_for(|u| u.open == 0).await.map(|u| *u) else { return };
            seen = u.started;
            // By count, not by what is open: a dial can fail before we look.
            match tokio::time::timeout(after, uses.wait_for(|u| u.started > seen)).await {
                Ok(Ok(_)) => {}
                Ok(Err(_)) => return,
                Err(_) => break,
            }
        }
        doze();
    }
}

/// Adds up what passes through the TCP connections Arti opens. Arti keeps no
/// such count itself, and Android's covers the whole app.
#[cfg(feature = "tor")]
mod counted {
    use std::io;
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::task::{Context, Poll, ready};

    use futures::{AsyncRead, AsyncWrite, Stream, StreamExt};
    use tor_rtcompat::{NetStreamListener, NetStreamProvider, StreamOps};

    /// A network provider whose connections add to `bytes`, or one of its
    /// listeners or connections.
    #[derive(Clone)]
    pub(super) struct Counted<T> {
        pub inner: T,
        pub bytes: Arc<AtomicU64>,
    }

    impl<T> Counted<T> {
        fn wrap<U>(&self, inner: U) -> Counted<U> {
            Counted { inner, bytes: self.bytes.clone() }
        }

        fn add(&self, n: usize) {
            self.bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    #[async_trait::async_trait]
    impl<R: NetStreamProvider> NetStreamProvider for Counted<R> {
        type Stream = Counted<R::Stream>;
        type Listener = Counted<R::Listener>;
        type ConnectOptions = R::ConnectOptions;
        type ListenOptions = R::ListenOptions;

        async fn connect(&self, addr: &SocketAddr, options: &Self::ConnectOptions) -> io::Result<Self::Stream> {
            Ok(self.wrap(self.inner.connect(addr, options).await?))
        }

        async fn listen(&self, addr: &SocketAddr, options: &Self::ListenOptions) -> io::Result<Self::Listener> {
            Ok(self.wrap(self.inner.listen(addr, options).await?))
        }
    }

    impl<L: NetStreamListener> NetStreamListener for Counted<L> {
        type Stream = Counted<L::Stream>;
        type Incoming = Counted<L::Incoming>;

        fn incoming(self) -> Self::Incoming {
            Counted { inner: self.inner.incoming(), bytes: self.bytes }
        }

        fn local_addr(&self) -> io::Result<SocketAddr> {
            self.inner.local_addr()
        }
    }

    /// A listener's incoming connections.
    impl<I, S> Stream for Counted<I>
    where
        I: Stream<Item = io::Result<(S, SocketAddr)>> + Unpin,
    {
        type Item = io::Result<(Counted<S>, SocketAddr)>;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let next = ready!(self.inner.poll_next_unpin(cx));
            Poll::Ready(next.map(|r| r.map(|(stream, from)| (self.wrap(stream), from))))
        }
    }

    impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<io::Result<usize>> {
            let n = ready!(Pin::new(&mut self.inner).poll_read(cx, buf))?;
            self.add(n);
            Poll::Ready(Ok(n))
        }
    }

    impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            let n = ready!(Pin::new(&mut self.inner).poll_write(cx, buf))?;
            self.add(n);
            Poll::Ready(Ok(n))
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_close(cx)
        }
    }

    impl<S: StreamOps> StreamOps for Counted<S> {
        fn set_tcp_notsent_lowat(&self, notsent_lowat: u32) -> io::Result<()> {
            self.inner.set_tcp_notsent_lowat(notsent_lowat)
        }

        fn new_handle(&self) -> Box<dyn StreamOps + Send + Unpin> {
            self.inner.new_handle()
        }
    }
}

#[cfg(feature = "tor")]
mod imp {
    use std::pin::Pin;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, PoisonError, Weak};
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use arti_client::config::TorClientConfigBuilder;
    use arti_client::{DataStream, DormantMode, ErrorKind, HasKind, StreamPrefs, TorAddr, TorClient};
    use futures::future::BoxFuture;
    use futures::stream::BoxStream;
    use futures::{AsyncRead, AsyncWrite, StreamExt};
    use libp2p::core::muxing::StreamMuxerBox;
    use libp2p::core::transport::timeout::TransportTimeout;
    use libp2p::core::transport::{DialOpts, ListenerId, OptionalTransport, TransportError, TransportEvent};
    use libp2p::core::upgrade::Version;
    use libp2p::{Multiaddr, Transport, identity, noise, yamux};
    use safelog::DisplayRedacted;
    use tokio::io::{AsyncRead as TokioRead, AsyncWrite as TokioWrite, ReadBuf};
    use tokio::sync::watch;
    use tokio::task::JoinSet;
    use tor_cell::relaycell::msg::Connected;
    use tor_hsservice::config::OnionServiceConfigBuilder;
    use tor_hsservice::status::{OnionServiceStatus, Problem, State};
    use tor_hsservice::{RunningOnionService, StreamRequest, handle_rend_requests};
    use tor_proto::stream::IncomingStreamRequest;
    use tor_rtcompat::tokio::TokioRustlsRuntime as Tokio;
    use tor_rtcompat::{CompoundRuntime, RuntimeSubstExt};

    use super::counted::Counted;
    use super::{BoxError, InUse, Monitor, Tor, TorState, TorStatus, Uses, doze_when_idle, onion_multiaddr, onion_target};
    use super::Letters;
    use crate::letterbox::{self, LETTERBOX_PORT, Letterbox};
    use crate::{NetError, TorConfig};

    /// Tokio, with the TCP connections counted.
    type Runtime = CompoundRuntime<Tokio, Tokio, Tokio, Counted<Tokio>, Tokio, Tokio, Tokio>;

    /// Dial and handshake through Tor. This can take minutes while the
    /// service asks for proof of work (eigenwallet/core#1190).
    const DIAL_TIMEOUT: Duration = Duration::from_secs(180);
    /// Handshake with a caller. Its circuit is already up by then, so this is
    /// a few slow round trips. Kept short because a caller that stalls holds
    /// one of `ConnLimits::max_pending_tor`.
    const ACCEPT_TIMEOUT: Duration = Duration::from_secs(60);
    /// Between attempts to connect to the Tor network.
    const BOOTSTRAP_RETRY: Duration = Duration::from_secs(60);
    /// `TorConfig::on_demand`: pause Tor when it was last used this long ago.
    const PAUSE_AFTER: Duration = Duration::from_secs(5 * 60);
    /// How often, and how far apart, to try for the service's files while
    /// the node before us still holds them.
    const LOCK_TRIES: u32 = 20;
    const LOCK_RETRY: Duration = Duration::from_millis(100);
    /// How long the service may publish itself anew before we no longer call
    /// it reachable. Arti says "bootstrapping" from the moment it wants to,
    /// often until the next upload for the current period, which comes within
    /// two hours of the last one; then it may wait a minute, and five for the
    /// slowest directory. What it published before holds for three hours.
    const RENEW_MAX: Duration = Duration::from_secs(130 * 60);
    /// How long entry points may be failing before we take it that we are
    /// cut off: Arti replaces a single one in seconds.
    const REPAIR_MAX: Duration = Duration::from_secs(60);

    pub(crate) fn transport(
        key: &identity::Keypair,
        cfg: Option<&TorConfig>,
        letterbox: Option<Letterbox>,
    ) -> Result<Tor, BoxError> {
        let Some(cfg) = cfg else { return Ok(Tor::none()) };
        // Tor only adds a way in. Without it the direct addresses still work.
        Ok(start(key, cfg, letterbox).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "Tor failed to start; running without it");
            let failed: Monitor = Box::new(|| TorStatus { state: TorState::Failed, bytes: 0 });
            Tor { monitor: cfg.onion_port.map(|_| failed), ..Tor::none() }
        }))
    }

    /// What the service's state means to its owner. Arti's word that it is
    /// reachable wins over its guess that the network is blocked: that guess
    /// is about connecting, and can outlive the problem. So does `renews`
    /// ([`Past::renews`]), which a blocked network ends within a minute.
    pub(super) fn tor_state(service: State, blocked: bool, renews: bool) -> TorState {
        match service {
            s if s.is_fully_reachable() => TorState::Reachable,
            State::Broken => TorState::Unavailable,
            State::Bootstrapping | State::Recovering if renews => TorState::Renewing,
            _ if blocked => TorState::Unavailable,
            _ => TorState::Starting,
        }
    }

    /// What we saw of the service before: it tells publishing it anew, when
    /// callers still get in, from being cut off.
    #[derive(Clone, Copy, Default)]
    pub(super) struct Past {
        /// Reachable at the last change.
        up: bool,
        /// When that ended, while what was published then still counts.
        until: Option<Instant>,
        /// Since when entry points have been failing.
        lost: Option<Instant>,
    }

    impl Past {
        /// The service changed to `state`; `lost` if entry points failed.
        pub(super) fn note(&mut self, state: State, lost: bool, now: Instant) {
            if state.is_fully_reachable() {
                *self = Self { up: true, ..Self::default() };
                return;
            }
            if std::mem::take(&mut self.up) {
                self.until = Some(now);
            }
            // After a long cut, or an upload that got nowhere, it takes a new
            // one before we call the service reachable again.
            if self.cut_off(now) || !matches!(state, State::Bootstrapping | State::Recovering) {
                self.until = None;
            }
            self.lost = if lost { self.lost.or(Some(now)) } else { None };
        }

        fn cut_off(&self, now: Instant) -> bool {
            self.lost.is_some_and(|since| now.duration_since(since) >= REPAIR_MAX)
        }

        /// Whether callers most likely still get in through what was
        /// published before.
        pub(super) fn renews(&self, now: Instant) -> bool {
            !self.cut_off(now) && (self.up || self.until.is_some_and(|at| now.duration_since(at) < RENEW_MAX))
        }
    }

    fn lost_entry_points(s: &OnionServiceStatus) -> bool {
        matches!(s.current_problem(), Some(Problem::Ipt(_)))
    }

    /// What holds the service up, for the log. Counts only: no relays.
    fn trouble(p: Option<&Problem>) -> String {
        match p {
            None => "none".into(),
            Some(Problem::Ipt(e)) => format!("entry points ({} errors)", e.len()),
            Some(Problem::DescriptorUpload(e)) => format!("publishing ({} errors)", e.len()),
            Some(_) => "other".into(),
        }
    }

    fn start(key: &identity::Keypair, cfg: &TorConfig, letterbox: Option<Letterbox>) -> Result<Tor, BoxError> {
        let rt = Tokio::current()?;
        let bytes = Arc::new(AtomicU64::new(0));
        let runtime = rt.with_tcp_provider(Counted { inner: rt.clone(), bytes: bytes.clone() });
        // Mutated only on Android, below.
        #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
        let mut builder = TorClientConfigBuilder::from_directories(cfg.dir.join("state"), cfg.dir.join("cache"));
        // App data on Android is private to the app by the OS sandbox, but its
        // directories are group-accessible, which Arti's permission check
        // refuses.
        #[cfg(target_os = "android")]
        builder.storage().permissions().dangerously_trust_everyone();
        let client = TorClient::with_runtime(runtime).config(builder.build()?).create_unbootstrapped()?;
        let (uses, in_use) = watch::channel(Uses::default());
        let mut background = JoinSet::new();
        let tor = client.clone();
        if cfg.on_demand && cfg.onion_port.is_none() {
            // Arti connects by itself at the first dial, and wakes at the
            // first one after a pause.
            background.spawn(doze_when_idle(in_use, PAUSE_AFTER, move || {
                tracing::info!("Tor not in use; pausing it");
                tor.set_dormant(DormantMode::Soft);
            }));
        } else {
            // Connect to the Tor network now, not at the first dial: an onion
            // service needs it to publish, and a dial shouldn't wait for it.
            background.spawn(async move {
                let started = Instant::now();
                while let Err(e) = tor.bootstrap().await {
                    tracing::warn!(error = %e, "Tor failed to connect; trying again");
                    tokio::time::sleep(BOOTSTRAP_RETRY).await;
                }
                tracing::info!(secs = started.elapsed().as_secs(), "Tor connected");
            });
        }
        let letters = letters(&client, &uses);
        let guests = guests(&client, &uses);
        let letterbox = letterbox.map(letterbox::Host::new);
        let mut tor = OnionTransport { client, uses, hosted: None, listening: None, letterbox, _background: background };
        let onion = cfg.onion_port.and_then(|port| {
            tor.host(&cfg.onion_name, port)
                .inspect_err(|e| tracing::warn!(error = %e, "can't host an onion service; only dialling through Tor"))
                .ok()
        });
        let monitor = cfg.onion_port.map(|_| tor.monitor(bytes));
        Ok(Tor { transport: secured(tor, key)?, onion, monitor, letters: Some(letters), guests: Some(guests) })
    }

    /// `tor` with the handshake as `key`, and its timeouts.
    fn secured(tor: OnionTransport, key: &identity::Keypair) -> Result<super::Optional, BoxError> {
        let upgraded = tor
            .upgrade(Version::V1)
            .authenticate(noise::Config::new(key)?)
            .multiplex(yamux::Config::default())
            .map(|(peer, muxer), _| (peer, StreamMuxerBox::new(muxer)));
        let timed = TransportTimeout::with_ingoing_timeout(upgraded, ACCEPT_TIMEOUT);
        let timed = TransportTimeout::with_outgoing_timeout(timed, DIAL_TIMEOUT);
        Ok(OptionalTransport::some(timed.boxed()))
    }

    fn guests(client: &Arc<TorClient<Runtime>>, uses: &watch::Sender<Uses>) -> super::Guests {
        let (client, uses) = (client.clone(), uses.clone());
        Box::new(move |key| {
            let tor = OnionTransport {
                // On a circuit we share with it, the node could tell that
                // this is the phone that fetches our own mail.
                client: client.isolated_client(),
                uses: uses.clone(),
                hosted: None,
                listening: None,
                letterbox: None,
                _background: JoinSet::new(),
            };
            secured(tor, key)
        })
    }

    /// Doesn't keep Tor running: that ends with the transport.
    fn letters(client: &Arc<TorClient<Runtime>>, uses: &watch::Sender<Uses>) -> Letters {
        let (client, uses) = (Arc::downgrade(client), uses.clone());
        Arc::new(move |addr, pass, letter| {
            let target = onion_target(addr).and_then(|(domain, _)| TorAddr::from((domain.as_str(), LETTERBOX_PORT)).ok());
            let (client, used) = (client.upgrade(), InUse::new(&uses));
            Box::pin(async move {
                let _used = used;
                let target = target.ok_or(NetError::Protocol("not an onion address"))?;
                // Send the letter along with the call, without waiting for
                // the phone to answer it: that takes a second or more.
                let mut prefs = StreamPrefs::new();
                prefs.optimistic();
                let mut stream = client
                    .ok_or(NetError::Closed)?
                    .connect_with_prefs(target, &prefs)
                    .await
                    .map_err(|e| NetError::Dial(e.to_string()))?;
                letterbox::post(&mut stream, &pass, &letter).await.map_err(|e| NetError::Request(e.to_string()))
            })
        })
    }

    /// The port a caller asks for.
    fn port_of(req: &StreamRequest) -> Option<u16> {
        match req.request() {
            IncomingStreamRequest::Begin(begin) => Some(begin.port().get()),
            _ => None,
        }
    }

    /// A failed Tor dial or accept.
    #[derive(Debug, thiserror::Error)]
    #[error("tor: {0}")]
    pub(crate) struct TorError(String);

    fn err(e: impl std::fmt::Display) -> TorError {
        TorError(e.to_string())
    }

    /// The onion service, launched but not yet listened on, or listened on.
    struct Hosted {
        /// Dropping it stops the service.
        service: Arc<RunningOnionService>,
        addr: Multiaddr,
        requests: BoxStream<'static, StreamRequest>,
        status: Option<BoxStream<'static, OnionServiceStatus>>,
        past: Arc<Mutex<Past>>,
        started: Instant,
    }

    struct OnionTransport {
        client: Arc<TorClient<Runtime>>,
        uses: watch::Sender<Uses>,
        hosted: Option<Hosted>,
        listening: Option<(ListenerId, Hosted)>,
        /// Serves the callers at [`LETTERBOX_PORT`].
        letterbox: Option<letterbox::Host>,
        /// Connects to the Tor network, or pauses Tor when it isn't used.
        /// Stops with the transport, so a node that stopped doesn't keep a
        /// client running.
        _background: JoinSet<()>,
    }

    impl OnionTransport {
        /// Launch the onion service and return its address. Arti keeps its
        /// key under `name`, so the address is the same on every start.
        fn host(&mut self, name: &str, port: u16) -> Result<Multiaddr, BoxError> {
            let svc = OnionServiceConfigBuilder::default().nickname(name.parse()?).build()?;
            let mut tries = 0;
            let launched = loop {
                match self.client.launch_onion_service(svc.clone()) {
                    // A helper that restarts gets here while the old one's
                    // service still shuts down in the background. Without
                    // the wait it would run without Tor until next time.
                    Err(e) if e.kind() == ErrorKind::LocalResourceAlreadyInUse && tries < LOCK_TRIES => {
                        tries += 1;
                        std::thread::sleep(LOCK_RETRY);
                    }
                    done => break done?,
                }
            };
            let (service, rend) = launched.ok_or("the onion service is disabled in its config")?;
            let id = service.onion_address().ok_or("the onion service has no address")?;
            // Our own address, ours to publish: shown unredacted.
            let domain = id.display_unredacted().to_string();
            let addr = onion_multiaddr(&domain, port).ok_or("Arti gave an onion address we can't parse")?;
            tracing::info!(%addr, "onion service launched");
            self.hosted = Some(Hosted {
                status: Some(Box::pin(service.status_events())),
                service,
                addr: addr.clone(),
                requests: Box::pin(handle_rend_requests(rend)),
                past: Arc::default(),
                started: Instant::now(),
            });
            Ok(addr)
        }

        /// Watches the service [`Self::host`] launched, if it did, without
        /// keeping it running.
        fn monitor(&self, bytes: Arc<AtomicU64>) -> Monitor {
            let client = self.client.clone();
            let service = self.hosted.as_ref().map_or_else(Weak::new, |h| Arc::downgrade(&h.service));
            let past = self.hosted.as_ref().map(|h| h.past.clone()).unwrap_or_default();
            Box::new(move || {
                let state = match service.upgrade() {
                    Some(s) => {
                        let renews = past.lock().unwrap_or_else(PoisonError::into_inner).renews(Instant::now());
                        tor_state(s.status().state(), client.bootstrap_status().blocked().is_some(), renews)
                    }
                    None => TorState::Failed,
                };
                TorStatus { state, bytes: bytes.load(Ordering::Relaxed) }
            })
        }
    }

    impl Transport for OnionTransport {
        type Output = TorStream;
        type Error = TorError;
        type ListenerUpgrade = BoxFuture<'static, Result<TorStream, TorError>>;
        type Dial = BoxFuture<'static, Result<TorStream, TorError>>;

        fn listen_on(&mut self, id: ListenerId, addr: Multiaddr) -> Result<(), TransportError<Self::Error>> {
            match self.hosted.take() {
                Some(h) if h.addr == addr => {
                    self.listening = Some((id, h));
                    Ok(())
                }
                other => {
                    self.hosted = other;
                    Err(TransportError::MultiaddrNotSupported(addr))
                }
            }
        }

        fn remove_listener(&mut self, id: ListenerId) -> bool {
            match self.listening.take() {
                Some((lid, h)) if lid == id => {
                    // Keep the service running: it may be listened on again.
                    self.hosted = Some(h);
                    true
                }
                other => {
                    self.listening = other;
                    false
                }
            }
        }

        // Tor neither hole-punches nor reuses ports, so the options don't apply.
        fn dial(&mut self, addr: Multiaddr, _opts: DialOpts) -> Result<Self::Dial, TransportError<Self::Error>> {
            let Some((domain, port)) = onion_target(&addr) else {
                return Err(TransportError::MultiaddrNotSupported(addr));
            };
            let target = TorAddr::from((domain.as_str(), port)).map_err(|e| TransportError::Other(err(e)))?;
            let client = self.client.clone();
            let used = InUse::new(&self.uses);
            Ok(Box::pin(async move {
                let started = Instant::now();
                let result = client.connect(target).await;
                // Includes starting Tor, if this dial had to.
                let secs = started.elapsed().as_secs();
                match result {
                    Ok(stream) => {
                        tracing::info!(secs, "connected through Tor");
                        Ok(TorStream { stream, _used: Some(used) })
                    }
                    Err(e) => {
                        tracing::info!(secs, error = %e, "could not connect through Tor");
                        Err(err(e))
                    }
                }
            }))
        }

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransportEvent<Self::ListenerUpgrade, Self::Error>> {
            let this = &mut *self;
            let Some((id, h)) = this.listening.as_mut() else { return Poll::Pending };
            let id = *id;
            // Log each state change, with the time since launch: T0 measures
            // how long publishing takes.
            let mut status_ended = false;
            if let Some(status) = h.status.as_mut() {
                loop {
                    match status.poll_next_unpin(cx) {
                        Poll::Ready(Some(s)) => {
                            let mut past = h.past.lock().unwrap_or_else(PoisonError::into_inner);
                            past.note(s.state(), lost_entry_points(&s), Instant::now());
                            drop(past);
                            let trouble = trouble(s.current_problem());
                            tracing::info!(state = ?s.state(), %trouble, secs = h.started.elapsed().as_secs(), "onion service");
                        }
                        Poll::Ready(None) => {
                            status_ended = true;
                            break;
                        }
                        Poll::Pending => break,
                    }
                }
            }
            if status_ended {
                h.status = None;
            }
            // No `NewAddress` event for the onion address: every behaviour
            // would see it, and identify and Kademlia would pass it on. The
            // driver has it from `transport`.
            let request = loop {
                match (h.requests.poll_next_unpin(cx), this.letterbox.as_mut()) {
                    // These never get to libp2p.
                    (Poll::Ready(Some(req)), Some(letterbox)) if port_of(&req) == Some(LETTERBOX_PORT) => {
                        letterbox.serve(async move { req.accept(Connected::new_empty()).await });
                    }
                    (request, _) => break request,
                }
            };
            match request {
                Poll::Ready(Some(req)) => {
                    // Any other port of ours is accepted: there is one
                    // service, and Noise decides who gets in.
                    let upgrade: Self::ListenerUpgrade = Box::pin(async move {
                        let stream = req.accept(Connected::new_empty()).await.map_err(err)?;
                        Ok(TorStream { stream, _used: None })
                    });
                    let addr = h.addr.clone();
                    Poll::Ready(TransportEvent::Incoming {
                        listener_id: id,
                        upgrade,
                        local_addr: addr.clone(),
                        // Tor hides the caller: there is no address to send
                        // back to. Ours marks it as `Caller::Tor`.
                        send_back_addr: addr,
                    })
                }
                Poll::Ready(None) => {
                    this.listening = None;
                    Poll::Ready(TransportEvent::ListenerClosed { listener_id: id, reason: Ok(()) })
                }
                Poll::Pending => Poll::Pending,
            }
        }
    }

    /// An Arti stream with the futures I/O traits libp2p's upgrades use.
    #[derive(Debug)]
    pub(crate) struct TorStream {
        stream: DataStream,
        /// `None` for a caller's connection: a client that hosts never pauses.
        _used: Option<InUse>,
    }

    impl AsyncRead for TorStream {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<std::io::Result<usize>> {
            let mut read = ReadBuf::new(buf);
            futures::ready!(TokioRead::poll_read(Pin::new(&mut self.stream), cx, &mut read))?;
            Poll::Ready(Ok(read.filled().len()))
        }
    }

    impl AsyncWrite for TorStream {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            TokioWrite::poll_write(Pin::new(&mut self.stream), cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            TokioWrite::poll_flush(Pin::new(&mut self.stream), cx)
        }

        fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            TokioWrite::poll_shutdown(Pin::new(&mut self.stream), cx)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd";

    #[test]
    fn onion_address_round_trip() {
        let addr = onion_multiaddr(&format!("{NAME}.onion"), 4001).unwrap();
        assert_eq!(addr.to_string(), format!("/onion3/{NAME}:4001"));
        assert_eq!(onion_target(&addr), Some((format!("{NAME}.onion"), 4001)));
        assert_eq!(onion_multiaddr(NAME, 4001), None, "needs the .onion suffix");
    }

    #[test]
    fn dials_onion_addresses_only() {
        let peer = "12D3KooWHKQdssMksNUVLEYeuEJhppu1sAs3RWikM2tebWLtJAef";
        let m = |s: &str| s.parse::<Multiaddr>().unwrap();
        assert_eq!(onion_target(&m(&format!("/onion3/{NAME}:4001/p2p/{peer}"))), Some((format!("{NAME}.onion"), 4001)));
        assert_eq!(onion_target(&m("/ip4/1.2.3.4/tcp/4001")), None);
        assert_eq!(onion_target(&m("/dns/example.org/tcp/4001")), None);
        assert_eq!(onion_target(&m(&format!("/onion3/{NAME}:4001/p2p/{peer}/p2p-circuit"))), None);
    }

    /// A phone's Tor pauses five minutes after its last use, every time.
    #[tokio::test(start_paused = true)]
    async fn tor_pauses_when_unused() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;
        use tokio::time::sleep;

        let after = Duration::from_secs(300);
        let (uses, in_use) = tokio::sync::watch::channel(Uses::default());
        let count = Arc::new(AtomicUsize::new(0));
        let counter = count.clone();
        tokio::spawn(doze_when_idle(in_use, after, move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        let pauses = || count.load(Ordering::Relaxed);

        sleep(after * 3).await;
        assert_eq!(pauses(), 0, "never used: nothing to pause");
        let conn = InUse::new(&uses);
        sleep(after * 3).await;
        assert_eq!(pauses(), 0, "a connection is open");
        drop(conn);
        sleep(after / 2).await;
        drop(InUse::new(&uses)); // a dial that failed at once
        sleep(after * 3 / 4).await;
        assert_eq!(pauses(), 0, "the dial started the wait again");
        sleep(after).await;
        assert_eq!(pauses(), 1);
        drop(InUse::new(&uses));
        sleep(after * 3).await;
        assert_eq!(pauses(), 2, "once more after the next use, and only once");
    }

    #[cfg(not(feature = "tor"))]
    #[test]
    fn refuses_tor_without_the_feature() {
        let key = identity::Keypair::generate_ed25519();
        let cfg = TorConfig {
            dir: std::env::temp_dir(),
            onion_port: None,
            onion_name: crate::ONION_NAME.into(),
            on_demand: false,
        };
        assert!(transport(&key, Some(&cfg), None).is_err());
        assert!(transport(&key, None, None).is_ok());
    }

    /// Tor that can't start (here: a file where its directory should be)
    /// leaves the swarm running on its direct addresses.
    #[cfg(feature = "tor")]
    #[tokio::test(flavor = "multi_thread")]
    async fn tor_failing_to_start_is_not_fatal() {
        let file = std::env::temp_dir().join(format!("mesh-tor-test-{}", std::process::id()));
        std::fs::write(&file, b"not a directory").unwrap();
        let mut cfg = crate::NetConfig::client();
        cfg.mdns = false;
        cfg.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
        cfg.tor = Some(crate::TorConfig {
            dir: file.join("tor"),
            onion_port: Some(4001),
            onion_name: crate::ONION_NAME.into(),
            on_demand: false,
        });
        let (net, _events) = crate::spawn(&[41; 32], cfg).expect("starts without Tor");
        let addrs = net.addresses().await.unwrap();
        assert_eq!(addrs.onion, None);
        assert_eq!(addrs.tor, Some(TorStatus { state: TorState::Failed, bytes: 0 }), "the owner is told");
        std::fs::remove_file(&file).unwrap();
    }

    #[cfg(feature = "tor")]
    #[test]
    fn service_state_for_the_owner() {
        use tor_hsservice::status::State;
        use {TorState::*, imp::tor_state};

        let state = |service, blocked| tor_state(service, blocked, false);
        assert_eq!(state(State::Shutdown, false), Starting, "launched a moment ago");
        assert_eq!(state(State::Bootstrapping, false), Starting);
        assert_eq!(state(State::Recovering, false), Starting);
        assert_eq!(state(State::Bootstrapping, true), Unavailable, "the network blocks Tor");
        assert_eq!(state(State::Broken, false), Unavailable);
        assert_eq!(state(State::Running, false), Reachable);
        assert_eq!(state(State::DegradedReachable, true), Reachable, "reachable whatever Arti guesses");
    }

    /// Arti calls the service "bootstrapping", for up to two hours, when it
    /// publishes it anew. Callers get in meanwhile, so that is not down.
    #[cfg(feature = "tor")]
    #[test]
    fn publishing_anew_is_not_down() {
        use std::time::{Duration, Instant};
        use tor_hsservice::status::State::{self, *};
        use {TorState::*, imp::Past, imp::tor_state};

        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        // The state after `changes` (when, to what, entry points failing), seen at `secs`.
        let seen = |changes: &[(u64, State, bool)], secs| {
            let mut past = Past::default();
            for &(when, state, lost) in changes {
                past.note(state, lost, at(when));
            }
            tor_state(changes.last().unwrap().1, false, past.renews(at(secs)))
        };

        assert_eq!(seen(&[(0, Bootstrapping, false)], 5), Starting, "never was up");
        assert_eq!(seen(&[(0, Running, false)], 9000), Reachable);
        let renews = [(0, Running, false), (3600, Bootstrapping, false)];
        assert_eq!(seen(&renews, 3600), Renewing);
        assert_eq!(seen(&renews, 3600 + 120 * 60), Renewing, "until the next upload");
        assert_eq!(seen(&renews, 3600 + 131 * 60), Starting, "what was published runs out");

        // One entry point is replaced, also long after publishing began.
        let repair = [(0, Running, false), (10, Bootstrapping, false), (3600, Bootstrapping, true)];
        assert_eq!(seen(&repair, 3610), Renewing);
        assert_eq!(seen(&repair, 3670), Starting, "cut off");
        let repaired = [&repair[..], &[(3630, Bootstrapping, false)]].concat();
        assert_eq!(seen(&repaired, 3700), Renewing);
        // Back after a long cut: not reachable before it published again.
        let back = [&repair[..], &[(3900, Bootstrapping, false)]].concat();
        assert_eq!(seen(&back, 3901), Starting);
        assert_eq!(seen(&[&back[..], &[(3950, Running, false)]].concat(), 3951), Reachable);

        // An upload that got nowhere.
        let failed = [(0, Running, false), (10, DegradedUnreachable, false), (20, Bootstrapping, false)];
        assert_eq!(seen(&failed[..2], 11), Starting);
        assert_eq!(seen(&failed, 21), Starting);
        assert_eq!(seen(&[(0, Running, false), (10, Broken, false)], 11), Unavailable);

        assert_eq!(tor_state(Bootstrapping, true, true), Renewing, "a guess that outlived the problem");
        assert!(Renewing.is_up() && Reachable.is_up());
        assert!(!Starting.is_up() && !Unavailable.is_up() && !Failed.is_up());
    }

    /// Tor's data use is what its TCP connections carry, both ways.
    #[cfg(feature = "tor")]
    #[tokio::test(flavor = "multi_thread")]
    async fn counts_what_tor_sends_and_receives() {
        use futures::{AsyncReadExt, AsyncWriteExt};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        use tor_rtcompat::NetStreamProvider;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let relay = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut s, _) = listener.accept().unwrap();
            let mut got = [0; 5];
            s.read_exact(&mut got).unwrap();
            s.write_all(b"answer").unwrap();
            got
        });

        let bytes = Arc::new(AtomicU64::new(0));
        let inner = tor_rtcompat::tokio::TokioRustlsRuntime::current().unwrap();
        let net = counted::Counted { inner, bytes: bytes.clone() };
        let mut s = net.connect(&addr, &Default::default()).await.unwrap();
        s.write_all(b"hello").await.unwrap();
        s.flush().await.unwrap();
        let mut answer = [0; 6];
        s.read_exact(&mut answer).await.unwrap();
        assert_eq!((&relay.join().unwrap(), &answer), (b"hello", b"answer"));
        assert_eq!(bytes.load(Ordering::Relaxed), 11);
    }
}
