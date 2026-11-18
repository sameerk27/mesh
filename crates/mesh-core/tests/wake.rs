//! P6 done-criterion, on one machine (§7.5): with Bob's client shut down
//! ("swiped away"), a message Alice sends makes the node POST an empty body
//! to Bob's UnifiedPush endpoint, and a wake-up then fetches the message.
//! A tiny HTTP listener stands in for the ntfy server.

use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::Duration;

use mesh_core::{Agent, AgentConfig, Config, MeshCore, MessageBody, Offline, Store};
use mesh_net::{Multiaddr, NetConfig};
use mesh_node::{NodeConfig, PushPolicy, Quotas, RunningNode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};

const KEY: [u8; 32] = [0x42; 32];
const PUSH_INTERVAL: Duration = Duration::from_secs(1);

fn loopback_net() -> NetConfig {
    let mut n = NetConfig::client();
    n.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    n.mdns = false;
    n.autonat = false;
    n
}

fn start_node(dir: &FsPath) -> RunningNode {
    let mut net = NetConfig::node(0);
    net.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    // The real limit is one push a minute (§7.5); the session setup above
    // would hold the test's push back that long.
    let push = PushPolicy { enabled: true, allow_local: true, min_interval: PUSH_INTERVAL };
    mesh_node::start(NodeConfig { data_dir: dir.to_path_buf(), net, mailbox: true, quotas: Quotas::default(), push })
        .unwrap()
}

async fn make_identity(dir: &FsPath, name: &str, node: &Multiaddr) {
    std::fs::create_dir_all(dir).unwrap();
    let store = Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let core = MeshCore::open(store, Arc::new(Offline), Config::default()).unwrap();
    core.create_identity(name).unwrap();
    core.add_node(&node.to_string()).unwrap();
    core.shutdown().await;
}

async fn start_agent(dir: &FsPath) -> Agent {
    let store = Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let cfg = AgentConfig {
        net: loopback_net(),
        force_mailbox: true,
        // Long poll: only an explicit sync or wake fetches, as on a sleeping phone.
        mailbox_poll: Duration::from_secs(3600),
        core: Config { retry_base: Duration::from_millis(300), retry_cap: Duration::from_secs(2), ..Config::default() },
        ..AgentConfig::default()
    };
    Agent::start(store, cfg).await.unwrap()
}

/// A one-request-per-connection HTTP server; sends `(request head, body length)`.
async fn push_server() -> (String, mpsc::UnboundedReceiver<(String, usize)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/upBob123?up=1", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n) = sock.read(&mut chunk).await else { return };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                let head = String::from_utf8_lossy(&buf[..end]).to_string();
                let body = buf.len() - end - 4;
                let _ = sock.write_all(b"HTTP/1.1 201 Created\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
                let _ = tx.send((head, body));
            });
        }
    });
    (url, rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deposit_pushes_the_sleeping_phone_and_wake_fetches() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    let dir = tempfile::tempdir().unwrap();
    let node = start_node(&dir.path().join("node"));
    let node_addr = node.addrs().await.into_iter().next().expect("node is listening");
    let (a_dir, b_dir) = (dir.path().join("alice"), dir.path().join("bob"));
    make_identity(&a_dir, "Alice", &node_addr).await;
    make_identity(&b_dir, "Bob", &node_addr).await;
    let alice = start_agent(&a_dir).await;
    let bob = start_agent(&b_dir).await;

    // Bob's distributor gave him an endpoint; his mailbox learns it on sync.
    let (endpoint, mut pushes) = push_server().await;
    bob.set_push_endpoint(Some(&endpoint)).unwrap();
    let alice_card = alice.core().my_contact_card_qr().unwrap();
    let bob_card = bob.core().my_contact_card_qr().unwrap();
    alice.sync_mailboxes().await.unwrap();
    bob.sync_mailboxes().await.unwrap();
    assert_eq!(bob.core().push_endpoint().unwrap().as_deref(), Some(endpoint.as_str()));
    assert!(bob.core().mailbox_accounts().unwrap().iter().all(|a| a.registered && a.push), "node confirmed push");
    let bob_at_alice = alice.add_contact(&bob_card).await.unwrap();
    bob.add_contact(&alice_card).await.unwrap();
    // Setting the same endpoint again changes nothing.
    bob.set_push_endpoint(Some(&endpoint)).unwrap();
    assert!(bob.core().mailbox_accounts().unwrap()[0].registered);

    // Bob's app is swiped away.
    bob.shutdown().await;
    tokio::time::sleep(PUSH_INTERVAL * 2).await;
    while pushes.try_recv().is_ok() {}

    let sent = Instant::now();
    alice.core().send_text(bob_at_alice, "wake up", None).unwrap();
    assert!(alice.wait_outbox_empty(Duration::from_secs(30)).await, "deposited");
    let (head, body) = timeout(Duration::from_secs(60), pushes.recv()).await.expect("push within 60 s").unwrap();
    let latency = sent.elapsed();
    assert!(head.starts_with("POST /upBob123?up=1 HTTP/1.1"), "{head}");
    assert_eq!(body, 0, "the push carries nothing");
    assert!(latency < Duration::from_secs(10), "pushed after {latency:?}");

    // The push wakes the app: connect, drain the mailbox, sleep.
    let bob = start_agent(&b_dir).await;
    // The startup sync may get there first; either way it is stored once wake returns.
    bob.wake(Duration::from_secs(5)).await.unwrap();
    let alice_at_bob = bob.core().contacts().unwrap()[0].id;
    let texts: Vec<MessageBody> = bob.core().messages(alice_at_bob).unwrap().into_iter().map(|m| m.body).collect();
    assert!(texts.contains(&MessageBody::Text("wake up".into())), "{texts:?}");

    // Turning push off tells the node again.
    bob.set_push_endpoint(None).unwrap();
    bob.sync_mailboxes().await.unwrap();
    let a = &bob.core().mailbox_accounts().unwrap()[0];
    assert_eq!((a.registered, a.push), (true, false));
    assert!(bob.set_push_endpoint(Some("ftp://nope")).is_err());

    alice.shutdown().await;
    bob.shutdown().await;
    drop(node);
}
