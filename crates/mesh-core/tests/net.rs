//! P3 done-criterion on one machine: two clients exchange text through one
//! community node on every path of §6.4 — direct, relay and mailbox.
//! (The real criterion uses two laptops on different networks and a VPS;
//! see docs/P3_DEMO.md.)

use std::time::Duration;

use mesh_core::net::{Client, ClientOptions, PathOptions};
use mesh_core::{ContactId, DeliveryStatus, Event, MessageBody, Store, create_identity};
use mesh_net::{Multiaddr, NetConfig, PeerId};
use mesh_node::{NodeConfig, Quotas, RunningNode};
use tokio::sync::broadcast;

const WAIT: Duration = Duration::from_secs(30);

fn loopback(cfg: &mut NetConfig, port: u16) {
    cfg.listen = vec![format!("/ip4/127.0.0.1/udp/{port}/quic-v1").parse().unwrap()];
}

async fn node(dir: &tempfile::TempDir) -> (RunningNode, Multiaddr) {
    logs();
    let mut net = NetConfig::node(0);
    loopback(&mut net, 0);
    let n = mesh_node::start(NodeConfig {
        data_dir: dir.path().to_owned(),
        net,
        mailbox: true,
        quotas: Quotas::default(),
    })
    .unwrap();
    let addr = n.addrs().await.into_iter().next().expect("node listens");
    (n, addr)
}

fn logs() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
}

fn client(name: &str, node: &Multiaddr, paths: PathOptions) -> Client {
    let store = Store::open_in_memory(&[7; 32]).unwrap();
    create_identity(&store, name).unwrap();
    store.db().add_node(&node.to_string(), 0).unwrap();
    let mut net = NetConfig::client();
    loopback(&mut net, 0);
    net.mdns = false;
    net.autonat = false;
    let opts = ClientOptions { net, paths, mailbox_poll: None, ..ClientOptions::default() };
    Client::start(store, opts).unwrap()
}

/// Exchange cards, add each other, and push the new inboxes to the node.
async fn befriend(a: &Client, b: &Client) -> (ContactId, ContactId) {
    let card_a = a.core().my_contact_card_qr().unwrap();
    let card_b = b.core().my_contact_card_qr().unwrap();
    a.sync_mailboxes().await.unwrap();
    b.sync_mailboxes().await.unwrap();
    let b_at_a = a.core().add_contact(&card_b).unwrap();
    let a_at_b = b.core().add_contact(&card_a).unwrap();
    (b_at_a, a_at_b)
}

/// Make `c` reachable: relay reservation plus a published locator.
async fn reachable(c: &Client) {
    assert!(!c.wait_for_reservations(WAIT).await.is_empty(), "no relay reservation");
    let published = c.publish_locator().await.unwrap();
    assert!(published.iter().any(|a| a.contains("p2p-circuit")), "{published:?}");
}

async fn wait_for<T>(rx: &mut broadcast::Receiver<Event>, mut f: impl FnMut(&Event) -> Option<T>) -> T {
    tokio::time::timeout(WAIT, async {
        loop {
            let ev = rx.recv().await.expect("event channel open");
            if let Some(v) = f(&ev) {
                return v;
            }
        }
    })
    .await
    .expect("timed out waiting for event")
}

fn text_of(ev: &Event) -> Option<String> {
    match ev {
        Event::Message(m) => match &m.body {
            MessageBody::Text(t) => Some(t.clone()),
            MessageBody::Media(_) => None,
        },
        _ => None,
    }
}

async fn status_reaches(rx: &mut broadcast::Receiver<Event>, want: DeliveryStatus) {
    wait_for(rx, |e| matches!(e, Event::Status { status, .. } if *status == want).then_some(())).await;
}

async fn connections(from: &Client, to: PeerId) -> Vec<bool> {
    from.net().connections(to).await.unwrap().into_iter().map(|c| c.relayed).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_path_with_delivery_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let (_node, addr) = node(&dir).await;
    let alice = client("alice", &addr, PathOptions::default());
    let bob = client("bob", &addr, PathOptions::default());
    let (bob_id, _) = befriend(&alice, &bob).await;
    reachable(&bob).await;

    let mut a_ev = alice.core().subscribe();
    let mut b_ev = bob.core().subscribe();
    alice.core().send_text(bob_id, "hello direct", None).unwrap();
    assert_eq!(wait_for(&mut b_ev, text_of).await, "hello direct");
    status_reaches(&mut a_ev, DeliveryStatus::Sent).await;
    let conns = connections(&alice, bob.peer_id()).await;
    assert!(conns.contains(&false), "expected a direct connection, got relayed={conns:?}");
    // "Delivered" comes from Bob's receipt, never from the transport ACK (§6.4).
    status_reaches(&mut a_ev, DeliveryStatus::Delivered).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_path() {
    let dir = tempfile::tempdir().unwrap();
    let (_node, addr) = node(&dir).await;
    let relay_only = PathOptions { force_relay: true, ..PathOptions::default() };
    let alice = client("alice", &addr, relay_only.clone());
    let bob = client("bob", &addr, relay_only);
    let (bob_id, _) = befriend(&alice, &bob).await;
    reachable(&bob).await;

    let mut a_ev = alice.core().subscribe();
    let mut b_ev = bob.core().subscribe();
    alice.core().send_text(bob_id, "hello relay", None).unwrap();
    assert_eq!(wait_for(&mut b_ev, text_of).await, "hello relay");
    status_reaches(&mut a_ev, DeliveryStatus::Sent).await;
    let conns = connections(&alice, bob.peer_id()).await;
    assert!(!conns.is_empty() && conns.iter().all(|r| *r), "expected only relayed connections, got {conns:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mailbox_path_while_recipient_is_offline() {
    let dir = tempfile::tempdir().unwrap();
    let (_node, addr) = node(&dir).await;
    let mailbox_only = PathOptions { force_mailbox: true, ..PathOptions::default() };
    let alice = client("alice", &addr, mailbox_only);
    let bob = client("bob", &addr, PathOptions::default());
    let (bob_id, alice_id) = befriend(&alice, &bob).await;

    let mut a_ev = alice.core().subscribe();
    alice.core().send_text(bob_id, "hello mailbox", None).unwrap();
    status_reaches(&mut a_ev, DeliveryStatus::Mailbox).await;
    assert_eq!(connections(&alice, bob.peer_id()).await, Vec::<bool>::new(), "never touched Bob");

    // Bob comes online later and polls.
    let mut b_ev = bob.core().subscribe();
    let n = bob.sync_mailboxes().await.unwrap();
    assert!(n >= 2, "intro + text, got {n}");
    assert_eq!(wait_for(&mut b_ev, text_of).await, "hello mailbox");
    let msgs = bob.core().messages(alice_id).unwrap();
    assert_eq!(msgs.len(), 1);
    // Fetched envelopes are deleted from the node.
    assert_eq!(bob.sync_mailboxes().await.unwrap(), 0);
}
