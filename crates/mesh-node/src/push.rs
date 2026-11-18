//! UnifiedPush wake sender (PROTOCOL.md §7.5, role in §7.1).
//!
//! When an envelope is deposited for an account that registered a push
//! endpoint, the node POSTs an **empty** body to that endpoint. The phone's
//! distributor wakes the app, which connects and fetches. The distributor
//! learns only that something arrived.
//!
//! At most one push per account per [`MIN_INTERVAL`]. A deposit inside the
//! window is not dropped: one trailing push goes out when the window ends, so
//! a message that lands just after the app finished fetching still wakes it.
//!
//! The endpoint is a URL chosen by an unauthenticated-in-practice client, so
//! the node treats it as hostile: HTTPS only, no redirects, no proxies, and
//! every address the host resolves to must be public (no SSRF into the
//! operator's network). `allow_local` lifts these checks for local tests.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::Instant;

/// §7.5: one push per 60 seconds per account.
pub const MIN_INTERVAL: Duration = Duration::from_secs(60);

/// How long one POST may take.
const POST_TIMEOUT: Duration = Duration::from_secs(10);

/// Most POSTs in flight at once.
const MAX_IN_FLIGHT: usize = 32;

/// Wakes waiting for the sender task; more are dropped (the app's periodic
/// check still picks the mail up).
const QUEUE: usize = 4096;

/// Push settings for the node.
#[derive(Debug, Clone, Copy)]
pub struct PushPolicy {
    /// The UnifiedPush wake sender role (§7.1: off by default).
    pub enabled: bool,
    /// Accept `http://` and private or loopback addresses. Tests only.
    pub allow_local: bool,
    /// Pushes per account are at least this far apart ([`MIN_INTERVAL`]).
    pub min_interval: Duration,
}

impl Default for PushPolicy {
    fn default() -> Self {
        Self { enabled: false, allow_local: false, min_interval: MIN_INTERVAL }
    }
}

/// One wake-up to send: an account received mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wake {
    /// The account's MOK; the rate limit is per account.
    pub account: Vec<u8>,
    pub endpoint: String,
}

/// Whether `url` is acceptable as a push endpoint. Called at `Register`, so a
/// bad endpoint is refused up front rather than failing on every deposit.
pub fn check_endpoint(url: &str, allow_local: bool) -> Result<(), &'static str> {
    let u = Url::parse(url).map_err(|_| "push endpoint is not a URL")?;
    match u.scheme() {
        "https" => {}
        "http" if allow_local => {}
        _ => return Err("push endpoint must be https"),
    }
    let host = u.host().ok_or("push endpoint has no host")?;
    if !allow_local {
        let literal = match host {
            url::Host::Ipv4(ip) => Some(IpAddr::V4(ip)),
            url::Host::Ipv6(ip) => Some(IpAddr::V6(ip)),
            url::Host::Domain(d) => {
                let d = d.trim_end_matches('.').to_ascii_lowercase();
                if d == "localhost" || d.ends_with(".localhost") {
                    return Err("push endpoint must be a public host");
                }
                None
            }
        };
        if literal.is_some_and(|ip| !is_public(ip)) {
            return Err("push endpoint must be a public host");
        }
    }
    Ok(())
}

/// Whether `ip` is a public unicast address (std's `is_global` is unstable).
pub fn is_public(ip: IpAddr) -> bool {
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

fn is_public_v4(ip: Ipv4Addr) -> bool {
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
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // benchmarking 198.18/15
        || o[0] >= 240) // reserved
}

/// Resolves names and drops every non-public address, so a public-looking
/// name that points inside the operator's network can't be used.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            let public: Vec<SocketAddr> = found.into_iter().filter(|a| is_public(a.ip())).collect();
            if public.is_empty() {
                return Err("push endpoint does not resolve to a public address".into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// Sends one empty POST. A trait so tests can record pushes instead.
pub trait Post: Send + Sync + 'static {
    fn post(&self, endpoint: String) -> Pin<Box<dyn Future<Output = Result<u16, String>> + Send>>;
}

/// The real sender: reqwest over rustls.
pub struct HttpPost {
    client: reqwest::Client,
}

impl HttpPost {
    pub fn new(allow_local: bool) -> Result<Self, reqwest::Error> {
        let mut b = reqwest::Client::builder()
            .user_agent(concat!("mesh-node/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(POST_TIMEOUT);
        if !allow_local {
            b = b.https_only(true).dns_resolver(Arc::new(PublicOnly));
        }
        Ok(Self { client: b.build()? })
    }
}

impl Post for HttpPost {
    fn post(&self, endpoint: String) -> Pin<Box<dyn Future<Output = Result<u16, String>> + Send>> {
        let req = self
            .client
            .post(endpoint)
            // Web Push headers (RFC 8030); plain UnifiedPush servers ignore them.
            .header("TTL", "86400")
            .header("Urgency", "high")
            .header(reqwest::header::CONTENT_LENGTH, "0")
            .body(Vec::<u8>::new());
        Box::pin(async move {
            let r = req.send().await.map_err(|e| e.without_url().to_string())?;
            Ok(r.status().as_u16())
        })
    }
}

/// Handle to the sender task. Cheap to clone.
#[derive(Clone)]
pub struct Pusher {
    tx: mpsc::Sender<Wake>,
}

impl Pusher {
    /// Start the sender task. Must be called inside a Tokio runtime.
    pub fn spawn(post: Arc<dyn Post>, min_interval: Duration) -> Self {
        let (tx, rx) = mpsc::channel(QUEUE);
        tokio::spawn(run(post, min_interval, rx));
        Self { tx }
    }

    /// Queue a wake-up. Never blocks; drops it if the queue is full.
    pub fn wake(&self, w: Wake) {
        if self.tx.try_send(w).is_err() {
            tracing::debug!("push queue full; dropping a wake-up");
        }
    }
}

struct Account {
    endpoint: String,
    last: Instant,
    /// A deposit arrived inside the window; push again when it ends.
    trailing: bool,
}

async fn run(post: Arc<dyn Post>, min_interval: Duration, mut rx: mpsc::Receiver<Wake>) {
    let mut accounts: HashMap<Vec<u8>, Account> = HashMap::new();
    let (due_tx, mut due_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let slots = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
    let send = |endpoint: String| {
        let post = post.clone();
        let slots = slots.clone();
        tokio::spawn(async move {
            let Ok(_permit) = slots.acquire_owned().await else { return };
            match post.post(endpoint).await {
                Ok(s) if (200..300).contains(&s) => {}
                // 404/410: the distributor dropped the registration. The app
                // re-registers with a new endpoint when that happens.
                Ok(s) => tracing::debug!(status = s, "push endpoint refused the wake-up"),
                Err(e) => tracing::debug!(error = %e, "push failed"),
            }
        });
    };
    loop {
        tokio::select! {
            w = rx.recv() => {
                let Some(w) = w else { break };
                let now = Instant::now();
                match accounts.get_mut(&w.account) {
                    Some(a) if now.duration_since(a.last) < min_interval => {
                        a.endpoint = w.endpoint;
                        if !a.trailing {
                            a.trailing = true;
                            let due = due_tx.clone();
                            let at = a.last + min_interval;
                            let account = w.account;
                            tokio::spawn(async move {
                                tokio::time::sleep_until(at).await;
                                let _ = due.send(account);
                            });
                        }
                    }
                    _ => {
                        send(w.endpoint.clone());
                        accounts.insert(w.account, Account { endpoint: w.endpoint, last: now, trailing: false });
                    }
                }
                if accounts.len() > 10_000 {
                    accounts.retain(|_, a| a.trailing || now.duration_since(a.last) < min_interval);
                }
            }
            Some(account) = due_rx.recv() => {
                if let Some(a) = accounts.get_mut(&account) && a.trailing {
                    a.trailing = false;
                    a.last = Instant::now();
                    send(a.endpoint.clone());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Record(Mutex<Vec<(String, Instant)>>);

    impl Post for Record {
        fn post(&self, endpoint: String) -> Pin<Box<dyn Future<Output = Result<u16, String>> + Send>> {
            self.0.lock().unwrap().push((endpoint, Instant::now()));
            Box::pin(async { Ok(200) })
        }
    }

    fn wake(account: u8, endpoint: &str) -> Wake {
        Wake { account: vec![account], endpoint: endpoint.into() }
    }

    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_push_per_minute_per_account_with_a_trailing_push() {
        let rec = Arc::new(Record::default());
        let p = Pusher::spawn(rec.clone(), MIN_INTERVAL);
        let t0 = Instant::now();
        p.wake(wake(1, "https://a/1"));
        settle().await;
        assert_eq!(rec.0.lock().unwrap().len(), 1, "first deposit pushes at once");

        // Three more deposits inside the minute: one trailing push at t0+60s.
        for _ in 0..3 {
            tokio::time::advance(Duration::from_secs(5)).await;
            p.wake(wake(1, "https://a/1"));
        }
        // Another account is limited separately.
        p.wake(wake(2, "https://b/2"));
        settle().await;
        assert_eq!(rec.0.lock().unwrap().len(), 2);

        tokio::time::advance(Duration::from_secs(46)).await;
        settle().await;
        let got = rec.0.lock().unwrap().clone();
        assert_eq!(got.len(), 3);
        assert_eq!(got[2].0, "https://a/1");
        assert!(got[2].1 - t0 >= MIN_INTERVAL, "trailing push waits for the window");

        // Quiet afterwards: nothing more is sent.
        tokio::time::advance(Duration::from_secs(300)).await;
        settle().await;
        assert_eq!(rec.0.lock().unwrap().len(), 3);

        // After a quiet minute the next deposit pushes at once again.
        p.wake(wake(1, "https://a/1"));
        settle().await;
        assert_eq!(rec.0.lock().unwrap().len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn trailing_push_uses_the_newest_endpoint() {
        let rec = Arc::new(Record::default());
        let p = Pusher::spawn(rec.clone(), MIN_INTERVAL);
        p.wake(wake(1, "https://old/"));
        tokio::time::advance(Duration::from_secs(1)).await;
        p.wake(wake(1, "https://new/"));
        tokio::time::advance(Duration::from_secs(60)).await;
        settle().await;
        let got: Vec<String> = rec.0.lock().unwrap().iter().map(|(e, _)| e.clone()).collect();
        assert_eq!(got, ["https://old/", "https://new/"]);
    }

    #[test]
    fn endpoint_checks() {
        assert!(check_endpoint("https://ntfy.sh/upAbC123?up=1", false).is_ok());
        assert!(check_endpoint("https://[2606:4700::1]/x", false).is_ok());
        for bad in [
            "http://ntfy.sh/up",
            "ftp://ntfy.sh/up",
            "not a url",
            "https://127.0.0.1/x",
            "https://10.1.2.3/x",
            "https://192.168.0.1/x",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/x",
            "https://[::1]/x",
            "https://[fd00::1]/x",
            "https://[::ffff:10.0.0.1]/x",
            "https://localhost/x",
            "https://foo.localhost./x",
        ] {
            assert!(check_endpoint(bad, false).is_err(), "{bad} should be refused");
        }
        assert!(check_endpoint("http://127.0.0.1:8080/up", true).is_ok());
    }

    #[test]
    fn public_addresses() {
        assert!(is_public("1.1.1.1".parse().unwrap()));
        assert!(is_public("2a01:4f8::1".parse().unwrap()));
        for ip in ["0.0.0.0", "172.16.5.4", "198.18.0.1", "240.0.0.1", "255.255.255.255", "fe80::1", "64:ff9b::a00:1"] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
    }
}
