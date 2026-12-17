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

/// What the swarm builder adds next to QUIC and TCP: nothing without a
/// [`crate::TorConfig`].
pub(crate) type Optional = OptionalTransport<Boxed<(PeerId, StreamMuxerBox)>>;
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The Tor transport, or none when `cfg` is `None`. If it hosts an onion
/// service, puts the service's address in `onion` for the swarm to listen on.
#[cfg(not(feature = "tor"))]
pub(crate) fn transport(
    _key: &identity::Keypair,
    cfg: Option<&TorConfig>,
    _onion: &mut Option<Multiaddr>,
) -> Result<Optional, BoxError> {
    match cfg {
        Some(_) => Err("this build has no Tor support (mesh-net feature `tor`)".into()),
        None => Ok(OptionalTransport::none()),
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

#[cfg(feature = "tor")]
mod imp {
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use arti_client::config::TorClientConfigBuilder;
    use arti_client::{DataStream, TorAddr, TorClient};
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
    use tor_cell::relaycell::msg::Connected;
    use tor_hsservice::config::OnionServiceConfigBuilder;
    use tor_hsservice::status::OnionServiceStatus;
    use tor_hsservice::{RunningOnionService, StreamRequest, handle_rend_requests};
    use tor_rtcompat::tokio::TokioRustlsRuntime;

    use super::{BoxError, Optional, onion_multiaddr, onion_target};
    use crate::TorConfig;

    /// Dial and handshake through Tor, both ways. An onion dial can take
    /// minutes while the service asks for proof of work (eigenwallet/core#1190).
    const ONION_TIMEOUT: Duration = Duration::from_secs(180);
    /// The onion service's name in Arti's keystore: its key, and so its
    /// address, persists under this name in `TorConfig::dir`.
    const NICKNAME: &str = "mesh";

    pub(crate) fn transport(
        key: &identity::Keypair,
        cfg: Option<&TorConfig>,
        onion: &mut Option<Multiaddr>,
    ) -> Result<Optional, BoxError> {
        let Some(cfg) = cfg else { return Ok(OptionalTransport::none()) };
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
        // Connect to the Tor network now, not at the first dial: an onion
        // service needs it to publish, and a dial shouldn't wait for it.
        let boot = client.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            match boot.bootstrap().await {
                Ok(()) => tracing::info!(secs = started.elapsed().as_secs(), "Tor connected"),
                Err(e) => tracing::warn!(error = %e, "Tor failed to connect"),
            }
        });
        let mut tor = OnionTransport { client, hosted: None, listening: None };
        if let Some(port) = cfg.onion_port {
            *onion = Some(tor.host(port)?);
        }
        let upgraded = tor
            .upgrade(Version::V1)
            .authenticate(noise::Config::new(key)?)
            .multiplex(yamux::Config::default())
            .map(|(peer, muxer), _| (peer, StreamMuxerBox::new(muxer)));
        Ok(OptionalTransport::some(TransportTimeout::new(upgraded, ONION_TIMEOUT).boxed()))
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
        announced: bool,
        started: Instant,
    }

    struct OnionTransport {
        client: Arc<TorClient<TokioRustlsRuntime>>,
        hosted: Option<Hosted>,
        listening: Option<(ListenerId, Hosted)>,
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
                announced: false,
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
            Ok(Box::pin(async move {
                let started = Instant::now();
                let stream = client.connect(target).await.map_err(err)?;
                tracing::debug!(%addr, ms = started.elapsed().as_millis(), "connected through Tor");
                Ok(TorStream(stream))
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
            // Announced at once, though it may take a while to be reachable:
            // the swarm only polls a listener that has reported an address.
            if !h.announced {
                h.announced = true;
                return Poll::Ready(TransportEvent::NewAddress { listener_id: id, listen_addr: h.addr.clone() });
            }
            match h.requests.poll_next_unpin(cx) {
                Poll::Ready(Some(req)) => {
                    // Any port of ours is accepted: there is one service, and
                    // Noise decides who gets in.
                    let upgrade: Self::ListenerUpgrade = Box::pin(async move {
                        let stream = req.accept(Connected::new_empty()).await.map_err(err)?;
                        Ok(TorStream(stream))
                    });
                    let addr = h.addr.clone();
                    Poll::Ready(TransportEvent::Incoming {
                        listener_id: id,
                        upgrade,
                        local_addr: addr.clone(),
                        // Tor hides the caller: there is no address to send back to.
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
    pub(crate) struct TorStream(DataStream);

    impl AsyncRead for TorStream {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<std::io::Result<usize>> {
            let mut read = ReadBuf::new(buf);
            futures::ready!(TokioRead::poll_read(Pin::new(&mut self.0), cx, &mut read))?;
            Poll::Ready(Ok(read.filled().len()))
        }
    }

    impl AsyncWrite for TorStream {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            TokioWrite::poll_write(Pin::new(&mut self.0), cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            TokioWrite::poll_flush(Pin::new(&mut self.0), cx)
        }

        fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            TokioWrite::poll_shutdown(Pin::new(&mut self.0), cx)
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

    #[cfg(not(feature = "tor"))]
    #[test]
    fn refuses_tor_without_the_feature() {
        let key = identity::Keypair::generate_ed25519();
        let cfg = TorConfig { dir: std::env::temp_dir(), onion_port: None };
        assert!(transport(&key, Some(&cfg), &mut None).is_err());
        assert!(transport(&key, None, &mut None).is_ok());
    }
}
