//! P8 on one machine: a dedicated phone node in `friends` scope is the only
//! node. Alice pairs it, Bob finds it in Alice's card, and it holds mail for
//! both once Alice's allowlist reaches it. A stranger who also has Alice's
//! card can't register there. See docs/BUILD_PLAN.md P8 for the phone demo.

use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::Duration;

use mesh_core::{Agent, AgentConfig, Config, MeshCore, MessageBody, NodeKind, Offline, Path, Store};
use mesh_crypto::encode_node_pairing;
use mesh_net::NetConfig;
use mesh_node::{NodeConfig, PhoneMode, RunningNode};
use mesh_proto::{NodeScope, availability};

const KEY: [u8; 32] = [0x42; 32];

fn loopback_net() -> NetConfig {
    let mut n = NetConfig::client();
    n.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    n.mdns = false;
    n.autonat = false;
    n
}

fn start_phone_node(dir: &FsPath) -> RunningNode {
    let mut cfg = NodeConfig::phone(dir, PhoneMode::Dedicated { storage_bytes: 64 << 20 }, Vec::new());
    cfg.net.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    cfg.net.upnp = false;
    cfg.net.autonat = false;
    mesh_node::start(cfg).unwrap()
}

async fn start_agent(dir: &FsPath, name: &str, force_mailbox: bool) -> Agent {
    std::fs::create_dir_all(dir).unwrap();
    let store = Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let core = MeshCore::open(store, Arc::new(Offline), Config::default()).unwrap();
    if core.identity_key().is_none() {
        core.create_identity(name).unwrap();
    }
    core.shutdown().await;
    let store = Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let cfg = AgentConfig {
        net: loopback_net(),
        force_mailbox,
        mailbox_poll: Duration::from_millis(500),
        core: Config { retry_base: Duration::from_millis(300), retry_cap: Duration::from_secs(2), ..Config::default() },
        ..AgentConfig::default()
    };
    Agent::start(store, cfg).await.unwrap()
}

async fn eventually<F, Fut>(what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_phone_node_serves_friends_only() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let dir = tempfile::tempdir().unwrap();
    let node = start_phone_node(&dir.path().join("node"));
    let code = encode_node_pairing(&node.pairing().await.unwrap().expect("unpaired node shows a QR"));

    // Alice pairs the spare phone; it becomes her always-on mailbox.
    let alice = start_agent(&dir.path().join("alice"), "Alice", true).await;
    let node_id = alice.pair_node(&code).await.unwrap();
    assert!(node.pairing().await.unwrap().is_none(), "pair secret used up");
    assert!(alice.pair_node(&code).await.is_err(), "the code works once");
    let row = alice.core().nodes().unwrap().into_iter().find(|n| n.id == node_id).unwrap();
    assert_eq!((row.kind, row.availability), (NodeKind::Paired, availability::ALWAYS_ON));
    let alice_card = alice.core().my_contact_card_qr().unwrap();
    alice.sync_mailboxes().await.unwrap();
    let stats = alice.node_stats(node_id).await.unwrap();
    assert_eq!((stats.scope(), stats.admins, stats.accounts), (NodeScope::Friends, 1, 1));

    // Bob has no node at all, so adding Alice uses the one her card offers
    // (D23): without it he couldn't even send his card. It shows as in use.
    let bob = start_agent(&dir.path().join("bob"), "Bob", false).await;
    let alice_at_bob = bob.add_contact(&alice_card).await.unwrap();
    let offered = bob.core().offered_nodes(alice_at_bob).unwrap();
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].availability, availability::ALWAYS_ON);
    assert!(offered[0].node_id.is_some(), "taken: Bob had no node");
    let bob_nodes = bob.core().nodes().unwrap();
    assert_eq!(bob_nodes.len(), 1);
    assert_eq!(bob_nodes[0].kind, NodeKind::Contact);
    let bob_card = bob.core().my_contact_card_qr().unwrap();

    // Carol has Alice's card too (and so her node), but Alice never adds her.
    let carol = start_agent(&dir.path().join("carol"), "Carol", false).await;
    carol.add_contact(&alice_card).await.unwrap();
    carol.sync_mailboxes().await.unwrap();

    // Alice adds Bob: her allowlist goes to the node, then Bob can register.
    let bob_at_alice = alice.add_contact(&bob_card).await.unwrap();
    eventually("Bob registered on the phone node", || async {
        bob.sync_mailboxes().await.unwrap();
        alice.node_stats(node_id).await.map(|s| s.accounts == 2).unwrap_or(false)
    })
    .await;
    carol.sync_mailboxes().await.unwrap();
    assert_eq!(alice.node_stats(node_id).await.unwrap().accounts, 2, "the stranger was refused");

    // Mail through the phone node, both ways.
    alice.core().send_text(bob_at_alice, "held on the spare phone", None).unwrap();
    assert!(alice.wait_outbox_empty(Duration::from_secs(30)).await);
    assert_eq!(alice.last_path(bob_at_alice), Some(Path::Mailbox));
    eventually("Bob fetched it", || async {
        bob.sync_mailboxes().await.unwrap();
        bob.core().messages(alice_at_bob).unwrap().iter().any(|m| m.body == MessageBody::Text("held on the spare phone".into()))
    })
    .await;

    // Unpairing hands the node a fresh QR.
    alice.unpair_node(node_id).await.unwrap();
    assert!(node.pairing().await.unwrap().is_some());
    for a in [alice, bob, carol] {
        a.shutdown().await;
    }
    node.stop().await;
}
