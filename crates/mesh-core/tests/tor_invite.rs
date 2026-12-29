//! One code is enough, over the real Tor network (PROTOCOL.md §6.7): two
//! whole apps without a node, a Wi-Fi in common or anything else between
//! them. It needs the internet and takes minutes, so it only runs by hand:
//!
//! ```bash
//! cargo test -p mesh-core -p mesh-net --features mesh-net/tor --test tor_invite -- --ignored --nocapture
//! ```

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesh_core::{
    Agent, AgentConfig, Config, ContactId, ContactState, DeliveryStatus, InviteState, MeshCore, MessageBody, Offline, Store,
};
use mesh_net::{NetConfig, ONION_NAME, TorConfig, TorState};
use tokio::time::sleep;

const KEY: [u8; 32] = [0x42; 32];
/// For one step. Most take a minute or two; a bad circuit, far more.
const PATIENCE: Duration = Duration::from_secs(10 * 60);

/// An app as on a phone, but with nothing except Tor. Its files are in `dir`.
async fn phone(dir: &Path, name: &str) -> Agent {
    let dir = dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let open = || Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let core = MeshCore::open(open(), Arc::new(Offline), Config::default()).unwrap();
    core.create_identity(name).unwrap();
    core.shutdown().await;
    let mut net = NetConfig::client();
    net.listen = Vec::new();
    net.mdns = false;
    net.autonat = false;
    net.idle_timeout = Duration::from_secs(5 * 60);
    net.tor =
        Some(TorConfig { dir: dir.join("tor"), onion_port: Some(4001), onion_name: ONION_NAME.into(), on_demand: false });
    Agent::start(open(), AgentConfig { net, ..AgentConfig::default() }).await.unwrap()
}

async fn until(what: &str, mut f: impl AsyncFnMut() -> bool) {
    let started = Instant::now();
    while !f().await {
        assert!(started.elapsed() < PATIENCE, "timed out: {what}");
        sleep(Duration::from_millis(200)).await;
    }
    println!("{what}: {:.1} s", started.elapsed().as_secs_f32());
}

async fn reachable(a: &Agent) -> bool {
    a.net().addresses().await.unwrap().tor.is_some_and(|t| t.state == TorState::Reachable)
}

/// The texts we got from them.
fn texts(a: &Agent, from: ContactId) -> Vec<String> {
    let texts = a.core().messages(from).unwrap().into_iter().filter(|m| !m.outgoing).filter_map(|m| match m.body {
        MessageBody::Text(t) => Some(t),
        _ => None,
    });
    texts.collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the real Tor network"]
async fn one_code_is_enough_over_tor() {
    let dir = tempfile::tempdir().unwrap();
    let (alice, bob) = tokio::join!(phone(dir.path(), "Alice"), phone(dir.path(), "Bob"));
    until("both can be reached", async || reachable(&alice).await && reachable(&bob).await).await;

    let code = alice.core().my_contact_card_qr().unwrap();
    let alice_id = bob.add_contact(&code).await.unwrap();
    let hi = bob.core().send_text(alice_id, "hi, it's Bob", None).unwrap();
    until("Alice has his request", async || {
        alice.core().contacts().unwrap().iter().any(|c| c.state == ContactState::Request)
    })
    .await;
    until("and his app says so", async || {
        bob.core().contact(alice_id).unwrap().invite == Some(InviteState::Delivered)
    })
    .await;
    // Nothing else of his gets to her before she accepts.
    sleep(Duration::from_secs(20)).await;
    let bob_id = alice.core().contacts().unwrap()[0].id;
    assert!(texts(&alice, bob_id).is_empty());
    assert_eq!(bob.core().message(&hi).unwrap().unwrap().status, DeliveryStatus::Queued);

    alice.core().accept_contact(bob_id).unwrap();
    until("once she accepts, his message comes", async || texts(&alice, bob_id) == ["hi, it's Bob"]).await;
    alice.core().send_text(bob_id, "hello Bob", None).unwrap();
    until("he has her answer", async || texts(&bob, alice_id) == ["hello Bob"]).await;
    assert_eq!(bob.core().contact(alice_id).unwrap().invite, None, "he knows that she accepted");
    until("and both know that all has come", async || {
        bob.core().message(&hi).unwrap().unwrap().status == DeliveryStatus::Delivered
            && [&alice, &bob].iter().all(|a| a.core().outbox_len().unwrap() == 0)
    })
    .await;
    alice.shutdown().await;
    bob.shutdown().await;
}
