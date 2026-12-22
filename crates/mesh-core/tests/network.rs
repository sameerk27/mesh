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
    mesh_node::start(NodeConfig { quotas: Quotas::default(), ..NodeConfig::new(dir, net) }).unwrap()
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

/// A phone that knows no node. A message it can't deliver waits 30 s.
async fn phone_without_a_node(dir: &FsPath, name: &str) -> Agent {
    std::fs::create_dir_all(dir).unwrap();
    let open = || Store::open(dir.join("mesh.db"), &KEY).unwrap();
    {
        let core = MeshCore::open(open(), Arc::new(Offline), Config::default()).unwrap();
        core.create_identity(name).unwrap();
        core.shutdown().await;
    }
    Agent::start(open(), AgentConfig { net: loopback_net(), ..AgentConfig::default() }).await.unwrap()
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

/// docs/TOR_PLAN.md T7: app to app, with no node anywhere. What waits for a
/// contact goes out when they connect to us, and a contact found on our own
/// network needs nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phones_without_any_node() {
    // CI has no Tor: the addresses only have to be in the codes.
    let onion = |c: char| format!("/onion3/{}:4001", c.to_string().repeat(56));
    let dir = tempfile::tempdir().unwrap();
    let alice = phone_without_a_node(&dir.path().join("alice"), "Alice").await;
    let bob = phone_without_a_node(&dir.path().join("bob"), "Bob").await;
    let carol = phone_without_a_node(&dir.path().join("carol"), "Carol").await;
    assert!(alice.core().my_contact_card_qr().is_err(), "no way to reach her: no code");
    for (agent, c) in [(&alice, 'a'), (&bob, 'b'), (&carol, 'c')] {
        assert!(agent.core().set_device_onion(Some(&onion(c))).unwrap());
    }
    let mut alice_rx = alice.core().subscribe();

    // Bob doesn't know where Alice is, until she connects to him.
    let (bob_id, alice_at_bob) = introduce(&alice, &bob).await;
    bob.core().send_text(alice_at_bob, "anyone home?", None).unwrap();
    assert!(!bob.wait_outbox_empty(Duration::from_secs(2)).await, "nowhere to send it");
    let addr_of = |a: &Agent| {
        let net = a.net().clone();
        async move { net.addresses().await.unwrap().listen.into_iter().next().expect("listening") }
    };
    alice.net().dial(bob.peer_id(), vec![addr_of(&bob).await]).await.unwrap();
    assert_eq!(timeout(Duration::from_secs(20), next_text(&mut alice_rx)).await.expect("before Bob's next retry"), "anyone home?");
    let mut bob_rx = bob.core().subscribe();
    assert_eq!(send_and_check(&alice, bob_id, "just back", &mut bob_rx).await, Path::Direct);

    // Carol finds Alice as mDNS would.
    carol.net().add_peer_address(alice.peer_id(), addr_of(&alice).await).await.unwrap();
    let (_, alice_at_carol) = introduce(&alice, &carol).await;
    assert_eq!(send_and_check(&carol, alice_at_carol, "same Wi-Fi", &mut alice_rx).await, Path::Direct);
    for a in [alice, bob, carol] {
        a.shutdown().await;
    }
}

/// docs/TOR_PLAN.md T6: our mail is on a node whose first address is dead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mail_is_fetched_at_a_nodes_second_address() {
    let dir = tempfile::tempdir().unwrap();
    let node = start_node(&dir.path().join("node"));
    let live = node.addrs().await.into_iter().next().expect("node is listening");
    let dead = format!("/ip4/127.0.0.1/tcp/9/p2p/{}", mesh_net::peer_of(&live).unwrap());
    let alice = phone_without_a_node(&dir.path().join("alice"), "Alice").await;
    alice.core().set_own_node(&[dead.as_str(), live.to_string().as_str()]).unwrap();
    alice.core().my_contact_card_qr().unwrap(); // makes our account there
    eventually("the account is registered", || async {
        alice.sync_mailboxes().await.unwrap();
        alice.core().mailbox_accounts().unwrap()[0].registered
    })
    .await;
    alice.shutdown().await;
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

/// The newest locator readable under `ls` for `ik`, as a reader would see it (§6.3).
async fn newest_locator(reader: &Agent, ls: &[u8; 32], ik: &[u8; 32]) -> Option<mesh_proto::Locator> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let epoch = mesh_crypto::locator_epoch(now);
    let mut best: Option<mesh_proto::Locator> = None;
    for e in [epoch, epoch.saturating_sub(1)] {
        let key = mesh_crypto::locator_record_key(ls, e);
        let Ok(values) = reader.net().get_record(key.to_vec()).await else { continue };
        for v in values {
            if let Ok(loc) = mesh_crypto::open_locator(ls, e, ik, &v)
                && best.as_ref().is_none_or(|b| loc.published_at > b.published_at)
            {
                best = Some(loc);
            }
        }
        if best.is_some() {
            break;
        }
    }
    best
}

/// §6.3 / R5: after Alice blocks Bob, what Bob can read under Alice's old
/// locator secret has no addresses, while Carol, who got Alice's new card,
/// still reaches her directly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_contact_can_no_longer_locate_us() {
    let dir = tempfile::tempdir().unwrap();
    let node = start_node(&dir.path().join("node"));
    let node_addr = node.addrs().await.into_iter().next().expect("node is listening");
    let mut dirs = Vec::new();
    for name in ["Alice", "Bob", "Carol"] {
        let d = dir.path().join(name);
        std::fs::create_dir_all(&d).unwrap();
        make_identity(&d, name, &node_addr).await;
        dirs.push(d);
    }
    let alice = start_agent(&dirs[0], false, false).await;
    let bob = start_agent(&dirs[1], false, false).await;
    let carol = start_agent(&dirs[2], false, false).await;
    for a in [&alice, &bob, &carol] {
        ready_for_contacts(a, false).await;
    }
    let (_, old_card) = mesh_crypto::decode_qr(&alice.core().my_contact_card_qr().unwrap()).unwrap();
    let old_ls: [u8; 32] = old_card.locator_secret.as_slice().try_into().unwrap();
    let alice_ik = alice.core().identity_key().unwrap();
    let (bob_at_alice, _) = introduce(&alice, &bob).await;
    let (_, alice_at_carol) = introduce(&alice, &carol).await;
    let before = newest_locator(&bob, &old_ls, &alice_ik).await.expect("Bob can find Alice before");
    assert!(!before.addrs.is_empty());

    alice.core().block_contact(bob_at_alice).unwrap();
    eventually("old locator records hidden", || async { alice.core().retired_locator_secrets().unwrap().is_empty() })
        .await;
    let after = newest_locator(&bob, &old_ls, &alice_ik).await.expect("the tombstone is readable");
    assert!(after.addrs.is_empty(), "Bob sees no address: {:?}", after.addrs);

    // Carol learns the new secret from Alice's card and still goes direct.
    assert!(alice.wait_outbox_empty(Duration::from_secs(60)).await, "Alice's new card went out");
    let (_, new_card) = mesh_crypto::decode_qr(&alice.core().my_contact_card_qr().unwrap()).unwrap();
    assert_ne!(new_card.locator_secret, old_card.locator_secret);
    let mut alice_rx = alice.core().subscribe();
    assert_eq!(send_and_check(&carol, alice_at_carol, "still here", &mut alice_rx).await, Path::Direct);

    for a in [alice, bob, carol] {
        a.shutdown().await;
    }
    drop(node);
}

/// §4.1 / R6: after Alice rotates her device key and restarts networking,
/// she has a new PeerId, Bob learns it from her card, and direct delivery
/// still works both ways.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_key_rotation_changes_our_peer_id_and_keeps_contacts() {
    let dir = tempfile::tempdir().unwrap();
    let node = start_node(&dir.path().join("node"));
    let node_addr = node.addrs().await.into_iter().next().expect("node is listening");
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
    let mut bob_rx = bob.core().subscribe();
    assert_eq!(send_and_check(&alice, bob_id, "before", &mut bob_rx).await, Path::Direct);
    let old_peer = alice.peer_id();

    alice.core().rotate_device_key().unwrap();
    alice.shutdown().await;
    let alice = start_agent(&a_dir, false, false).await;
    assert_ne!(alice.peer_id(), old_peer, "a new PeerId");
    ready_for_contacts(&alice, false).await;
    // Alice's new card reaches Bob (queued by the rotation).
    assert!(alice.wait_outbox_empty(Duration::from_secs(60)).await, "the new card went out");
    let mut alice_rx = alice.core().subscribe();
    assert_eq!(send_and_check(&bob, alice_id, "after", &mut alice_rx).await, Path::Direct);
    let mut bob_rx = bob.core().subscribe();
    assert_eq!(send_and_check(&alice, bob_id, "and back", &mut bob_rx).await, Path::Direct);

    alice.shutdown().await;
    bob.shutdown().await;
    drop(node);
}
