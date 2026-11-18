//! P3 done-criterion, on one machine: two clients exchange text through one
//! `mesh-node`, covering all three paths of §6.4 — direct, relay and mailbox.
//! The cross-network version is the manual demo in docs/BUILD_PLAN.md.

use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::Duration;

use mesh_core::{Agent, AgentConfig, Config, ContactId, Event, MeshCore, MessageBody, Offline, Path, Store};
use mesh_net::{Multiaddr, NetConfig};
use mesh_node::{NodeConfig, Quotas, RunningNode};
use tokio::sync::broadcast;
use tokio::time::timeout;

const KEY: [u8; 32] = [0x42; 32];

fn loopback_net() -> NetConfig {
    let mut n = NetConfig::client();
    n.listen = vec!["/ip4/127.0.0.1/udp/0/quic-v1".parse().unwrap(), "/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    n.mdns = false; // keep tests independent of each other
    n.autonat = false;
    n
}

fn start_node(dir: &FsPath) -> RunningNode {
    let mut net = NetConfig::node(0);
    net.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    mesh_node::start(NodeConfig { data_dir: dir.to_path_buf(), net, mailbox: true, quotas: Quotas::default(), push: Default::default() }).unwrap()
}

/// Create an identity that relies on `node`, offline.
async fn make_identity(dir: &FsPath, name: &str, node: &Multiaddr) {
    let store = Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let core = MeshCore::open(store, Arc::new(Offline), Config::default()).unwrap();
    core.create_identity(name).unwrap();
    core.add_node(&node.to_string()).unwrap();
    core.shutdown().await;
}

async fn start_agent(dir: &FsPath, force_relay: bool, force_mailbox: bool) -> Agent {
    let store = Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let cfg = AgentConfig {
        net: loopback_net(),
        force_relay,
        force_mailbox,
        publish_listen_addrs: true,
        mailbox_poll: Duration::from_millis(500),
        core: Config { retry_base: Duration::from_millis(300), retry_cap: Duration::from_secs(2), ..Config::default() },
        ..AgentConfig::default()
    };
    Agent::start(store, cfg).await.unwrap()
}

/// Retry `f` until it is true or ~20 s pass.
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

async fn ready_for_contacts(a: &Agent, relay: bool) {
    if relay {
        eventually("relay reservation", || async { !a.net().addresses().await.unwrap().relayed.is_empty() }).await;
    }
    eventually("locator published", || async { a.publish_locator().await.is_ok() }).await;
}

async fn card(a: &Agent) -> String {
    let qr = a.core().my_contact_card_qr().unwrap();
    a.sync_mailboxes().await.unwrap(); // the node must know the new inboxes
    qr
}

/// Introduce two agents to each other; returns (bob as seen by alice, alice as seen by bob).
async fn introduce(alice: &Agent, bob: &Agent) -> (ContactId, ContactId) {
    let alice_card = card(alice).await;
    let bob_card = card(bob).await;
    let bob_at_alice = alice.add_contact(&bob_card).await.unwrap();
    let alice_at_bob = bob.add_contact(&alice_card).await.unwrap();
    (bob_at_alice, alice_at_bob)
}

async fn next_text(rx: &mut broadcast::Receiver<Event>) -> String {
    timeout(Duration::from_secs(30), async {
        loop {
            if let Event::Message(m) = rx.recv().await.unwrap()
                && let MessageBody::Text(t) = m.body {
                    return t;
                }
        }
    })
    .await
    .expect("message did not arrive")
}

async fn send_and_check(from: &Agent, to: ContactId, text: &str, rx: &mut broadcast::Receiver<Event>) -> Path {
    from.core().send_text(to, text, None).unwrap();
    assert!(from.wait_outbox_empty(Duration::from_secs(60)).await, "outbox did not drain");
    let path = from.last_path(to).expect("a path was recorded");
    if path != Path::Mailbox {
        assert_eq!(next_text(rx).await, text);
    }
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_relay_and_mailbox_paths() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let dir = tempfile::tempdir().unwrap();
    let node = start_node(&dir.path().join("node"));
    let node_addr = node.addrs().await.into_iter().next().expect("node is listening");

    // ── Direct ────────────────────────────────────────────────────────────
    let (a_dir, b_dir) = (dir.path().join("alice"), dir.path().join("bob"));
    std::fs::create_dir_all(&a_dir).unwrap();
    std::fs::create_dir_all(&b_dir).unwrap();
    make_identity(&a_dir, "Alice", &node_addr).await;
    make_identity(&b_dir, "Bob", &node_addr).await;
    let alice = start_agent(&a_dir, false, false).await;
    let bob = start_agent(&b_dir, false, false).await;
    ready_for_contacts(&alice, false).await;
    ready_for_contacts(&bob, false).await;
    let (bob_id, alice_id) = introduce(&alice, &bob).await;
    let mut alice_rx = alice.core().subscribe();
    let mut bob_rx = bob.core().subscribe();

    assert_eq!(send_and_check(&bob, alice_id, "hello direct", &mut alice_rx).await, Path::Direct);
    assert_eq!(send_and_check(&alice, bob_id, "and back", &mut bob_rx).await, Path::Direct);

    // ── Mailbox: Alice goes offline, Bob deposits, Alice comes back ───────
    alice.shutdown().await;
    let path = send_and_check(&bob, alice_id, "while you were away", &mut alice_rx).await;
    assert_eq!(path, Path::Mailbox);
    let alice = start_agent(&a_dir, false, false).await;
    let mut alice_rx = alice.core().subscribe();
    alice.sync_mailboxes().await.unwrap();
    let msgs = alice.core().messages(bob_id).unwrap();
    assert!(
        msgs.iter().any(|m| m.body == MessageBody::Text("while you were away".into())),
        "mailbox message stored after sync"
    );
    // --force-mailbox works even when the peer is online.
    alice.shutdown().await;
    bob.shutdown().await;
    let bob = start_agent(&b_dir, false, true).await;
    let alice = start_agent(&a_dir, false, false).await;
    let mut alice_rx2 = alice.core().subscribe();
    assert_eq!(send_and_check(&bob, alice_id, "forced via mailbox", &mut alice_rx).await, Path::Mailbox);
    alice.sync_mailboxes().await.unwrap();
    assert_eq!(next_text(&mut alice_rx2).await, "forced via mailbox");
    alice.shutdown().await;
    bob.shutdown().await;

    // ── Relay: both sides refuse direct paths ─────────────────────────────
    let (c_dir, d_dir) = (dir.path().join("carol"), dir.path().join("dave"));
    std::fs::create_dir_all(&c_dir).unwrap();
    std::fs::create_dir_all(&d_dir).unwrap();
    make_identity(&c_dir, "Carol", &node_addr).await;
    make_identity(&d_dir, "Dave", &node_addr).await;
    let carol = start_agent(&c_dir, true, false).await;
    let dave = start_agent(&d_dir, true, false).await;
    ready_for_contacts(&carol, true).await;
    ready_for_contacts(&dave, true).await;
    let (dave_id, carol_id) = introduce(&carol, &dave).await;
    let mut carol_rx = carol.core().subscribe();
    let mut dave_rx = dave.core().subscribe();
    assert_eq!(send_and_check(&dave, carol_id, "hello via relay", &mut carol_rx).await, Path::Relay);
    assert_eq!(send_and_check(&carol, dave_id, "relay reply", &mut dave_rx).await, Path::Relay);
    carol.shutdown().await;
    dave.shutdown().await;
    drop(node);
}
