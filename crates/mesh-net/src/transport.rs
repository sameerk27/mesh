//! The transport stack: relay circuits, TCP and QUIC (with DNS names), and
//! Tor. This is what libp2p's `SwarmBuilder` puts together, except that the
//! builder has one connection timeout for every transport. Its 10 s cuts off
//! onion dials, which can take minutes, and raising it for all would let
//! stalled handshakes hold a node's inbound slots just as long.

use std::time::Duration;

use libp2p::core::muxing::StreamMuxerBox;
use libp2p::core::transport::Boxed;
use libp2p::core::transport::timeout::TransportTimeout;
use libp2p::core::upgrade::Version;
use libp2p::{PeerId, Transport, dns, identity, noise, quic, relay, tcp, yamux};

use crate::tor;

/// Connect and handshake without Tor, both ways: the builder's default.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// What every transport yields: an authenticated peer and its streams.
type Connected = (PeerId, StreamMuxerBox);
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Everything the swarm dials and listens with, and the relay client
/// behaviour that belongs to its circuits.
pub(crate) fn build(
    key: &identity::Keypair,
    tor: tor::Optional,
) -> Result<(Boxed<Connected>, relay::client::Behaviour), BoxError> {
    let tcp = tcp::tokio::Transport::new(tcp::Config::default().nodelay(true))
        .upgrade(Version::V1Lazy)
        .authenticate(noise::Config::new(key)?)
        .multiplex(yamux::Config::default())
        .map(|(peer, muxer), _| (peer, StreamMuxerBox::new(muxer)));
    let quic = quic::tokio::Transport::new(quic::Config::new(key))
        .map(|(peer, muxer), _| (peer, StreamMuxerBox::new(muxer)));
    let direct = dns::tokio::Transport::system(tcp.or_transport(quic).map(|either, _| either.into_inner()))?;
    let (circuits, relay_client) = relay::client::new(key.public().to_peer_id());
    let circuits = circuits
        .upgrade(Version::V1Lazy)
        .authenticate(noise::Config::new(key)?)
        .multiplex(yamux::Config::default())
        .map(|(peer, muxer), _| (peer, StreamMuxerBox::new(muxer)));
    // Circuits first: TCP would dial a circuit address's relay as the peer.
    let ip = circuits.or_transport(direct).map(|either, _| either.into_inner());
    Ok((join(ip, CONNECT_TIMEOUT, tor), relay_client))
}

/// `ip` under its own timeout next to Tor, which brings its own.
fn join<T>(ip: T, timeout: Duration, tor: tor::Optional) -> Boxed<Connected>
where
    T: Transport<Output = Connected> + Send + Unpin + 'static,
    T::Dial: Send + 'static,
    T::ListenerUpgrade: Send + 'static,
    T::Error: Send + Sync + 'static,
{
    tor.or_transport(TransportTimeout::new(ip, timeout)).map(|either, _| either.into_inner()).boxed()
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use futures::future::{Pending, pending};
    use libp2p::Multiaddr;
    use libp2p::core::Endpoint;
    use libp2p::core::transport::{DialOpts, ListenerId, OptionalTransport, PortUse, TransportError, TransportEvent};

    use super::*;
    use crate::is_onion;

    /// Dials that never finish, to onion addresses or to all others.
    struct Stuck {
        onion: bool,
    }

    impl Transport for Stuck {
        type Output = Connected;
        type Error = io::Error;
        type ListenerUpgrade = Pending<Result<Connected, io::Error>>;
        type Dial = Pending<Result<Connected, io::Error>>;

        fn listen_on(&mut self, _: ListenerId, addr: Multiaddr) -> Result<(), TransportError<io::Error>> {
            Err(TransportError::MultiaddrNotSupported(addr))
        }

        fn remove_listener(&mut self, _: ListenerId) -> bool {
            false
        }

        fn dial(&mut self, addr: Multiaddr, _: DialOpts) -> Result<Self::Dial, TransportError<io::Error>> {
            if is_onion(&addr) == self.onion { Ok(pending()) } else { Err(TransportError::MultiaddrNotSupported(addr)) }
        }

        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransportEvent<Self::ListenerUpgrade, io::Error>> {
            Poll::Pending
        }
    }

    /// An onion dial outlives the timeout of every other dial.
    #[tokio::test]
    async fn onion_dials_have_their_own_timeout() {
        let short = Duration::from_millis(50);
        let tor = TransportTimeout::new(Stuck { onion: true }, Duration::from_secs(60)).boxed();
        let mut t = join(Stuck { onion: false }, short, OptionalTransport::some(tor));
        let opts = DialOpts { role: Endpoint::Dialer, port_use: PortUse::Reuse };
        let onion = "/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001".parse().unwrap();
        let Ok(direct) = t.dial("/ip4/192.0.2.1/tcp/1".parse().unwrap(), opts) else { panic!("direct dial refused") };
        let Ok(onion) = t.dial(onion, opts) else { panic!("onion dial refused") };
        let direct = tokio::time::timeout(Duration::from_secs(10), direct).await;
        assert!(matches!(direct, Ok(Err(_))), "the direct dial timed out by itself");
        assert!(tokio::time::timeout(short * 4, onion).await.is_err(), "the onion dial is still going");
    }

    /// Without Tor, onion addresses are refused, not left hanging.
    #[tokio::test]
    async fn onion_dials_need_tor() {
        let mut t = join(Stuck { onion: false }, CONNECT_TIMEOUT, OptionalTransport::none());
        let opts = DialOpts { role: Endpoint::Dialer, port_use: PortUse::Reuse };
        let onion = "/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001".parse().unwrap();
        assert!(matches!(t.dial(onion, opts), Err(TransportError::MultiaddrNotSupported(_))));
    }
}
