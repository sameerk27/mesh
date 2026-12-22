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
use {crate::TorConfig, libp2p::identity};

/// The Tor side of the transport stack (transport.rs): nothing without a
/// [`crate::TorConfig`].
pub(crate) type Optional = OptionalTransport<Boxed<(PeerId, StreamMuxerBox)>>;
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The Tor transport, or none when `cfg` is `None`, and the address of the
/// onion service it hosts, if any, for the swarm to listen on.
#[cfg(not(feature = "tor"))]
pub(crate) fn transport(
    _key: &identity::Keypair,
    cfg: Option<&TorConfig>,
) -> Result<(Optional, Option<Multiaddr>), BoxError> {
    match cfg {
        Some(_) => Err("this build has no Tor support (mesh-net feature `tor`)".into()),
        None => Ok((OptionalTransport::none(), None)),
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

#[cfg(feature = "tor")]
mod imp {
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use arti_client::config::TorClientConfigBuilder;
    use arti_client::{DataStream, DormantMode, TorAddr, TorClient};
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
    use tor_hsservice::status::OnionServiceStatus;
    use tor_hsservice::{RunningOnionService, StreamRequest, handle_rend_requests};
    use tor_rtcompat::tokio::TokioRustlsRuntime;

    use super::{BoxError, InUse, Optional, Uses, doze_when_idle, onion_multiaddr, onion_target};
    use crate::TorConfig;

    /// Dial and handshake through Tor. This can take minutes while the
    /// service asks for proof of work (eigenwallet/core#1190).
    const DIAL_TIMEOUT: Duration = Duration::from_secs(180);
    /// Handshake with a caller. Its circuit is already up by then, so this is
    /// a few slow round trips. Kept short because a caller that stalls holds
    /// one of `ConnLimits::max_pending_incoming`, shared with direct callers.
    const ACCEPT_TIMEOUT: Duration = Duration::from_secs(60);
    /// Between attempts to connect to the Tor network.
    const BOOTSTRAP_RETRY: Duration = Duration::from_secs(60);
    /// `TorConfig::on_demand`: pause Tor when it was last used this long ago.
    const PAUSE_AFTER: Duration = Duration::from_secs(5 * 60);
    /// The onion service's name in Arti's keystore: its key, and so its
    /// address, persists under this name in `TorConfig::dir`.
    const NICKNAME: &str = "mesh";

    pub(crate) fn transport(
        key: &identity::Keypair,
        cfg: Option<&TorConfig>,
    ) -> Result<(Optional, Option<Multiaddr>), BoxError> {
        let Some(cfg) = cfg else { return Ok((OptionalTransport::none(), None)) };
        // Tor only adds a way in. Without it the direct addresses still work.
        Ok(start(key, cfg).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "Tor failed to start; running without it");
            (OptionalTransport::none(), None)
        }))
    }

    fn start(key: &identity::Keypair, cfg: &TorConfig) -> Result<(Optional, Option<Multiaddr>), BoxError> {
        let runtime = TokioRustlsRuntime::current()?;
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
        let mut tor = OnionTransport { client, uses, hosted: None, listening: None, _background: background };
        let onion = cfg.onion_port.and_then(|port| {
            tor.host(port)
                .inspect_err(|e| tracing::warn!(error = %e, "can't host an onion service; only dialling through Tor"))
                .ok()
        });
        let upgraded = tor
            .upgrade(Version::V1)
            .authenticate(noise::Config::new(key)?)
            .multiplex(yamux::Config::default())
            .map(|(peer, muxer), _| (peer, StreamMuxerBox::new(muxer)));
        let timed = TransportTimeout::with_ingoing_timeout(upgraded, ACCEPT_TIMEOUT);
        let timed = TransportTimeout::with_outgoing_timeout(timed, DIAL_TIMEOUT);
        Ok((OptionalTransport::some(timed.boxed()), onion))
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
        _service: Arc<RunningOnionService>,
        addr: Multiaddr,
        requests: BoxStream<'static, StreamRequest>,
        status: Option<BoxStream<'static, OnionServiceStatus>>,
        started: Instant,
    }

    struct OnionTransport {
        client: Arc<TorClient<TokioRustlsRuntime>>,
        uses: watch::Sender<Uses>,
        hosted: Option<Hosted>,
        listening: Option<(ListenerId, Hosted)>,
        /// Connects to the Tor network, or pauses Tor when it isn't used.
        /// Stops with the transport, so a node that stopped doesn't keep a
        /// client running.
        _background: JoinSet<()>,
    }

    impl OnionTransport {
        /// Launch the onion service and return its address. Arti keeps its
        /// key, so the address is the same on every start.
        fn host(&mut self, port: u16) -> Result<Multiaddr, BoxError> {
            let svc = OnionServiceConfigBuilder::default().nickname(NICKNAME.parse()?).build()?;
            let (service, rend) =
                self.client.launch_onion_service(svc)?.ok_or("the onion service is disabled in its config")?;
            let id = service.onion_address().ok_or("the onion service has no address")?;
            // Our own address, ours to publish: shown unredacted.
            let domain = id.display_unredacted().to_string();
            let addr = onion_multiaddr(&domain, port).ok_or("Arti gave an onion address we can't parse")?;
            tracing::info!(%addr, "onion service launched");
            self.hosted = Some(Hosted {
                status: Some(Box::pin(service.status_events())),
                _service: service,
                addr: addr.clone(),
                requests: Box::pin(handle_rend_requests(rend)),
                started: Instant::now(),
            });
            Ok(addr)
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
            let Some((id, h)) = self.listening.as_mut() else { return Poll::Pending };
            let id = *id;
            // Log each state change, with the time since launch: T0 measures
            // how long publishing takes.
            let mut status_ended = false;
            if let Some(status) = h.status.as_mut() {
                loop {
                    match status.poll_next_unpin(cx) {
                        Poll::Ready(Some(s)) => {
                            tracing::info!(state = ?s.state(), secs = h.started.elapsed().as_secs(), "onion service");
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
            match h.requests.poll_next_unpin(cx) {
                Poll::Ready(Some(req)) => {
                    // Any port of ours is accepted: there is one service, and
                    // Noise decides who gets in.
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
                    self.listening = None;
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
        let cfg = TorConfig { dir: std::env::temp_dir(), onion_port: None, on_demand: false };
        assert!(transport(&key, Some(&cfg)).is_err());
        assert!(transport(&key, None).is_ok());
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
        cfg.tor = Some(crate::TorConfig { dir: file.join("tor"), onion_port: Some(4001), on_demand: false });
        let (net, _events) = crate::spawn(&[41; 32], cfg).expect("starts without Tor");
        assert_eq!(net.addresses().await.unwrap().onion, None);
        std::fs::remove_file(&file).unwrap();
    }
}
