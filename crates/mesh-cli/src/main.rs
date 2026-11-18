//! `mesh`: a command-line Mesh client for the P3 demo (BUILD_PLAN.md).
//!
//! State lives in one directory (`--home`, default `~/.mesh`): an encrypted
//! SQLCipher database and the key that opens it. On a phone that key sits in
//! the Android Keystore (P4); here it is a 0600 file, which is fine for a
//! demo and not for real use.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use mesh_core::net::{Client, ClientOptions, PathOptions};
use mesh_core::{
    BoxFuture, ContactId, ContactRow, ContactState, Delivery, DeliveryStatus, Event, MeshCore, MessageBody,
    MessageView, Route, Store, Transport, TransportError, create_identity,
};
use mesh_net::{Multiaddr, NetConfig, peer_of};

type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[derive(Parser, Debug)]
#[command(name = "mesh", version, about = "Mesh command-line client")]
struct Cli {
    /// Directory holding this identity's database.
    #[arg(long, global = true, env = "MESH_HOME")]
    home: Option<PathBuf>,
    /// Log more (repeat for debug output).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Create an identity.
    Init {
        /// Display name shown to contacts (≤ 64 bytes).
        #[arg(long)]
        name: String,
        /// Community node multiaddr ending in /p2p/<PeerId>, or a MESHNODE1: string (repeatable).
        #[arg(long = "node")]
        nodes: Vec<String>,
    },
    /// List, add or remove community nodes.
    Nodes {
        #[command(subcommand)]
        op: Option<NodesOp>,
    },
    /// Print your contact card (MESH1:…) and register its inboxes with your node.
    Card {
        /// Don't contact the node. The card's inboxes are registered on your next send or listen.
        #[arg(long)]
        offline: bool,
    },
    /// Add a contact from their MESH1: card.
    Add { card: String },
    /// Accept a contact request.
    Accept { contact: String },
    /// List contacts.
    Contacts,
    /// Show the conversation with a contact.
    Messages { contact: String },
    /// Send a text message and wait for the transport ACK.
    Send {
        /// Contact ID or display name.
        contact: String,
        /// Message text.
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        #[command(flatten)]
        paths: PathArgs,
        /// Seconds to wait for an ACK before leaving the message queued.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    /// Stay online: receive messages, keep a relay reservation, publish your locator.
    Listen {
        #[command(flatten)]
        paths: PathArgs,
        /// Seconds between mailbox polls.
        #[arg(long, default_value_t = 10)]
        poll: u64,
        /// UDP/TCP port to listen on (0 picks one).
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
}

#[derive(Subcommand, Debug)]
enum NodesOp {
    /// Add a node (multiaddr ending in /p2p/<PeerId>, or MESHNODE1:…).
    Add { addr: String },
    /// Remove a node by ID.
    Remove { id: i64 },
}

#[derive(Args, Debug, Clone, Copy)]
struct PathArgs {
    /// Use only relay circuits: no direct dials, no LAN discovery, no hole punching.
    #[arg(long, conflicts_with = "force_mailbox")]
    force_relay: bool,
    /// Skip the device entirely and deposit at the contact's mailbox.
    #[arg(long)]
    force_mailbox: bool,
}

impl PathArgs {
    fn options(self) -> PathOptions {
        PathOptions { force_relay: self.force_relay, force_mailbox: self.force_mailbox }
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let level = match cli.verbose {
        0 => "warn,libp2p=error",
        1 => "info,libp2p=warn",
        _ => "debug,libp2p=info",
    };
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| level.into()))
        .with_writer(std::io::stderr)
        .init();
    if let Err(e) = run(cli).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Res {
    let home = match cli.home {
        Some(h) => h,
        None => std::env::var_os("HOME").map(PathBuf::from).ok_or("set --home or HOME")?.join(".mesh"),
    };
    match cli.cmd {
        Cmd::Init { name, nodes } => init(&home, &name, &nodes),
        Cmd::Nodes { op } => nodes(&home, op).await,
        Cmd::Card { offline } => card(&home, offline).await,
        Cmd::Add { card } => add(&home, &card).await,
        Cmd::Accept { contact } => {
            let core = offline_core(&home)?;
            let c = find_contact(&core, &contact)?;
            core.accept_contact(c.id)?;
            println!("accepted {} (#{})", c.display_name, c.id);
            core.shutdown().await;
            Ok(())
        }
        Cmd::Contacts => contacts(&home).await,
        Cmd::Messages { contact } => messages(&home, &contact).await,
        Cmd::Send { contact, text, paths, timeout } => {
            send(&home, &contact, &text.join(" "), paths.options(), Duration::from_secs(timeout)).await
        }
        Cmd::Listen { paths, poll, port } => listen(&home, paths.options(), poll, port).await,
    }
}

// ───────────── storage ─────────────

fn db_path(home: &Path) -> PathBuf {
    home.join("mesh.db")
}

fn key_path(home: &Path) -> PathBuf {
    home.join("db.key")
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        f.write_all(bytes)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

fn open_store(home: &Path) -> Res<Store> {
    let key = std::fs::read(key_path(home))
        .map_err(|_| format!("no identity in {}; run `mesh init --name <NAME>` first", home.display()))?;
    let key: [u8; 32] = key.try_into().map_err(|_| "db.key is corrupt")?;
    Ok(Store::open(db_path(home), &key)?)
}

/// Accept a multiaddr ending in /p2p/<PeerId>, or a MESHNODE1: list (§7.1).
fn parse_nodes(s: &str) -> Res<Vec<String>> {
    let list: Vec<&str> = match s.strip_prefix("MESHNODE1:") {
        Some(rest) => rest.split(',').map(str::trim).filter(|a| !a.is_empty()).collect(),
        None => vec![s.trim()],
    };
    let mut out = Vec::new();
    for a in list {
        let m: Multiaddr = a.parse().map_err(|e| format!("{a}: {e}"))?;
        if peer_of(&m).is_none() {
            return Err(format!("{a}: must end in /p2p/<PeerId>").into());
        }
        out.push(m.to_string());
    }
    Ok(out)
}

/// A transport that never completes: offline commands open the core without
/// the network, and queued envelopes must keep their retry schedule.
struct Offline;

impl Transport for Offline {
    fn send(&self, _: Route, _: Vec<u8>) -> BoxFuture<Result<Delivery, TransportError>> {
        Box::pin(std::future::pending())
    }
}

fn offline_core(home: &Path) -> Res<MeshCore> {
    Ok(MeshCore::open(open_store(home)?, Arc::new(Offline), mesh_core::Config::default())?)
}

fn client(home: &Path, paths: PathOptions, online: bool, port: u16) -> Res<Client> {
    let mut net = NetConfig::client();
    if port != 0 {
        net.listen = vec![
            format!("/ip4/0.0.0.0/udp/{port}/quic-v1").parse()?,
            format!("/ip4/0.0.0.0/tcp/{port}").parse()?,
        ];
    }
    let opts = ClientOptions {
        net,
        paths,
        // One-shot commands only send; staying reachable is `listen`'s job.
        reserve_relays: online,
        publish_locator: online,
        mailbox_poll: None,
        ..ClientOptions::default()
    };
    Ok(Client::start(open_store(home)?, opts)?)
}

// ───────────── commands ─────────────

fn init(home: &Path, name: &str, nodes: &[String]) -> Res {
    if key_path(home).exists() {
        return Err(format!("{} already holds an identity", home.display()).into());
    }
    let mut addrs = Vec::new();
    for n in nodes {
        addrs.extend(parse_nodes(n)?);
    }
    std::fs::create_dir_all(home)?;
    let mut key = [0u8; 32];
    getrandom::fill(&mut key)?;
    write_private(&key_path(home), &key)?;
    let store = Store::open(db_path(home), &key)?;
    create_identity(&store, name)?;
    for a in &addrs {
        store.db().add_node(a, now_secs())?;
    }
    println!("created identity \"{name}\" in {}", home.display());
    if addrs.is_empty() {
        println!("next: mesh nodes add <node multiaddr>   (a card needs a mailbox node)");
    } else {
        println!("next: mesh card");
    }
    Ok(())
}

async fn nodes(home: &Path, op: Option<NodesOp>) -> Res {
    let core = offline_core(home)?;
    match op {
        Some(NodesOp::Add { addr }) => {
            for a in parse_nodes(&addr)? {
                let id = core.add_node(&a)?;
                println!("added node #{id} {a}");
            }
        }
        Some(NodesOp::Remove { id }) => {
            core.remove_node(id)?;
            println!("removed node #{id}");
        }
        None => {
            let list = core.nodes()?;
            if list.is_empty() {
                println!("no nodes; add one with `mesh nodes add <multiaddr>`");
            }
            for n in list {
                println!("#{} {}{}", n.id, n.addr, if n.enabled { "" } else { " (disabled)" });
            }
        }
    }
    core.shutdown().await;
    Ok(())
}

async fn card(home: &Path, offline: bool) -> Res {
    if offline {
        let core = offline_core(home)?;
        println!("{}", core.my_contact_card_qr()?);
        core.shutdown().await;
        return Ok(());
    }
    let client = client(home, PathOptions::default(), false, 0)?;
    let qr = client.core().my_contact_card_qr()?;
    // The card names fresh inboxes; the node must know them before anyone deposits.
    let synced = client.sync_mailboxes().await;
    println!("{qr}");
    if let Err(e) = synced {
        eprintln!("warning: could not register the card's inboxes with your node yet ({e}).");
        eprintln!("         They are registered on your next `mesh listen` or `mesh send`.");
    }
    client.shutdown().await;
    Ok(())
}

async fn add(home: &Path, card: &str) -> Res {
    let core = offline_core(home)?;
    let id = core.add_contact(card.trim())?;
    let c = core.contact(id)?;
    println!("added contact #{id} \"{}\"", c.display_name);
    println!("safety number: {}", core.safety_number(id)?);
    core.shutdown().await;
    Ok(())
}

async fn contacts(home: &Path) -> Res {
    let core = offline_core(home)?;
    let list = core.contacts()?;
    if list.is_empty() {
        println!("no contacts; add one with `mesh add <MESH1:…>`");
    }
    for c in list {
        let state = match c.state {
            ContactState::Accepted => "",
            ContactState::Request => " (request: `mesh accept`)",
            ContactState::Blocked => " (blocked)",
        };
        println!("#{} {}{}{}", c.id, c.display_name, if c.verified { " ✓" } else { "" }, state);
    }
    core.shutdown().await;
    Ok(())
}

async fn messages(home: &Path, who: &str) -> Res {
    let core = offline_core(home)?;
    let c = find_contact(&core, who)?;
    for m in core.messages(c.id)? {
        println!("{}", line(&c.display_name, &m));
    }
    core.shutdown().await;
    Ok(())
}

async fn send(home: &Path, who: &str, text: &str, paths: PathOptions, wait: Duration) -> Res {
    let client = client(home, paths, false, 0)?;
    let core = client.core().clone();
    let c = find_contact(&core, who)?;
    let mut events = core.subscribe();
    let id = core.send_text(c.id, text, None)?;
    println!("queued for {} ({})", c.display_name, short(&id));

    let outcome = tokio::time::timeout(wait, async {
        loop {
            match events.recv().await {
                Ok(Event::Status { id: got, status, .. }) if got == id && status != DeliveryStatus::Queued => {
                    return Some(status);
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return None,
            }
        }
    })
    .await;
    match outcome {
        Ok(Some(DeliveryStatus::Failed)) => println!("failed; see `mesh -v send …` for why"),
        Ok(Some(status)) => match client.last_delivery(&c.identity_key) {
            Some(Delivery::Direct) => println!("{} directly to {}'s device", status_word(status), c.display_name),
            Some(Delivery::Relay) => println!("{} to {}'s device via relay", status_word(status), c.display_name),
            Some(Delivery::Mailbox) => println!("deposited in {}'s mailbox (their device was not reachable)", c.display_name),
            None => println!("{}", status_word(status)),
        },
        Ok(None) | Err(_) => {
            println!("not acknowledged within {}s; it stays queued and is retried by `mesh listen`", wait.as_secs());
        }
    }
    // A first message carries our card with fresh inboxes: register them.
    if let Err(e) = client.sync_mailboxes().await {
        eprintln!("warning: mailbox sync failed: {e}");
    }
    client.shutdown().await;
    Ok(())
}

async fn listen(home: &Path, paths: PathOptions, poll: u64, port: u16) -> Res {
    let client = client(home, paths, true, port)?;
    let core = client.core().clone();
    let mut events = core.subscribe();
    let name = core.display_name().unwrap_or_default();
    println!("{name} is online as {}", client.peer_id());

    let relays = client.wait_for_reservations(Duration::from_secs(15)).await;
    if relays.is_empty() {
        println!("warning: no relay reservation yet; contacts behind NAT can't reach you directly until one is up");
    }
    match client.publish_locator().await {
        Ok(addrs) => {
            println!("reachable at:");
            for a in addrs {
                println!("  {a}");
            }
        }
        Err(e) => println!("warning: locator not published yet ({e}); retrying in the background"),
    }
    match client.sync_mailboxes().await {
        Ok(0) => {}
        Ok(n) => println!("fetched {n} envelope(s) from your mailbox"),
        Err(e) => println!("warning: mailbox sync failed ({e})"),
    }
    // Anything queued from an earlier `send` goes out now.
    core.on_network_changed()?;

    println!("listening (Ctrl-C to stop)…");
    let mut tick = tokio::time::interval(Duration::from_secs(poll.max(1)));
    tick.tick().await;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = tick.tick() => {
                if let Err(e) = client.sync_mailboxes().await {
                    tracing::warn!(error = %e, "mailbox poll failed");
                }
            }
            ev = events.recv() => match ev {
                Ok(Event::Message(m)) => {
                    let who = core.contact(m.contact).map(|c| c.display_name).unwrap_or_default();
                    println!("{}", line(&who, &m));
                    // We're looking at it: send a read receipt too.
                    let _ = core.mark_read(m.contact, m.id);
                }
                Ok(Event::Status { id, contact, status }) => {
                    let who = core.contact(contact).map(|c| c.display_name).unwrap_or_default();
                    println!("  {} → {who}: {}", short(&id), status_word(status));
                }
                Ok(Event::ContactRequest { contact, display_name }) => {
                    println!("contact request from \"{display_name}\" (#{contact}); run `mesh accept {contact}` to see their messages");
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => tracing::warn!(missed = n, "events lagged"),
                Err(_) => break,
            }
        }
    }
    println!("stopping");
    client.shutdown().await;
    Ok(())
}

// ───────────── helpers ─────────────

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn find_contact(core: &MeshCore, who: &str) -> Res<ContactRow> {
    if let Ok(id) = who.trim_start_matches('#').parse::<ContactId>() {
        return Ok(core.contact(id)?);
    }
    let matches: Vec<ContactRow> =
        core.contacts()?.into_iter().filter(|c| c.display_name.eq_ignore_ascii_case(who)).collect();
    match matches.len() {
        1 => Ok(matches.into_iter().next().expect("one match")),
        0 => Err(format!("no contact named \"{who}\"; see `mesh contacts`").into()),
        _ => Err(format!("several contacts are named \"{who}\"; use the #ID from `mesh contacts`").into()),
    }
}

fn short(id: &[u8; 16]) -> String {
    id[..4].iter().map(|b| format!("{b:02x}")).collect()
}

fn status_word(s: DeliveryStatus) -> &'static str {
    match s {
        DeliveryStatus::Queued => "queued",
        DeliveryStatus::Mailbox => "in mailbox",
        DeliveryStatus::Sent => "sent",
        DeliveryStatus::Delivered => "delivered",
        DeliveryStatus::Read => "read",
        DeliveryStatus::Failed => "failed",
    }
}

/// `HH:MM:SS` UTC.
fn clock(ms: u64) -> String {
    let s = (ms / 1000) % 86_400;
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

fn line(contact: &str, m: &MessageView) -> String {
    let body = match &m.body {
        MessageBody::Text(t) => t.clone(),
        MessageBody::Media(mm) => format!("[media {} bytes, {}]", mm.plaintext_size, mm.mime),
    };
    if m.outgoing {
        format!("{} you → {contact}: {body}  [{}]", clock(m.sent_at_ms), status_word(m.status))
    } else {
        format!("{} {contact}: {body}", clock(m.sent_at_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_strings() {
        let peer = "12D3KooWFuNByz2LurEghqybag4yWfSDtVb5qSSFiyyQAcibSA22";
        let a = format!("/ip4/203.0.113.7/udp/4001/quic-v1/p2p/{peer}");
        let b = format!("/ip4/203.0.113.7/tcp/4001/p2p/{peer}");
        assert_eq!(parse_nodes(&a).unwrap(), vec![a.clone()]);
        assert_eq!(parse_nodes(&format!("MESHNODE1:{a},{b}")).unwrap(), vec![a, b]);
        assert!(parse_nodes("/ip4/203.0.113.7/udp/4001/quic-v1").is_err(), "needs /p2p");
        assert!(parse_nodes("not an addr").is_err());
    }

    #[test]
    fn formatting() {
        assert_eq!(clock(3_723_000), "01:02:03");
        assert_eq!(short(&[0xab; 16]), "abababab");
    }
}
