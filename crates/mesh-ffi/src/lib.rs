//! UniFFI bindings for the Android app (PROTOCOL.md §10.1, BUILD_PLAN P4).
//!
//! [`MeshClient`] owns a Tokio runtime and one session: either an offline
//! [`MeshCore`] (before an identity exists, or while stopped) or a running
//! [`Agent`]. Quick database reads are plain functions; anything that touches
//! the network or restarts the session is `async` and runs on the client's own
//! runtime, so Kotlin `suspend` calls never block the caller's thread.
//!
//! Events go to the Kotlin [`EventListener`] from a runtime thread. Listeners
//! must not block; hop to the main thread or a coroutine instead.

uniffi::setup_scaffolding!();

mod types;

#[cfg(target_os = "android")]
mod android;

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures::FutureExt;
use mesh_core::{Agent, AgentConfig, Config, CoreError, Event, MeshCore, MessageBody, Offline, Store};
use mesh_net::{Multiaddr, peer_of};
use mesh_node::{NodeConfig, PhoneMode, RunningNode};
use tokio::runtime::Runtime;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

pub use types::*;

/// Callbacks into Kotlin (§10.1). Called on a background thread.
#[uniffi::export(with_foreign)]
pub trait EventListener: Send + Sync {
    /// A new incoming message from an accepted contact.
    fn on_message(&self, message: MessageItem);
    /// An outgoing message changed status.
    fn on_status(&self, id: String, contact: i64, status: MessageStatus);
    /// Someone sent us their card; show screen 8.
    fn on_contact_request(&self, contact: i64, display_name: String);
    /// Media bytes moved (§10.1). Throttled to a few per second; sent once
    /// more when a transfer finishes or fails (then reload the message).
    fn on_transfer_progress(&self, id: String, contact: i64, done: u64, total: u64);
    /// Events were dropped (the listener fell behind) or the session
    /// restarted: reload whatever is on screen.
    fn on_resync(&self);
    /// A contact invited us to a group (§5.5.4): show the invite with its
    /// members (`group_members`), then accept or decline.
    fn on_group_invite(&self, group: i64, name: String, invited_by: i64);
    /// A group's members, name, roles or our standing in it changed: reload it.
    fn on_group_changed(&self, group: i64);
    /// A contact sent a newer card (name, mailboxes, device key): reload it.
    fn on_contact_changed(&self, contact: i64);
    /// A contact is typing to us, or stopped. Forget it after a few seconds,
    /// and when a message from them arrives.
    fn on_typing(&self, contact: i64, active: bool);
    /// Something in a chat other than a new message changed (§5.6): a
    /// message was edited, deleted, reacted to or disappeared, or the timer
    /// was set. Reload the chat; `contact` is 0 for a group. `message` is
    /// the one it was about, if it was about one.
    fn on_chat_changed(&self, contact: i64, group: Option<i64>, message: Option<String>);
}

enum Session {
    Offline(MeshCore),
    Online(Agent),
}

impl Session {
    fn core(&self) -> &MeshCore {
        match self {
            Self::Offline(c) => c,
            Self::Online(a) => a.core(),
        }
    }

    async fn shutdown(self) {
        match self {
            Self::Offline(c) => c.shutdown().await,
            Self::Online(a) => a.shutdown().await,
        }
    }
}

/// State shared with tasks on the runtime. Never owns the runtime, so the
/// last reference can drop on a runtime thread without panicking.
struct Shared {
    /// Ourselves, for tasks that outlive a borrow (the event forwarder).
    this: std::sync::Weak<Shared>,
    dir: PathBuf,
    key: Zeroizing<[u8; 32]>,
    listener: Arc<dyn EventListener>,
    session: RwLock<Option<Arc<Session>>>,
    /// Serialises session restarts.
    transition: tokio::sync::Mutex<()>,
    forwarder: Mutex<Option<JoinHandle<()>>>,
    /// The node on this phone (§7.6), and the task that keeps a helper
    /// node's allowlist in step with our contacts.
    node: tokio::sync::Mutex<Option<PhoneNode>>,
    /// Whether that is a helper node: the agent leaves its mailbox alone
    /// while it doesn't run.
    helper_runs: Arc<AtomicBool>,
    /// Use Tor when nothing else works: to reach contacts, and for them to
    /// reach us.
    tor_dialing: AtomicBool,
}

/// The node on this phone: its mode, the node, and a helper's allowlist task.
type PhoneNode = (NodeMode, RunningNode, Option<JoinHandle<()>>);

const STARTING: &str = "Mesh is starting; try again in a moment";

/// How long a restart lets in-flight calls finish on the old session
/// before taking it out of service.
const RESTART_WAIT: Duration = Duration::from_secs(5);

impl Shared {
    fn session(&self) -> Result<Arc<Session>> {
        self.session
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| MeshError::internal(STARTING))
    }

    fn open_store(&self) -> Result<Store> {
        std::fs::create_dir_all(&self.dir).map_err(|e| MeshError::Storage { msg: e.to_string() })?;
        Store::open(self.dir.join("mesh.db"), &self.key).map_err(|e| CoreError::from(e).into())
    }

    fn install(&self, s: Session) {
        let mut rx = s.core().subscribe();
        let listener = self.listener.clone();
        let this = self.this.clone();
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        // A contact's new card may carry a new device key,
                        // which phone-node allowlists list (§7.6.4).
                        if matches!(ev, Event::ContactChanged { .. })
                            && let Some(s) = this.upgrade()
                        {
                            s.contacts_changed();
                        }
                        forward(listener.as_ref(), ev);
                    }
                    Err(RecvError::Lagged(_)) => listener.on_resync(),
                    Err(RecvError::Closed) => break,
                }
            }
        });
        if let Some(old) = self.forwarder.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(task) {
            old.abort();
        }
        *self.session.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(s));
    }

    /// Replace the session: shut the current one down, reopen the store and
    /// start networking if `online` and an identity exists. Runs on the runtime.
    async fn restart(&self, online: bool) -> Result<()> {
        self.restart_with(online, None).await
    }

    /// As [`Self::restart`], running `between` while no session holds the
    /// database (restore replaces the file).
    async fn restart_with(&self, online: bool, between: Option<Box<dyn FnOnce() -> Result<()> + Send>>) -> Result<()> {
        let guard = self.transition.lock().await;
        self.restart_locked(&guard, online, between).await
    }

    /// As [`Self::restart_with`], for a caller that holds `transition`.
    async fn restart_locked(
        &self,
        _guard: &tokio::sync::MutexGuard<'_, ()>,
        online: bool,
        between: Option<Box<dyn FnOnce() -> Result<()> + Send>>,
    ) -> Result<()> {
        tracing::info!(online, "session restart");
        // Leave the old session in the slot while calls are still using it,
        // so the UI keeps working instead of answering "Mesh is starting"
        // for the whole wait. Take it once we hold the only reference (or
        // after a bound, then wait for the stragglers below as before).
        let waiting = tokio::time::Instant::now();
        let old = loop {
            {
                let mut slot = self.session.write().unwrap_or_else(std::sync::PoisonError::into_inner);
                match slot.as_ref() {
                    None => break None,
                    Some(s) if Arc::strong_count(s) == 1 || waiting.elapsed() >= RESTART_WAIT => break slot.take(),
                    Some(_) => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        if let Some(mut old) = old {
            // In-flight calls hold clones for at most their own timeouts.
            let started = tokio::time::Instant::now();
            let mut warned = 0u64;
            let s = loop {
                match Arc::try_unwrap(old) {
                    Ok(s) => break s,
                    Err(still_shared) => {
                        old = still_shared;
                        let secs = started.elapsed().as_secs();
                        if secs >= 5 && secs / 5 > warned {
                            warned = secs / 5;
                            tracing::warn!(secs, refs = Arc::strong_count(&old), "session restart waiting for in-flight calls");
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            };
            tracing::info!("old session released; shutting it down");
            s.shutdown().await;
        }
        let between = between.map_or(Ok(()), |f| f());
        tracing::info!(online, "opening session");
        // A panic while starting (e.g. in a dependency) must not leave the
        // slot empty, or every call answers "Mesh is starting" forever.
        let result = match AssertUnwindSafe(self.open_session(online)).catch_unwind().await {
            Ok(r) => r,
            Err(panic) => {
                let msg = panic
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                tracing::error!(%msg, "starting the session panicked");
                Err(MeshError::internal(format!("starting Mesh failed: {msg}")))
            }
        };
        let s = match result {
            Ok(s) => s,
            Err(e) => {
                // Keep the app usable offline even if networking failed to start.
                tracing::warn!(error = %e, "starting session failed; staying offline");
                self.install(Session::Offline(MeshCore::open(self.open_store()?, Arc::new(Offline), Config::default())?));
                self.listener.on_resync();
                return Err(e);
            }
        };
        self.install(s);
        tracing::info!(online, "session ready");
        self.listener.on_resync();
        between
    }

    fn uses_tor(&self) -> bool {
        mesh_net::TOR_SUPPORTED && self.tor_dialing.load(Ordering::Relaxed)
    }

    async fn open_session(&self, online: bool) -> Result<Session> {
        let store = self.open_store()?;
        let has_identity = store.db().identity().map_err(CoreError::from)?.is_some();
        if online && has_identity {
            let mut cfg = agent_config();
            cfg.own_node_runs = self.helper_runs.clone();
            if self.uses_tor() {
                // For contacts no direct address reaches, and for them to
                // reach us: the agent lets nobody else in (docs/TOR_PLAN.md
                // T7). Not the helper's directory: that is a Tor client of
                // its own, and Arti locks its state.
                cfg.net.tor = Some(mesh_net::TorConfig {
                    dir: self.dir.join("tor"),
                    onion_port: Some(DEVICE_ONION_PORT),
                    onion_name: mesh_net::ONION_NAME.into(), // the agent has the current one
                    on_demand: false,
                });
                // A conversation has pauses, and a new connection through
                // Tor takes many seconds.
                cfg.net.idle_timeout = TOR_IDLE;
            }
            Ok(Session::Online(Agent::start(store, cfg).await?))
        } else {
            Ok(Session::Offline(MeshCore::open(store, Arc::new(Offline), Config::default())?))
        }
    }
}

/// Send the core's tracing output to logcat, once per process.
fn init_logging() {
    #[cfg(target_os = "android")]
    {
        use tracing_subscriber::layer::SubscriberExt;
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let filter = tracing_subscriber::EnvFilter::new("info,libp2p=warn");
            let subscriber = tracing_subscriber::registry().with(paranoid_android::layer("mesh").with_ansi(false)).with(filter);
            let _ = tracing::subscriber::set_global_default(subscriber);
        });
    }
}

/// The port of our onion service. Part of its address; nothing listens
/// there on the phone's own network.
const DEVICE_ONION_PORT: u16 = 4001;
/// How long an unused connection stays open while Tor is on.
const TOR_IDLE: Duration = Duration::from_secs(5 * 60);
/// How long a wake-up waits for the outbox (receipts) after fetching.
const WAKE_DRAIN: Duration = Duration::from_secs(10);

/// Nodes the app ships with (P12-a, decision D22): always-on servers that
/// let a fresh install make a contact code and reach contacts on any
/// network. Each entry is a full multiaddr ending in `/p2p/<PeerId>`: one
/// address from the node's `MESHNODE1:` line (docs/SERVER_SETUP.md, step
/// 14). New entries are added on the next start; one the user removed is
/// never added back. Empty until the project's nodes exist.
const DEFAULT_NODES: &[&str] = &[];

fn agent_config() -> AgentConfig {
    AgentConfig {
        // The app is in the foreground while the agent runs (P4); poll
        // mailboxes often so a phone that was off catches up quickly.
        mailbox_poll: Duration::from_secs(20),
        ..AgentConfig::default()
    }
}

fn forward(l: &dyn EventListener, ev: Event) {
    match ev {
        Event::Message(m) => l.on_message(MessageItem::from(m.as_ref())),
        Event::Status { id, contact, status } => l.on_status(hex(&id), contact, status.into()),
        Event::ContactRequest { contact, display_name } => l.on_contact_request(contact, display_name),
        Event::Transfer { id, contact, done, total } => l.on_transfer_progress(hex(&id), contact, done, total),
        Event::GroupInvite { group, name, invited_by } => l.on_group_invite(group, name, invited_by),
        Event::GroupChanged { group } => l.on_group_changed(group),
        Event::ContactChanged { contact } => l.on_contact_changed(contact),
        Event::Typing { contact, active } => l.on_typing(contact, active),
        Event::ChatChanged { contact, group, message } => l.on_chat_changed(contact, group, message.map(|m| hex(&m))),
    }
}

/// A contact code that fails to decode or verify is a bad code, not a crypto
/// fault: say so in words a person can act on instead of "malformed input: base45".
/// A page holds 1–500 messages: enough for any screen, small enough that a
/// careless caller can't pull a whole history through the FFI.
fn page_limit(limit: u32) -> u32 {
    limit.clamp(1, 500)
}

/// What the app keeps loaded and reloads: up to 5,000 messages.
fn window_limit(limit: u32) -> u32 {
    limit.clamp(1, 5_000)
}

fn bad_contact_code(e: CoreError) -> MeshError {
    match e {
        CoreError::Crypto(_) | CoreError::Decode(_) => {
            MeshError::invalid("that isn't a valid Mesh contact code; check it was copied in full, or ask them to send it again")
        }
        e => e.into(),
    }
}

/// How often a helper node re-reads our contacts into its allowlist.
const HELPER_ALLOWLIST_REFRESH: Duration = Duration::from_secs(60);

/// How long after a network change to re-read the helper's addresses.
const NETWORK_SETTLE: Duration = Duration::from_secs(3);

impl Shared {
    /// Bootstrap nodes for the node on this phone: our own nodes and our
    /// contacts' (§7.6.7). A dedicated phone has neither, and relies on
    /// the nodes its owner's contacts dial in through it.
    fn node_bootstrap(&self) -> Vec<Multiaddr> {
        let Ok(session) = self.session() else { return Vec::new() };
        let core = session.core();
        let mut addrs: Vec<String> = core.nodes().unwrap_or_default().into_iter().filter(|n| n.enabled).map(|n| n.addr).collect();
        addrs.extend(core.contact_node_addrs().unwrap_or_default());
        let mut out: Vec<Multiaddr> = Vec::new();
        for m in addrs.iter().filter_map(|a| a.parse::<Multiaddr>().ok()) {
            if peer_of(&m).is_some() && !mesh_net::is_relayed(&m) && !out.contains(&m) {
                out.push(m);
            }
        }
        out.truncate(8);
        out
    }

    /// Contacts changed (added, accepted, blocked, or a new card): tell our
    /// paired nodes, and the helper node here. Call inside the runtime.
    fn contacts_changed(&self) {
        if let Ok(session) = self.session()
            && let Session::Online(a) = session.as_ref()
        {
            a.allowlist_changed();
        }
        let Some(s) = self.this.upgrade() else { return };
        tokio::spawn(async move {
            if let Some((NodeMode::Helper { .. }, node, _)) = s.node.lock().await.as_ref() {
                s.sync_helper_allowlist(node);
            }
        });
    }

    /// Our contacts as a helper node's allowlist (§7.6.4).
    fn sync_helper_allowlist(&self, node: &RunningNode) {
        let Ok(session) = self.session() else { return };
        match session.core().allowlist() {
            Ok(list) => {
                if let Err(e) = node.set_local_allowlist(&list) {
                    tracing::warn!(error = %e, "cannot update the helper node's allowlist");
                }
            }
            Err(CoreError::NoIdentity) => {}
            Err(e) => tracing::warn!(error = %e, "cannot read contacts for the helper node"),
        }
    }

    /// How the helper node on this phone is doing. Waits only briefly for
    /// whoever else asks the node something.
    async fn helper_state(&self) -> HelperState {
        if !self.helper_runs.load(Ordering::Relaxed) {
            return HelperState::Off;
        }
        let Ok(slot) = tokio::time::timeout(Duration::from_millis(500), self.node.lock()).await else {
            return HelperState::Running;
        };
        let Some((NodeMode::Helper { .. }, node, _)) = slot.as_ref() else { return HelperState::Off };
        if node.reachable_from_outside().await { HelperState::Reachable } else { HelperState::Running }
    }

    /// List the helper in our cards (§7.6.1) at the addresses contacts can use
    /// now ([`RunningNode::card_addrs`]). Called when the helper starts, when
    /// the network changes (new Wi-Fi, new IP) and every minute after, so a
    /// changed address replaces the old one, and the core re-sends our card
    /// to contacts who hold the old address (`set_own_node`, §7.6.9).
    async fn refresh_own_node(&self, node: &RunningNode) {
        let addrs: Vec<String> = node.card_addrs().await.iter().map(ToString::to_string).collect();
        if addrs.is_empty() {
            return;
        }
        let Ok(session) = self.session() else { return };
        let known = session.core().nodes().unwrap_or_default().into_iter().any(|n| n.kind == mesh_core::NodeKind::Own && n.addrs() == addrs);
        if known {
            return;
        }
        match session.core().set_own_node(&addrs) {
            Ok(_) => {
                tracing::info!(?addrs, "helper node listed at new addresses");
                if let Session::Online(a) = session.as_ref() {
                    a.allowlist_changed();
                }
            }
            Err(CoreError::NoIdentity) => {}
            Err(e) => tracing::warn!(error = %e, "cannot list the helper node"),
        }
    }
}

async fn local_node_info(mode: NodeMode, node: &RunningNode) -> Result<LocalNode> {
    let stats = node.stats().await;
    let pairing = node.pairing().await.map_err(|e| MeshError::Storage { msg: e.to_string() })?;
    let addrs: Vec<String> = node.addrs().await.iter().map(ToString::to_string).collect();
    Ok(LocalNode {
        mode,
        peer_id: node.peer_id.to_string(),
        info: stats.into(),
        tor: node.tor().await.map(Into::into),
        // Helper nodes are never paired: their allowlist is our contacts.
        pairing_code: pairing.filter(|_| matches!(mode, NodeMode::Dedicated { .. })).map(|p| mesh_crypto::encode_node_pairing(&p)),
        node_code: format!("{}{}", mesh_crypto::NODE_QR_PREFIX, addrs.join(",")),
    })
}

/// The TCP port of a listen address, if it names one (not 0).
fn tcp_port(addr: &Multiaddr) -> Option<u16> {
    addr.iter().find_map(|p| match p {
        mesh_net::Protocol::Tcp(port) if port != 0 => Some(port),
        _ => None,
    })
}

/// Parse `MESHNODE1:<addr>,<addr>` (as printed by mesh-node) or one multiaddr.
fn parse_node_code(code: &str) -> Result<Vec<String>> {
    let code = code.trim();
    let list = code.strip_prefix("MESHNODE1:").unwrap_or(code);
    let mut out = Vec::new();
    for a in list.split(',').map(str::trim).filter(|a| !a.is_empty()) {
        let m: Multiaddr = a.parse().map_err(|_| MeshError::invalid(format!("not a node address: {a}")))?;
        if peer_of(&m).is_none() {
            return Err(MeshError::invalid(format!("{a} must end in /p2p/<PeerId>")));
        }
        out.push(a.to_owned());
    }
    if out.is_empty() {
        return Err(MeshError::invalid("no node address found"));
    }
    Ok(out)
}

/// Whether this build can use Tor (docs/TOR_PLAN.md). Without it the app
/// shows no Tor settings.
#[uniffi::export]
pub fn tor_supported() -> bool {
    mesh_net::TOR_SUPPORTED
}

/// The code of [`MeshClient::my_card`] in the form for a message (§4.2):
/// letters and digits only, which no other app changes on the way.
/// [`MeshClient::add_contact`] finds it among the words around it.
#[uniffi::export]
pub fn contact_code_text(code: String) -> Result<String> {
    let (signed, _) = mesh_crypto::decode_qr(&code).map_err(|e| bad_contact_code(e.into()))?;
    Ok(mesh_crypto::encode_text(&signed))
}

/// Whether the code of [`MeshClient::my_card`] is good for one person, and
/// not for long (§6.7). With a node, a request also gets in without its pass.
#[uniffi::export]
pub fn contact_code_works_once(code: String) -> Result<bool> {
    let (_, card) = mesh_crypto::decode_qr(&code).map_err(|e| bad_contact_code(e.into()))?;
    Ok(!card.invite_pass.is_empty() && card.mailboxes.is_empty())
}

/// A Mesh client for one data directory.
#[derive(uniffi::Object)]
pub struct MeshClient {
    rt: Option<Runtime>,
    shared: Arc<Shared>,
}

impl MeshClient {
    fn rt(&self) -> &Runtime {
        self.rt.as_ref().expect("runtime lives until drop")
    }

    /// Run `f` on the client's runtime and await it from any executor.
    async fn run<T, F, Fut>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Shared>) -> Fut,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.rt().spawn(f(self.shared.clone())).await.map_err(|e| MeshError::internal(e.to_string()))?
    }

    /// Restart networking for a change that is saved already. If it can't
    /// start now (no network, say), the change still holds, so that is no
    /// error. The app hears of it through `on_resync` and starts it again.
    async fn restart_for(&self, why: &'static str) {
        if let Err(e) = self.run(|s| async move { s.restart(true).await }).await {
            tracing::warn!(error = %e, why, "restarting networking failed");
        }
    }

    fn core<T>(&self, f: impl FnOnce(&MeshCore) -> mesh_core::Result<T>) -> Result<T> {
        let s = self.shared.session()?;
        Ok(f(s.core())?)
    }

    /// Restart networking in the background, if it is running, for a change
    /// it only reads at the start.
    fn reconnect(&self, why: &'static str) {
        let s = self.shared.clone();
        self.rt().spawn(async move {
            // Decide under the lock: a start under way may have read the old
            // state, and a stop must not be undone.
            let guard = s.transition.lock().await;
            if !matches!(s.session().as_deref(), Ok(Session::Online(_))) {
                return; // the next start reads the new one
            }
            if let Err(e) = s.restart_locked(&guard, true, None).await {
                tracing::warn!(error = %e, why, "reconnecting failed");
            }
        });
    }

    /// Contacts changed: tell our paired nodes, and the helper node here.
    fn allowlist_changed(&self) {
        let _ctx = self.rt().enter();
        self.shared.contacts_changed();
    }
}

impl Drop for MeshClient {
    /// Wait (briefly) for the runtime's workers: they drop the session's
    /// tasks, and with them the core and its SQLCipher connection. Shutting
    /// down in the background left that close running on a worker after
    /// `drop` returned, so a process exiting right after (a test binary)
    /// could tear down SQLCipher under it: SIGSEGV in `sqlite3FreeCodecArg`.
    /// From inside an async context blocking isn't allowed, so there it
    /// still shuts down in the background.
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            if tokio::runtime::Handle::try_current().is_ok() {
                rt.shutdown_background();
            } else {
                rt.shutdown_timeout(Duration::from_secs(5));
            }
        }
    }
}

#[uniffi::export]
impl MeshClient {
    /// Open (or create) the encrypted store in `data_dir` with a 32-byte key.
    /// Starts offline and returns quickly; call [`Self::start`] to connect.
    #[uniffi::constructor]
    pub fn open(data_dir: String, db_key: Vec<u8>, listener: Arc<dyn EventListener>) -> Result<Arc<Self>> {
        init_logging();
        let key: [u8; 32] = db_key.as_slice().try_into().map_err(|_| MeshError::invalid("db key must be 32 bytes"))?;
        drop(Zeroizing::new(db_key));
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("mesh")
            .enable_all()
            .build()
            .map_err(|e| MeshError::internal(e.to_string()))?;
        let shared = Arc::new_cyclic(|this| Shared {
            this: this.clone(),
            dir: PathBuf::from(data_dir),
            key: Zeroizing::new(key),
            listener,
            session: RwLock::new(None),
            transition: tokio::sync::Mutex::new(()),
            forwarder: Mutex::new(None),
            node: tokio::sync::Mutex::new(None),
            helper_runs: Arc::new(AtomicBool::new(false)),
            tor_dialing: AtomicBool::new(true),
        });
        {
            let _ctx = rt.enter();
            let s = MeshCore::open(shared.open_store()?, Arc::new(Offline), Config::default())?;
            // New default nodes from this build (P12-a). A failure here must
            // not stop the app opening: they are a convenience, not the data.
            if let Err(e) = s.seed_default_nodes(DEFAULT_NODES) {
                tracing::warn!(error = %e, "could not add the default nodes");
            }
            shared.install(Session::Offline(s));
        }
        Ok(Arc::new(Self { rt: Some(rt), shared }))
    }

    // ───────────── lifecycle ─────────────

    /// Start networking if an identity exists. Safe to call repeatedly.
    pub async fn start(&self) -> Result<()> {
        if matches!(self.shared.session()?.as_ref(), Session::Online(_)) {
            return Ok(());
        }
        self.run(|s| async move { s.restart(true).await }).await
    }

    /// Stop networking. Queued messages stay stored and go out on the next start.
    pub async fn stop(&self) -> Result<()> {
        self.run(|s| async move { s.restart(false).await }).await
    }

    /// Connectivity changed (ConnectivityManager): retry the outbox now and
    /// republish our locator (§6.4 step 4).
    pub fn on_network_changed(&self) -> Result<()> {
        // A new Wi-Fi gives the helper node new addresses: list it at the
        // new one once its listeners have caught up (if-watch takes a moment).
        let shared = Arc::downgrade(&self.shared);
        self.rt().spawn(async move {
            tokio::time::sleep(NETWORK_SETTLE).await;
            let Some(s) = shared.upgrade() else { return };
            let guard = s.node.lock().await;
            if let Some((NodeMode::Helper { .. }, node, _)) = guard.as_ref() {
                s.refresh_own_node(node).await;
            }
        });
        match self.shared.session()?.as_ref() {
            Session::Online(a) => Ok(a.on_network_changed()?),
            Session::Offline(c) => Ok(c.on_network_changed()?),
        }
    }

    /// Woken by a push or the periodic job (§7.5, §10.1): fetch from every
    /// mailbox, then give receipts and queued messages up to 10 s to leave,
    /// or about two minutes while one may still go through Tor.
    /// Call [`Self::start`] first; offline this does nothing. When it
    /// returns, everything that was on the nodes is stored and announced.
    /// Returns how many envelopes this call fetched.
    pub async fn on_wake(&self) -> Result<u32> {
        self.run(|s| async move {
            match s.session()?.as_ref() {
                Session::Online(a) => Ok(u32::try_from(a.wake(WAKE_DRAIN).await?).unwrap_or(u32::MAX)),
                Session::Offline(_) => Ok(0),
            }
        })
        .await
    }

    /// Set or clear the UnifiedPush endpoint (§7.5). Our mailbox nodes are
    /// told at once when online, else on the next start.
    pub fn set_push_endpoint(&self, endpoint: Option<String>) -> Result<()> {
        match self.shared.session()?.as_ref() {
            Session::Online(a) => Ok(a.set_push_endpoint(endpoint.as_deref())?),
            Session::Offline(c) => {
                c.set_push_endpoint(endpoint.as_deref())?;
                Ok(())
            }
        }
    }

    /// Whether push wake-ups are set up, and how many nodes will send them.
    pub fn push_status(&self) -> Result<PushStatus> {
        self.core(|c| {
            let endpoint = c.push_endpoint()?;
            let accounts = if c.identity_key().is_some() { c.mailbox_accounts()? } else { Vec::new() };
            let count = |f: &dyn Fn(&mesh_core::MailboxAccount) -> bool| {
                u32::try_from(accounts.iter().filter(|a| f(a)).count()).unwrap_or(u32::MAX)
            };
            Ok(PushStatus {
                nodes: count(&|_| true),
                nodes_pushing: count(&|a| a.registered && a.push),
                nodes_pending: count(&|a| !a.registered),
                endpoint,
            })
        })
    }

    /// State for the connection strip on the chats list.
    pub async fn connection(&self) -> Result<ConnectionInfo> {
        self.run(|s| async move {
            let session = s.session()?;
            let core = session.core();
            // Our own helper is not a node we connect to: see `helper`.
            let (own, nodes): (Vec<_>, Vec<_>) =
                core.nodes()?.into_iter().filter(|n| n.enabled).partition(|n| n.kind == mesh_core::NodeKind::Own);
            let helper = if own.is_empty() { None } else { Some(s.helper_state().await) };
            let outbox = core.outbox_len()?;
            let mut info = ConnectionInfo {
                online: false,
                nodes: u32::try_from(nodes.len()).unwrap_or(u32::MAX),
                nodes_connected: 0,
                helper,
                relays: 0,
                direct: false,
                tor: None,
                outbox,
            };
            if let Session::Online(a) = session.as_ref() {
                info.online = true;
                for n in &nodes {
                    let Some(peer) = n.addr.parse::<Multiaddr>().ok().as_ref().and_then(peer_of) else { continue };
                    if a.net().connections(peer).await.is_ok_and(|c| !c.is_empty()) {
                        info.nodes_connected += 1;
                    }
                }
                if let Ok(addrs) = a.net().addresses().await {
                    info.relays = u32::try_from(addrs.relayed.len()).unwrap_or(u32::MAX);
                    info.direct = addrs.direct;
                    info.tor = addrs.tor.map(|t| TorInfo::from(t).state);
                }
            }
            Ok(info)
        })
        .await
    }

    // ───────────── identity and nodes ─────────────

    pub fn me(&self) -> Result<Option<MyIdentity>> {
        self.core(|c| {
            Ok(match (c.display_name(), c.identity_key()) {
                (Some(display_name), Some(ik)) => Some(MyIdentity { display_name, short_id: short_id(&ik) }),
                _ => None,
            })
        })
    }

    /// Create our identity (screen 1) and start networking.
    pub async fn create_identity(&self, display_name: String) -> Result<MyIdentity> {
        let name = display_name.trim().to_owned();
        if name.is_empty() {
            return Err(MeshError::invalid("enter a display name"));
        }
        self.core(|c| c.create_identity(&name))?;
        // Networking failing to start is not fatal for onboarding.
        if let Err(e) = self.run(|s| async move { s.restart(true).await }).await {
            tracing::warn!(error = %e, "could not go online after creating the identity");
        }
        self.me()?.ok_or_else(|| MeshError::internal("identity was not saved"))
    }

    /// Rotate our device key, our PeerId on the network (§4.1, Settings):
    /// relays and DHT nodes can no longer link connections before and after.
    /// Contacts and groups get the new key with our card. Networking
    /// restarts on the new key if it was running, and our paired nodes get
    /// the new key for relay reservations.
    pub async fn rotate_device_key(&self) -> Result<()> {
        self.core(|c| c.rotate_device_key().map(|_| ()))?;
        if matches!(self.shared.session()?.as_ref(), Session::Online(_)) {
            self.restart_for("a new device key").await;
        }
        self.allowlist_changed();
        Ok(())
    }

    /// Rename ourselves (Settings). Contacts and groups get the new name
    /// with our card; the QR carries it from now on.
    pub fn set_display_name(&self, display_name: String) -> Result<MyIdentity> {
        let name = display_name.trim().to_owned();
        if name.is_empty() {
            return Err(MeshError::invalid("enter a display name"));
        }
        self.core(|c| c.set_display_name(&name))?;
        self.me()?.ok_or_else(|| MeshError::internal("no identity"))
    }

    /// Add community nodes from a `MESHNODE1:` code or one multiaddr, then
    /// reconnect so relays and mailboxes on them are used. Returns their IDs.
    pub async fn add_node(&self, code: String) -> Result<Vec<i64>> {
        let addrs = parse_node_code(&code)?;
        let known: Vec<String> = self.core(|c| c.nodes())?.into_iter().map(|n| n.addr).collect();
        let mut ids = Vec::new();
        for a in addrs.iter().filter(|a| !known.contains(a)) {
            ids.push(self.core(|c| c.add_node(a))?);
        }
        if !ids.is_empty() {
            self.restart_for("adding a node").await;
        }
        Ok(ids)
    }

    pub fn nodes(&self) -> Result<Vec<NodeItem>> {
        self.core(|c| c.nodes()).map(|v| v.iter().map(NodeItem::from).collect())
    }

    /// Whether to use Tor (docs/TOR_PLAN.md): to reach contacts no direct
    /// address leads to, and for contacts, and nobody else, to reach this
    /// phone. On until told otherwise; reconnects when it changes while
    /// online.
    pub fn set_tor_dialing(&self, on: bool) {
        if self.shared.tor_dialing.swap(on, Ordering::Relaxed) != on && mesh_net::TOR_SUPPORTED {
            self.reconnect("the Tor setting changed");
        }
    }

    // ───────────── phone nodes (§7.6) ─────────────

    /// Run a node on this phone, or restart it in another mode. Helper mode serves our
    /// contacts; dedicated mode serves whoever pairs it. Its key and mailbox
    /// live in `<data_dir>/node`, apart from our identity. Kotlin keeps it
    /// alive in a foreground service and calls [`Self::stop_node`] when the
    /// conditions for the mode end.
    pub async fn start_node(&self, mode: NodeMode) -> Result<LocalNode> {
        self.run(move |s| async move {
            let mut slot = s.node.lock().await;
            if let Some((m, node, _)) = slot.as_ref()
                && *m == mode
            {
                return local_node_info(mode, node).await;
            }
            if let Some((_, old, task)) = slot.take() {
                s.helper_runs.store(false, Ordering::Relaxed);
                if let Some(t) = task {
                    t.abort();
                }
                old.stop().await;
            }
            let (phone_mode, tor) = match mode {
                NodeMode::Helper { tor } => (PhoneMode::Helper, tor),
                NodeMode::Dedicated { storage_mib } => {
                    (PhoneMode::Dedicated { storage_bytes: storage_mib.max(64) << 20 }, false)
                }
            };
            let helper = matches!(mode, NodeMode::Helper { .. });
            #[allow(unused_mut)]
            let mut cfg = NodeConfig::phone(s.dir.join("node"), phone_mode, s.node_bootstrap());
            if mesh_net::TOR_SUPPORTED && tor && !cfg!(test) {
                // The helper also hosts an onion service on its port, listed
                // in our cards after its direct address (docs/TOR_PLAN.md).
                let port = cfg.net.listen.iter().find_map(tcp_port).unwrap_or(4001);
                let dir = s.dir.join("node").join("tor");
                cfg.net.tor = Some(mesh_net::TorConfig {
                    dir,
                    onion_port: Some(port),
                    onion_name: mesh_net::ONION_NAME.into(),
                    on_demand: false,
                });
            }
            #[cfg(test)]
            {
                // Unit tests stay off the LAN and the router.
                cfg.net.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().expect("valid multiaddr")];
                cfg.net.upnp = false;
            }
            let node = mesh_node::start(cfg).map_err(|e| MeshError::Network { msg: e.to_string() })?;
            tracing::info!(peer = %node.peer_id, ?mode, "node started on this phone");
            let task = helper.then(|| {
                s.sync_helper_allowlist(&node);
                let weak = Arc::downgrade(&s);
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(HELPER_ALLOWLIST_REFRESH).await;
                        let Some(s) = weak.upgrade() else { return };
                        let guard = s.node.lock().await;
                        if let Some((_, node, _)) = guard.as_ref() {
                            s.sync_helper_allowlist(node);
                            s.refresh_own_node(node).await;
                        }
                    }
                })
            });
            let info = match local_node_info(mode, &node).await {
                Ok(info) => info,
                Err(e) => {
                    // The caller takes it for not running, and tries again.
                    if let Some(t) = task {
                        t.abort();
                    }
                    node.stop().await;
                    return Err(e);
                }
            };
            if helper {
                // List the helper in our cards (§7.6.1) so contacts can use it.
                s.refresh_own_node(&node).await;
            }
            *slot = Some((mode, node, task));
            if helper {
                s.helper_runs.store(true, Ordering::Relaxed);
                // Our mailbox on it may need registering, and may hold mail.
                if let Ok(session) = s.session()
                    && let Session::Online(a) = session.as_ref()
                {
                    a.sync_soon();
                }
            }
            Ok(info)
        })
        .await
    }

    /// Stop the node on this phone, if one runs. Mail it holds stays on
    /// disk and is served again on the next start.
    pub async fn stop_node(&self) -> Result<()> {
        self.run(|s| async move {
            if let Some((_, node, task)) = s.node.lock().await.take() {
                s.helper_runs.store(false, Ordering::Relaxed);
                if let Some(t) = task {
                    t.abort();
                }
                node.stop().await;
                tracing::info!("node on this phone stopped");
            }
            Ok(())
        })
        .await
    }

    /// The node on this phone: reachability, accounts, storage, pairing QR.
    /// `None` when no node runs. Poll every few seconds on its status screen.
    pub async fn local_node(&self) -> Result<Option<LocalNode>> {
        self.run(|s| async move {
            let slot = s.node.lock().await;
            match slot.as_ref() {
                Some((mode, node, _)) => {
                    let mut info = local_node_info(*mode, node).await?;
                    // The node counts every account it holds, ours included when
                    // this phone keeps its own mailbox there; `accounts` is
                    // documented as "held for others".
                    if let Ok(session) = s.session() {
                        let core = session.core();
                        if core.identity_key().is_some() {
                            let own = core.mailbox_accounts()?.iter().filter(|a| {
                                let peer = a.addrs.iter().find_map(|s| peer_of(&s.parse::<Multiaddr>().ok()?));
                                a.registered && peer == Some(node.peer_id)
                            }).count();
                            info.info.accounts = info.info.accounts.saturating_sub(u32::try_from(own).unwrap_or(u32::MAX));
                        }
                    }
                    Ok(Some(info))
                }
                None => Ok(None),
            }
        })
        .await
    }

    /// Pair our spare phone from its `MESHNODE2:` QR (§7.6.5): we manage it,
    /// it holds our mail and our contacts', and it shows on screen 6.
    /// Needs to be online. Returns the node's id in our list.
    pub async fn pair_node(&self, code: String) -> Result<i64> {
        let code = code.trim().to_owned();
        if !code.starts_with(mesh_crypto::NODE_PAIRING_PREFIX) {
            return Err(MeshError::invalid("that isn't a node pairing code; scan the QR on the spare phone's node screen"));
        }
        self.run(move |s| async move {
            match s.session()?.as_ref() {
                Session::Online(a) => a.pair_node(&code).await.map_err(|e| match e {
                    CoreError::Crypto(_) | CoreError::Decode(_) => {
                        MeshError::invalid("that pairing code is damaged; scan it again")
                    }
                    CoreError::Config(msg) => MeshError::Network { msg: format!("the node did not accept pairing: {msg}") },
                    e => e.into(),
                }),
                Session::Offline(_) => Err(MeshError::Network { msg: "go online to pair a node".into() }),
            }
        })
        .await
    }

    /// Live state of a node we paired, as it reports it.
    pub async fn paired_node_info(&self, id: i64) -> Result<NodeInfo> {
        self.run(move |s| async move {
            match s.session()?.as_ref() {
                Session::Online(a) => Ok(a.node_stats(id).await?.into()),
                Session::Offline(_) => Err(MeshError::Network { msg: "offline".into() }),
            }
        })
        .await
    }

    /// Let anyone use a node we paired (`open`), or only our contacts.
    pub async fn set_paired_node_scope(&self, id: i64, scope: NodeScope) -> Result<()> {
        self.run(move |s| async move {
            match s.session()?.as_ref() {
                Session::Online(a) => Ok(a.set_node_scope(id, scope.into()).await?),
                Session::Offline(_) => Err(MeshError::Network { msg: "go online to change the node".into() }),
            }
        })
        .await
    }

    /// Stop managing a node we paired and remove it from our list.
    pub async fn unpair_node(&self, id: i64) -> Result<()> {
        self.run(move |s| async move {
            match s.session()?.as_ref() {
                Session::Online(a) => a.unpair_node(id).await?,
                Session::Offline(c) => c.remove_node(id)?,
            }
            Ok(())
        })
        .await?;
        self.restart_for("removing a paired node").await;
        Ok(())
    }

    /// Every node with its live state (screen 6). Poll every few seconds.
    pub async fn node_statuses(&self) -> Result<Vec<NodeStatus>> {
        self.run(|s| async move {
            let session = s.session()?;
            let core = session.core();
            let accounts = if core.identity_key().is_some() { core.mailbox_accounts()? } else { Vec::new() };
            let inboxes = if core.identity_key().is_some() { core.inboxes()? } else { Vec::new() };
            let mut out = Vec::new();
            for n in core.nodes()? {
                let acct = accounts.iter().find(|a| a.node_id == n.id);
                let mut st = NodeStatus {
                    id: n.id,
                    enabled: n.enabled,
                    connected: false,
                    relayed: false,
                    mailbox: acct.is_some_and(|a| a.registered),
                    push: acct.is_some_and(|a| a.registered && a.push),
                    inboxes: u32::try_from(inboxes.iter().filter(|i| i.1 == n.id).count()).unwrap_or(u32::MAX),
                    kind: n.kind.into(),
                    always_on: n.always_on(),
                    addr: n.addr,
                };
                if let (Session::Online(a), Some(peer)) =
                    (session.as_ref(), st.addr.parse::<Multiaddr>().ok().as_ref().and_then(peer_of))
                    && let Ok(conns) = a.net().connections(peer).await
                {
                    st.connected = !conns.is_empty();
                    st.relayed = !conns.is_empty() && conns.iter().all(|c| c.relayed);
                }
                out.push(st);
            }
            Ok(out)
        })
        .await
    }

    /// The nodes contact `contact` offers, and which we use (P12-c).
    pub fn offered_nodes(&self, contact: i64) -> Result<Vec<OfferedNodeItem>> {
        self.core(|c| c.offered_nodes(contact)).map(|v| v.iter().map(OfferedNodeItem::from).collect())
    }

    /// Keep a mailbox on a node contact `contact` offers (P12-c). Networking
    /// restarts so it is dialled at once, as for [`Self::add_node`]. Stop
    /// with [`Self::remove_node`].
    pub async fn use_offered_node(&self, contact: i64, addr: String) -> Result<i64> {
        let id = self.core(|c| c.use_offered_node(contact, &addr))?;
        self.restart_for("using a contact's node").await;
        Ok(id)
    }

    pub async fn remove_node(&self, id: i64) -> Result<()> {
        self.core(|c| c.remove_node(id))?;
        self.restart_for("removing a node").await;
        Ok(())
    }

    /// Our `MESH1:` card for the QR code (screen 4). A new one each time: with
    /// no node, it lets one person send us a request (§6.7). Registers its inboxes
    /// with our mailbox nodes before returning when we are online.
    pub async fn my_card(&self) -> Result<String> {
        self.run(|s| async move {
            let session = s.session()?;
            let qr = session.core().my_contact_card_qr()?;
            if let Session::Online(a) = session.as_ref() {
                match tokio::time::timeout(Duration::from_secs(20), a.sync_mailboxes()).await {
                    Ok(Err(e)) => tracing::warn!(error = %e, "mailbox sync after making a card failed"),
                    Err(_) => tracing::warn!("mailbox sync after making a card timed out"),
                    Ok(Ok(_)) => {}
                }
            }
            Ok(qr)
        })
        .await
    }

    /// Whether the code of [`MeshClient::my_card`] can still be shown to the
    /// next person. Otherwise get a new one: somebody has used it, or it is
    /// older than a day.
    pub fn my_card_is_fresh(&self, code: String) -> Result<bool> {
        self.core(|c| c.code_is_fresh(&code))
    }

    // ───────────── backup (P7, screen 14) ─────────────

    /// Write an encrypted backup to `dest_path` (app cache; Kotlin copies it
    /// to where the user chose). About a second of Argon2id plus the copy.
    pub async fn export_backup(&self, dest_path: String, passphrase: String, include_media: bool) -> Result<()> {
        let passphrase = Zeroizing::new(passphrase);
        let session = self.shared.session()?;
        self.rt()
            .spawn_blocking(move || session.core().export_backup(std::path::Path::new(&dest_path), &passphrase, include_media))
            .await
            .map_err(|e| MeshError::internal(e.to_string()))?
            .map_err(Into::into)
    }

    /// Restore an encrypted backup (screen 1, "Restore from backup"). Only
    /// before an identity exists. Stays offline, so that the app can apply
    /// the settings the backup brought before [`Self::start`].
    pub async fn restore_backup(&self, backup_path: String, passphrase: String) -> Result<MyIdentity> {
        if self.core(|c| Ok(c.identity_key()))?.is_some() {
            return Err(MeshError::invalid("this phone already has an identity; restore only works on a fresh install"));
        }
        let passphrase = Zeroizing::new(passphrase);
        self.run(move |s| async move {
            let s2 = s.clone();
            let restore = move || -> Result<()> {
                let db = s2.dir.join("mesh.db");
                // Only the empty database `open` made; never one with an identity.
                let empty = Store::open(&db, &s2.key).map_err(CoreError::from)?.db().identity().map_err(CoreError::from)?.is_none();
                if !empty {
                    return Err(MeshError::invalid("this phone already has an identity"));
                }
                for ext in ["", "-wal", "-shm"] {
                    let _ = std::fs::remove_file(s2.dir.join(format!("mesh.db{ext}")));
                }
                Ok(mesh_core::restore_backup(std::path::Path::new(&backup_path), &passphrase, &db, &s2.key)?)
            };
            s.restart_with(false, Some(Box::new(restore))).await
        })
        .await?;
        self.me()?.ok_or_else(|| MeshError::internal("restore finished without an identity"))
    }

    // ───────────── contacts ─────────────

    /// Add a contact from a scanned code, or a pasted message with their code
    /// in it (screen 7). Scanning in person marks them verified (§4.3). Opens
    /// the session right away.
    pub async fn add_contact(&self, code: String, scanned_in_person: bool) -> Result<ContactItem> {
        let code = code.trim().to_owned();
        if code.starts_with("MESHNODE1:") {
            return Err(MeshError::invalid("that is a community node code; add it under Network"));
        }
        if code.starts_with(mesh_crypto::NODE_PAIRING_PREFIX) {
            return Err(MeshError::invalid("that is a node pairing code; pair it under Network"));
        }
        self.run(move |s| async move {
            let session = s.session()?;
            let id = match session.as_ref() {
                Session::Online(a) => a.add_contact(&code).await.map_err(bad_contact_code)?,
                Session::Offline(c) => {
                    let id = c.add_contact(&code).map_err(bad_contact_code)?;
                    match c.establish_session(id, None) {
                        // They are added. The rest follows once we have an address.
                        Ok(_) | Err(CoreError::NoMailboxNode) => {}
                        Err(e) => return Err(e.into()),
                    }
                    id
                }
            };
            let core = session.core();
            if core.contact(id)?.state != mesh_core::ContactState::Accepted {
                core.accept_contact(id)?;
            }
            if scanned_in_person {
                core.set_verified(id, true)?;
            }
            Ok(ContactItem::from(&core.contact(id)?))
        })
        .await
    }

    pub fn contacts(&self) -> Result<Vec<ContactItem>> {
        self.core(|c| c.contacts()).map(|v| v.iter().map(ContactItem::from).collect())
    }

    pub fn contact(&self, id: i64) -> Result<ContactItem> {
        self.core(|c| c.contact(id)).map(|c| ContactItem::from(&c))
    }

    /// Call a contact something else than they do, on this phone only; empty
    /// for the name they chose.
    pub fn set_nickname(&self, id: i64, name: String) -> Result<()> {
        self.core(|c| c.set_nickname(id, &name))
    }

    pub fn accept_contact(&self, id: i64) -> Result<()> {
        self.core(|c| c.accept_contact(id))?;
        self.allowlist_changed();
        Ok(())
    }

    /// Block (screen 12). Their inboxes are dropped at our nodes on the next
    /// sync, they leave our phone nodes' allowlists, and this phone gets a
    /// new onion address. We stop using their nodes.
    pub fn block_contact(&self, id: i64) -> Result<()> {
        let left_node = self.core(|c| c.block_contact(id))?;
        self.allowlist_changed();
        if left_node || self.shared.uses_tor() {
            // Moves our onion service, and drops the connections to them and
            // to their node.
            self.reconnect("blocking a contact");
        }
        Ok(())
    }

    /// Remove a contact and our chat with them (screen 12), on this phone
    /// only. As with blocking, they can no longer find or reach this phone,
    /// but they may ask to be added again. We stop using their nodes.
    pub fn remove_contact(&self, id: i64) -> Result<()> {
        let left_node = self.core(|c| c.remove_contact(id))?;
        self.allowlist_changed();
        if left_node || self.shared.uses_tor() {
            // Moves our onion service, and drops the connections to them and
            // to their node.
            self.reconnect("removing a contact");
        }
        Ok(())
    }

    /// Unblock (P11-d): back to Accepted, and they get our current card. They
    /// go back on our phone nodes' allowlists.
    pub fn unblock_contact(&self, id: i64) -> Result<()> {
        self.core(|c| c.unblock_contact(id))?;
        self.allowlist_changed();
        Ok(())
    }

    /// Send a failed 1:1 message again (P11-d). Refused for anything else.
    pub fn resend(&self, id: String) -> Result<()> {
        let id = parse_message_id(&id)?;
        self.core(|c| c.resend(&id))
    }

    /// Delete a message on this phone only (P11-d, D18).
    pub fn delete_message(&self, id: String) -> Result<()> {
        let id = parse_message_id(&id)?;
        self.core(|c| c.delete_message(&id))
    }

    /// Delete a 1:1 conversation on this phone only; the contact stays.
    pub fn delete_chat(&self, contact: i64) -> Result<u32> {
        self.core(|c| c.delete_chat(contact)).map(|n| u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// Delete a group's messages on this phone only; the group stays.
    pub fn delete_group_chat(&self, group: i64) -> Result<u32> {
        self.core(|c| c.delete_group_chat(group)).map(|n| u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// Keep what's typed in a chat (a contact, or a group's id negated) until
    /// it is sent; empty drops it. It stays in the encrypted store.
    pub fn set_draft(&self, chat: i64, text: String) -> Result<()> {
        self.core(|c| c.set_draft(chat, &text))
    }

    pub fn drafts(&self) -> Result<Vec<DraftItem>> {
        self.core(|c| c.drafts()).map(|v| v.into_iter().map(|(chat, text)| DraftItem { chat, text }).collect())
    }

    /// Whether a contact's messages notify; on this phone only.
    pub fn set_contact_muted(&self, id: i64, muted: bool) -> Result<()> {
        self.core(|c| c.set_contact_muted(id, muted))
    }

    pub fn muted_contacts(&self) -> Result<Vec<i64>> {
        self.core(|c| c.muted_contacts())
    }

    /// Keep a chat (a contact, or a group's id negated) at the top of the
    /// list; on this phone only.
    pub fn set_pinned(&self, chat: i64, pinned: bool) -> Result<()> {
        self.core(|c| c.set_pinned(chat, pinned))
    }

    /// The pinned chats, the last one pinned first.
    pub fn pinned_chats(&self) -> Result<Vec<i64>> {
        self.core(|c| c.pinned())
    }

    /// Put a chat in the archive, or take it out. That also unpins it.
    pub fn set_archived(&self, chat: i64, archived: bool) -> Result<()> {
        self.core(|c| c.set_archived(chat, archived))
    }

    pub fn archived_chats(&self) -> Result<Vec<i64>> {
        self.core(|c| c.archived())
    }

    /// Messages with these words, newest first, in one chat (a contact, or a
    /// group's id negated) or in all; captions and file names count too. Goes
    /// through the whole store: not on the UI thread.
    pub fn search(&self, words: String, chat: Option<i64>, limit: u32) -> Result<Vec<MessageItem>> {
        self.core(|c| c.search(&words, chat, page_limit(limit) as usize)).map(|v| v.iter().map(MessageItem::from).collect())
    }

    // ───────────── after a message was sent (§5.6) ─────────────

    /// React to a message with one emoji, in place of our last one; an empty
    /// one takes it back.
    pub fn react(&self, message_id: String, emoji: String) -> Result<()> {
        let id = parse_message_id(&message_id)?;
        self.core(|c| c.react(&id, &emoji))
    }

    /// Change our message's text, or a photo's caption, for everyone, and in
    /// a group whom it means. Within two days of sending it.
    pub fn edit_message(&self, message_id: String, text: String, mentions: Vec<Mention>) -> Result<()> {
        let id = parse_message_id(&message_id)?;
        let mentions = mentions_in(&text, &mentions)?;
        self.core(|c| c.edit_with(&id, text.trim(), &mentions))
    }

    /// Delete our message for everyone, within two days of sending it.
    pub fn delete_for_everyone(&self, message_id: String) -> Result<()> {
        let id = parse_message_id(&message_id)?;
        self.core(|c| c.delete_for_everyone(&id))
    }

    /// How long messages last in a chat (a contact, or a group's id negated),
    /// in seconds; 0 for good.
    pub fn chat_timer(&self, chat: i64) -> Result<u32> {
        self.core(|c| c.timer(chat))
    }

    /// Let messages sent from now on disappear, for everyone in the chat. In
    /// a group only admins may.
    pub fn set_chat_timer(&self, chat: i64, seconds: u32) -> Result<()> {
        self.core(|c| c.set_timer(chat, seconds))
    }

    /// A contact's photo, or ours for 0: a small WebP or JPEG.
    pub fn photo(&self, contact: i64) -> Result<Option<Vec<u8>>> {
        self.core(|c| c.photo(contact))
    }

    /// Who has a photo; 0 is us.
    pub fn with_photo(&self) -> Result<Vec<i64>> {
        self.core(|c| c.with_photo())
    }

    /// Set our photo (WebP or JPEG, at most 32 KiB), or remove it. Every
    /// contact we accepted gets it.
    pub fn set_my_photo(&self, photo: Option<Vec<u8>>) -> Result<()> {
        self.core(|c| c.set_my_photo(photo.as_deref()))
    }

    pub fn set_verified(&self, id: i64, verified: bool) -> Result<()> {
        self.core(|c| c.set_verified(id, verified))
    }

    /// Verify contact `id` in person from their scanned `MESH1:` code (screen 5).
    /// Marks them verified and returns true only if the code's identity key
    /// is theirs; a different person's code is never stored.
    pub fn verify_contact_code(&self, id: i64, code: String) -> Result<bool> {
        let (_, card) = mesh_crypto::decode_qr(&code).map_err(|e| bad_contact_code(e.into()))?;
        self.core(|c| {
            if c.contact(id)?.identity_key.as_slice() != card.identity_key.as_slice() {
                return Ok(false);
            }
            c.set_verified(id, true)?;
            Ok(true)
        })
    }

    /// 60 digits (§4.3), for screen 5.
    pub fn safety_number(&self, id: i64) -> Result<String> {
        self.core(|c| c.safety_number(id))
    }

    /// How the last message to this contact travelled, if known this session.
    pub fn last_path(&self, id: i64) -> Result<Option<DeliveryPath>> {
        Ok(match self.shared.session()?.as_ref() {
            Session::Online(a) => a.last_path(id).map(Into::into),
            Session::Offline(_) => None,
        })
    }

    // ───────────── messages ─────────────

    /// Accepted contacts, newest conversation first (screen 2).
    pub fn chats(&self) -> Result<Vec<ChatSummary>> {
        self.core(|core| {
            let mut out = Vec::new();
            for c in core.contacts()?.iter().filter(|c| c.state == mesh_core::ContactState::Accepted) {
                let (last, unread) = core.chat_state(c.id)?;
                out.push(ChatSummary { contact: ContactItem::from(c), last: last.as_ref().map(MessageItem::from), unread });
            }
            out.sort_by_key(|s| std::cmp::Reverse(s.last.as_ref().map_or(s.contact.added_at * 1000, |m| m.sent_at_ms)));
            Ok(out)
        })
    }

    /// The whole conversation. The app pages instead ([`Self::messages_page`]);
    /// kept for tests and small tools.
    pub fn messages(&self, contact: i64) -> Result<Vec<MessageItem>> {
        self.core(|c| c.messages(contact)).map(|v| v.iter().map(MessageItem::from).collect())
    }

    /// A page of a conversation in display order (P11-a): at most `limit`
    /// messages older than `before_id`, or the newest without it. Fewer than
    /// `limit` means the start of the chat was reached.
    pub fn messages_page(&self, contact: i64, before_id: Option<String>, limit: u32) -> Result<Vec<MessageItem>> {
        let before = before_id.as_deref().map(parse_message_id).transpose()?;
        self.core(|c| c.messages_page(contact, before.as_ref(), page_limit(limit)))
            .map(|v| v.iter().map(MessageItem::from).collect())
    }

    /// The conversation from `from_id` (inclusive) to the newest message, at
    /// most `limit` (the newest win): what the app reloads after an event.
    /// `NotFound` if `from_id` isn't in this chat any more; load a fresh page.
    pub fn messages_from(&self, contact: i64, from_id: String, limit: u32) -> Result<Vec<MessageItem>> {
        let from = parse_message_id(&from_id)?;
        self.core(|c| c.messages_from(contact, &from, window_limit(limit))).map(|v| v.iter().map(MessageItem::from).collect())
    }

    /// One message, by id (the media viewer, a status change).
    pub fn message(&self, id: String) -> Result<MessageItem> {
        let id = parse_message_id(&id)?;
        self.core(|c| c.message(&id)?.ok_or(CoreError::NoSuchMessage)).map(|m| MessageItem::from(&m))
    }

    /// The first message a contact sent us, if any (contact info).
    pub fn first_incoming(&self, contact: i64) -> Result<Option<MessageItem>> {
        self.core(|c| c.first_incoming(contact)).map(|m| m.as_ref().map(MessageItem::from))
    }

    /// A media message's preview (≤ 8 KiB WebP), empty if it has none.
    /// Untrusted: decode with size checks.
    pub fn thumbnail(&self, id: String) -> Result<Vec<u8>> {
        let id = parse_message_id(&id)?;
        self.core(|c| match c.message(&id)?.ok_or(CoreError::NoSuchMessage)?.body {
            MessageBody::Media(m) => Ok(m.thumbnail),
            _ => Err(CoreError::NotMedia),
        })
    }

    /// Queue a text message; it goes out in the background.
    /// `reply_to` is the message this one answers, if any.
    pub fn send_text(&self, contact: i64, text: String, reply_to: Option<String>) -> Result<MessageItem> {
        let reply_to = reply_to.as_deref().map(parse_message_id).transpose()?;
        let text = text.trim();
        if text.is_empty() {
            return Err(MeshError::invalid("message is empty"));
        }
        self.core(|c| {
            let id = c.send_text(contact, text, reply_to)?;
            c.message(&id)?.ok_or(CoreError::Rejected("message vanished")).map(|m| MessageItem::from(&m))
        })
    }

    /// Send a prepared photo, video or file (§8.1 is done in Kotlin: EXIF
    /// stripped, scaled and re-encoded). The file is encrypted into the store
    /// right away, so the caller may delete it afterwards.
    pub async fn send_media(&self, contact: i64, media: OutgoingMedia) -> Result<MessageItem> {
        self.run(move |s| async move {
            let meta = media.meta()?;
            let session = s.session()?;
            // Encrypting 50 MB is CPU work: keep it off the async workers.
            tokio::task::spawn_blocking(move || {
                let core = session.core();
                let id = core.send_media(contact, std::path::Path::new(&media.path), &media.mime, meta)?;
                let m = core.message(&id)?.ok_or(CoreError::Rejected("message vanished"))?;
                Ok(MessageItem::from(&m))
            })
            .await
            .map_err(|e| MeshError::internal(e.to_string()))?
        })
        .await
    }

    /// Start (or retry) downloading an incoming media message.
    pub fn download_media(&self, message_id: String) -> Result<()> {
        let id = parse_message_id(&message_id)?;
        self.core(|c| c.request_download(&id))
    }

    /// Decrypt a downloaded (or sent) media message to `dest_path`: the app's
    /// cache dir to show it, or a user-chosen file to save it (§9).
    pub async fn export_media(&self, message_id: String, dest_path: String) -> Result<()> {
        let id = parse_message_id(&message_id)?;
        self.run(move |s| async move {
            let session = s.session()?;
            tokio::task::spawn_blocking(move || Ok(session.core().export_media(&id, std::path::Path::new(&dest_path))?))
                .await
                .map_err(|e| MeshError::internal(e.to_string()))?
        })
        .await
    }

    /// A setting of the app's own, as last left here for a backup to carry.
    pub fn app_setting(&self, key: String) -> Result<Option<String>> {
        self.core(|c| c.app_setting(&key))
    }

    pub fn set_app_setting(&self, key: String, value: Option<String>) -> Result<()> {
        self.core(|c| c.set_app_setting(&key, value.as_deref()))
    }

    /// Whether people learn that we read their messages, in chats and groups.
    pub fn read_receipts(&self) -> Result<bool> {
        self.core(|c| c.read_receipts())
    }

    pub fn set_read_receipts(&self, on: bool) -> Result<()> {
        self.core(|c| c.set_read_receipts(on))
    }

    /// Whether contacts see us typing, and we them.
    pub fn typing_notices(&self) -> Result<bool> {
        self.core(|c| c.typing_notices())
    }

    pub fn set_typing_notices(&self, on: bool) -> Result<()> {
        self.core(|c| c.set_typing_notices(on))
    }

    /// Tell a contact that we are typing, or stopped; only if we are
    /// connected to them right now. Returns whether they got it.
    pub async fn send_typing(&self, contact: i64, active: bool) -> Result<bool> {
        self.run(move |s| async move {
            // Don't hold the session while it is on its way.
            let sending = s.session()?.core().send_typing(contact, active)?;
            Ok(sending.await)
        })
        .await
    }

    /// Mark every incoming message in the conversation read and send a read
    /// receipt, unless those are turned off.
    pub fn mark_read(&self, contact: i64) -> Result<()> {
        // Any unread incoming message, not just the newest: messages sort by
        // the sender's clock, so one that arrives late lands above a newer,
        // already-read one and would otherwise stay unread for good.
        self.core(|c| match c.chat_state(contact)? {
            (Some(last), unread) if unread > 0 => c.mark_read(contact, last.id),
            _ => Ok(()),
        })
    }

    /// Mark one message (and everything before it) read.
    pub fn mark_read_up_to(&self, contact: i64, message_id: String) -> Result<()> {
        let id = parse_message_id(&message_id)?;
        self.core(|c| c.mark_read(contact, id))
    }

    // ───────────── groups (§5.5) ─────────────

    /// Every group we are in or invited to, newest activity first.
    pub fn groups(&self) -> Result<Vec<GroupItem>> {
        let mut out: Vec<GroupItem> = self.core(|c| c.groups())?.iter().map(GroupItem::from).collect();
        out.sort_by_key(|g| std::cmp::Reverse(g.last.as_ref().map_or(0, |m| m.sent_at_ms)));
        Ok(out)
    }

    pub fn group(&self, group: i64) -> Result<GroupItem> {
        self.core(|c| c.group(group)).map(|g| GroupItem::from(&g))
    }

    /// The roster, also for an invite we haven't answered yet.
    pub fn group_members(&self, group: i64) -> Result<Vec<GroupMemberItem>> {
        self.core(|c| c.group_members(group)).map(|v| v.iter().map(GroupMemberItem::from).collect())
    }

    /// Make a group and invite `members` (accepted contacts whose app
    /// supports groups). Returns the new group's id.
    pub fn create_group(&self, name: String, members: Vec<i64>) -> Result<i64> {
        let name = name.trim().to_owned();
        if name.is_empty() {
            return Err(MeshError::invalid("group name is empty"));
        }
        self.core(|c| c.create_group(&name, &members))
    }

    pub fn invite_to_group(&self, group: i64, members: Vec<i64>) -> Result<()> {
        self.core(|c| c.invite_to_group(group, &members))
    }

    pub fn accept_group_invite(&self, group: i64) -> Result<()> {
        self.core(|c| c.accept_group_invite(group))
    }

    pub fn decline_group_invite(&self, group: i64) -> Result<()> {
        self.core(|c| c.decline_group_invite(group))
    }

    pub fn leave_group(&self, group: i64) -> Result<()> {
        self.core(|c| c.leave_group(group))
    }

    /// Admins only. `identity_key` as in `GroupMemberItem`.
    pub fn remove_group_member(&self, group: i64, identity_key: String) -> Result<()> {
        let ik = parse_identity_key(&identity_key)?;
        self.core(|c| c.remove_group_member(group, &ik))
    }

    /// Admins only.
    pub fn set_group_role(&self, group: i64, identity_key: String, role: MemberRole) -> Result<()> {
        let ik = parse_identity_key(&identity_key)?;
        self.core(|c| c.set_group_role(group, &ik, role.into()))
    }

    pub fn rename_group(&self, group: i64, name: String) -> Result<()> {
        let name = name.trim().to_owned();
        if name.is_empty() {
            return Err(MeshError::invalid("group name is empty"));
        }
        self.core(|c| c.rename_group(group, &name))
    }

    pub fn set_group_muted(&self, group: i64, muted: bool) -> Result<()> {
        self.core(|c| c.set_group_muted(group, muted))
    }

    /// Whether a message that means us is told though the group is muted.
    pub fn set_group_tell_mentions(&self, group: i64, tell: bool) -> Result<()> {
        self.core(|c| c.set_group_tell_mentions(group, tell))
    }

    pub fn group_messages(&self, group: i64) -> Result<Vec<MessageItem>> {
        self.core(|c| c.group_messages(group)).map(|v| v.iter().map(MessageItem::from).collect())
    }

    /// [`Self::messages_page`] for a group, system lines included.
    pub fn group_messages_page(&self, group: i64, before_id: Option<String>, limit: u32) -> Result<Vec<MessageItem>> {
        let before = before_id.as_deref().map(parse_message_id).transpose()?;
        self.core(|c| c.group_messages_page(group, before.as_ref(), page_limit(limit)))
            .map(|v| v.iter().map(MessageItem::from).collect())
    }

    /// [`Self::messages_from`] for a group.
    pub fn group_messages_from(&self, group: i64, from_id: String, limit: u32) -> Result<Vec<MessageItem>> {
        let from = parse_message_id(&from_id)?;
        self.core(|c| c.group_messages_from(group, &from, window_limit(limit)))
            .map(|v| v.iter().map(MessageItem::from).collect())
    }

    pub fn send_group_text(
        &self,
        group: i64,
        text: String,
        reply_to: Option<String>,
        mentions: Vec<Mention>,
    ) -> Result<MessageItem> {
        let reply_to = reply_to.as_deref().map(parse_message_id).transpose()?;
        let mentions = mentions_in(&text, &mentions)?;
        let text = text.trim();
        if text.is_empty() {
            return Err(MeshError::invalid("message is empty"));
        }
        self.core(|c| {
            let id = c.send_group_text_with(group, text, reply_to, &mentions)?;
            c.message(&id)?.ok_or(CoreError::Rejected("message vanished")).map(|m| MessageItem::from(&m))
        })
    }

    /// Like `send_media`, to everyone in a group.
    pub async fn send_group_media(&self, group: i64, media: OutgoingMedia) -> Result<MessageItem> {
        self.run(move |s| async move {
            let meta = media.meta()?;
            let session = s.session()?;
            tokio::task::spawn_blocking(move || {
                let core = session.core();
                let id = core.send_group_media(group, std::path::Path::new(&media.path), &media.mime, meta)?;
                let m = core.message(&id)?.ok_or(CoreError::Rejected("message vanished"))?;
                Ok(MessageItem::from(&m))
            })
            .await
            .map_err(|e| MeshError::internal(e.to_string()))?
        })
        .await
    }

    /// Mark every incoming message in a group read; receipts go to each author.
    pub fn mark_group_read(&self, group: i64) -> Result<()> {
        // As in mark_read: a late message sorts above newer ones.
        self.core(|c| {
            let g = c.group(group)?;
            match g.last_message {
                Some(last) if g.unread > 0 => c.mark_group_read(group, last.id),
                _ => Ok(()),
            }
        })
    }

    /// Each member's status for one of our group messages (the info sheet).
    pub fn message_receipts(&self, message_id: String) -> Result<Vec<MemberReceipt>> {
        let id = parse_message_id(&message_id)?;
        self.core(|c| {
            c.message_receipts(&id)?
                .into_iter()
                .map(|(contact, status)| {
                    let display_name = c.contact(contact).map(|r| r.name().to_owned()).unwrap_or_default();
                    Ok(MemberReceipt { contact, display_name, status: status.into() })
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn webp(path: String) -> OutgoingMedia {
        OutgoingMedia {
            path,
            mime: "image/webp".into(),
            width: 4,
            height: 3,
            duration_ms: 0,
            thumbnail: vec![1, 2],
            file_name: None,
            reply_to: None,
            caption: None,
            mentions: Vec::new(),
        }
    }
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct Recorder {
        log: StdMutex<Vec<String>>,
    }

    impl EventListener for Recorder {
        fn on_message(&self, m: MessageItem) {
            self.log.lock().unwrap().push(format!("msg {}", m.text.unwrap_or_default()));
        }
        fn on_status(&self, _: String, _: i64, s: MessageStatus) {
            self.log.lock().unwrap().push(format!("status {s:?}"));
        }
        fn on_contact_request(&self, _: i64, name: String) {
            self.log.lock().unwrap().push(format!("request {name}"));
        }
        fn on_transfer_progress(&self, _: String, _: i64, done: u64, total: u64) {
            self.log.lock().unwrap().push(format!("transfer {done}/{total}"));
        }
        fn on_group_invite(&self, _: i64, name: String, _: i64) {
            self.log.lock().unwrap().push(format!("group invite {name}"));
        }
        fn on_group_changed(&self, group: i64) {
            self.log.lock().unwrap().push(format!("group changed {group}"));
        }
        fn on_contact_changed(&self, contact: i64) {
            self.log.lock().unwrap().push(format!("contact changed {contact}"));
        }
        fn on_typing(&self, contact: i64, active: bool) {
            self.log.lock().unwrap().push(format!("typing {contact} {active}"));
        }
        fn on_chat_changed(&self, contact: i64, group: Option<i64>, message: Option<String>) {
            self.log.lock().unwrap().push(format!("chat changed {contact} {group:?} {}", message.is_some()));
        }
        fn on_resync(&self) {
            self.log.lock().unwrap().push("resync".into());
        }
    }

    fn key() -> Vec<u8> {
        let mut k = vec![0u8; 32];
        getrandom::fill(&mut k).unwrap();
        k
    }

    fn block<T>(f: impl Future<Output = T>) -> T {
        // Any executor works: the client runs its work on its own runtime.
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    #[test]
    fn rejects_a_bad_key() {
        let dir = tempfile::tempdir().unwrap();
        let r = MeshClient::open(dir.path().display().to_string(), vec![1; 31], Arc::new(Recorder::default()));
        assert!(matches!(r, Err(MeshError::InvalidInput { .. })));
    }

    #[test]
    fn node_codes_parse() {
        let peer = "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";
        let one = format!("/ip4/203.0.113.7/udp/4001/quic-v1/p2p/{peer}");
        assert_eq!(parse_node_code(&one).unwrap(), vec![one.clone()]);
        let two = format!("MESHNODE1:{one},/ip4/203.0.113.7/tcp/4001/p2p/{peer}");
        assert_eq!(parse_node_code(&two).unwrap().len(), 2);
        assert!(parse_node_code("/ip4/1.2.3.4/tcp/1").is_err());
        assert!(parse_node_code("MESHNODE1:").is_err());
        assert!(parse_node_code("hello").is_err());
    }

    /// Onboarding without a node: identity is created, the card asks for a
    /// node, and the data survives reopening with the same key.
    #[test]
    fn onboarding_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().display().to_string();
        let k = key();
        let rec = Arc::new(Recorder::default());
        let client = MeshClient::open(path.clone(), k.clone(), rec.clone()).unwrap();
        assert_eq!(client.me().unwrap(), None);
        assert!(client.chats().unwrap().is_empty());

        let me = block(client.create_identity("  Alex ".into())).unwrap();
        assert_eq!(me.display_name, "Alex");
        assert!(matches!(block(client.my_card()), Err(MeshError::NoNode { .. })));
        let info = block(client.connection()).unwrap();
        assert_eq!((info.nodes, info.helper), (0, None));
        assert!(rec.log.lock().unwrap().contains(&"resync".to_string()));
        block(client.stop()).unwrap();
        drop(client);

        let again = MeshClient::open(path.clone(), k, Arc::new(Recorder::default())).unwrap();
        assert_eq!(again.me().unwrap(), Some(me));
        drop(again);
        // A different key must not open the store.
        assert!(MeshClient::open(path, key(), Arc::new(Recorder::default())).is_err());
    }

    /// §7.6: a node on this phone starts in either mode with its own key,
    /// reports itself, shows a pairing QR only in dedicated mode, and stops.
    #[test]
    fn phone_node_modes() {
        let dir = tempfile::tempdir().unwrap();
        let c = MeshClient::open(dir.path().display().to_string(), key(), Arc::new(Recorder::default())).unwrap();
        assert_eq!(block(c.local_node()).unwrap(), None);
        let mode = NodeMode::Helper { tor: true };
        let helper = block(c.start_node(mode)).unwrap();
        assert_eq!(helper.mode, mode);
        assert_eq!(helper.tor, None, "tests stay off the Tor network");
        assert_eq!(helper.info.scope, NodeScope::Friends);
        assert_eq!(helper.info.storage_total, 512 << 20);
        assert!(helper.pairing_code.is_none(), "helpers aren't paired");
        assert!(helper.node_code.starts_with("MESHNODE1:/"));
        assert!(dir.path().join("node").join("node.key").exists());

        // Turning Tor off restarts the helper as the same node.
        let no_tor = block(c.start_node(NodeMode::Helper { tor: false })).unwrap();
        assert_eq!((no_tor.mode, &no_tor.peer_id), (NodeMode::Helper { tor: false }, &helper.peer_id));

        let dedicated = block(c.start_node(NodeMode::Dedicated { storage_mib: 1024 })).unwrap();
        assert_eq!(dedicated.peer_id, helper.peer_id, "same node key in both modes");
        assert_eq!(dedicated.info.storage_total, 1 << 30);
        assert!(dedicated.pairing_code.as_deref().unwrap().starts_with("MESHNODE2:"));
        assert!(matches!(block(c.add_contact(dedicated.pairing_code.clone().unwrap(), true)), Err(MeshError::InvalidInput { .. })));
        assert!(matches!(block(c.pair_node("MESH1:x".into())), Err(MeshError::InvalidInput { .. })));
        block(c.stop_node()).unwrap();
        assert_eq!(block(c.local_node()).unwrap(), None);
        block(c.stop_node()).unwrap();
    }

    /// The helper on this very phone is no proof of a connection: it is
    /// reported apart from the nodes elsewhere, running or not.
    #[test]
    fn our_own_helper_is_not_a_connection() {
        let dir = tempfile::tempdir().unwrap();
        let c = MeshClient::open(dir.path().display().to_string(), key(), Arc::new(Recorder::default())).unwrap();
        c.core(|core| core.create_identity("Alex")).unwrap();
        c.core(|core| core.set_own_node(&["/ip4/127.0.0.1/tcp/9/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN"]))
            .unwrap();
        let now = || {
            let info = block(c.connection()).unwrap();
            (info.nodes, info.nodes_connected, info.helper)
        };
        assert_eq!(now(), (0, 0, Some(HelperState::Off)));
        block(c.start_node(NodeMode::Helper { tor: false })).unwrap();
        let (nodes, connected, helper) = now();
        assert_eq!((nodes, connected), (0, 0));
        assert_ne!(helper, Some(HelperState::Off));
        block(c.stop_node()).unwrap();
        assert_eq!(now(), (0, 0, Some(HelperState::Off)));
        // A node for others is no helper of ours.
        block(c.start_node(NodeMode::Dedicated { storage_mib: 1024 })).unwrap();
        assert_eq!(now(), (0, 0, Some(HelperState::Off)));
        block(c.stop_node()).unwrap();
    }

    /// Push endpoint set while offline: stored, and every node is marked to
    /// be told on the next start (§7.5).
    #[test]
    fn push_endpoint_offline() {
        let node = "/ip4/127.0.0.1/udp/9/quic-v1/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";
        let dir = tempfile::tempdir().unwrap();
        let c = MeshClient::open(dir.path().display().to_string(), key(), Arc::new(Recorder::default())).unwrap();
        let empty = PushStatus { endpoint: None, nodes: 0, nodes_pushing: 0, nodes_pending: 0 };
        assert_eq!(c.push_status().unwrap(), empty, "no identity yet");
        c.core(|core| core.create_identity("Alex")).unwrap();
        c.core(|core| core.add_node(node)).unwrap();
        c.set_push_endpoint(Some("https://ntfy.sh/upX?up=1".into())).unwrap();
        let st = c.push_status().unwrap();
        assert_eq!(st.endpoint.as_deref(), Some("https://ntfy.sh/upX?up=1"));
        assert_eq!((st.nodes, st.nodes_pushing, st.nodes_pending), (1, 0, 1));
        assert!(matches!(c.set_push_endpoint(Some("nope".into())), Err(MeshError::InvalidInput { .. })));
        c.set_push_endpoint(Some("  ".into())).unwrap();
        assert_eq!(c.push_status().unwrap().endpoint, None, "blank clears it");
        assert_eq!(block(c.on_wake()).unwrap(), 0, "offline wake does nothing");
    }

    /// Neither has a node, and Tor hasn't started on Bob's phone. Alice is
    /// added all the same, and Bob's request waits.
    #[test]
    fn adds_somebody_before_we_have_an_address() {
        let dir = tempfile::tempdir().unwrap();
        let open = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir(&path).unwrap();
            let c = MeshClient::open(path.display().to_string(), key(), Arc::new(Recorder::default())).unwrap();
            c.core(|core| core.create_identity(name)).unwrap();
            c
        };
        let (a, b) = (open("Alice"), open("Bob"));
        a.core(|core| core.set_device_onion(Some(&format!("/onion3/{}:4001", "a".repeat(56))))).unwrap();
        let code = block(a.my_card()).unwrap();
        assert!(contact_code_works_once(code.clone()).unwrap());
        assert!(a.my_card_is_fresh(code.clone()).unwrap());
        assert!(!b.my_card_is_fresh(code.clone()).unwrap(), "not one of his");
        let alice = block(b.add_contact(code, false)).unwrap();
        assert_eq!((alice.invite, alice.has_us), (Some(InviteStatus::OnItsWay), false));
        assert_eq!(b.contacts().unwrap(), [alice]);
        assert!(contact_code_works_once("hello".into()).is_err());
    }

    /// Two offline clients with a (fake, unreachable) node: cards swap, the
    /// chat list fills, sending queues, and marking read is a no-op on our side.
    #[test]
    fn two_clients_swap_cards_and_queue_text() {
        let node = "/ip4/127.0.0.1/udp/9/quic-v1/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = MeshClient::open(da.path().display().to_string(), key(), Arc::new(Recorder::default())).unwrap();
        let b = MeshClient::open(db.path().display().to_string(), key(), Arc::new(Recorder::default())).unwrap();
        for (c, name) in [(&a, "Alice"), (&b, "Bob")] {
            c.core(|core| core.create_identity(name)).unwrap();
            c.core(|core| core.add_node(node)).unwrap();
        }
        // Stay offline: these are database paths only.
        let card_b = block(b.my_card()).unwrap();
        assert!(card_b.starts_with("MESH1:"));
        assert!(!contact_code_works_once(card_b.clone()).unwrap(), "the node takes any request");
        assert!(b.my_card_is_fresh(card_b.clone()).unwrap());
        let bob = block(a.add_contact(card_b, true)).unwrap();
        assert_eq!(bob.display_name, "Bob");
        assert!(bob.verified);
        assert_eq!(bob.status, ContactStatus::Accepted);
        assert!(matches!(block(a.add_contact(block(a.my_card()).unwrap(), true)), Err(MeshError::InvalidInput { .. })));
        // A garbled code gets a plain-language error, not the decoder's.
        match block(a.add_contact("MESH1:notarealcode".into(), false)) {
            Err(MeshError::InvalidInput { msg }) => assert!(msg.contains("valid Mesh contact code"), "{msg}"),
            other => panic!("expected InvalidInput, got {other:?}"),
        }
        // The same person again, now from an invite they sent.
        let invite = format!("Add me on Mesh.\n\n{}\n", contact_code_text(block(b.my_card()).unwrap()).unwrap());
        assert_eq!(block(a.add_contact(invite, false)).unwrap().id, bob.id);
        assert!(contact_code_text("hello".into()).is_err());

        let sent = a.send_text(bob.id, "hello".into(), None).unwrap();
        assert_eq!(sent.reply_to, None);
        assert_eq!(sent.text.as_deref(), Some("hello"));
        assert!(sent.outgoing);
        assert!(a.send_text(bob.id, "   ".into(), None).is_err());
        let chats = a.chats().unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].last.as_ref().unwrap().id, sent.id);
        assert_eq!(chats[0].unread, 0);
        a.mark_read(bob.id).unwrap();

        // Media: encrypted into the store at once, so the source can go.
        let src = da.path().join("pic.webp");
        std::fs::write(&src, vec![7u8; 100_000]).unwrap();
        let pic = block(a.send_media(bob.id, webp(src.display().to_string()))).unwrap();
        std::fs::remove_file(&src).unwrap();
        let m = pic.media.clone().unwrap();
        assert!(pic.is_media && pic.text.is_none());
        assert_eq!((m.mime.as_str(), m.size, m.width, m.has_thumbnail), ("image/webp", 100_000, 4, true));
        assert_eq!(a.thumbnail(pic.id.clone()).unwrap(), vec![1, 2]);
        assert_eq!(a.message(pic.id.clone()).unwrap(), pic);
        assert!(matches!(a.message("00".repeat(16)), Err(MeshError::NotFound { .. })));

        let answer = a.send_text(bob.id, "see above".into(), Some(pic.id.clone())).unwrap();
        assert_eq!(answer.reply_to, Some(pic.id.clone()));
        assert_eq!(a.message(answer.id.clone()).unwrap().reply_to, Some(pic.id.clone()));
        assert!(a.send_text(bob.id, "x".into(), Some("zz".into())).is_err());
        let notes = da.path().join("tmp-1234");
        std::fs::write(&notes, b"notes").unwrap();
        let named = OutgoingMedia {
            mime: "text/plain".into(),
            file_name: Some("dir/Notes.txt".into()),
            reply_to: Some(answer.id.clone()),
            ..webp(notes.display().to_string())
        };
        let file = block(a.send_media(bob.id, named)).unwrap();
        assert_eq!(file.media.unwrap().file_name.as_deref(), Some("Notes.txt"));
        assert_eq!(file.reply_to, Some(answer.id));
        assert_eq!(pic.media.as_ref().unwrap().file_name, None);
        assert!(a.read_receipts().unwrap() && a.typing_notices().unwrap());
        a.set_read_receipts(false).unwrap();
        a.set_typing_notices(false).unwrap();
        assert!(!a.read_receipts().unwrap() && !a.typing_notices().unwrap());
        assert!(!block(a.send_typing(bob.id, true)).unwrap(), "off, and offline");
        a.set_contact_muted(bob.id, true).unwrap();
        assert_eq!(a.muted_contacts().unwrap(), [bob.id]);
        a.set_draft(bob.id, "later".into()).unwrap();
        assert_eq!(a.drafts().unwrap(), [DraftItem { chat: bob.id, text: "later".into() }]);

        // After a message was sent (§5.6).
        assert!(bob.supports_changes);
        let captioned = OutgoingMedia { caption: Some(" The Alps ".into()), ..webp(notes.display().to_string()) };
        let alps = block(a.send_media(bob.id, captioned)).unwrap();
        assert_eq!(alps.media.unwrap().caption.as_deref(), Some("The Alps"));
        let found = a.search("alps".into(), None, 10).unwrap();
        assert!(a.search("alps".into(), Some(bob.id + 1), 10).unwrap().is_empty());
        assert_eq!(found.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [alps.id.as_str()]);
        let typo = a.send_text(bob.id, "helo".into(), None).unwrap();
        a.edit_message(typo.id.clone(), "hello".into(), Vec::new()).unwrap();
        a.react(typo.id.clone(), "👋".into()).unwrap();
        let m2 = a.message(typo.id.clone()).unwrap();
        assert_eq!((m2.text.as_deref(), m2.edited, m2.reactions.len()), (Some("hello"), true, 1));
        assert_eq!((m2.reactions[0].contact, m2.reactions[0].emoji.as_str()), (0, "👋"));
        assert!(matches!(a.edit_message(typo.id.clone(), "  ".into(), Vec::new()), Err(MeshError::InvalidInput { .. })));
        a.delete_for_everyone(typo.id.clone()).unwrap();
        let gone = a.message(typo.id).unwrap();
        assert!(gone.is_deleted && gone.text.is_none() && gone.reactions.is_empty());
        assert!(a.chats().unwrap()[0].last.as_ref().unwrap().is_deleted);
        a.set_chat_timer(bob.id, 3600).unwrap();
        assert_eq!(a.chat_timer(bob.id).unwrap(), 3600);
        assert!(a.send_text(bob.id, "soon gone".into(), None).unwrap().expires_at_ms.is_some());
        a.set_chat_timer(bob.id, 0).unwrap();
        a.set_pinned(bob.id, true).unwrap();
        assert_eq!(a.pinned_chats().unwrap(), [bob.id]);
        a.set_archived(bob.id, true).unwrap();
        assert_eq!((a.pinned_chats().unwrap(), a.archived_chats().unwrap()), (vec![], vec![bob.id]));
        assert!(matches!(a.set_pinned(bob.id + 1000, true), Err(MeshError::NotFound { .. })));
        a.set_my_photo(Some(vec![0xFF, 0xD8, 0xFF, 0xE0])).unwrap();
        assert_eq!((a.with_photo().unwrap(), a.photo(bob.id).unwrap()), (vec![0], None));

        // Pages (P11-a) join up with the whole chat, and a cursor from
        // another chat is refused.
        let all: Vec<_> = a.messages(bob.id).unwrap().into_iter().map(|m| m.id).collect();
        let newest = a.messages_page(bob.id, None, 1).unwrap();
        assert_eq!(newest.iter().map(|m| m.id.clone()).collect::<Vec<_>>(), all[all.len() - 1..]);
        let older = a.messages_page(bob.id, Some(newest[0].id.clone()), 500).unwrap();
        assert_eq!(older.len(), all.len() - 1);
        let from = a.messages_from(bob.id, all[0].clone(), 0).unwrap();
        assert_eq!(from.len(), 1, "limit 0 is clamped to 1: the newest");
        assert!(matches!(a.messages_page(bob.id + 1000, Some(all[0].clone()), 10), Err(MeshError::NotFound { .. })));
        assert_eq!((m.download, m.upload, m.have_bytes), (TransferStatus::Done, TransferStatus::Idle, 100_000));
        let out = da.path().join("export.webp");
        block(a.export_media(pic.id.clone(), out.display().to_string())).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), vec![7u8; 100_000]);
        assert!(a.download_media(pic.id.clone()).is_ok(), "outgoing: nothing to do");
        assert!(matches!(a.download_media("00".repeat(16)), Err(MeshError::NotFound { .. })));
        let missing = block(a.send_media(bob.id, webp("/no/such/file".into())));
        assert!(matches!(missing, Err(MeshError::Storage { .. })));
        assert_eq!(a.safety_number(bob.id).unwrap().len(), 60 + 11);
        assert_eq!(a.last_path(bob.id).unwrap(), None);
        a.block_contact(bob.id).unwrap();
        assert_eq!(a.contact(bob.id).unwrap().status, ContactStatus::Blocked);
        assert!(a.chats().unwrap().is_empty());
        a.unblock_contact(bob.id).unwrap();
        a.remove_contact(bob.id).unwrap();
        assert!(a.contacts().unwrap().is_empty() && a.chats().unwrap().is_empty());
        assert!(matches!(a.contact(bob.id), Err(MeshError::NotFound { .. })));
    }

    /// Verifying a contact by scanning their code: their own code marks them
    /// verified; anyone else's code changes nothing and adds no one.
    #[test]
    fn verify_scan_only_accepts_the_contacts_own_code() {
        let node = "/ip4/127.0.0.1/udp/9/quic-v1/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";
        let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
        let c: Vec<_> = dirs
            .iter()
            .zip(["Alice", "Bob", "Carol"])
            .map(|(d, name)| {
                let c = MeshClient::open(d.path().display().to_string(), key(), Arc::new(Recorder::default())).unwrap();
                c.core(|core| core.create_identity(name)).unwrap();
                c.core(|core| core.add_node(node)).unwrap();
                c
            })
            .collect();
        let (a, card_b, card_c) = (&c[0], block(c[1].my_card()).unwrap(), block(c[2].my_card()).unwrap());
        let bob = block(a.add_contact(card_b.clone(), false)).unwrap();
        assert!(!bob.verified);

        assert!(!a.verify_contact_code(bob.id, card_c).unwrap(), "Carol's code is not Bob's");
        assert!(!a.contact(bob.id).unwrap().verified);
        assert_eq!(a.contacts().unwrap().len(), 1, "Carol was not added");
        assert!(matches!(a.verify_contact_code(bob.id, "MESH1:notarealcode".into()), Err(MeshError::InvalidInput { .. })));

        assert!(a.verify_contact_code(bob.id, card_b).unwrap());
        assert!(a.contact(bob.id).unwrap().verified);

        assert_eq!((bob.display_name.as_str(), bob.own_name), ("Bob", None));
        a.set_nickname(bob.id, "Bobby".into()).unwrap();
        let named = a.contact(bob.id).unwrap();
        assert_eq!((named.display_name.as_str(), named.own_name.as_deref()), ("Bobby", Some("Bob")));
    }

    /// The group calls work offline: create, list, roster, input checks (§5.5).
    #[test]
    fn create_a_group_offline() {
        let node = "/ip4/127.0.0.1/udp/9/quic-v1/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = MeshClient::open(da.path().display().to_string(), key(), Arc::new(Recorder::default())).unwrap();
        let b = MeshClient::open(db.path().display().to_string(), key(), Arc::new(Recorder::default())).unwrap();
        for (c, name) in [(&a, "Alice"), (&b, "Bob")] {
            c.core(|core| core.create_identity(name)).unwrap();
            c.core(|core| core.add_node(node)).unwrap();
        }
        let bob = block(a.add_contact(block(b.my_card()).unwrap(), true)).unwrap();
        assert!(bob.supports_groups, "this build's cards announce groups");

        assert!(matches!(a.create_group("  ".into(), vec![bob.id]), Err(MeshError::InvalidInput { .. })));
        let g = a.create_group("Hikers".into(), vec![bob.id]).unwrap();
        let item = a.group(g).unwrap();
        assert_eq!((item.name.as_str(), item.status, item.my_role), ("Hikers", GroupStatus::Joined, Some(MemberRole::Admin)));
        assert_eq!(a.groups().unwrap().len(), 1);
        // Bob is only invited until he accepts: the roster is just us.
        let members = a.group_members(g).unwrap();
        assert_eq!(members.len(), 1);
        assert!(members[0].is_me && members[0].role == MemberRole::Admin);
        // Nobody else is in it yet, so there is no one to send to.
        assert!(a.send_group_text(g, "hi".into(), None, Vec::new()).is_err());
        assert!(a.send_group_text(g, "  ".into(), None, Vec::new()).is_err());
        assert!(matches!(a.group(9999), Err(MeshError::NotFound { .. })));
        assert!(matches!(a.remove_group_member(g, "zz".into()), Err(MeshError::InvalidInput { .. })));
        assert!(a.contacts().unwrap().iter().all(|c| c.status != ContactStatus::GroupPeer));
        a.set_draft(-g, "to all".into()).unwrap();
        assert_eq!(a.drafts().unwrap(), [DraftItem { chat: -g, text: "to all".into() }]);
        a.delete_group_chat(g).unwrap();
        assert!(a.drafts().unwrap().is_empty());
        a.set_group_muted(g, true).unwrap();
        assert!(a.group(g).unwrap().muted && !a.group(g).unwrap().tell_mentions);
        a.set_group_tell_mentions(g, true).unwrap();
        assert!(a.group(g).unwrap().tell_mentions);
        a.mark_group_read(g).unwrap();
    }
}
