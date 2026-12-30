//! P2 done-criterion and pipeline behaviour, over the in-memory fake network.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use mesh_core::fake::{FakeNet, Faults};
use mesh_core::*;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

const NODE: &str = "/dns4/node.example/udp/4001/quic-v1/p2p/12D3KooWExample";

fn fast() -> Config {
    Config {
        retry_base: Duration::from_millis(2),
        retry_cap: Duration::from_millis(40),
        event_capacity: 100_000,
        ..Config::default()
    }
}

struct Peer {
    core: Arc<MeshCore>,
    ik: [u8; 32],
    events: Option<broadcast::Receiver<Event>>,
    pump: JoinHandle<()>,
}

impl Peer {
    fn new(net: &FakeNet, name: &str, mailbox: bool, store: Store, config: Config) -> Self {
        let core = Arc::new(MeshCore::open(store, net.transport(), config).unwrap());
        if core.identity_key().is_none() {
            core.create_identity(name).unwrap();
            core.add_node(NODE).unwrap();
        }
        let events = Some(core.subscribe());
        let ik = core.identity_key().unwrap();
        let mut rx = net.register(ik, mailbox);
        let c = core.clone();
        let pump = tokio::spawn(async move {
            while let Some(env) = rx.recv().await {
                c.receive(&env).expect("receive failed");
            }
        });
        Self { core, ik, events, pump }
    }

    fn mem(net: &FakeNet, name: &str) -> Self {
        Self::new(net, name, true, Store::open_in_memory(&[0x5A; 32]).unwrap(), fast())
    }

    /// Every event buffered so far (the test config's bus is large enough).
    fn drain_events(&mut self) -> Vec<Event> {
        let rx = self.events.as_mut().unwrap();
        let mut out = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(e) => out.push(e),
                Err(broadcast::error::TryRecvError::Lagged(n)) => panic!("event bus lagged by {n}"),
                Err(_) => return out,
            }
        }
    }

    async fn stop(self) {
        self.pump.abort();
        self.core.shutdown().await;
    }
}

/// Both peers scan each other's QR.
fn pair(a: &Peer, b: &Peer) -> (ContactId, ContactId) {
    let b_at_a = a.core.add_contact(&b.core.my_contact_card_qr().unwrap()).unwrap();
    let a_at_b = b.core.add_contact(&a.core.my_contact_card_qr().unwrap()).unwrap();
    (b_at_a, a_at_b)
}

async fn until(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn texts(core: &MeshCore, contact: ContactId, outgoing: bool) -> Vec<String> {
    core.messages(contact)
        .unwrap()
        .into_iter()
        .filter(|m| m.outgoing == outgoing)
        .map(|m| match m.body {
            MessageBody::Text(t) => t,
            MessageBody::Media(_) | MessageBody::System(_) | MessageBody::Deleted => panic!("unexpected media"),
        })
        .collect()
}

fn all_at_least(core: &MeshCore, contact: ContactId, status: DeliveryStatus) -> bool {
    core.messages(contact)
        .unwrap()
        .iter()
        .filter(|m| m.outgoing)
        .all(|m| m.status == status || (status == DeliveryStatus::Delivered && m.status == DeliveryStatus::Read))
}

/// BUILD_PLAN.md P2 "done when": 1,000 messages between two cores over a fake
/// transport, with no losses and no duplicates. Here 1,000 go each way at the
/// same time, while 20% of sends fail, 15% of ACKs are lost (so receivers see
/// retransmissions), and Bob drops offline twice (so some go via his mailbox).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thousand_messages_each_way_no_loss_no_duplicates() {
    const N: usize = 1000;
    let net = FakeNet::new(0xC0FFEE, Faults { drop: 0.20, lost_ack: 0.15, reorder: 0.0 });
    let mut alice = Peer::mem(&net, "Alice");
    let mut bob = Peer::mem(&net, "Bob");
    let (bob_id, alice_id) = pair(&alice, &bob);
    // Bob's phone starts asleep: the first sends land in his mailbox.
    net.set_online(&bob.ik, false);

    let a = alice.core.clone();
    let send_a = tokio::spawn(async move {
        let mut ids = Vec::new();
        for i in 0..N {
            ids.push(a.send_text(bob_id, &format!("a→b {i}"), None).unwrap());
            if i % 50 == 0 {
                tokio::task::yield_now().await;
            }
        }
        ids
    });
    let b = bob.core.clone();
    let send_b = tokio::spawn(async move {
        let mut ids = Vec::new();
        for i in 0..N {
            ids.push(b.send_text(alice_id, &format!("b→a {i}"), None).unwrap());
            if i % 50 == 0 {
                tokio::task::yield_now().await;
            }
        }
        ids
    });
    until("deposits while asleep", 60, || net.stats().mailbox >= 20).await;
    net.set_online(&bob.ik, true);
    // And sleeps once more mid-stream.
    until("half delivered", 60, || texts(&bob.core, alice_id, false).len() >= N / 2).await;
    net.set_online(&bob.ik, false);
    let before = net.stats().mailbox;
    until("more deposits", 60, || net.stats().mailbox >= before + 20).await;
    net.set_online(&bob.ik, true);
    let a_ids = send_a.await.unwrap();
    let b_ids = send_b.await.unwrap();

    until("all messages delivered both ways", 120, || {
        texts(&bob.core, alice_id, false).len() == N
            && texts(&alice.core, bob_id, false).len() == N
            && all_at_least(&alice.core, bob_id, DeliveryStatus::Delivered)
            && all_at_least(&bob.core, alice_id, DeliveryStatus::Delivered)
    })
    .await;

    // No losses, no duplicates, and nothing garbled.
    let want_ab: HashSet<String> = (0..N).map(|i| format!("a→b {i}")).collect();
    let want_ba: HashSet<String> = (0..N).map(|i| format!("b→a {i}")).collect();
    assert_eq!(texts(&bob.core, alice_id, false).into_iter().collect::<HashSet<_>>(), want_ab);
    assert_eq!(texts(&alice.core, bob_id, false).into_iter().collect::<HashSet<_>>(), want_ba);

    // Read receipts: Bob reads everything.
    let last = bob.core.messages(alice_id).unwrap().into_iter().rfind(|m| !m.outgoing).unwrap();
    bob.core.mark_read(alice_id, last.id).unwrap();
    until("read receipts", 60, || all_at_least(&alice.core, bob_id, DeliveryStatus::Read)).await;
    until("outboxes drained", 60, || {
        alice.core.outbox_len().unwrap() == 0 && bob.core.outbox_len().unwrap() == 0
    })
    .await;

    // The faults really happened.
    let s = net.stats();
    assert!(s.dropped > 100 && s.lost_acks > 100, "{s:?}");
    assert!(s.mailbox > 0, "mailbox path not exercised: {s:?}");

    let a_events = alice.drain_events();
    let b_events = bob.drain_events();
    alice.stop().await;
    bob.stop().await;

    // Each incoming message raised exactly one Message event.
    for (events, n) in [(&a_events, N), (&b_events, N)] {
        let mut seen = HashMap::new();
        for e in events.iter() {
            if let Event::Message(m) = e {
                *seen.entry(m.id).or_insert(0) += 1;
            }
        }
        assert_eq!(seen.len(), n);
        assert!(seen.values().all(|&c| c == 1), "duplicate message event");
    }
    // Status events per outgoing message only ever move forward.
    for (events, ids) in [(&a_events, &a_ids), (&b_events, &b_ids)] {
        let ids: HashSet<_> = ids.iter().collect();
        let mut last: HashMap<MessageId, DeliveryStatus> = HashMap::new();
        for e in events.iter() {
            if let Event::Status { id, status, .. } = e {
                assert!(ids.contains(id));
                if let Some(prev) = last.insert(*id, *status) {
                    assert!(prev.can_advance_to(*status), "{prev:?} -> {status:?}");
                }
            }
        }
        assert_eq!(last.len(), N);
    }
    // Only Bob read; only Alice gets read ticks.
    assert!(!b_events.iter().any(|e| matches!(e, Event::Status { status: DeliveryStatus::Read, .. })));
    assert!(a_events.iter().any(|e| matches!(e, Event::Status { status: DeliveryStatus::Read, .. })));
}

/// §4.2 remote add: Bob has Alice's card, Alice doesn't have his.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn contact_request_is_held_until_accepted() {
    let net = FakeNet::new(1, Faults::default());
    let mut alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let alice_at_bob = bob.core.add_contact(&alice.core.my_contact_card_qr().unwrap()).unwrap();
    let mut events = alice.events.take().unwrap();

    let id = bob.core.send_text(alice_at_bob, "hi, it's Bob", None).unwrap();
    let Event::ContactRequest { contact: bob_at_alice, display_name } =
        tokio::time::timeout(Duration::from_secs(10), events.recv()).await.unwrap().unwrap()
    else {
        panic!("expected a contact request")
    };
    assert_eq!(display_name, "Bob");
    assert_eq!(alice.core.contact(bob_at_alice).unwrap().state, ContactState::Request);
    until("message stored", 10, || alice.core.messages(bob_at_alice).unwrap().len() == 1).await;
    // Held: Alice can't reply yet, and Bob gets no delivered tick.
    assert!(matches!(alice.core.send_text(bob_at_alice, "x", None), Err(CoreError::ContactNotAccepted)));
    until("sent", 10, || bob.core.message(&id).unwrap().unwrap().status == DeliveryStatus::Sent).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(bob.core.message(&id).unwrap().unwrap().status, DeliveryStatus::Sent);
    assert!(events.try_recv().is_err(), "no Message event before accepting");

    alice.core.accept_contact(bob_at_alice).unwrap();
    until("delivered after accept", 10, || {
        bob.core.message(&id).unwrap().unwrap().status == DeliveryStatus::Delivered
    })
    .await;
    alice.core.send_text(bob_at_alice, "hello Bob", None).unwrap();
    until("reply", 10, || texts(&bob.core, alice_at_bob, false) == ["hello Bob"]).await;
    assert_eq!(alice.core.safety_number(bob_at_alice).unwrap(), bob.core.safety_number(alice_at_bob).unwrap());

    alice.stop().await;
    bob.stop().await;
}

/// Queued messages, sessions and keys survive a restart of the sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outbox_and_sessions_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("alice.db");
    let key = [0x42; 32];
    let net = FakeNet::new(2, Faults::default());

    let alice = Peer::new(&net, "Alice", false, Store::open(&path, &key).unwrap(), fast());
    let bob = Peer::new(&net, "Bob", false, Store::open_in_memory(&[1; 32]).unwrap(), fast());
    let (bob_id, alice_id) = pair(&alice, &bob);
    alice.core.send_text(bob_id, "before", None).unwrap();
    until("first", 10, || texts(&bob.core, alice_id, false).len() == 1).await;

    // Bob goes offline with no mailbox: Alice's next messages stay queued.
    net.set_online(&bob.ik, false);
    let queued: Vec<_> = (0..5).map(|i| alice.core.send_text(bob_id, &format!("q{i}"), None).unwrap()).collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(alice.core.outbox_len().unwrap() >= 5);
    let alice_ik = alice.ik;
    alice.stop().await;

    // Restart Alice from disk; Bob comes back.
    let alice = Peer::new(&net, "Alice", false, Store::open(&path, &key).unwrap(), fast());
    assert_eq!(alice.ik, alice_ik, "identity reloaded");
    net.set_online(&bob.ik, true);
    alice.core.on_network_changed().unwrap();
    until("queued delivered after restart", 20, || {
        queued.iter().all(|id| alice.core.message(id).unwrap().unwrap().status == DeliveryStatus::Delivered)
    })
    .await;
    // The ratchet continues in both directions.
    bob.core.send_text(alice_id, "after", None).unwrap();
    until("reply after restart", 10, || texts(&alice.core, bob_id, false) == ["after"]).await;
    assert_eq!(texts(&bob.core, alice_id, false), ["before", "q0", "q1", "q2", "q3", "q4"]);

    alice.stop().await;
    bob.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_and_expired_sends_fail() {
    let net = FakeNet::new(3, Faults::default());
    let alice = Peer::new(
        &net,
        "Alice",
        false,
        Store::open_in_memory(&[3; 32]).unwrap(),
        Config { max_age: Duration::from_millis(150), ..fast() },
    );
    // Bob is offline and has no mailbox: every attempt fails until max_age.
    let bob = Peer::new(&net, "Bob", false, Store::open_in_memory(&[4; 32]).unwrap(), fast());
    let (bob_id, _) = pair(&alice, &bob);
    net.set_online(&bob.ik, false);

    let id = alice.core.send_text(bob_id, "into the void", None).unwrap();
    until("failed after max_age", 10, || {
        alice.core.message(&id).unwrap().unwrap().status == DeliveryStatus::Failed
    })
    .await;
    assert_eq!(alice.core.outbox_len().unwrap(), 0);
    alice.stop().await;
    bob.stop().await;
}

/// A transport that refuses everything for good.
struct Refuse;
impl Transport for Refuse {
    fn send(&self, _: Route, _: Vec<u8>) -> BoxFuture<Result<Delivery, TransportError>> {
        Box::pin(async { Err(TransportError::Rejected("inbox deleted".into())) })
    }
}

#[tokio::test]
async fn permanently_rejected_send_fails_at_once() {
    let net = FakeNet::new(6, Faults::default());
    let bob = Peer::mem(&net, "Bob");
    let alice = MeshCore::open(Store::open_in_memory(&[8; 32]).unwrap(), Arc::new(Refuse), fast()).unwrap();
    alice.create_identity("Alice").unwrap();
    alice.add_node(NODE).unwrap();
    let bob_id = alice.add_contact(&bob.core.my_contact_card_qr().unwrap()).unwrap();
    let mut events = alice.subscribe();
    let id = alice.send_text(bob_id, "x", None).unwrap();
    let mut statuses = Vec::new();
    while statuses.last() != Some(&DeliveryStatus::Failed) {
        if let Event::Status { id: got, status, .. } = events.recv().await.unwrap() {
            assert_eq!(got, id);
            statuses.push(status);
        }
    }
    assert_eq!(statuses, [DeliveryStatus::Queued, DeliveryStatus::Failed]);
    // The intro envelope (no message id) was dropped too.
    until("outbox empty", 5, || alice.outbox_len().unwrap() == 0).await;
    alice.shutdown().await;
    bob.stop().await;
}

/// A retransmitted envelope (lost ACK) is recognised, not re-processed.
#[tokio::test]
async fn retransmission_is_a_duplicate() {
    let net = FakeNet::new(7, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    // Bob without a pump, so the test sees his raw envelopes.
    let bob = MeshCore::open(Store::open_in_memory(&[2; 32]).unwrap(), net.transport(), fast()).unwrap();
    bob.create_identity("Bob").unwrap();
    bob.add_node(NODE).unwrap();
    let mut wire = net.register(bob.identity_key().unwrap(), false);
    let bob_id = alice.core.add_contact(&bob.my_contact_card_qr().unwrap()).unwrap();
    let alice_id = bob.add_contact(&alice.core.my_contact_card_qr().unwrap()).unwrap();

    alice.core.send_text(bob_id, "once", None).unwrap();
    let intro = wire.recv().await.unwrap();
    let text = wire.recv().await.unwrap();
    assert_eq!(bob.receive(&intro).unwrap(), Inbound::Accepted);
    assert_eq!(bob.receive(&text).unwrap(), Inbound::Accepted);
    assert_eq!(bob.receive(&text).unwrap(), Inbound::Duplicate);
    assert_eq!(bob.receive(&intro).unwrap(), Inbound::Duplicate);
    assert_eq!(texts(&bob, alice_id, false), ["once"]);

    // A flipped byte is an error, and doesn't poison the session.
    alice.core.send_text(bob_id, "twice", None).unwrap();
    let mut env = wire.recv().await.unwrap();
    let last = env.len() - 1;
    env[last] ^= 1;
    assert!(bob.receive(&env).is_err());
    env[last] ^= 1;
    assert_eq!(bob.receive(&env).unwrap(), Inbound::Accepted);
    assert_eq!(texts(&bob, alice_id, false), ["once", "twice"]);

    alice.stop().await;
    bob.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicates_blocking_and_bad_input() {
    let net = FakeNet::new(4, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let mallory = Peer::mem(&net, "Mallory");
    let (bob_id, alice_id) = pair(&alice, &bob);

    alice.core.send_text(bob_id, "one", None).unwrap();
    until("one", 10, || texts(&bob.core, alice_id, false).len() == 1).await;

    // Garbage is an error, not a panic; your own card is refused.
    assert!(bob.core.receive(b"\xff\xff\xff").is_err());
    assert!(matches!(bob.core.add_contact(&bob.core.my_contact_card_qr().unwrap()), Err(CoreError::OwnCard)));

    // Mallory adds Bob remotely; her intro makes her a request, which Bob blocks.
    let mal_qr = mallory.core.my_contact_card_qr().unwrap();
    let bob_at_mal = mallory.core.add_contact(&bob.core.my_contact_card_qr().unwrap()).unwrap();
    let mut bob_events = bob.core.subscribe();
    mallory.core.send_text(bob_at_mal, "spam", None).unwrap();
    let mal_at_bob = loop {
        if let Event::ContactRequest { contact, .. } = bob_events.recv().await.unwrap() {
            break contact;
        }
    };
    until("spam stored", 10, || bob.core.messages(mal_at_bob).unwrap().len() == 1).await;
    bob.core.block_contact(mal_at_bob).unwrap();
    assert!(matches!(bob.core.accept_contact(mal_at_bob), Err(CoreError::ContactBlocked)));
    assert!(matches!(bob.core.add_contact(&mal_qr), Err(CoreError::ContactBlocked)));
    assert!(matches!(bob.core.send_text(mal_at_bob, "x", None), Err(CoreError::ContactBlocked)));
    mallory.core.send_text(bob_at_mal, "more spam", None).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(bob.core.messages(mal_at_bob).unwrap().len(), 1, "blocked sender's mail is dropped");

    assert!(matches!(alice.core.contact(999), Err(CoreError::NoSuchContact)));
    assert!(matches!(alice.core.send_text(999, "x", None), Err(CoreError::NoSuchContact)));
    assert!(matches!(alice.core.create_identity("again"), Err(CoreError::Store(_))));
    assert!(alice.core.set_verified(bob_id, true).is_ok());
    assert!(alice.core.contact(bob_id).unwrap().verified);
    assert_eq!(alice.core.contacts().unwrap().len(), 1);

    alice.stop().await;
    bob.stop().await;
    mallory.stop().await;
}

#[tokio::test]
async fn needs_identity_and_node() {
    let net = FakeNet::new(5, Faults::default());
    let core = MeshCore::open(Store::open_in_memory(&[9; 32]).unwrap(), net.transport(), Config::default()).unwrap();
    assert!(matches!(core.my_contact_card_qr(), Err(CoreError::NoIdentity)));
    assert!(matches!(core.receive(b"x"), Err(CoreError::NoIdentity)));
    assert!(matches!(core.create_identity(&"x".repeat(65)), Err(CoreError::NameTooLong)));
    core.create_identity("Solo").unwrap();
    assert!(matches!(core.my_contact_card_qr(), Err(CoreError::NoMailboxNode)));
    core.add_node(NODE).unwrap();
    assert!(core.my_contact_card_qr().unwrap().starts_with("MESH1:"));
    core.shutdown().await;
}

/// P5, core side: a media manifest goes through the normal pipeline; the
/// sender keeps the encrypted chunks, the receiver tracks what it lacks, and
/// a manifest that went via the mailbox marks the chunks for upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_manifest_and_transfer_state() {
    let net = FakeNet::new(7, Faults::default());
    let mut alice = Peer::mem(&net, "Alice");
    let auto = Config { auto_download: true, ..fast() };
    let bob = Peer::new(&net, "Bob", true, Store::open_in_memory(&[0x5B; 32]).unwrap(), auto);
    let (bob_id, alice_id) = pair(&alice, &bob);
    until("sessions open", 5, || alice.core.outbox_len().unwrap() == 0 && bob.core.outbox_len().unwrap() == 0).await;

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("photo.webp");
    let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file, &data).unwrap();
    let before = alice.core.send_text(bob_id, "here it comes", None).unwrap();
    let meta = MediaMeta {
        width: 640,
        height: 480,
        duration_ms: 0,
        thumbnail: vec![1; 100],
        file_name: "/sdcard/Beach.webp".into(),
        mentions: Vec::new(),
        reply_to: Some(before),
        caption: "The beach".into(),
    };

    // Online: direct delivery, nothing to upload.
    let id = alice.core.send_media(bob_id, &file, "image/webp", meta.clone()).unwrap();
    until("delivered", 5, || all_at_least(&alice.core, bob_id, DeliveryStatus::Delivered)).await;
    let out = alice.core.media_status(&id).unwrap();
    assert_eq!((out.download, out.upload, out.have_bytes, out.total_bytes), (TransferState::Done, TransferState::Idle, 200_000, 200_000));
    let copy = dir.path().join("sent-copy");
    alice.core.export_media(&id, &copy).unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), data);

    // Bob has the manifest and wants the chunks (auto-download is on), but has none yet.
    let got = bob.core.message(&id).unwrap().unwrap();
    let MessageBody::Media(m) = &got.body else { panic!("expected media") };
    assert_eq!((m.mime.as_str(), m.width, m.height, m.thumbnail.len()), ("image/webp", 640, 480, 100));
    assert_eq!((m.file_name.as_str(), got.reply_to), ("Beach.webp", Some(before)));
    assert_eq!(alice.core.message(&id).unwrap().unwrap().reply_to, Some(before));
    assert_eq!(m.sources.len(), 1, "sources = Bob's own mailboxes");
    let st = got.media.unwrap();
    assert_eq!((st.download, st.have_bytes, st.total_bytes), (TransferState::Pending, 0, 200_000));
    assert!(matches!(bob.core.export_media(&id, &dir.path().join("x")), Err(CoreError::MediaIncomplete)));
    assert!(!dir.path().join("x").exists() && !dir.path().join("x.part").exists());

    // Offline recipient: the manifest goes via the mailbox, so the chunks must follow.
    net.set_online(&bob.ik, false);
    let id2 = alice.core.send_media(bob_id, &file, "image/webp", MediaMeta::default()).unwrap();
    until("deposited", 5, || alice.core.message(&id2).unwrap().unwrap().status == DeliveryStatus::Mailbox).await;
    assert_eq!(alice.core.media_status(&id2).unwrap().upload, TransferState::Pending);

    // Without auto-download, the receiver waits for the user.
    let events = alice.drain_events();
    assert!(!events.is_empty());
    bob.core.send_media(alice_id, &file, "image/webp", MediaMeta::default()).unwrap();
    until("alice got it", 5, || alice.core.messages(bob_id).unwrap().iter().any(|m| !m.outgoing)).await;
    let incoming = alice.core.messages(bob_id).unwrap().into_iter().find(|m| !m.outgoing).unwrap();
    assert_eq!(incoming.media.unwrap().download, TransferState::Idle);
    alice.core.request_download(&incoming.id).unwrap();
    assert_eq!(alice.core.media_status(&incoming.id).unwrap().download, TransferState::Pending);
    assert!(matches!(alice.core.request_download(&[0; 16]), Err(CoreError::NotMedia)));

    // Limits.
    let big = MediaMeta { thumbnail: vec![0; MAX_THUMBNAIL + 1], ..MediaMeta::default() };
    assert!(alice.core.send_media(bob_id, &file, "image/webp", big).is_err());
    assert!(matches!(
        alice.core.send_media(bob_id, &dir.path().join("missing"), "image/webp", MediaMeta::default()),
        Err(CoreError::Io(_))
    ));
    alice.stop().await;
    bob.stop().await;
}

/// D14: with read receipts off the sender learns that a message arrived, not
/// that it was read, and turning them on again doesn't tell on the past.
#[tokio::test]
async fn read_receipts_can_be_turned_off() {
    let net = FakeNet::new(31, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let (bob_id, alice_id) = pair(&alice, &bob);
    let status = |id: &MessageId| alice.core.message(id).unwrap().unwrap().status;
    assert!(bob.core.read_receipts().unwrap(), "on unless turned off");
    bob.core.set_read_receipts(false).unwrap();

    let first = alice.core.send_text(bob_id, "secretly read", None).unwrap();
    until("delivered", 10, || status(&first) == DeliveryStatus::Delivered).await;
    bob.core.mark_read(alice_id, first).unwrap();
    assert_eq!(bob.core.message(&first).unwrap().unwrap().status, DeliveryStatus::Read, "Bob's own list knows");

    bob.core.set_read_receipts(true).unwrap();
    let second = alice.core.send_text(bob_id, "openly read", None).unwrap();
    until("second delivered", 10, || status(&second) == DeliveryStatus::Delivered).await;
    bob.core.mark_read(alice_id, second).unwrap();
    until("second read", 10, || status(&second) == DeliveryStatus::Read).await;
    assert_eq!(status(&first), DeliveryStatus::Delivered);

    // Whoever doesn't tell isn't told either.
    alice.core.set_read_receipts(false).unwrap();
    let third = alice.core.send_text(bob_id, "read, I suppose", None).unwrap();
    until("third delivered", 10, || status(&third) == DeliveryStatus::Delivered).await;
    bob.core.mark_read(alice_id, third).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    until("the receipt has left", 10, || bob.core.outbox_len().unwrap() == 0).await;
    assert_eq!(status(&third), DeliveryStatus::Delivered);
    alice.stop().await;
    bob.stop().await;
}

/// Typing goes over a live connection or not at all, and doesn't disturb the
/// messages around it.
#[tokio::test]
async fn typing_is_live_only() {
    let net = FakeNet::new(32, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let mut bob = Peer::mem(&net, "Bob");
    let (bob_id, alice_id) = pair(&alice, &bob);
    let quiet = || alice.core.outbox_len().unwrap() == 0;
    let typed = |events: Vec<Event>| -> Vec<bool> {
        events
            .into_iter()
            .filter_map(|e| match e {
                Event::Typing { contact, active } => {
                    assert_eq!(contact, alice_id);
                    Some(active)
                }
                _ => None,
            })
            .collect()
    };
    assert!(!alice.core.send_typing(bob_id, true).unwrap().await, "no session yet, and typing opens none");

    alice.core.send_text(bob_id, "one", None).unwrap();
    until("one", 10, || texts(&bob.core, alice_id, false).len() == 1).await;
    until("Alice's outbox is empty", 10, quiet).await;
    assert!(alice.core.send_typing(bob_id, true).unwrap().await);
    assert!(alice.core.send_typing(bob_id, false).unwrap().await);
    alice.core.send_text(bob_id, "two", None).unwrap();
    until("two", 10, || texts(&bob.core, alice_id, false).len() == 2).await;
    assert_eq!(typed(bob.drain_events()), [true, false]);
    assert_eq!(bob.core.messages(alice_id).unwrap().len(), 2, "nothing stored");

    // Offline: not even his mailbox gets it.
    until("Alice's outbox is empty again", 10, quiet).await;
    let deposits = net.stats().mailbox;
    net.set_online(&bob.ik, false);
    assert!(!alice.core.send_typing(bob_id, true).unwrap().await);
    assert_eq!((alice.core.outbox_len().unwrap(), net.stats().mailbox), (0, deposits));
    net.set_online(&bob.ik, true);

    // Off: Bob neither tells nor hears.
    bob.core.set_typing_notices(false).unwrap();
    assert!(!bob.core.send_typing(alice_id, true).unwrap().await);
    assert!(alice.core.send_typing(bob_id, true).unwrap().await, "she can't know");
    alice.core.send_text(bob_id, "three", None).unwrap();
    until("three", 10, || texts(&bob.core, alice_id, false).len() == 3).await;
    assert!(typed(bob.drain_events()).is_empty());

    alice.core.block_contact(bob_id).unwrap();
    assert!(matches!(alice.core.send_typing(bob_id, true), Err(CoreError::ContactBlocked)));
    alice.stop().await;
    bob.stop().await;
}

/// §7.6.6: a deposit at an intermittent (helper phone) mailbox shows as
/// Mailbox but stays in the outbox. If the helper is unplugged before the
/// recipient fetches it, a direct retry still delivers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn intermittent_mailbox_keeps_direct_retries() {
    let net = FakeNet::new(7, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let (bob_id, alice_id) = pair(&alice, &bob);
    net.set_intermittent(&bob.ik, true);
    net.set_online(&bob.ik, false);
    alice.core.send_text(bob_id, "one", None).unwrap();
    until("deposited", 5, || all_at_least(&alice.core, bob_id, DeliveryStatus::Mailbox)).await;
    // The session's first envelope (Alice's card) and the text: both held.
    assert_eq!(alice.core.outbox_len().unwrap(), 2, "held for direct retries");

    net.lose_mailbox(&bob.ik);
    net.set_online(&bob.ik, true);
    alice.core.on_network_changed().unwrap();
    until("arrived directly", 10, || texts(&bob.core, alice_id, false) == ["one"]).await;
    until("delivered", 10, || all_at_least(&alice.core, bob_id, DeliveryStatus::Delivered)).await;
    until("outbox empty", 10, || alice.core.outbox_len().unwrap() == 0).await;
    alice.stop().await;
    bob.stop().await;
}

/// §7.6.9: when our helper node's address changes (new Wi-Fi), contacts get
/// our card again with the new address and the same inbox IDs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn contacts_learn_our_helpers_new_address() {
    use mesh_proto::{ContactCard, Message, SignedContactCard};
    const OLD: &str = "/ip4/172.16.2.102/tcp/4001/p2p/12D3KooWH7wFFqqbtsVnt6QVT4fDnwSAmowAmHW3NhZARLSKXaMa";
    const NEW: &str = "/ip4/192.168.1.50/tcp/4001/p2p/12D3KooWH7wFFqqbtsVnt6QVT4fDnwSAmowAmHW3NhZARLSKXaMa";
    let net = FakeNet::new(76, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let own = alice.core.set_own_node(&[OLD]).unwrap();
    let (bob_at_alice, alice_at_bob) = pair(&alice, &bob);
    let card_at_bob = || {
        let row = bob.core.contact(alice_at_bob).unwrap();
        ContactCard::decode(SignedContactCard::decode(row.card.as_slice()).unwrap().card.as_slice()).unwrap()
    };
    assert!(card_at_bob().mailboxes.iter().any(|m| m.node_addrs == [OLD]), "Alice's QR card lists her helper");
    let lists = |addr: &'static str| move || card_at_bob().mailboxes.iter().any(|m| m.node_addrs == [addr]);

    // Same address again: nothing to announce.
    assert_eq!(alice.core.set_own_node(&[OLD]).unwrap(), own);
    // Bob only has her QR card: he gets a card of his own at the new address.
    assert_eq!(alice.core.set_own_node(&[NEW]).unwrap(), own, "the helper keeps its node row");
    until("Bob has Alice's new address", 10, lists(NEW)).await;
    let first = card_at_bob();
    assert!(!first.mailboxes.iter().any(|m| m.node_addrs == [OLD]));

    // Moving back keeps those inboxes: only the address changes.
    alice.core.set_own_node(&[OLD]).unwrap();
    until("Bob has the address again", 10, lists(OLD)).await;
    let second = card_at_bob();
    let inboxes = |c: &ContactCard| c.mailboxes.iter().map(|m| m.inbox_id.clone()).collect::<HashSet<_>>();
    assert_eq!(inboxes(&second), inboxes(&first), "same inboxes, new address");
    // And messages still flow.
    alice.core.send_text(bob_at_alice, "still here", None).unwrap();
    until("Bob got it", 10, || bob.core.messages(alice_at_bob).unwrap().iter().any(|m| m.body == MessageBody::Text("still here".into()))).await;
    alice.stop().await;
    bob.stop().await;
}

/// Our helper at its `i`th address.
fn helper_at(i: usize) -> String {
    format!("/ip4/192.168.1.{i}/tcp/4001/p2p/12D3KooWH7wFFqqbtsVnt6QVT4fDnwSAmowAmHW3NhZARLSKXaMa")
}

/// Whether the card `peer` has from `contact` lists that address.
fn card_lists(peer: &Peer, contact: ContactId, addr: &str) -> bool {
    use mesh_proto::{ContactCard, Message, SignedContactCard};
    let row = peer.core.contact(contact).unwrap();
    let signed = SignedContactCard::decode(row.card.as_slice()).unwrap();
    let card = ContactCard::decode(signed.card.as_slice()).unwrap();
    card.mailboxes.iter().any(|m| m.node_addrs == [addr])
}

/// However often our address changes, only one card waits for a contact who
/// is offline. What we wrote meanwhile arrives, and they end up with the
/// address we have by then. There are more changes here than the 40 skipped
/// envelopes whose keys a receiver keeps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_card_waits_for_an_offline_contact() {
    let net = FakeNet::new(80, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::new(&net, "Bob", false, Store::open_in_memory(&[80; 32]).unwrap(), fast());
    alice.core.set_own_node(&[helper_at(1)]).unwrap();
    let (bob_id, alice_id) = pair(&alice, &bob);
    alice.core.send_text(bob_id, "before", None).unwrap();
    until("before", 10, || texts(&bob.core, alice_id, false) == ["before"]).await;
    until("nothing on its way", 10, || alice.core.outbox_len().unwrap() == 0).await;

    net.set_online(&bob.ik, false);
    let mut sent = vec!["before".to_string()];
    for i in 2..=60 {
        alice.core.set_own_node(&[helper_at(i)]).unwrap();
        if i % 20 == 0 {
            sent.push(format!("at {i}"));
            alice.core.send_text(bob_id, &sent[sent.len() - 1], None).unwrap();
        }
    }
    assert_eq!(alice.core.outbox_len().unwrap(), 4, "one card and three texts");

    net.set_online(&bob.ik, true);
    alice.core.on_network_changed().unwrap();
    until("every text", 10, || texts(&bob.core, alice_id, false) == sent).await;
    until("Bob has the address she has now", 10, || card_lists(&bob, alice_id, &helper_at(60))).await;
    until("nothing left", 10, || alice.core.outbox_len().unwrap() == 0).await;
    bob.core.send_text(alice_id, "all here", None).unwrap();
    until("Bob's answer", 10, || texts(&alice.core, bob_id, false) == ["all here"]).await;
    alice.stop().await;
    bob.stop().await;
}

/// §7.6.6: cards that only a helper phone took are kept for a direct try. A
/// newer one makes them pointless, except the first, which what we wrote
/// after it may need.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_cards_make_way_for_newer_ones() {
    let net = FakeNet::new(81, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    alice.core.set_own_node(&[helper_at(1)]).unwrap();
    let (bob_id, alice_id) = pair(&alice, &bob);
    alice.core.send_text(bob_id, "before", None).unwrap();
    until("before", 10, || texts(&bob.core, alice_id, false) == ["before"]).await;
    until("nothing on its way", 10, || alice.core.outbox_len().unwrap() == 0).await;

    net.set_intermittent(&bob.ik, true);
    net.set_online(&bob.ik, false);
    let before = net.stats().mailbox;
    alice.core.set_own_node(&[helper_at(2)]).unwrap();
    alice.core.send_text(bob_id, "meanwhile", None).unwrap();
    until("card and text at the helper", 10, || net.stats().mailbox == before + 2).await;
    for i in 3..=12 {
        if i == 12 {
            // Direct tries come in any order, and of two cards from the same
            // second the later to arrive counts.
            tokio::time::sleep(Duration::from_millis(1100)).await;
        }
        let deposits = net.stats().mailbox;
        alice.core.set_own_node(&[helper_at(i)]).unwrap();
        until("the new card is there too", 10, || net.stats().mailbox > deposits).await;
    }
    assert_eq!(alice.core.outbox_len().unwrap(), 3, "the first card, the text and the last card");

    // The helper is unplugged before Bob fetches anything.
    net.lose_mailbox(&bob.ik);
    net.set_online(&bob.ik, true);
    alice.core.on_network_changed().unwrap();
    until("the text", 10, || texts(&bob.core, alice_id, false) == ["before", "meanwhile"]).await;
    until("Bob has the address she has now", 10, || card_lists(&bob, alice_id, &helper_at(12))).await;
    until("nothing left", 10, || alice.core.outbox_len().unwrap() == 0).await;
    alice.stop().await;
    bob.stop().await;
}

/// docs/TOR_PLAN.md T2: when our helper gets an onion address, contacts get
/// our card with it after the direct one; and without it once it is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn contacts_learn_our_helpers_onion_address() {
    use mesh_proto::{ContactCard, Message, SignedContactCard};
    const DIRECT: &str = "/ip4/192.168.1.50/tcp/4001/p2p/12D3KooWH7wFFqqbtsVnt6QVT4fDnwSAmowAmHW3NhZARLSKXaMa";
    const ONION: &str = "/onion3/vww6ybal4bd7szmgncyruucpgfkqahzddi37ktceo3ah7ngmcopnpyyd:4001/p2p/12D3KooWH7wFFqqbtsVnt6QVT4fDnwSAmowAmHW3NhZARLSKXaMa";
    let net = FakeNet::new(77, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let own = alice.core.set_own_node(&[DIRECT]).unwrap();
    let (_, alice_at_bob) = pair(&alice, &bob);
    let lists = |addrs: &'static [&'static str]| {
        let bob = &bob;
        move || {
            let row = bob.core.contact(alice_at_bob).unwrap();
            let signed = SignedContactCard::decode(row.card.as_slice()).unwrap();
            let card = ContactCard::decode(signed.card.as_slice()).unwrap();
            card.mailboxes.iter().any(|m| m.node_addrs == addrs)
        }
    };
    assert!(lists(&[DIRECT])());

    assert_eq!(alice.core.set_own_node(&[DIRECT, ONION]).unwrap(), own, "the helper keeps its node row");
    until("Bob has both addresses", 10, lists(&[DIRECT, ONION])).await;
    // To bootstrap from and to take as his own node, Bob sees the direct one only.
    let bootstrap = bob.core.contact_node_addrs().unwrap();
    assert!(bootstrap.contains(&DIRECT.to_string()) && !bootstrap.contains(&ONION.to_string()), "{bootstrap:?}");
    let offered = bob.core.offered_nodes(alice_at_bob).unwrap();
    assert!(offered.iter().any(|o| o.addr == DIRECT) && !offered.iter().any(|o| o.addr == ONION), "{offered:?}");

    alice.core.set_own_node(&[DIRECT]).unwrap();
    until("Bob has the direct address only", 10, lists(&[DIRECT])).await;
    alice.stop().await;
    bob.stop().await;
}

/// docs/TOR_PLAN.md T7: two fresh phones and no node. Their codes carry the
/// phones' own onion addresses, and contacts learn a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phones_own_addresses_replace_a_node() {
    use mesh_proto::{ContactCard, Message, SignedContactCard};
    let onion = |c: char| format!("/onion3/{}:4001", c.to_string().repeat(56));
    let net = FakeNet::new(78, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    for (p, c) in [(&alice, 'a'), (&bob, 'b')] {
        for n in p.core.nodes().unwrap() {
            p.core.remove_node(n.id).unwrap();
        }
        assert!(matches!(p.core.my_contact_card_qr(), Err(CoreError::NoMailboxNode)));
        assert!(p.core.set_device_onion(Some(&onion(c))).unwrap());
        assert!(!p.core.set_device_onion(Some(&onion(c))).unwrap(), "nothing new");
    }
    let (bob_id, alice_id) = pair(&alice, &bob);
    let card_at_bob = || {
        let row = bob.core.contact(alice_id).unwrap();
        ContactCard::decode(SignedContactCard::decode(row.card.as_slice()).unwrap().card.as_slice()).unwrap()
    };
    assert_eq!((card_at_bob().mailboxes.len(), card_at_bob().device_addrs), (0, vec![onion('a')]));
    alice.core.send_text(bob_id, "no servers", None).unwrap();
    until("Bob got it", 10, || texts(&bob.core, alice_id, false) == ["no servers"]).await;

    assert!(alice.core.set_device_onion(Some(&onion('d'))).unwrap());
    until("Bob has her new address", 10, || card_at_bob().device_addrs == [onion('d')]).await;
    alice.stop().await;
    bob.stop().await;
}

/// docs/TOR_PLAN.md T6: Bob keeps his mail on Alice's helper. When it moves,
/// her card tells him, he follows, and his own card tells her.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn we_follow_a_contacts_node() {
    use mesh_proto::{ContactCard, Message, SignedContactCard};
    const HELPER: &str = "p2p/12D3KooWH7wFFqqbtsVnt6QVT4fDnwSAmowAmHW3NhZARLSKXaMa";
    let old = format!("/ip4/172.16.2.102/tcp/4001/{HELPER}");
    let new = format!("/ip4/192.168.1.50/tcp/4001/{HELPER}");
    let onion = format!("/onion3/{}:4001/{HELPER}", "a".repeat(56));
    let net = FakeNet::new(79, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    alice.core.set_own_node(&[old.as_str(), onion.as_str()]).unwrap();
    for p in [&alice, &bob] {
        for n in p.core.nodes().unwrap().into_iter().filter(|n| n.kind != NodeKind::Own) {
            p.core.remove_node(n.id).unwrap();
        }
    }
    // Bob scans first: he has a code only once he has her helper.
    let (_, bob_id) = pair(&bob, &alice);
    let bobs_node = || {
        let nodes = bob.core.nodes().unwrap();
        assert_eq!((nodes.len(), nodes[0].kind), (1, NodeKind::Contact));
        (nodes[0].id, nodes[0].addrs())
    };
    let (id, addrs) = bobs_node();
    assert_eq!(addrs, [old, onion.clone()], "every address, not just the first");

    alice.core.set_own_node(&[new.as_str(), onion.as_str()]).unwrap();
    let moved = vec![new, onion];
    until("Bob follows", 10, || bobs_node() == (id, moved.clone())).await;
    until("Alice writes to Bob there", 10, || {
        let row = alice.core.contact(bob_id).unwrap();
        let signed = SignedContactCard::decode(row.card.as_slice()).unwrap();
        let card = ContactCard::decode(signed.card.as_slice()).unwrap();
        card.mailboxes.iter().any(|m| m.node_addrs == moved)
    })
    .await;
    alice.stop().await;
    bob.stop().await;
}

/// P11-d: a failed message can be sent again, and arrives once.
#[tokio::test]
async fn a_failed_message_is_sent_again_and_arrives_once() {
    let net = FakeNet::new(21, Faults::default());
    let alice = Peer::new(
        &net,
        "Alice",
        false,
        Store::open_in_memory(&[21; 32]).unwrap(),
        Config { max_age: Duration::from_millis(500), ..fast() },
    );
    let bob = Peer::new(&net, "Bob", false, Store::open_in_memory(&[22; 32]).unwrap(), fast());
    let (bob_id, alice_id) = pair(&alice, &bob);
    net.set_online(&bob.ik, false);

    let id = alice.core.send_text(bob_id, "second try", None).unwrap();
    until("failed", 10, || alice.core.message(&id).unwrap().unwrap().status == DeliveryStatus::Failed).await;

    net.set_online(&bob.ik, true);
    alice.core.resend(&id).unwrap();
    assert!(
        matches!(alice.core.resend(&id), Err(CoreError::CannotRetry(_))),
        "only a failed message can be retried"
    );
    until("delivered", 10, || all_at_least(&alice.core, bob_id, DeliveryStatus::Delivered)).await;
    assert_eq!(texts(&bob.core, alice_id, false), ["second try"]);
    alice.stop().await;
    bob.stop().await;
}

/// P11-d: deleting is local; a whole chat goes, the contact stays.
#[tokio::test]
async fn deleting_messages_and_chats_is_local() {
    let net = FakeNet::new(23, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let (bob_id, alice_id) = pair(&alice, &bob);
    let one = alice.core.send_text(bob_id, "one", None).unwrap();
    alice.core.send_text(bob_id, "two", None).unwrap();
    until("both delivered", 10, || texts(&bob.core, alice_id, false).len() == 2).await;

    alice.core.delete_message(&one).unwrap();
    assert!(matches!(alice.core.delete_message(&one), Err(CoreError::NoSuchMessage)));
    assert_eq!(texts(&alice.core, bob_id, true), ["two"]);
    assert_eq!(alice.core.delete_chat(bob_id).unwrap(), 1);
    assert!(alice.core.messages(bob_id).unwrap().is_empty());
    assert_eq!(texts(&bob.core, alice_id, false), ["one", "two"], "Bob keeps his copies");

    // The chat goes on as before.
    alice.core.send_text(bob_id, "three", None).unwrap();
    until("three", 10, || texts(&bob.core, alice_id, false).len() == 3).await;
    alice.stop().await;
    bob.stop().await;
}

/// Removing a contact takes the chat along and shuts them out; scanning
/// their code again starts over, and both sides can message.
#[tokio::test]
async fn a_removed_contact_can_be_added_again() {
    let net = FakeNet::new(26, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let (bob_id, alice_id) = pair(&alice, &bob);
    let hi = alice.core.send_text(bob_id, "hi", None).unwrap();
    until("hi", 10, || texts(&bob.core, alice_id, false).len() == 1).await;
    bob.core.send_text(alice_id, "hello", Some(hi)).unwrap();
    until("hello", 10, || texts(&alice.core, bob_id, false).len() == 1).await;
    let hello = alice.core.messages(bob_id).unwrap().into_iter().find(|m| !m.outgoing).unwrap();
    assert_eq!(hello.reply_to, Some(hi), "both sides know a message by the same id");
    alice.core.set_draft(bob_id, "typing").unwrap();
    alice.core.set_contact_muted(bob_id, true).unwrap();
    assert_eq!(alice.core.muted_contacts().unwrap(), [bob_id]);

    alice.core.block_contact(bob_id).unwrap();
    assert!(matches!(alice.core.remove_contact(bob_id), Err(CoreError::ContactBlocked)), "that would undo the block");
    alice.core.unblock_contact(bob_id).unwrap();

    until("the unblock card is out", 10, || alice.core.outbox_len().unwrap() == 0).await;

    assert!(!alice.core.remove_contact(bob_id).unwrap(), "we used no node of his");
    assert!(alice.core.contacts().unwrap().is_empty());
    assert!(alice.core.drafts().unwrap().is_empty() && alice.core.muted_contacts().unwrap().is_empty());
    assert!(matches!(alice.core.set_draft(bob_id, "late"), Err(CoreError::NoSuchContact)));
    assert!(matches!(alice.core.contact(bob_id), Err(CoreError::NoSuchContact)));
    assert!(matches!(alice.core.remove_contact(bob_id), Err(CoreError::NoSuchContact)));
    assert!(!alice.core.retired_locator_secrets().unwrap().is_empty(), "Bob's card no longer finds us");
    assert_eq!(texts(&bob.core, alice_id, false), ["hi"], "Bob keeps his copy");

    // Bob isn't told and writes on. Alice drops it: an error would leave it at
    // the head of his queue, and hold up everything after it for weeks.
    bob.core.send_text(alice_id, "anyone?", None).unwrap();
    until("Bob's message is out", 10, || bob.core.outbox_len().unwrap() == 0).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!alice.pump.is_finished(), "receiving it failed");
    assert!(alice.core.contacts().unwrap().is_empty(), "his app sending is no request");

    let bob_id = alice.core.add_contact(&bob.core.my_contact_card_qr().unwrap()).unwrap();
    assert!(alice.core.establish_session(bob_id, None).unwrap());
    assert!(alice.core.messages(bob_id).unwrap().is_empty(), "a new chat");
    // Bob writes first. He has a session with Alice that she deleted; her
    // card, sent on adding him, gives him one she can read.
    until("Alice's card is out", 10, || alice.core.outbox_len().unwrap() == 0).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    bob.core.send_text(alice_id, "welcome back", None).unwrap();
    until("Bob's message", 10, || texts(&alice.core, bob_id, false) == ["welcome back"]).await;
    alice.core.send_text(bob_id, "me again", None).unwrap();
    until("Alice's reply", 10, || texts(&bob.core, alice_id, false) == ["hi", "me again"]).await;
    alice.stop().await;
    bob.stop().await;
}

/// Alice removed Bob, who doesn't know. Scanning her code again asks her, as
/// for a stranger, and once she accepts both can message.
#[tokio::test]
async fn a_removed_contact_can_ask_again() {
    use mesh_proto::{ContactCard, Message, SignedContactCard};
    let net = FakeNet::new(27, Faults::default());
    let mut alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let (bob_id, alice_id) = pair(&alice, &bob);
    alice.core.send_text(bob_id, "hi", None).unwrap();
    until("hi", 10, || texts(&bob.core, alice_id, false).len() == 1).await;
    until("receipts are out", 10, || bob.core.outbox_len().unwrap() == 0).await;
    alice.core.remove_contact(bob_id).unwrap();
    // Cards carry whole seconds, and only a newer one counts.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    alice.drain_events();

    assert_eq!(bob.core.add_contact(&alice.core.my_contact_card_qr().unwrap()).unwrap(), alice_id, "still a contact there");
    assert!(bob.core.establish_session(alice_id, None).unwrap(), "a new session, which opens with his card");
    until("Bob's request", 10, || alice.core.contacts().unwrap().len() == 1).await;
    let c = alice.core.contacts().unwrap().remove(0);
    assert_eq!(c.state, ContactState::Request);
    assert_ne!(c.id, bob_id, "nothing meant for the old chat ends up in this one");
    assert!(alice.drain_events().iter().any(|e| matches!(e, Event::ContactRequest { contact, .. } if *contact == c.id)));

    alice.core.accept_contact(c.id).unwrap();
    bob.core.send_text(alice_id, "me again", None).unwrap();
    until("Bob's message", 10, || texts(&alice.core, c.id, false) == ["me again"]).await;
    alice.core.send_text(c.id, "welcome back", None).unwrap();
    until("Alice's reply", 10, || texts(&bob.core, alice_id, false) == ["hi", "welcome back"]).await;
    let secret = |signed: &[u8]| {
        let signed = SignedContactCard::decode(signed).unwrap();
        ContactCard::decode(signed.card.as_slice()).unwrap().locator_secret
    };
    let held = secret(&bob.core.contact(alice_id).unwrap().card);
    assert!(!alice.core.retired_locator_secrets().unwrap().iter().any(|old| old.as_slice() == held), "her current address");
    alice.stop().await;
    bob.stop().await;
}

/// Bob asked, and Alice deleted the request without an answer. His app goes on
/// sending on the session it has, which opens with her fallback key and so
/// would open again. None of that asks anew.
#[tokio::test]
async fn a_deleted_request_stays_deleted() {
    let net = FakeNet::new(29, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let alice_id = bob.core.add_contact(&alice.core.my_contact_card_qr().unwrap()).unwrap();
    bob.core.establish_session(alice_id, None).unwrap();
    until("Bob's request", 10, || alice.core.contacts().unwrap().len() == 1).await;
    alice.core.remove_contact(alice.core.contacts().unwrap()[0].id).unwrap();

    bob.core.set_display_name("Robert").unwrap();
    bob.core.send_text(alice_id, "hello?", None).unwrap();
    until("Bob's app sent it all", 10, || bob.core.outbox_len().unwrap() == 0).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!alice.pump.is_finished(), "receiving it failed");
    assert!(alice.core.contacts().unwrap().is_empty(), "nobody asked again");
    alice.stop().await;
    bob.stop().await;
}

/// Removing a contact also leaves the node we have from them, unless another
/// contact offers the same one.
#[tokio::test]
async fn removing_a_contact_leaves_their_node() {
    const HOME: &str = "/dns4/home.example/udp/4001/quic-v1/p2p/12D3KooWHome";
    let net = FakeNet::new(28, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let carol = Peer::mem(&net, "Carol");
    bob.core.add_paired_node(HOME).unwrap();
    carol.core.add_paired_node(HOME).unwrap();
    let (bob_id, _) = pair(&alice, &bob);
    let (carol_id, _) = pair(&alice, &carol);
    let node = alice.core.use_offered_node(bob_id, HOME).unwrap();
    let uses_it = || alice.core.nodes().unwrap().iter().any(|n| n.id == node);

    assert!(!alice.core.remove_contact(bob_id).unwrap());
    assert!(uses_it(), "Carol offers it too");
    assert!(alice.core.remove_contact(carol_id).unwrap());
    assert!(!uses_it());
    assert!(!alice.core.nodes().unwrap().is_empty(), "our other nodes stay");
    for p in [alice, bob, carol] {
        p.stop().await;
    }
}

/// So does blocking one: their node would go on seeing our address and when
/// we are online. The card our other contacts get doesn't name it any more.
#[tokio::test]
async fn blocking_a_contact_leaves_their_node() {
    const HOME: &str = "/dns4/home.example/udp/4001/quic-v1/p2p/12D3KooWHome";
    let net = FakeNet::new(29, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let carol = Peer::mem(&net, "Carol");
    bob.core.add_paired_node(HOME).unwrap();
    let (bob_id, _) = pair(&alice, &bob);
    let (carol_id, _) = pair(&alice, &carol);
    let node = alice.core.use_offered_node(bob_id, HOME).unwrap();
    let carol_knows = || carol.core.contact_node_addrs().unwrap().contains(&HOME.to_string());
    until("Carol learns of the node", 10, carol_knows).await;

    assert!(alice.core.block_contact(bob_id).unwrap());
    assert!(alice.core.nodes().unwrap().iter().all(|n| n.id != node));
    assert!(!alice.core.nodes().unwrap().is_empty(), "our other nodes stay");
    until("Carol forgets it", 10, || !carol_knows()).await;
    alice.core.unblock_contact(bob_id).unwrap();
    assert!(alice.core.nodes().unwrap().iter().all(|n| n.id != node), "unblocking doesn't take it again");
    assert!(!alice.core.block_contact(carol_id).unwrap(), "she offers no node");
    for p in [alice, bob, carol] {
        p.stop().await;
    }
}

/// P11-d: after unblocking, both sides can message again.
#[tokio::test]
async fn an_unblocked_contact_can_message_again() {
    let net = FakeNet::new(24, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let (bob_id, alice_id) = pair(&alice, &bob);
    alice.core.send_text(bob_id, "hi", None).unwrap();
    until("hi", 10, || texts(&bob.core, alice_id, false).len() == 1).await;

    alice.core.block_contact(bob_id).unwrap();
    alice.core.unblock_contact(bob_id).unwrap();
    assert_eq!(alice.core.contact(bob_id).unwrap().state, ContactState::Accepted);

    bob.core.send_text(alice_id, "still there?", None).unwrap();
    until("Bob's message", 10, || texts(&alice.core, bob_id, false) == ["still there?"]).await;
    alice.core.send_text(bob_id, "yes", None).unwrap();
    until("Alice's reply", 10, || texts(&bob.core, alice_id, false) == ["hi", "yes"]).await;
    alice.stop().await;
    bob.stop().await;
}

/// P12-d: when Bob's nodes change, Alice's copy of his card follows,
/// without Bob showing his code again.
#[tokio::test]
async fn contacts_learn_when_our_nodes_change() {
    const SECOND: &str = "/dns4/second.example/udp/4001/quic-v1/p2p/12D3KooWSecond";
    let net = FakeNet::new(25, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    let (bob_id, _alice_id) = pair(&alice, &bob);
    let bob_nodes = || alice.core.contact_node_addrs().unwrap();
    // Alice's card for Bob, as he made it when they paired.
    until("Alice has Bob's card", 10, || bob_nodes().contains(&NODE.to_string())).await;
    assert!(!bob_nodes().contains(&SECOND.to_string()));
    let card_at = |c: &MeshCore| c.contact(bob_id).unwrap().card_issued_at;
    let first = card_at(&alice.core);

    let second = bob.core.add_node(SECOND).unwrap();
    until("Alice learns Bob's new node", 10, || bob_nodes().contains(&SECOND.to_string())).await;
    assert!(card_at(&alice.core) >= first);

    bob.core.remove_node(second).unwrap();
    until("Alice forgets it", 10, || !bob_nodes().contains(&SECOND.to_string())).await;
    assert!(bob_nodes().contains(&NODE.to_string()), "the node Bob kept stays");
    alice.stop().await;
    bob.stop().await;
}

/// P12-c: with a node of our own, a contact's nodes are offered, not taken.
/// Only an address their card offers can be used.
#[tokio::test]
async fn contacts_nodes_are_offered_and_chosen() {
    const HOME: &str = "/dns4/home.example/udp/4001/quic-v1/p2p/12D3KooWHome";
    let net = FakeNet::new(26, Faults::default());
    let alice = Peer::mem(&net, "Alice");
    let bob = Peer::mem(&net, "Bob");
    bob.core.add_paired_node(HOME).unwrap(); // always-on: his card offers it
    let (bob_id, _) = pair(&alice, &bob);

    let offered = alice.core.offered_nodes(bob_id).unwrap();
    let home = offered.iter().find(|o| o.addr == HOME).expect("Bob's card offers his node");
    assert_eq!(home.availability, mesh_proto::availability::ALWAYS_ON);
    assert_eq!(home.node_id, None, "Alice has a node already: nothing taken");
    assert!(!alice.core.nodes().unwrap().iter().any(|n| n.addr == HOME));

    let id = alice.core.use_offered_node(bob_id, HOME).unwrap();
    assert_eq!(alice.core.offered_nodes(bob_id).unwrap().iter().find(|o| o.addr == HOME).unwrap().node_id, Some(id));
    assert!(alice.core.nodes().unwrap().iter().any(|n| n.id == id && n.kind == NodeKind::Contact));
    assert!(
        matches!(alice.core.use_offered_node(bob_id, "/dns4/evil.example/tcp/1/p2p/12D3KooWEvil"), Err(CoreError::Rejected(_))),
        "only what the card offers"
    );

    alice.core.remove_node(id).unwrap();
    assert_eq!(alice.core.offered_nodes(bob_id).unwrap().iter().find(|o| o.addr == HOME).unwrap().node_id, None);
    alice.stop().await;
    bob.stop().await;
}

/// P12-a: default nodes let a fresh install make a code, come last in our
/// cards, are added once (a removed one stays removed), and never change a
/// node the user already has.
#[tokio::test]
async fn default_nodes_fill_in_last_and_stay_removed() {
    const D1: &str = "/dns4/d1.example/udp/4001/quic-v1/p2p/12D3KooWDefaultOne";
    const OWN: &str = "/dns4/own.example/udp/4001/quic-v1/p2p/12D3KooWOwnNode";
    let card_nodes = |c: &MeshCore| -> Vec<String> {
        let (_, card) = mesh_crypto::decode_qr(&c.my_contact_card_qr().unwrap()).unwrap();
        card.mailboxes.into_iter().flat_map(|m| m.node_addrs).collect()
    };
    let core = MeshCore::open(Store::open_in_memory(&[0x31; 32]).unwrap(), Arc::new(Offline), fast()).unwrap();
    core.create_identity("New").unwrap();
    assert!(matches!(core.my_contact_card_qr(), Err(CoreError::NoMailboxNode)), "no node: no code");

    // A fresh install gets a working code from the defaults.
    assert_eq!(core.seed_default_nodes(&[D1, "/dns4/no-peer.example/tcp/1"]).unwrap(), 1, "no /p2p/: skipped");
    assert_eq!(card_nodes(&core), [D1]);
    assert_eq!(core.nodes().unwrap()[0].kind, NodeKind::Default);

    // Our own always-on node comes first; the default only fills in.
    core.add_paired_node(OWN).unwrap();
    assert_eq!(card_nodes(&core), [OWN, D1]);
    for n in 0..2 {
        core.add_paired_node(&format!("/dns4/p{n}.example/udp/4001/quic-v1/p2p/12D3KooWPaired{n}")).unwrap();
    }
    assert!(!card_nodes(&core).contains(&D1.to_string()), "three of our own: no default");

    // Added once: a default the user removed isn't added back.
    let d1 = core.nodes().unwrap().into_iter().find(|n| n.addr == D1).unwrap().id;
    core.remove_node(d1).unwrap();
    assert_eq!(core.seed_default_nodes(&[D1]).unwrap(), 0);
    assert!(!core.nodes().unwrap().iter().any(|n| n.addr == D1));

    // A node the user already has keeps its kind when it is also a default.
    assert_eq!(core.seed_default_nodes(&[OWN]).unwrap(), 1);
    assert_eq!(core.nodes().unwrap().into_iter().find(|n| n.addr == OWN).unwrap().kind, NodeKind::Paired);
    core.shutdown().await;
}
