//! `mesh-cli`: desktop test client (BUILD_PLAN.md P3).
//!
//! ```text
//! mesh-cli --data alice init Alice
//! mesh-cli --data alice nodes add /ip4/203.0.113.7/udp/4001/quic-v1/p2p/12D3…
//! mesh-cli --data alice card            # prints MESH1:…
//! mesh-cli --data bob add 'MESH1:…'
//! mesh-cli --data alice listen          # type "<contact>: <text>" to send
//! mesh-cli --data bob send Alice "hi"   # add --force-relay / --force-mailbox
//! ```
//!
//! The database key is kept in `<data>/db.key` in plain text. That is fine
//! for a test client and wrong for anything else (§9).

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use mesh_core::{
    Agent, AgentConfig, Config, ContactId, ContactState, DeliveryStatus, Event, MeshCore, MessageBody, Offline, Store,
};
use mesh_net::{Multiaddr, NetConfig, peer_of};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Parser, Debug)]
#[command(name = "mesh-cli", version, about = "Mesh desktop test client")]
struct Cli {
    /// Data directory (identity, contacts, messages).
    #[arg(long, global = true, env = "MESH_DATA", default_value = "./mesh-data")]
    data: PathBuf,
    /// Deliver through relay circuits only: no direct dials, no hole punching.
    #[arg(long, global = true)]
    force_relay: bool,
    /// Deliver through the contact's mailbox only.
    #[arg(long, global = true)]
    force_mailbox: bool,
    /// Publish LAN/listen addresses in the locator (reveals private IPs to contacts).
    #[arg(long, global = true)]
    lan: bool,
    /// Local port for QUIC and TCP (0 = any).
    #[arg(long, global = true, default_value_t = 0)]
    port: u16,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Create a new identity.
    Init { name: String },
    /// Print our contact card (registers fresh inboxes with our nodes first).
    Card,
    /// Add a contact from a MESH1: card.
    Add { card: String },
    /// List contacts.
    Contacts,
    /// Accept a contact request.
    Accept { contact: String },
    /// Send one text message and wait for it to leave.
    Send {
        contact: String,
        text: String,
        /// Seconds to wait for the outbox to drain.
        #[arg(long, default_value_t = 60)]
        wait: u64,
    },
    /// Stay online: print incoming messages; type "<contact>: <text>" to send.
    Listen,
    /// List or change community nodes.
    Nodes {
        #[command(subcommand)]
        action: Option<NodeCmd>,
    },
}

#[derive(Subcommand, Debug)]
enum NodeCmd {
    /// Add a node by multiaddr (must end in /p2p/<PeerId>), or MESHNODE1:<addrs>.
    Add { addr: String },
    /// Remove a node by id.
    Remove { id: i64 },
}

type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn db_key(dir: &FsPath) -> Res<[u8; 32]> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("db.key");
    match std::fs::read(&path) {
        Ok(b) => Ok(b.try_into().map_err(|_| "db.key is corrupt")?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut k = [0u8; 32];
            getrandom::fill(&mut k)?;
            std::fs::write(&path, k)?;
            Ok(k)
        }
        Err(e) => Err(e.into()),
    }
}

fn open_store(dir: &FsPath) -> Res<Store> {
    Ok(Store::open(dir.join("mesh.db"), &db_key(dir)?)?)
}

/// A core with no network, for local-only commands.
fn offline(dir: &FsPath) -> Res<MeshCore> {
    Ok(MeshCore::open(open_store(dir)?, Arc::new(Offline), Config::default())?)
}

async fn online(cli: &Cli) -> Res<Agent> {
    let mut net = NetConfig::client();
    if cli.port != 0 {
        net.listen = vec![
            format!("/ip4/0.0.0.0/udp/{}/quic-v1", cli.port).parse()?,
            format!("/ip4/0.0.0.0/tcp/{}", cli.port).parse()?,
        ];
    }
    let cfg = AgentConfig {
        net,
        force_relay: cli.force_relay,
        force_mailbox: cli.force_mailbox,
        publish_listen_addrs: cli.lan,
        mailbox_poll: Duration::from_secs(15),
        ..AgentConfig::default()
    };
    let agent = Agent::start(open_store(&cli.data)?, cfg).await?;
    // Give the bootstrap dials and relay reservations a moment.
    tokio::time::sleep(Duration::from_secs(2)).await;
    Ok(agent)
}

fn find_contact(core: &MeshCore, name: &str) -> Res<ContactId> {
    let contacts = core.contacts()?;
    if let Ok(id) = name.parse::<ContactId>()
        && contacts.iter().any(|c| c.id == id) {
            return Ok(id);
        }
    let matches: Vec<_> = contacts.iter().filter(|c| c.display_name.eq_ignore_ascii_case(name)).collect();
    match matches.as_slice() {
        [c] => Ok(c.id),
        [] => Err(format!("no contact called {name:?}; see `mesh-cli contacts`").into()),
        _ => Err(format!("several contacts called {name:?}; use the id").into()),
    }
}

fn contact_name(core: &MeshCore, id: ContactId) -> String {
    core.contact(id).map(|c| c.display_name).unwrap_or_else(|_| format!("#{id}"))
}

fn print_event(core: &MeshCore, ev: &Event) {
    match ev {
        Event::Message(m) => {
            if let MessageBody::Text(t) = &m.body {
                println!("[{}] {t}", contact_name(core, m.contact));
            } else {
                println!("[{}] <media>", contact_name(core, m.contact));
            }
        }
        Event::Status { contact, status, .. } if *status != DeliveryStatus::Queued => {
            println!("  ({} → {status:?})", contact_name(core, *contact));
        }
        Event::ContactRequest { contact, display_name } => {
            println!("Contact request #{contact} from {display_name:?}: run `mesh-cli accept {contact}`");
        }
        _ => {}
    }
}

#[tokio::main]
async fn main() -> Res {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,mesh_core=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    match &cli.cmd {
        Cmd::Init { name } => {
            let core = offline(&cli.data)?;
            core.create_identity(name)?;
            println!("Created identity {name:?} in {}", cli.data.display());
            println!("Next: mesh-cli nodes add <node multiaddr>");
        }
        Cmd::Nodes { action } => {
            let core = offline(&cli.data)?;
            match action {
                Some(NodeCmd::Add { addr }) => {
                    let list = addr.strip_prefix("MESHNODE1:").unwrap_or(addr);
                    for a in list.split(',').filter(|a| !a.is_empty()) {
                        let m: Multiaddr = a.parse()?;
                        if peer_of(&m).is_none() {
                            return Err(format!("{a} must end in /p2p/<PeerId>").into());
                        }
                        println!("node #{} {a}", core.add_node(a)?);
                    }
                }
                Some(NodeCmd::Remove { id }) => core.remove_node(*id)?,
                None => {
                    for n in core.nodes()? {
                        println!("#{} {} {}", n.id, if n.enabled { "on " } else { "off" }, n.addr);
                    }
                }
            }
        }
        Cmd::Contacts => {
            let core = offline(&cli.data)?;
            for c in core.contacts()? {
                let state = match c.state {
                    ContactState::Accepted => "",
                    ContactState::Request => " (request)",
                    ContactState::Blocked => " (blocked)",
                };
                println!("#{} {}{state}{}", c.id, c.display_name, if c.verified { " ✓" } else { "" });
            }
        }
        Cmd::Accept { contact } => {
            let core = offline(&cli.data)?;
            let id = find_contact(&core, contact)?;
            core.accept_contact(id)?;
            println!("Accepted {}", contact_name(&core, id));
        }
        Cmd::Card => {
            let agent = online(&cli).await?;
            let qr = agent.core().my_contact_card_qr()?;
            agent.sync_mailboxes().await?;
            println!("{qr}");
            agent.shutdown().await;
        }
        Cmd::Add { card } => {
            let agent = online(&cli).await?;
            let id = agent.add_contact(card.trim()).await?;
            println!("Added {} as #{id}", contact_name(agent.core(), id));
            // Our intro (with our card) goes out now if they are reachable.
            agent.wait_outbox_empty(Duration::from_secs(20)).await;
            agent.shutdown().await;
        }
        Cmd::Send { contact, text, wait } => {
            let agent = online(&cli).await?;
            let mut events = agent.core().subscribe();
            agent.sync_mailboxes().await?;
            let id = find_contact(agent.core(), contact)?;
            agent.core().send_text(id, text, None)?;
            let drained = agent.wait_outbox_empty(Duration::from_secs(*wait)).await;
            while let Ok(ev) = events.try_recv() {
                print_event(agent.core(), &ev);
            }
            match (drained, agent.last_path(id)) {
                (true, Some(path)) => println!("Sent via {path:?}"),
                _ => println!("Still queued; it will go out next time this client runs"),
            }
            agent.shutdown().await;
        }
        Cmd::Listen => {
            let agent = online(&cli).await?;
            let mut events = agent.core().subscribe();
            agent.sync_mailboxes().await?;
            println!("Online as {}. Type \"<contact>: <text>\" to send, Ctrl-C to quit.", agent.peer_id());
            let mut stdin = BufReader::new(tokio::io::stdin()).lines();
            loop {
                tokio::select! {
                    ev = events.recv() => match ev {
                        Ok(ev) => print_event(agent.core(), &ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => eprintln!("({n} events skipped)"),
                        Err(_) => break,
                    },
                    line = stdin.next_line() => match line? {
                        Some(line) => {
                            let Some((who, text)) = line.split_once(':') else {
                                eprintln!("format: <contact>: <text>");
                                continue;
                            };
                            match find_contact(agent.core(), who.trim()) {
                                Ok(id) => { agent.core().send_text(id, text.trim(), None)?; }
                                Err(e) => eprintln!("{e}"),
                            }
                        }
                        None => break,
                    },
                    _ = tokio::signal::ctrl_c() => break,
                }
            }
            agent.shutdown().await;
        }
    }
    Ok(())
}
