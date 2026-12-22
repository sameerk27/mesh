//! `mesh-node` binary: run a community node (PROTOCOL.md §7).

use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use mesh_net::{Multiaddr, NetConfig, RelayLimits, TorConfig};
use mesh_node::{NodeConfig, PushPolicy, Quotas};

#[derive(Parser, Debug)]
#[command(name = "mesh-node", version, about = "Mesh community node: DHT, relay and mailbox")]
struct Args {
    /// Directory for node.key and mailbox.db.
    #[arg(long, env = "MESH_NODE_DATA", default_value = "./mesh-node-data")]
    data_dir: PathBuf,
    /// UDP (QUIC) and TCP port to listen on.
    #[arg(long, env = "MESH_NODE_PORT", default_value_t = 4001)]
    port: u16,
    /// Public address to announce, e.g. /ip4/203.0.113.7/udp/4001/quic-v1 (repeatable).
    #[arg(long = "external", env = "MESH_NODE_EXTERNAL", value_delimiter = ',')]
    external: Vec<Multiaddr>,
    /// Other community nodes to join the DHT through (…/p2p/<PeerId>, repeatable).
    #[arg(long = "peer", value_delimiter = ',')]
    peers: Vec<Multiaddr>,
    /// Turn off the mailbox role.
    #[arg(long)]
    no_mailbox: bool,
    /// Turn off the circuit relay role.
    #[arg(long)]
    no_relay: bool,
    /// Longest relayed circuit, in seconds (§6.5).
    #[arg(long, default_value_t = 600)]
    relay_max_secs: u64,
    /// Most bytes per relayed circuit (§6.5).
    #[arg(long, default_value_t = 8 * 1024 * 1024)]
    relay_max_bytes: u64,
    /// Mailbox storage per account, in MiB (§7.3).
    #[arg(long, default_value_t = 64)]
    quota_mib: u64,
    /// Days an undelivered envelope is kept (§7.3).
    #[arg(long, default_value_t = 30)]
    ttl_days: u64,
    /// Media chunk storage per account, in MiB (§7.3).
    #[arg(long, default_value_t = 512)]
    chunk_quota_mib: u64,
    /// Days uploaded media chunks are kept (§7.3).
    #[arg(long, default_value_t = 7)]
    chunk_ttl_days: u64,
    /// Disk budget for envelopes and chunks of all accounts together, in GiB.
    #[arg(long, env = "MESH_NODE_STORAGE_GIB", default_value_t = 16)]
    storage_gib: u64,
    /// Unsigned group chunk reads by token (§5.5.8) per inbox per minute.
    #[arg(long, default_value_t = 600)]
    token_reads_per_inbox: u32,
    /// Unsigned group chunk reads by token per source address per minute.
    #[arg(long, default_value_t = 1200)]
    token_reads_per_ip: u32,
    /// Turn on the UnifiedPush wake sender: POST an empty body to an account's
    /// push endpoint when mail arrives, at most once a minute (§7.5).
    #[arg(long, env = "MESH_NODE_PUSH")]
    push: bool,
    /// Let push endpoints use plain HTTP and private addresses. Local tests only:
    /// clients could then make the node send requests inside your network.
    #[arg(long, requires = "push")]
    push_allow_local: bool,
    /// Also host a Tor onion service on --port, its key kept in
    /// <data-dir>/tor (docs/TOR_PLAN.md). Needs a build with `--features tor`.
    #[arg(long)]
    tor: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,libp2p=warn".into()),
        )
        .init();
    let args = Args::parse();

    let mut net = NetConfig::node(args.port);
    net.external = args.external;
    net.bootstrap = args.peers;
    net.relay_server = !args.no_relay;
    if args.tor {
        net.tor = Some(TorConfig {
            dir: args.data_dir.join("tor"),
            onion_port: Some(args.port),
            onion_name: mesh_net::ONION_NAME.into(),
            on_demand: false,
        });
    }
    net.relay_limits = RelayLimits {
        max_circuit_duration: Duration::from_secs(args.relay_max_secs),
        max_circuit_bytes: args.relay_max_bytes,
        ..RelayLimits::default()
    };
    let quotas = Quotas {
        max_account_bytes: args.quota_mib * 1024 * 1024,
        envelope_ttl: Duration::from_secs(args.ttl_days * 86_400),
        max_chunk_bytes: args.chunk_quota_mib * 1024 * 1024,
        chunk_ttl: Duration::from_secs(args.chunk_ttl_days * 86_400),
        max_total_bytes: args.storage_gib * 1024 * 1024 * 1024,
        token_reads_per_inbox_per_min: args.token_reads_per_inbox,
        token_reads_per_ip_per_min: args.token_reads_per_ip,
        ..Quotas::default()
    };
    let push = PushPolicy { enabled: args.push && !args.no_mailbox, allow_local: args.push_allow_local, ..PushPolicy::default() };
    let node = mesh_node::start(NodeConfig { mailbox: !args.no_mailbox, quotas, push, ..NodeConfig::new(args.data_dir, net) })?;
    if push.enabled {
        println!("UnifiedPush wake sender on{}", if push.allow_local { " (local endpoints allowed)" } else { "" });
    }

    println!("mesh-node {} running as {}", env!("CARGO_PKG_VERSION"), node.peer_id);
    let addrs = node.addrs().await;
    println!("Add this node in clients with one of:");
    for a in &addrs {
        println!("  {a}");
    }
    // Not in the code below: clients would add it as a second node.
    if let Some(onion) = node.net.addresses().await.ok().and_then(|a| a.onion) {
        println!("Through Tor (mesh-cli --tor):");
        println!("  {onion}/p2p/{}", node.peer_id);
    }
    // Node QR payload (§7.1).
    let joined: Vec<String> = addrs.iter().map(ToString::to_string).collect();
    println!("MESHNODE1:{}", joined.join(","));

    tokio::signal::ctrl_c().await?;
    println!("shutting down");
    Ok(())
}
