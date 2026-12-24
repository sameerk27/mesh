//! Two apps write to each other over the real Tor network, with no node
//! anywhere (docs/P13_PLAN.md, P13-a). It stands in for two phones as far as
//! a computer can: the same core, but not Android's sleep, battery or mobile
//! networks. It needs the internet and takes minutes, so it only runs by
//! hand, or in the `tor-network` workflow:
//!
//! ```bash
//! cargo test -p mesh-core --features tor --test tor_delivery -- --ignored --nocapture
//! ```

#![cfg(feature = "tor")]

use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesh_core::{Agent, AgentConfig, Config, Event, MeshCore, MessageBody, Offline, Path, Store};
use mesh_net::{NetConfig, ONION_NAME, TorConfig, TorState};
use tokio::sync::broadcast::Receiver;
use tokio::time::{sleep, timeout};

const KEY: [u8; 32] = [0x42; 32];
/// For one step. Most take a minute or two; a bad circuit, far more.
const PATIENCE: Duration = Duration::from_secs(10 * 60);

fn store(dir: &FsPath) -> Store {
    Store::open(dir.join("mesh.db"), &KEY).unwrap()
}

async fn new_phone(dir: &FsPath, name: &str) -> Agent {
    std::fs::create_dir_all(dir).unwrap();
    let core = MeshCore::open(store(dir), Arc::new(Offline), Config::default()).unwrap();
    core.create_identity(name).unwrap();
    core.shutdown().await;
    start(dir).await
}

/// The app's settings (mesh-ffi, `open_session`), without any address but
/// the onion one: nothing else can carry a message here.
async fn start(dir: &FsPath) -> Agent {
    let mut net = NetConfig::client();
    net.listen = Vec::new();
    net.mdns = false;
    net.autonat = false;
    net.idle_timeout = Duration::from_secs(5 * 60);
    net.tor = Some(TorConfig {
        dir: dir.join("tor"),
        onion_port: Some(4001),
        onion_name: ONION_NAME.into(),
        on_demand: false,
    });
    Agent::start(store(dir), AgentConfig { net, ..AgentConfig::default() }).await.unwrap()
}

async fn reachable(who: &str, phone: &Agent) {
    let started = Instant::now();
    timeout(PATIENCE, async {
        while phone.net().addresses().await.unwrap().tor.expect("a Tor status").state != TorState::Reachable {
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{who} never became reachable"));
    println!("RESULT {who} reachable through Tor after {} s", started.elapsed().as_secs());
}

async fn arrives(what: &str, text: &str, rx: &mut Receiver<Event>) {
    let started = Instant::now();
    timeout(PATIENCE, async {
        loop {
            if let Event::Message(m) = rx.recv().await.unwrap()
                && let MessageBody::Text(t) = &m.body
                && t == text
            {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}: did not arrive"));
    println!("RESULT {what}: {:.1} s", started.elapsed().as_secs_f32());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the real Tor network"]
async fn two_phones_and_no_node() {
    let dir = tempfile::tempdir().unwrap();
    let home = |name: &str| dir.path().join(name);
    let (alice, bob, carol) = tokio::join!(
        new_phone(&home("alice"), "Alice"),
        new_phone(&home("bob"), "Bob"),
        new_phone(&home("carol"), "Carol"),
    );
    tokio::join!(reachable("Alice", &alice), reachable("Bob", &bob), reachable("Carol", &carol));

    let code = |a: &Agent| a.core().my_contact_card_qr().expect("a code without any node");
    let (alice_code, bob_code) = (code(&alice), code(&bob));
    let bob_at_alice = alice.add_contact(&bob_code).await.unwrap();
    let alice_at_bob = bob.add_contact(&alice_code).await.unwrap();
    let mut alice_rx = alice.core().subscribe();
    let mut bob_rx = bob.core().subscribe();

    alice.core().send_text(bob_at_alice, "hello Bob", None).unwrap();
    arrives("first message", "hello Bob", &mut bob_rx).await;
    bob.core().send_text(alice_at_bob, "hello Alice", None).unwrap();
    arrives("first answer", "hello Alice", &mut alice_rx).await;
    for i in 1..=5 {
        let text = format!("message {i}");
        alice.core().send_text(bob_at_alice, &text, None).unwrap();
        arrives(&format!("later message {i}"), &text, &mut bob_rx).await;
    }
    assert!(alice.wait_outbox_empty(Duration::from_secs(60)).await);
    assert_eq!(alice.last_path(bob_at_alice), Some(Path::Tor));

    // Carol has a photo of Alice's code. Alice never added her.
    let alice_at_carol = carol.add_contact(&alice_code).await.unwrap();
    carol.core().send_text(alice_at_carol, "let me in", None).unwrap();
    assert!(!carol.wait_outbox_empty(Duration::from_secs(150)).await, "a stranger's message was taken");
    while let Ok(ev) = alice_rx.try_recv() {
        assert!(!matches!(ev, Event::Message(_) | Event::ContactRequest { .. }), "a stranger got through");
    }
    println!("RESULT a stranger with Alice's code: refused");

    // Bob closes his app. What Alice writes waits, and arrives by itself.
    bob.shutdown().await;
    alice.core().send_text(bob_at_alice, "while you were away", None).unwrap();
    assert!(!alice.wait_outbox_empty(Duration::from_secs(60)).await, "Bob is gone");
    let bob = start(&home("bob")).await;
    let mut bob_rx = bob.core().subscribe();
    arrives("waiting message, after Bob opens his app", "while you were away", &mut bob_rx).await;

    let used = alice.net().addresses().await.unwrap().tor.unwrap().bytes;
    println!("RESULT Alice's Tor traffic for all this: {:.1} MB", used as f64 / 1e6);
    for a in [alice, bob, carol] {
        a.shutdown().await;
    }
}
