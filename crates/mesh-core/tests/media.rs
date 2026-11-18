//! P5 done-criteria on one machine (BUILD_PLAN.md): media goes directly from
//! the sender's device, through the recipient's mailbox chunk store when the
//! sender is gone, and a transfer interrupted half-way resumes without
//! starting over. The size tested here is a few MB to keep the debug build
//! quick; docs/P5_DEMO.md runs the 50 MB / 20 MB versions with the CLI.

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mesh_core::{
    Agent, AgentConfig, Config, ContactId, Event, MediaMeta, MeshCore, MessageId, Offline, Store, TransferState,
};
use mesh_net::{Multiaddr, NetConfig};
use mesh_node::{NodeConfig, Quotas, RunningNode};
use tokio::sync::broadcast;
use tokio::time::timeout;

const KEY: [u8; 32] = [0x43; 32];

fn loopback_net() -> NetConfig {
    let mut n = NetConfig::client();
    n.listen = vec!["/ip4/127.0.0.1/udp/0/quic-v1".parse().unwrap(), "/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    n.mdns = false;
    n.autonat = false;
    n
}

fn start_node(dir: &FsPath) -> RunningNode {
    let mut net = NetConfig::node(0);
    net.listen = vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()];
    mesh_node::start(NodeConfig { data_dir: dir.to_path_buf(), net, mailbox: true, quotas: Quotas::default(), push: Default::default() }).unwrap()
}

async fn make_identity(dir: &FsPath, name: &str, node: &Multiaddr) {
    std::fs::create_dir_all(dir).unwrap();
    let store = Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let core = MeshCore::open(store, Arc::new(Offline), Config::default()).unwrap();
    core.create_identity(name).unwrap();
    core.add_node(&node.to_string()).unwrap();
    core.shutdown().await;
}

async fn start_agent(dir: &FsPath, force_mailbox: bool) -> Agent {
    let store = Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let cfg = AgentConfig {
        net: loopback_net(),
        force_mailbox,
        publish_listen_addrs: true,
        mailbox_poll: Duration::from_millis(500),
        core: Config {
            retry_base: Duration::from_millis(300),
            retry_cap: Duration::from_secs(2),
            auto_download: true,
            ..Config::default()
        },
        ..AgentConfig::default()
    };
    Agent::start(store, cfg).await.unwrap()
}

/// Read a core's view of a message with no networking (between agent runs).
async fn offline_status(dir: &FsPath, id: &MessageId) -> mesh_core::MediaStatus {
    let store = Store::open(dir.join("mesh.db"), &KEY).unwrap();
    let core = MeshCore::open(store, Arc::new(Offline), Config::default()).unwrap();
    let st = core.media_status(id).unwrap();
    core.shutdown().await;
    st
}

async fn eventually<F, Fut>(what: &str, secs: u64, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !f().await {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn introduce(a: &Agent, b: &Agent) -> (ContactId, ContactId) {
    for x in [a, b] {
        eventually("locator published", 20, || async { x.publish_locator().await.is_ok() }).await;
    }
    let card_a = a.core().my_contact_card_qr().unwrap();
    a.sync_mailboxes().await.unwrap();
    let card_b = b.core().my_contact_card_qr().unwrap();
    b.sync_mailboxes().await.unwrap();
    let b_at_a = a.add_contact(&card_b).await.unwrap();
    let a_at_b = b.add_contact(&card_a).await.unwrap();
    assert!(a.wait_outbox_empty(Duration::from_secs(30)).await && b.wait_outbox_empty(Duration::from_secs(30)).await);
    (b_at_a, a_at_b)
}

fn test_file(dir: &FsPath, name: &str, len: usize, seed: u32) -> (PathBuf, Vec<u8>) {
    let data: Vec<u8> = (0..len as u32).map(|i| (i.wrapping_mul(2_654_435_761).wrapping_add(seed) >> 13) as u8).collect();
    let path = dir.join(name);
    std::fs::write(&path, &data).unwrap();
    (path, data)
}

async fn wait_downloaded(a: &Agent, id: &MessageId, secs: u64) {
    eventually("download complete", secs, || async {
        a.core().message(id).unwrap().and_then(|m| m.media).is_some_and(|s| s.download == TransferState::Done)
    })
    .await;
}

fn assert_file(a: &Agent, id: &MessageId, dir: &FsPath, expected: &[u8]) {
    let out = dir.join(format!("out-{}", id[0]));
    a.core().export_media(id, &out).unwrap();
    assert!(std::fs::read(&out).unwrap() == expected, "exported file differs");
}

async fn next_transfer(rx: &mut broadcast::Receiver<Event>, id: &MessageId) -> (u64, u64) {
    timeout(Duration::from_secs(60), async {
        loop {
            if let Ok(Event::Transfer { id: got, done, total, .. }) = rx.recv().await
                && got == *id
            {
                return (done, total);
            }
        }
    })
    .await
    .expect("no transfer progress")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_direct_mailbox_and_resume() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let dir = tempfile::tempdir().unwrap();
    let node = start_node(&dir.path().join("node"));
    let node_addr = node.addrs().await.into_iter().next().expect("node is listening");
    let (a_dir, b_dir) = (dir.path().join("alice"), dir.path().join("bob"));
    make_identity(&a_dir, "Alice", &node_addr).await;
    make_identity(&b_dir, "Bob", &node_addr).await;

    // ── Direct: Bob pulls the chunks from Alice's phone ──────────────────
    let alice = start_agent(&a_dir, false).await;
    let bob = start_agent(&b_dir, false).await;
    let (bob_id, alice_id) = introduce(&alice, &bob).await;
    let (file, data) = test_file(dir.path(), "direct.mp4", 3 * 1024 * 1024 + 123, 1);
    let mut bob_rx = bob.core().subscribe();
    let meta = MediaMeta { width: 1280, height: 720, duration_ms: 4000, thumbnail: vec![9; 64] };
    let id = alice.core().send_media(bob_id, &file, "video/mp4", meta).unwrap();
    wait_downloaded(&bob, &id, 90).await;
    assert_file(&bob, &id, dir.path(), &data);
    let (done, total) = next_transfer(&mut bob_rx, &id).await;
    assert!(done <= total && total == data.len() as u64);
    assert_eq!(alice.core().media_status(&id).unwrap().upload, TransferState::Idle, "direct: no mailbox upload");

    // ── Resume: Bob's app closes half-way through a download ─────────────
    let (file, data) = test_file(dir.path(), "resume.mp4", 8 * 1024 * 1024, 2);
    let mut bob_rx = bob.core().subscribe();
    let id = alice.core().send_media(bob_id, &file, "video/mp4", MediaMeta::default()).unwrap();
    loop {
        let (done, total) = next_transfer(&mut bob_rx, &id).await;
        if done > 0 && done < total {
            break;
        }
        assert!(done < total, "finished before we could interrupt it");
    }
    bob.shutdown().await;
    let part = offline_status(&b_dir, &id).await;
    assert!(part.have_bytes > 0 && part.have_bytes < part.total_bytes, "partial: {part:?}");
    let bob = start_agent(&b_dir, false).await;
    let mut bob_rx = bob.core().subscribe();
    // The first progress after the restart counts what was already there.
    let (first, _) = next_transfer(&mut bob_rx, &id).await;
    assert!(first >= part.have_bytes, "resumed from {first}, had {}", part.have_bytes);
    wait_downloaded(&bob, &id, 120).await;
    assert_file(&bob, &id, dir.path(), &data);

    // ── Mailbox: Bob is offline; Alice uploads, then goes offline too ────
    bob.shutdown().await;
    alice.shutdown().await;
    let alice = start_agent(&a_dir, true).await;
    let (file, data) = test_file(dir.path(), "mailbox.mp4", 2 * 1024 * 1024 + 7, 3);
    let id = alice.core().send_media(bob_id, &file, "video/mp4", MediaMeta::default()).unwrap();
    eventually("chunks uploaded to Bob's mailbox", 120, || async {
        alice.core().media_status(&id).unwrap().upload == TransferState::Done
    })
    .await;
    let st = alice.core().media_status(&id).unwrap();
    assert_eq!(st.uploaded_bytes, st.total_bytes);
    alice.shutdown().await;

    let bob = start_agent(&b_dir, true).await;
    bob.sync_mailboxes().await.unwrap();
    wait_downloaded(&bob, &id, 120).await;
    assert_file(&bob, &id, dir.path(), &data);
    assert!(bob.core().messages(alice_id).unwrap().iter().any(|m| m.id == id));
    bob.shutdown().await;
    drop(node);
}
