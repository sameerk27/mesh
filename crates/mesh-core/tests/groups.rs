//! P9 group chats (PROTOCOL.md §5.5) over the in-memory fake network.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mesh_core::fake::{FakeNet, Faults};
use mesh_core::*;
use mesh_proto::{Message, MsgAck};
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
    pump: JoinHandle<()>,
}

impl Peer {
    fn new(net: &FakeNet, name: &str) -> Self {
        Self::with(net, name, fast(), true)
    }

    /// With our own `config`; `mailbox: false` means nothing is held for us
    /// while we're offline, so a send to us can fail.
    fn with(net: &FakeNet, name: &str, config: Config, mailbox: bool) -> Self {
        let store = Store::open_in_memory(&[0x5A; 32]).unwrap();
        let core = Arc::new(MeshCore::open(store, net.transport(), config).unwrap());
        core.create_identity(name).unwrap();
        core.add_node(NODE).unwrap();
        let ik = core.identity_key().unwrap();
        let mut rx = net.register(ik, mailbox);
        let c = core.clone();
        let pump = tokio::spawn(async move {
            while let Some(env) = rx.recv().await {
                // Shuffled delivery may bring an envelope we can't use yet;
                // the core holds what it can. Losses show up in the asserts.
                if let Err(e) = c.receive(&env) {
                    eprintln!("receive failed: {e}");
                }
            }
        });
        Self { core, ik, pump }
    }

    /// A phone without a node: only who has its address, from its card, gets
    /// through to it, and only while it is online.
    fn without_node(net: &FakeNet, name: &str, address: char) -> Self {
        let p = Self::with(net, name, fast(), false);
        for n in p.core.nodes().unwrap() {
            p.core.remove_node(n.id).unwrap();
        }
        p.move_to(net, address);
        p
    }

    /// Give this phone another address. Its contacts get to know it.
    fn move_to(&self, net: &FakeNet, address: char) {
        let address = format!("/onion3/{}:4001", address.to_string().repeat(56));
        self.core.set_device_onion(Some(&address)).unwrap();
        net.set_address(&self.ik, &address);
    }

    /// How our messages get to another member.
    fn reach(&self, g: GroupRef, other: &Peer) -> Reach {
        self.core.group_members(g).unwrap().into_iter().find(|m| m.identity_key == other.ik).expect("in the group").reach
    }

    async fn stop(self) {
        self.pump.abort();
        self.core.shutdown().await;
    }

    /// This core's local row for the group with wire ID `gid`.
    fn group(&self, gid: &GroupId) -> Option<GroupView> {
        self.core.groups().unwrap().into_iter().find(|g| &g.group_id == gid)
    }

    fn texts(&self, g: GroupRef) -> Vec<String> {
        self.core
            .group_messages(g)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.body {
                MessageBody::Text(t) => Some(t),
                _ => None,
            })
            .collect()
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

/// Every peer joined, with the same roster, epoch and state hash.
fn converged(peers: &[&Peer], gid: &GroupId, members: u32) -> bool {
    let views: Vec<Option<GroupView>> = peers.iter().map(|p| p.group(gid)).collect();
    let Some(Some(first)) = views.first() else { return false };
    views.iter().all(|v| {
        v.as_ref().is_some_and(|v| {
            v.state == GroupState::Joined
                && v.member_count == members
                && v.epoch == first.epoch
                && v.state_hash == first.state_hash
        })
    })
}

/// Converged, with nothing left to send.
fn settled(_net: &FakeNet, peers: &[&Peer], gid: &GroupId, members: u32) -> bool {
    converged(peers, gid, members) && peers.iter().all(|p| p.core.outbox_len().unwrap() == 0)
}

/// `admin` (who has every other peer as a contact) makes a group and
/// everyone accepts. Returns the group's wire ID and each peer's local ref.
async fn form_group(admin: &Peer, others: &[&Peer], name: &str) -> (GroupId, Vec<GroupRef>) {
    let mut ids = Vec::new();
    for p in others {
        let (id, _) = pair(admin, p);
        ids.push(id);
    }
    let g = admin.core.create_group(name, &ids).unwrap();
    let gid = admin.core.group(g).unwrap().group_id;
    for p in others {
        until("invite arrives", 30, || p.group(&gid).is_some_and(|v| v.state == GroupState::Invited)).await;
        let local = p.group(&gid).unwrap();
        assert_eq!(local.name, name);
        // The invite lists who is in the group before we join (§5.5.4 step 3).
        assert!(p.core.group_members(local.id).unwrap().iter().any(|m| m.identity_key == admin.ik));
        p.core.accept_group_invite(local.id).unwrap();
    }
    let all: Vec<&Peer> = std::iter::once(admin).chain(others.iter().copied()).collect();
    until("everyone joined", 60, || converged(&all, &gid, all.len() as u32)).await;
    let refs = all.iter().map(|p| p.group(&gid).unwrap().id).collect();
    (gid, refs)
}

/// BUILD_PLAN.md P9 "done when" 1, scaled: five cores, where only the
/// admin knows everyone; every core sends 40 messages while the fake net
/// shuffles delivery, drops sends and loses ACKs. Everyone ends with every
/// message once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_members_shuffled_no_loss_no_duplicates() {
    const N: usize = 40;
    let net = FakeNet::new(0x6E0, Faults { drop: 0.1, lost_ack: 0.1, reorder: 0.3 });
    let names = ["Alice", "Bob", "Carol", "Dave", "Erin"];
    let peers: Vec<Peer> = names.iter().map(|n| Peer::new(&net, n)).collect();
    let others: Vec<&Peer> = peers[1..].iter().collect();
    let (gid, refs) = form_group(&peers[0], &others, "Hikers").await;

    // Bob and Carol aren't contacts: each holds the other as a group peer,
    // invisible in the contact list and refused for 1:1 messages (§5.5.2).
    assert_eq!(peers[1].core.contacts().unwrap().len(), 1);
    let members = peers[1].core.group_members(refs[1]).unwrap();
    assert_eq!(members.len(), 5);
    let carol = members.iter().find(|m| m.identity_key == peers[2].ik).unwrap();
    assert!(!carol.is_contact && !carol.is_me && carol.display_name == "Carol");
    assert!(matches!(
        peers[1].core.send_text(carol.contact.unwrap(), "psst", None),
        Err(CoreError::ContactNotAccepted)
    ));

    let mut senders = Vec::new();
    for (i, p) in peers.iter().enumerate() {
        let (core, g, name) = (p.core.clone(), refs[i], names[i]);
        senders.push(tokio::spawn(async move {
            let mut ids = Vec::new();
            for k in 0..N {
                ids.push(core.send_group_text(g, &format!("{name} {k}"), None).unwrap());
                if k % 5 == 0 {
                    tokio::task::yield_now().await;
                }
            }
            ids
        }));
    }
    let mut sent = Vec::new();
    for s in senders {
        sent.push(s.await.unwrap());
    }

    let want: HashSet<String> = names.iter().flat_map(|n| (0..N).map(move |k| format!("{n} {k}"))).collect();
    until("every message everywhere", 120, || {
        peers.iter().zip(&refs).all(|(p, g)| p.texts(*g).len() >= want.len())
    })
    .await;
    for (p, g) in peers.iter().zip(&refs) {
        let texts = p.texts(*g);
        assert_eq!(texts.len(), want.len(), "duplicates");
        assert_eq!(texts.into_iter().collect::<HashSet<_>>(), want);
        let incoming = p.core.group_messages(*g).unwrap();
        // Incoming messages carry their author's name.
        assert!(incoming.iter().filter(|m| !m.outgoing && m.group.is_some()).all(|m| {
            matches!(m.body, MessageBody::System(_)) || m.sender_name.is_some()
        }));
    }

    // Delivery receipts go to each author and lift the aggregate status (§5.5.7).
    until("all delivered", 120, || {
        peers.iter().zip(&sent).all(|(p, ids)| {
            ids.iter().all(|id| {
                let s = p.core.message(id).unwrap().unwrap().status;
                s == DeliveryStatus::Delivered || s == DeliveryStatus::Read
            })
        })
    })
    .await;
    let per_member = peers[3].core.message_receipts(&sent[3][0]).unwrap();
    assert_eq!(per_member.len(), 4);
    assert!(per_member.iter().all(|(_, s)| *s == DeliveryStatus::Delivered));

    // Read receipts in a group, too.
    let last = peers[1].core.group_messages(refs[1]).unwrap().into_iter().rfind(|m| m.contact == peers[1].core.contacts().unwrap()[0].id).unwrap();
    peers[1].core.mark_group_read(refs[1], last.id).unwrap();
    until("Bob's read receipt", 60, || {
        peers[0].core.message_receipts(&last.id).unwrap().iter().any(|(_, s)| *s == DeliveryStatus::Read)
    })
    .await;
    assert!(net.stats().reordered > 50, "{:?}", net.stats());
    assert!(converged(&peers.iter().collect::<Vec<_>>(), &gid, 5));
    for p in peers {
        p.stop().await;
    }
}

/// §5.5.4 step 7: a removed member learns it, gets nothing afterwards, and
/// can't read what is sent after the removal with the sessions it kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removed_member_reads_nothing_after_removal() {
    let net = FakeNet::new(0xBAD, Faults::default());
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let c = Peer::new(&net, "Carol");
    let e = Peer::new(&net, "Erin");
    let (gid, refs) = form_group(&a, &[&b, &c, &e], "Book club").await;
    let (ga, gb, gc, ge) = (refs[0], refs[1], refs[2], refs[3]);

    net.set_capture(&e.ik, true);
    a.core.send_group_text(ga, "before", None).unwrap();
    until("everyone has 'before'", 30, || [(&b, gb), (&c, gc), (&e, ge)].iter().all(|(p, g)| p.texts(*g).contains(&"before".to_string()))).await;
    let old: Vec<Vec<u8>> =
        net.captured(&e.ik).iter().filter_map(|env| e.core.debug_open_group_envelope(env).unwrap()).collect();
    let old = old.first().expect("a group envelope for Erin").clone();
    let old_sid = String::from_utf8(mesh_proto::GroupCiphertext::decode(old.as_slice()).unwrap().session_id).unwrap();
    assert!(e.core.debug_decrypt_group(ge, &a.ik, &old_sid, &old).unwrap());
    net.set_capture(&e.ik, false);

    a.core.remove_group_member(ga, &e.ik).unwrap();
    until("Erin sees she was removed", 30, || e.group(&gid).is_some_and(|v| v.state == GroupState::Removed)).await;
    until("the rest converge", 30, || converged(&[&a, &b, &c], &gid, 3)).await;
    assert!(e.core.group_messages(ge).unwrap().iter().any(|m| m.body == MessageBody::System("Alice removed you".into())));
    assert!(matches!(e.core.send_group_text(ge, "let me in", None), Err(CoreError::NotInGroup)));

    net.set_capture(&b.ik, true);
    a.core.send_group_text(ga, "after from Alice", None).unwrap();
    b.core.send_group_text(gb, "after from Bob", None).unwrap();
    c.core.send_group_text(gc, "after from Carol", None).unwrap();
    for (p, g) in [(&a, ga), (&b, gb), (&c, gc)] {
        until("the rest get 'after'", 30, || p.texts(g).iter().filter(|t| t.starts_with("after")).count() == 3).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(e.texts(ge).iter().all(|t| !t.starts_with("after")), "{:?}", e.texts(ge));

    // Alice rotated on the removal: her new session isn't the one Erin holds.
    let new: Vec<Vec<u8>> = net
        .captured(&b.ik)
        .iter()
        .filter_map(|env| b.core.debug_open_group_envelope(env).unwrap())
        .filter(|gct| {
            let x = mesh_proto::GroupCiphertext::decode(gct.as_slice()).unwrap();
            b.core.debug_decrypt_group(gb, &a.ik, &String::from_utf8(x.session_id).unwrap(), gct).unwrap()
        })
        .collect();
    let new = new.first().expect("Alice's post-removal message to Bob").clone();
    let new_sid = String::from_utf8(mesh_proto::GroupCiphertext::decode(new.as_slice()).unwrap().session_id).unwrap();
    assert_ne!(new_sid, old_sid);
    assert!(!e.core.debug_decrypt_group(ge, &a.ik, &old_sid, &new).unwrap());
    assert!(!e.core.debug_decrypt_group(ge, &a.ik, &new_sid, &new).unwrap());

    for p in [a, b, c, e] {
        p.stop().await;
    }
}

/// §5.5.3: two admins commit on the same epoch; the smaller commit hash
/// wins everywhere, the loser re-issues, and every core ends on one state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_commits_converge() {
    let net = FakeNet::new(0xF0, Faults { drop: 0.0, lost_ack: 0.0, reorder: 0.3 });
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let c = Peer::new(&net, "Carol");
    let (gid, refs) = form_group(&a, &[&b, &c], "Plans").await;
    let (ga, gb) = (refs[0], refs[1]);
    a.core.set_group_role(ga, &b.ik, GroupRole::Admin).unwrap();
    until("Bob is an admin everywhere", 30, || {
        converged(&[&a, &b, &c], &gid, 3) && b.group(&gid).unwrap().role == Some(GroupRole::Admin)
    })
    .await;
    let epoch = a.group(&gid).unwrap().epoch;

    // Bob is asleep while Alice commits, so both build on the same epoch.
    net.set_online(&b.ik, false);
    a.core.rename_group(ga, "Alice's plans").unwrap();
    b.core.rename_group(gb, "Bob's plans").unwrap();
    a.core.remove_group_member(ga, &c.ik).ok();
    net.set_online(&b.ik, true);

    until("one state everywhere", 60, || settled(&net, &[&a, &b], &gid, 2)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(settled(&net, &[&a, &b], &gid, 2));
    let (va, vb) = (a.group(&gid).unwrap(), b.group(&gid).unwrap());
    assert_eq!(va.name, vb.name);
    assert!(va.epoch >= epoch + 2);
    until("Carol learns she was removed", 30, || c.group(&gid).unwrap().state == GroupState::Removed).await;
    // Both renames survived as commits, in some order.
    for p in [&a, &b] {
        let lines: Vec<String> = p
            .core
            .group_messages(p.group(&gid).unwrap().id)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.body {
                MessageBody::System(t) => Some(t),
                _ => None,
            })
            .collect();
        assert!(lines.iter().any(|l| l.contains("Alice's plans")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("Bob's plans")), "{lines:?}");
    }
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// Two admins commit on the same epoch with all three members online and
/// shuffled delivery: every core still ends on one state hash.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_commits_converge_three_ways() {
    let net = FakeNet::new(0xF1, Faults { drop: 0.05, lost_ack: 0.05, reorder: 0.5 });
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let c = Peer::new(&net, "Carol");
    let (gid, refs) = form_group(&a, &[&b, &c], "Race").await;
    a.core.set_group_role(refs[0], &b.ik, GroupRole::Admin).unwrap();
    until("Bob is an admin", 30, || converged(&[&a, &b, &c], &gid, 3) && b.group(&gid).unwrap().role.is_some_and(|r| r == GroupRole::Admin)).await;
    let epoch = a.group(&gid).unwrap().epoch;
    for round in 0..3 {
        a.core.rename_group(refs[0], &format!("A{round}")).unwrap();
        b.core.rename_group(refs[1], &format!("B{round}")).unwrap();
    }
    until("one state everywhere", 60, || {
        settled(&net, &[&a, &b, &c], &gid, 3) && a.group(&gid).unwrap().epoch >= epoch + 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(settled(&net, &[&a, &b, &c], &gid, 3));
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// §5.5.5: a message that overtakes its key waits for it, then shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn message_before_its_key_waits_for_it() {
    let net = FakeNet::new(0xD, Faults::default());
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let c = Peer::new(&net, "Carol");
    let (_, refs) = form_group(&a, &[&b, &c], "Order").await;

    net.hold(&c.ik);
    b.core.send_group_text(refs[1], "key comes second", None).unwrap();
    until("Bob's key and message to Carol are held", 30, || net.held(&c.ik) >= 2).await;
    let mut events = c.core.subscribe();
    net.release(&c.ik, true);
    until("Carol shows it", 30, || c.texts(refs[2]).contains(&"key comes second".to_string())).await;
    // The row is committed before the core emits its events (they go out
    // once the store lock is released), so wait for the event itself rather
    // than draining whatever happens to be queued already.
    let mut shown = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        match events.try_recv() {
            Ok(Event::Message(m)) => {
                assert_eq!(m.group, Some(refs[2]));
                assert_eq!(m.sender_name.as_deref(), Some("Bob"));
                shown += 1;
            }
            Ok(_) => {}
            Err(_) if shown > 0 => break,
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
    // Anything still in flight would be a duplicate.
    tokio::time::sleep(Duration::from_millis(200)).await;
    while let Ok(ev) = events.try_recv() {
        if matches!(ev, Event::Message(_)) {
            shown += 1;
        }
    }
    assert_eq!(shown, 1);
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// §5.5.2: a contact whose card lacks the groups bit (an older app) can't
/// be put in a group.
#[tokio::test]
async fn contacts_without_groups_are_refused() {
    use mesh_crypto::{DeviceKey, IdentityKey, OlmAccount, encode_qr, sign_card};
    use mesh_proto::{ContactCard, MailboxRef, PROTOCOL_VERSION};

    let net = FakeNet::new(0xE, Faults::default());
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let (bob, _) = pair(&a, &b);

    let ik = IdentityKey::generate();
    let mut olm = OlmAccount::new();
    let fallback = olm.rotate_fallback_key();
    let card = ContactCard {
        version: PROTOCOL_VERSION,
        identity_key: ik.public().to_vec(),
        display_name: "Old phone".into(),
        device_key: DeviceKey::generate().public().to_vec(),
        olm_curve25519: olm.curve25519().to_vec(),
        olm_ed25519: olm.ed25519().to_vec(),
        fallback_key: fallback.to_vec(),
        locator_secret: vec![3; 32],
        mailboxes: vec![MailboxRef { node_addrs: vec![NODE.into()], inbox_id: vec![1; 32], availability: 0 }],
        issued_at: 1,
        features: 0,
        device_addrs: vec![],
        invite_pass: vec![],
    };
    let old = a.core.add_contact(&encode_qr(&sign_card(&ik, &card).unwrap())).unwrap();

    assert!(matches!(a.core.create_group("x", &[bob, old]), Err(CoreError::NoGroupSupport)));
    assert!(a.core.groups().unwrap().is_empty(), "nothing created");
    let g = a.core.create_group("x", &[bob]).unwrap();
    assert!(matches!(a.core.invite_to_group(g, &[old]), Err(CoreError::NoGroupSupport)));
    // Nobody has joined yet, so there is no one to send to.
    assert!(matches!(a.core.send_group_text(g, "hello?", None), Err(CoreError::GroupEmpty)));
    // Only admins invite.
    let gid = a.core.group(g).unwrap().group_id;
    until("invite arrives", 30, || b.group(&gid).is_some()).await;
    let gb = b.group(&gid).unwrap().id;
    b.core.accept_group_invite(gb).unwrap();
    until("Bob joined", 30, || converged(&[&a, &b], &gid, 2)).await;
    assert!(matches!(b.core.invite_to_group(gb, &[b.core.contacts().unwrap()[0].id]), Err(CoreError::NotGroupAdmin)));
    assert!(matches!(b.core.rename_group(gb, "mine"), Err(CoreError::NotGroupAdmin)));
    // A member may leave; the group goes on with the admin.
    b.core.leave_group(gb).unwrap();
    assert_eq!(b.core.group(gb).unwrap().state, GroupState::Left);
    until("Alice sees Bob leave", 30, || a.core.group(g).unwrap().member_count == 1).await;
    for p in [a, b] {
        p.stop().await;
    }
}

/// §5.2 / R6: a member's fallback key rotation reaches the group as an
/// `update_card` commit; everyone applies it and ends on one state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fallback_rotation_updates_our_group_card() {
    let net = FakeNet::new(0x5EED, Faults::default());
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let c = Peer::new(&net, "Carol");
    let (gid, refs) = form_group(&a, &[&b, &c], "Keys").await;
    let epoch = a.group(&gid).unwrap().epoch;
    let hash = a.group(&gid).unwrap().state_hash;

    b.core.rotate_fallback_key_now().unwrap();
    until("everyone applied Bob's new card", 30, || {
        converged(&[&a, &b, &c], &gid, 3) && a.group(&gid).unwrap().epoch == epoch + 1
    })
    .await;
    assert_ne!(a.group(&gid).unwrap().state_hash, hash, "the roster now holds Bob's new card");
    // The group still works.
    b.core.send_group_text(refs[1], "new keys, same group", None).unwrap();
    until("Alice shows it", 30, || a.texts(refs[0]).contains(&"new keys, same group".to_string())).await;
    until("Carol shows it", 30, || c.texts(refs[2]).contains(&"new keys, same group".to_string())).await;
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// Removing a contact leaves the groups we share alone: what they wrote
/// stays, and both keep writing there, but they are no contact any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_a_contact_keeps_shared_groups() {
    let net = FakeNet::new(0xDE1, Faults::default());
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let (_, refs) = form_group(&a, &[&b], "Still here").await;
    b.core.send_group_text(refs[1], "before", None).unwrap();
    until("before", 30, || a.texts(refs[0]).contains(&"before".to_string())).await;

    let bob = a.core.contacts().unwrap()[0].id;
    a.core.remove_contact(bob).unwrap();
    assert!(a.core.contacts().unwrap().is_empty());
    assert!(matches!(a.core.send_text(bob, "psst", None), Err(CoreError::ContactNotAccepted)));
    assert!(a.texts(refs[0]).contains(&"before".to_string()), "group history stays");

    a.core.send_group_text(refs[0], "from Alice", None).unwrap();
    b.core.send_group_text(refs[1], "from Bob", None).unwrap();
    until("Bob shows it", 30, || b.texts(refs[1]).contains(&"from Alice".to_string())).await;
    until("Alice shows it", 30, || a.texts(refs[0]).contains(&"from Bob".to_string())).await;

    // Bob still has Alice as a contact, so his app sends her his new cards.
    // That is no contact request.
    b.core.set_display_name("Robert").unwrap();
    until("the group has his new name", 30, || {
        a.core.group_members(refs[0]).unwrap().iter().any(|m| m.display_name == "Robert") && b.core.outbox_len().unwrap() == 0
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(a.core.contacts().unwrap().is_empty(), "nobody asked");

    // Scanning his code makes him a contact again, and tells him where Alice
    // is now: her address changed when she removed him.
    let secret = |signed: &[u8]| {
        let signed = mesh_proto::SignedContactCard::decode(signed).unwrap();
        mesh_proto::ContactCard::decode(signed.card.as_slice()).unwrap().locator_secret
    };
    let alice_at_bob = b.core.contacts().unwrap()[0].id;
    let before = secret(&b.core.contact(alice_at_bob).unwrap().card);
    assert!(a.core.retired_locator_secrets().unwrap().iter().any(|old| old.as_slice() == before));
    assert_eq!(a.core.add_contact(&b.core.my_contact_card_qr().unwrap()).unwrap(), bob);
    a.core.establish_session(bob, None).unwrap();
    until("Bob has her new card", 30, || secret(&b.core.contact(alice_at_bob).unwrap().card) != before).await;
    a.core.send_text(bob, "psst", None).unwrap();
    until("Bob reads it", 30, || b.core.messages(alice_at_bob).unwrap().iter().any(|m| m.body == MessageBody::Text("psst".into()))).await;
    for p in [a, b] {
        p.stop().await;
    }
}

/// An invite doesn't outlive the contact: who we removed can't join by it any
/// more, and an invite from someone we removed or blocked can still be declined.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invites_and_removed_contacts() {
    let net = FakeNet::new(0xDE2, Faults::default());
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let c = Peer::new(&net, "Carol");
    // Bob stays known to Alice through this group.
    form_group(&a, &[&b], "Shared").await;
    let bob = a.core.contacts().unwrap()[0].id;
    let (carol, alice_at_carol) = pair(&a, &c);
    let mut gids = Vec::new();
    for name in ["One", "Two", "Three"] {
        let g = a.core.create_group(name, &[bob, carol]).unwrap();
        gids.push((g, a.core.group(g).unwrap().group_id));
    }
    let invited = |p: &Peer| gids.iter().all(|(_, gid)| p.group(gid).is_some_and(|g| g.state == GroupState::Invited));
    until("the invites arrive", 30, || invited(&b) && invited(&c)).await;

    a.core.remove_contact(bob).unwrap();
    let (one, gid) = gids[0];
    b.core.accept_group_invite(b.group(&gid).unwrap().id).unwrap();
    until("Bob's answer is out", 30, || b.core.outbox_len().unwrap() == 0).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(a.core.group(one).unwrap().member_count, 1, "Bob isn't let in");

    let decline = |i: usize| {
        let g = c.group(&gids[i].1).unwrap().id;
        c.core.decline_group_invite(g).unwrap();
        assert_eq!(c.core.group(g).unwrap().state, GroupState::Declined);
    };
    c.core.block_contact(alice_at_carol).unwrap();
    decline(0);
    c.core.unblock_contact(alice_at_carol).unwrap();
    c.core.remove_contact(alice_at_carol).unwrap();
    decline(1);
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// Carol declined, removed Alice, and later added her back. Alice's next
/// invite to the same group is answered to her, and works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invited_again_after_a_new_start() {
    let net = FakeNet::new(0xDE3, Faults::default());
    let a = Peer::new(&net, "Alice");
    let c = Peer::new(&net, "Carol");
    let (carol, alice) = pair(&a, &c);
    let g = a.core.create_group("Again", &[carol]).unwrap();
    let gid = a.core.group(g).unwrap().group_id;
    let invited = || c.group(&gid).is_some_and(|v| v.state == GroupState::Invited);
    until("the invite arrives", 30, invited).await;
    let local = c.group(&gid).unwrap().id;
    c.core.decline_group_invite(local).unwrap();
    let quiet = || a.core.outbox_len().unwrap() == 0 && c.core.outbox_len().unwrap() == 0;
    until("her answer is out", 30, quiet).await;

    c.core.remove_contact(alice).unwrap();
    assert!(matches!(c.core.contact(alice), Err(CoreError::NoSuchContact)), "no group needs her");
    let alice = c.core.add_contact(&a.core.my_contact_card_qr().unwrap()).unwrap();
    c.core.establish_session(alice, None).unwrap();
    until("Alice has Carol's card", 30, quiet).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    a.core.invite_to_group(g, &[carol]).unwrap();
    until("the second invite arrives", 30, invited).await;
    c.core.accept_group_invite(local).unwrap();
    until("Carol joined", 30, || converged(&[&a, &c], &gid, 2)).await;
    for p in [a, c] {
        p.stop().await;
    }
}

/// An invite that never got out goes with the contact.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiting_invite_goes_with_the_contact() {
    let net = FakeNet::new(0xDE4, Faults::default());
    let a = Peer::new(&net, "Alice");
    let d = Peer::with(&net, "Dave", fast(), false);
    let (dave, _) = pair(&a, &d);
    net.set_online(&d.ik, false);
    a.core.create_group("Late", &[dave]).unwrap();
    assert!(a.core.outbox_len().unwrap() > 0);
    a.core.remove_contact(dave).unwrap();
    assert_eq!(a.core.outbox_len().unwrap(), 0);
    assert!(matches!(a.core.contact(dave), Err(CoreError::NoSuchContact)));
    for p in [a, d] {
        p.stop().await;
    }
}

/// Leaving a removed contact's node takes our group inboxes there along, so
/// the group gets our card without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn groups_learn_that_we_left_a_node() {
    const HOME: &str = "/dns4/home.example/udp/4001/quic-v1/p2p/12D3KooWHome";
    let net = FakeNet::new(0xDE5, Faults::default());
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let c = Peer::new(&net, "Carol");
    b.core.add_paired_node(HOME).unwrap();
    let (bob, _) = pair(&a, &b);
    a.core.use_offered_node(bob, HOME).unwrap();
    let (gid, _) = form_group(&a, &[&c], "Moved").await;
    let epoch = a.group(&gid).unwrap().epoch;
    assert!(a.core.remove_contact(bob).unwrap(), "his node goes");
    until("Carol has the new card", 30, || {
        converged(&[&a, &c], &gid, 2) && c.group(&gid).unwrap().epoch == epoch + 1
    })
    .await;
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// docs/TOR_PLAN.md T7: our phone's own address is for contacts. A group's
/// members never get it, with a node or without.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn groups_never_get_our_phones_address() {
    use mesh_proto::{ContactCard, Message, SignedGroupCard};
    let net = FakeNet::new(0x7072, Faults::default());
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let c = Peer::new(&net, "Carol");
    b.core.set_device_onion(Some(&format!("/onion3/{}:4001", "b".repeat(56)))).unwrap();
    let (_, refs) = form_group(&a, &[&b, &c], "Not contacts").await;
    let members = c.core.group_members(refs[2]).unwrap();
    let bob = members.iter().find(|m| m.identity_key == b.ik && !m.is_contact).expect("Bob is no contact of Carol's");
    let bob_at_carol = c.core.contact(bob.contact.unwrap()).unwrap();
    let signed = SignedGroupCard::decode(bob_at_carol.card.as_slice()).unwrap();
    let card = ContactCard::decode(signed.card.as_slice()).unwrap();
    assert_eq!((card.mailboxes.len(), card.device_addrs.len()), (1, 0));

    for n in b.core.nodes().unwrap() {
        b.core.remove_node(n.id).unwrap();
    }
    // His card names no way to him now: who can't reach him goes through Alice.
    let card = |p: &Peer, g: GroupRef| p.core.debug_group_card(g, &b.ik).unwrap().unwrap();
    until("they have his new card", 30, || card(&a, refs[0]).mailboxes.is_empty() && card(&c, refs[2]).mailboxes.is_empty()).await;
    assert!(card(&a, refs[0]).device_addrs.is_empty() && card(&c, refs[2]).device_addrs.is_empty());
    let alice = b.core.contacts().unwrap()[0].id;
    b.core.create_group("No node", &[alice]).unwrap();

    // Without either, nobody could reach him.
    b.core.set_device_onion(None).unwrap();
    assert!(matches!(b.core.create_group("Alone", &[alice]), Err(CoreError::NoMailboxNode)));
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// R6: a member's rename reaches the group as an `update_card` commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rename_updates_our_group_card() {
    let net = FakeNet::new(0x2A3E, Faults::default());
    let a = Peer::new(&net, "Alice");
    let b = Peer::new(&net, "Bob");
    let c = Peer::new(&net, "Carol");
    let (gid, refs) = form_group(&a, &[&b, &c], "Names").await;
    let epoch = a.group(&gid).unwrap().epoch;
    b.core.set_display_name("Robert").unwrap();
    until("everyone applied Bob's new card", 30, || {
        converged(&[&a, &b, &c], &gid, 3) && a.group(&gid).unwrap().epoch == epoch + 1
    })
    .await;
    let names: Vec<String> = c.core.group_members(refs[2]).unwrap().into_iter().map(|m| m.display_name).collect();
    assert!(names.contains(&"Robert".to_string()), "{names:?}");
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// P11-d: a group message that failed for one member goes again to that
/// member only, and nobody ends up with two copies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_group_message_goes_again_to_whoever_missed_it() {
    let net = FakeNet::new(31, Faults::default());
    let alice = Peer::with(&net, "Alice", Config { max_age: Duration::from_millis(500), ..fast() }, true);
    let bob = Peer::new(&net, "Bob");
    // No mailbox: while Carol is offline, her copy fails instead of waiting.
    let carol = Peer::with(&net, "Carol", fast(), false);
    let (gid, refs) = form_group(&alice, &[&bob, &carol], "trip").await;
    let all = [&alice, &bob, &carol];
    until("settled", 30, || settled(&net, &all, &gid, 3)).await;

    net.set_online(&carol.ik, false);
    let id = alice.core.send_group_text(refs[0], "meet at 8", None).unwrap();
    until("Bob has it", 10, || bob.texts(refs[1]) == ["meet at 8"]).await;
    let carol_at_alice = alice.core.contacts().unwrap().into_iter().find(|c| c.identity_key == carol.ik).unwrap().id;
    until("failed for Carol", 10, || {
        alice.core.message_receipts(&id).unwrap().contains(&(carol_at_alice, DeliveryStatus::Failed))
    })
    .await;

    net.set_online(&carol.ik, true);
    alice.core.resend(&id).unwrap();
    until("Carol has it", 10, || carol.texts(refs[2]) == ["meet at 8"]).await;
    until("delivered to all", 10, || {
        alice.core.message_receipts(&id).unwrap().iter().all(|(_, s)| *s != DeliveryStatus::Failed && *s != DeliveryStatus::Queued)
    })
    .await;
    assert_eq!(bob.texts(refs[1]), ["meet at 8"], "Bob got no second copy");
    assert!(matches!(alice.core.resend(&id), Err(CoreError::CannotRetry(_))), "nothing left to retry");
    for p in [alice, bob, carol] {
        p.stop().await;
    }
}

/// §5.6 in a group: everyone may react, only the author changes a message,
/// only an admin sets the timer, and whoever was away catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_reach_the_whole_group() {
    let net = FakeNet::new(33, Faults::default());
    let (alice, bob, carol) = (Peer::new(&net, "Alice"), Peer::new(&net, "Bob"), Peer::new(&net, "Carol"));
    let (gid, refs) = form_group(&alice, &[&bob, &carol], "trip").await;
    let all = [&alice, &bob, &carol];
    until("settled", 30, || settled(&net, &all, &gid, 3)).await;
    assert!(all.iter().all(|p| p.group(&gid).unwrap().supports_changes));

    let id = alice.core.send_group_text(refs[0], "meet at 8", None).unwrap();
    until("everyone has it", 10, || bob.core.message(&id).unwrap().is_some() && carol.core.message(&id).unwrap().is_some()).await;
    net.set_online(&carol.ik, false);
    bob.core.react(&id, "👍").unwrap();
    assert!(matches!(bob.core.edit(&id, "meet at 9"), Err(CoreError::CannotChange(_))));
    alice.core.edit(&id, "meet at 9").unwrap();
    net.set_online(&carol.ik, true);
    let body = |p: &Peer, id: &MessageId| p.core.message(id).unwrap().unwrap().body;
    for p in &all {
        until("edited, with the reaction", 20, || {
            let m = p.core.message(&id).unwrap().unwrap();
            m.edited && m.body == MessageBody::Text("meet at 9".into()) && m.reactions.len() == 1
        })
        .await;
    }
    let seen = carol.core.message(&id).unwrap().unwrap().reactions;
    assert_eq!((seen[0].name.as_str(), seen[0].emoji.as_str()), ("Bob", "👍"));

    assert!(matches!(bob.core.set_timer(-refs[1], 3600), Err(CoreError::NotGroupAdmin)));
    alice.core.set_timer(-refs[0], 3600).unwrap();
    until("the timer is set", 10, || bob.core.timer(-refs[1]).unwrap() == 3600 && carol.core.timer(-refs[2]).unwrap() == 3600).await;
    let brief = bob.core.send_group_text(refs[1], "soon gone", None).unwrap();
    until("it has a time", 10, || carol.core.message(&brief).unwrap().is_some_and(|m| m.expires_at_ms.is_some())).await;

    alice.core.delete_for_everyone(&id).unwrap();
    for p in &all {
        until("deleted", 10, || body(p, &id) == MessageBody::Deleted).await;
    }
    for p in [alice, bob, carol] {
        p.stop().await;
    }
}

/// What Alice calls Bob stands wherever she sees his name, and nowhere else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nickname_shows_in_groups() {
    let net = FakeNet::new(36, Faults::default());
    let alice = Peer::new(&net, "Alice");
    let bob = Peer::new(&net, "Bob");
    let carol = Peer::new(&net, "Carol");
    let (gid, refs) = form_group(&alice, &[&bob, &carol], "trip").await;
    until("settled", 30, || settled(&net, &[&alice, &bob, &carol], &gid, 3)).await;
    let bob_at_alice = alice.core.contacts().unwrap().into_iter().find(|c| c.identity_key == bob.ik).unwrap().id;
    alice.core.set_nickname(bob_at_alice, "Bobby").unwrap();

    let id = bob.core.send_group_text(refs[1], "hi", None).unwrap();
    for (p, name) in [(&alice, "Bobby"), (&carol, "Bob")] {
        until("it is there", 10, || p.core.message(&id).unwrap().is_some()).await;
        assert_eq!(p.core.message(&id).unwrap().unwrap().sender_name.as_deref(), Some(name));
    }
    let member = |p: &Peer, g: GroupRef| {
        let m = p.core.group_members(g).unwrap().into_iter().find(|m| m.identity_key == bob.ik).unwrap();
        (m.display_name, m.own_name)
    };
    assert_eq!(member(&alice, refs[0]), ("Bobby".into(), Some("Bob".into())));
    assert_eq!(member(&carol, refs[2]), ("Bob".into(), None));

    alice.core.set_group_role(refs[0], &bob.ik, GroupRole::Admin).unwrap();
    for (p, g, line) in [(&alice, refs[0], "You made Bobby an admin"), (&carol, refs[2], "Alice made Bob an admin")] {
        until(line, 10, || {
            p.core.group_messages(g).unwrap().iter().any(|m| matches!(&m.body, MessageBody::System(t) if t == line))
        })
        .await;
    }
    for p in [alice, bob, carol] {
        p.stop().await;
    }
}

/// Whom `text` means at `piece`, as the app would say it.
fn mention(who: &Peer, text: &str, piece: &str) -> NewMention {
    let start = text.find(piece).expect("in the text");
    NewMention { identity_key: who.ik, start, end: start + piece.len() }
}

/// §5.5.13: everyone learns which member a message means, also from a caption,
/// an edit and a copy that is sent again; a contact's chat knows no mentions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_says_whom_it_means() {
    let net = FakeNet::new(35, Faults::default());
    let alice = Peer::with(&net, "Alice", Config { max_age: Duration::from_millis(500), ..fast() }, true);
    let bob = Peer::new(&net, "Bob");
    let carol = Peer::with(&net, "Carol", fast(), false);
    let stranger = Peer::new(&net, "Mallory");
    let (gid, refs) = form_group(&alice, &[&bob, &carol], "trip").await;
    until("settled", 30, || settled(&net, &[&alice, &bob, &carol], &gid, 3)).await;
    // Who `p` sees meant, and in which words.
    let meant = |p: &Peer, id: &MessageId| -> Vec<([u8; 32], bool, String)> {
        let m = p.core.message(id).unwrap().unwrap();
        let text = match &m.body {
            MessageBody::Text(t) => t.clone(),
            MessageBody::Media(x) => x.caption.clone(),
            _ => String::new(),
        };
        m.mentions.iter().map(|x| (x.identity_key, x.contact == 0, text[x.start..x.end].to_string())).collect()
    };

    // Carol's copy fails and goes again. She and Bob aren't contacts.
    net.set_online(&carol.ik, false);
    let text = "Zoë? @Carol, ask @Bob. Not @Mallory or @Alice";
    let who = [
        mention(&bob, text, "@Bob"),
        mention(&carol, text, "@Carol"),
        mention(&stranger, text, "@Mallory"),
        mention(&alice, text, "@Alice"),
    ];
    let id = alice.core.send_group_text_with(refs[0], text, None, &who).unwrap();
    let (at_carol, at_bob) = ((carol.ik, "@Carol".to_string()), (bob.ik, "@Bob".to_string()));
    let seen_by = |me: &Peer| vec![(at_carol.0, me.ik == carol.ik, at_carol.1.clone()), (at_bob.0, me.ik == bob.ik, at_bob.1.clone())];
    assert_eq!(meant(&alice, &id), seen_by(&alice), "in the order of the text, and only members");
    until("Bob has it", 10, || bob.core.message(&id).unwrap().is_some()).await;
    assert_eq!(meant(&bob, &id), seen_by(&bob));
    until("failed for Carol", 10, || {
        alice.core.message_receipts(&id).unwrap().iter().any(|(_, s)| *s == DeliveryStatus::Failed)
    })
    .await;
    net.set_online(&carol.ik, true);
    alice.core.resend(&id).unwrap();
    until("Carol has it", 10, || carol.core.message(&id).unwrap().is_some()).await;
    assert_eq!(meant(&carol, &id), seen_by(&carol));

    // An edit says it anew. The same words change nothing, unless they mean
    // somebody they didn't mean before.
    alice.core.edit(&id, text).unwrap();
    alice.core.edit_with(&id, text, &who[..1]).unwrap();
    assert_eq!(meant(&alice, &id).len(), 2);
    assert!(!alice.core.message(&id).unwrap().unwrap().edited);
    let forwarded = alice.core.send_group_text(refs[0], "@Bob", None).unwrap();
    until("Bob has that too", 10, || bob.core.message(&forwarded).unwrap().is_some()).await;
    assert_eq!(meant(&bob, &forwarded), []);
    alice.core.edit_with(&forwarded, "@Bob", &[mention(&bob, "@Bob", "@Bob")]).unwrap();
    until("it means him now", 10, || meant(&bob, &forwarded) == [(bob.ik, true, "@Bob".to_string())]).await;
    alice.core.edit_with(&id, "@Bob only", &[mention(&bob, "@Bob only", "@Bob")]).unwrap();
    for p in [&alice, &bob, &carol] {
        until("edited", 10, || meant(p, &id) == [(bob.ik, p.ik == bob.ik, "@Bob".to_string())]).await;
    }
    alice.core.delete_for_everyone(&id).unwrap();
    until("deleted", 10, || meant(&bob, &id).is_empty()).await;

    // A photo's caption.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("p.webp");
    std::fs::write(&file, vec![7u8; 5000]).unwrap();
    let caption = "you, @Carol!";
    let meta = MediaMeta { caption: caption.into(), mentions: vec![mention(&carol, caption, "@Carol")], ..MediaMeta::default() };
    let photo = bob.core.send_group_media(refs[1], &file, "image/webp", meta).unwrap();
    until("the photo's message is there", 10, || carol.core.message(&photo).unwrap().is_some()).await;
    assert_eq!(meant(&carol, &photo), [(carol.ik, true, "@Carol".to_string())]);

    // In a chat of two there is nobody to tell apart.
    let bob_at_alice = alice.core.contacts().unwrap().into_iter().find(|c| c.identity_key == bob.ik).unwrap().id;
    let direct = alice.core.send_text(bob_at_alice, "@Bob", None).unwrap();
    alice.core.edit_with(&direct, "@Bob!", &[mention(&bob, "@Bob!", "@Bob")]).unwrap();
    until("the edit is there", 10, || bob.core.message(&direct).unwrap().is_some_and(|m| m.edited)).await;
    assert!(meant(&alice, &direct).is_empty() && meant(&bob, &direct).is_empty());

    let muted = |p: &Peer| p.group(&gid).map(|g| (g.muted, g.tell_mentions));
    bob.core.set_group_muted(refs[1], true).unwrap();
    assert_eq!(muted(&bob), Some((true, false)), "muted means muted, until they say otherwise");
    bob.core.set_group_tell_mentions(refs[1], true).unwrap();
    assert_eq!(muted(&bob), Some((true, true)));
    for p in [alice, bob, carol, stranger] {
        p.stop().await;
    }
}

/// `admin` adds one more contact of theirs. Returns the newcomer's group.
async fn add_member(admin: &Peer, who: &Peer, gid: &GroupId) -> GroupRef {
    let (id, _) = pair(admin, who);
    admin.core.invite_to_group(admin.group(gid).unwrap().id, &[id]).unwrap();
    until("the invite arrives", 30, || who.group(gid).is_some_and(|v| v.state == GroupState::Invited)).await;
    let g = who.group(gid).unwrap().id;
    who.core.accept_group_invite(g).unwrap();
    until("they are in", 30, || who.group(gid).is_some_and(|v| v.state == GroupState::Joined)).await;
    g
}

/// §5.5.7: three phones without any node, two of which aren't contacts, all
/// get every message once: Alice passes on what Bob and Carol write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_works_without_any_node() {
    const N: usize = 20;
    let net = FakeNet::new(0xF0D, Faults { drop: 0.1, lost_ack: 0.1, reorder: 0.3 });
    let names = ["Alice", "Bob", "Carol"];
    let peers = [
        Peer::without_node(&net, names[0], 'a'),
        Peer::without_node(&net, names[1], 'b'),
        Peer::without_node(&net, names[2], 'c'),
    ];
    let [a, b, c] = &peers;
    let (gid, refs) = form_group(a, &[b, c], "No nodes").await;
    assert_eq!(b.reach(refs[1], c), Reach::Through("Alice".into()));
    assert_eq!(c.reach(refs[2], b), Reach::Through("Alice".into()));
    assert_eq!((a.reach(refs[0], b), b.reach(refs[1], a)), (Reach::Direct, Reach::Direct));

    let mut sent: Vec<Vec<MessageId>> = vec![Vec::new(); 3];
    for k in 0..N {
        for (i, p) in peers.iter().enumerate() {
            sent[i].push(p.core.send_group_text(refs[i], &format!("{} {k}", names[i]), None).unwrap());
        }
        tokio::task::yield_now().await;
    }
    let want: HashSet<String> = names.iter().flat_map(|n| (0..N).map(move |k| format!("{n} {k}"))).collect();
    until("every message everywhere", 120, || {
        peers.iter().zip(&refs).all(|(p, g)| p.texts(*g).len() >= want.len())
    })
    .await;
    // The receipts take the same way back.
    until("all delivered", 120, || {
        peers.iter().zip(&sent).all(|(p, ids)| {
            ids.iter().all(|id| {
                let all = p.core.message_receipts(id).unwrap();
                all.len() == 2 && all.iter().all(|(_, s)| *s == DeliveryStatus::Delivered)
            })
        })
    })
    .await;
    until("nothing is left to send", 60, || settled(&net, &[a, b, c], &gid, 3)).await;
    for (p, g) in peers.iter().zip(&refs) {
        let texts = p.texts(*g);
        assert_eq!(texts.len(), want.len(), "duplicates");
        assert_eq!(texts.into_iter().collect::<HashSet<_>>(), want);
    }

    // Leaving reaches those who aren't our contacts, too.
    c.core.leave_group(refs[2]).unwrap();
    until("both see Carol leave", 30, || converged(&[a, b], &gid, 2)).await;
    for p in peers {
        p.stop().await;
    }
}

/// Bob, whom Alice added, added Dave, who added Erin: each knows only who is
/// next to them. What Alice writes goes all the way, and so does the news
/// that she removed Erin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn messages_go_through_more_than_one_member() {
    let net = FakeNet::new(0xF0E, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let b = Peer::without_node(&net, "Bob", 'b');
    let d = Peer::without_node(&net, "Dave", 'd');
    let e = Peer::without_node(&net, "Erin", 'e');
    let (gid, refs) = form_group(&a, &[&b], "Chain").await;
    let (ga, gb) = (refs[0], refs[1]);
    a.core.set_group_role(ga, &b.ik, GroupRole::Admin).unwrap();
    until("Bob is an admin", 30, || b.group(&gid).unwrap().epoch == a.group(&gid).unwrap().epoch).await;
    let gd = add_member(&b, &d, &gid).await;
    until("all know Dave", 30, || converged(&[&a, &b, &d], &gid, 3)).await;
    b.core.set_group_role(gb, &d.ik, GroupRole::Admin).unwrap();
    until("Dave is an admin", 30, || {
        d.group(&gid).unwrap().epoch == b.group(&gid).unwrap().epoch && converged(&[&a, &b, &d], &gid, 3)
    })
    .await;
    let ge = add_member(&d, &e, &gid).await;
    let all = [&a, &b, &d, &e];
    until("all know Erin", 30, || settled(&net, &all, &gid, 4)).await;
    assert_eq!((a.reach(ga, &d), a.reach(ga, &e)), (Reach::Through("Bob".into()), Reach::Through("Bob".into())));
    assert_eq!((e.reach(ge, &a), e.reach(ge, &b)), (Reach::Through("Dave".into()), Reach::Through("Dave".into())));

    a.core.send_group_text(ga, "from Alice", None).unwrap();
    until("Erin has it", 30, || e.texts(ge) == ["from Alice"]).await;
    e.core.send_group_text(ge, "from Erin", None).unwrap();
    until("Alice has it", 30, || a.texts(ga) == ["from Alice", "from Erin"]).await;
    until("quiet", 30, || settled(&net, &all, &gid, 4)).await;

    a.core.remove_group_member(ga, &e.ik).unwrap();
    until("Erin knows", 30, || e.group(&gid).unwrap().state == GroupState::Removed).await;
    a.core.send_group_text(ga, "without Erin", None).unwrap();
    until("Dave has it", 30, || d.texts(gd).contains(&"without Erin".to_string())).await;
    until("nothing is left to send", 30, || settled(&net, &[&a, &b, &d], &gid, 3)).await;
    assert_eq!(e.texts(ge).len(), 2);
    for p in [a, b, d, e] {
        p.stop().await;
    }
}

/// Carol deleted Bob, and her address changed. He still has her as a contact
/// and doesn't know. His messages to the group reach her through Alice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_member_helps_when_a_contact_is_out_of_reach() {
    let net = FakeNet::new(0xF0F, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let b = Peer::without_node(&net, "Bob", 'b');
    let c = Peer::without_node(&net, "Carol", 'c');
    let (gid, refs) = form_group(&a, &[&b, &c], "One way").await;
    let (_, bob_at_carol) = pair(&b, &c);
    b.core.send_group_text(refs[1], "before", None).unwrap();
    until("quiet", 30, || c.texts(refs[2]) == ["before"] && settled(&net, &[&a, &b, &c], &gid, 3)).await;
    assert_eq!(b.reach(refs[1], &c), Reach::Direct);

    c.core.remove_contact(bob_at_carol).unwrap();
    c.move_to(&net, 'd');
    until("Alice knows where Carol is", 30, || c.core.outbox_len().unwrap() == 0).await;
    let mut ids = Vec::new();
    for text in ["one", "two", "three"] {
        ids.push(b.core.send_group_text(refs[1], text, None).unwrap());
    }
    until("Carol has them", 30, || c.texts(refs[2]).len() >= 4).await;
    until("all delivered", 30, || {
        ids.iter().all(|id| b.core.message_receipts(id).unwrap().iter().all(|(_, s)| *s == DeliveryStatus::Delivered))
    })
    .await;
    c.core.send_group_text(refs[2], "four", None).unwrap();
    until("Bob has it", 30, || b.texts(refs[1]).contains(&"four".to_string())).await;
    until("nothing is left to send", 30, || settled(&net, &[&a, &b, &c], &gid, 3)).await;
    let mut texts = c.texts(refs[2]);
    texts.sort();
    assert_eq!(texts, ["before", "four", "one", "three", "two"], "each once");
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// Something private waits for Carol, who will never get it: she deleted Bob.
/// It holds up nothing that Bob writes to their group.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_message_that_waits_holds_up_no_group() {
    let net = FakeNet::new(0xF12, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let b = Peer::without_node(&net, "Bob", 'b');
    let c = Peer::without_node(&net, "Carol", 'c');
    let (gid, refs) = form_group(&a, &[&b, &c], "Both ways").await;
    let (carol_at_bob, bob_at_carol) = pair(&b, &c);
    until("quiet", 30, || settled(&net, &[&a, &b, &c], &gid, 3)).await;
    c.core.remove_contact(bob_at_carol).unwrap();
    c.move_to(&net, 'd');
    until("Alice knows where Carol is", 30, || c.core.outbox_len().unwrap() == 0).await;

    let private = b.core.send_text(carol_at_bob, "just for you", None).unwrap();
    b.core.send_group_text(refs[1], "for all", None).unwrap();
    until("Carol has it", 30, || c.texts(refs[2]) == ["for all"]).await;
    assert_eq!(b.core.message(&private).unwrap().unwrap().status, DeliveryStatus::Queued);
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// Alice took a message for Carol, who is offline, and then went offline
/// herself. Bob has Carol as a contact, so she gets it when she is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_contact_still_gets_it_directly_when_the_one_in_between_is_gone() {
    let net = FakeNet::new(0xF13, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let b = Peer::without_node(&net, "Bob", 'b');
    let c = Peer::without_node(&net, "Carol", 'c');
    let (gid, refs) = form_group(&a, &[&b, &c], "Off and on").await;
    pair(&b, &c);
    until("quiet", 30, || settled(&net, &[&a, &b, &c], &gid, 3)).await;

    net.set_online(&c.ik, false);
    let id = b.core.send_group_text(refs[1], "see you there", None).unwrap();
    let status = |of: &Peer| {
        let all = b.core.message_receipts(&id).unwrap();
        all.into_iter().find(|(c, _)| b.core.contact(*c).unwrap().identity_key == of.ik).unwrap().1
    };
    until("Alice has a copy for Carol", 30, || status(&c) == DeliveryStatus::Mailbox).await;
    net.set_online(&a.ik, false);
    a.stop().await;
    net.set_online(&c.ik, true);
    until("Carol has it from Bob", 30, || c.texts(refs[2]) == ["see you there"]).await;
    until("Bob knows", 30, || status(&c) == DeliveryStatus::Delivered).await;
    for p in [b, c] {
        p.stop().await;
    }
}

/// Alice added everybody, so she is asked first to pass messages on. She is
/// gone, but Dave is an admin too, and knows both others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_admin_passes_on_when_the_first_is_gone() {
    let net = FakeNet::new(0xF14, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let b = Peer::without_node(&net, "Bob", 'b');
    let c = Peer::without_node(&net, "Carol", 'c');
    let d = Peer::without_node(&net, "Dave", 'd');
    let all = [&a, &b, &c, &d];
    let (gid, refs) = form_group(&a, &[&b, &c, &d], "Two admins").await;
    pair(&d, &b);
    pair(&d, &c);
    a.core.set_group_role(refs[0], &d.ik, GroupRole::Admin).unwrap();
    until("quiet", 30, || settled(&net, &all, &gid, 4)).await;
    assert_eq!(b.reach(refs[1], &c), Reach::Through("Alice".into()));

    net.set_online(&a.ik, false);
    let mut ids = Vec::new();
    for k in 0..10 {
        ids.push(b.core.send_group_text(refs[1], &format!("{k}"), None).unwrap());
    }
    until("Carol has them", 60, || c.texts(refs[2]).len() == 10).await;
    assert_eq!(b.reach(refs[1], &c), Reach::Through("Dave".into()));
    let carol = b.core.group_members(refs[1]).unwrap().into_iter().find(|m| m.identity_key == c.ik).unwrap();
    until("Bob knows", 60, || {
        ids.iter().all(|id| {
            let all = b.core.message_receipts(id).unwrap();
            all.iter().any(|(who, s)| Some(*who) == carol.contact && *s == DeliveryStatus::Delivered)
        })
    })
    .await;

    net.set_online(&a.ik, true);
    until("Alice has them too", 60, || a.texts(refs[0]).len() == 10 && settled(&net, &all, &gid, 4)).await;
    assert_eq!(c.texts(refs[2]).len(), 10, "each once");
    for p in [a, b, c, d] {
        p.stop().await;
    }
}

/// Erin knows only Carol, who added her and is offline. Dave takes what Alice
/// writes to Erin, as he is an admin, but has no way to her. So Carol gets it
/// too when she is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn somebody_who_knows_no_way_is_not_the_last_to_be_asked() {
    let net = FakeNet::new(0xF17, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let c = Peer::without_node(&net, "Carol", 'c');
    let d = Peer::without_node(&net, "Dave", 'd');
    let e = Peer::without_node(&net, "Erin", 'e');
    let (gid, refs) = form_group(&a, &[&c, &d], "No way").await;
    a.core.set_group_role(refs[0], &c.ik, GroupRole::Admin).unwrap();
    a.core.set_group_role(refs[0], &d.ik, GroupRole::Admin).unwrap();
    until("both are admins", 30, || settled(&net, &[&a, &c, &d], &gid, 3)).await;
    let ge = add_member(&c, &e, &gid).await;
    until("quiet", 30, || settled(&net, &[&a, &c, &d, &e], &gid, 4)).await;

    net.set_online(&c.ik, false);
    let id = a.core.send_group_text(refs[0], "are you there?", None).unwrap();
    let status = || {
        let all = a.core.message_receipts(&id).unwrap();
        all.into_iter().find(|(who, _)| a.core.contact(*who).unwrap().identity_key == e.ik).unwrap().1
    };
    until("Dave has it", 30, || status() == DeliveryStatus::Mailbox).await;
    assert!(e.texts(ge).is_empty());
    net.set_online(&c.ik, true);
    until("Erin has it", 30, || e.texts(ge) == ["are you there?"]).await;
    until("Alice knows", 30, || status() == DeliveryStatus::Delivered).await;
    until("nothing is left at Alice's", 30, || a.core.outbox_len().unwrap() == 0).await;
    for p in [a, c, d, e] {
        p.stop().await;
    }
}

/// Bob is an admin and takes what is for Carol, who is offline, but he has no
/// way to her. Alice, whose contact she is, still tells her herself: that a
/// message is gone, and that she was removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_offline_contact_still_hears_of_deletes_and_removals() {
    let net = FakeNet::new(0xF18, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let b = Peer::without_node(&net, "Bob", 'b');
    let c = Peer::without_node(&net, "Carol", 'c');
    let (gid, refs) = form_group(&a, &[&b, &c], "Taken back").await;
    a.core.set_group_role(refs[0], &b.ik, GroupRole::Admin).unwrap();
    let id = a.core.send_group_text(refs[0], "oops", None).unwrap();
    until("both have it", 30, || b.texts(refs[1]).len() == 1 && c.texts(refs[2]).len() == 1).await;
    until("quiet", 30, || settled(&net, &[&a, &b, &c], &gid, 3)).await;

    net.set_online(&c.ik, false);
    a.core.delete_for_everyone(&id).unwrap();
    until("Bob took it for Carol", 30, || b.core.outbox_len().unwrap() == 1 && b.texts(refs[1]).is_empty()).await;
    net.set_online(&c.ik, true);
    until("it is gone at Carol's", 30, || c.texts(refs[2]).is_empty()).await;
    until("nothing is left at Alice's", 30, || a.core.outbox_len().unwrap() == 0).await;

    net.set_online(&c.ik, false);
    a.core.remove_group_member(refs[0], &c.ik).unwrap();
    until("Bob took that for Carol, too", 30, || {
        converged(&[&a, &b], &gid, 2) && b.core.outbox_len().unwrap() == 2
    })
    .await;
    net.set_online(&c.ik, true);
    until("Carol knows", 30, || c.group(&gid).unwrap().state == GroupState::Removed).await;
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// Carol passes on between Bob and Erin, and is offline. Then Erin gets a
/// node: what waits for Carol goes to Erin's mailbox instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_mailbox_takes_what_waits_for_somebody_in_between() {
    let net = FakeNet::new(0xF19, Faults::default());
    let c = Peer::without_node(&net, "Carol", 'c');
    let b = Peer::new(&net, "Bob");
    let e = Peer::without_node(&net, "Erin", 'e');
    let (gid, refs) = form_group(&c, &[&b, &e], "Own mailbox").await;
    until("quiet", 30, || settled(&net, &[&b, &c, &e], &gid, 3)).await;

    net.set_online(&c.ik, false);
    b.core.send_group_text(refs[1], "one", None).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(e.texts(refs[2]).is_empty());
    net.set_mailbox(&e.ik, true);
    e.core.add_node(NODE).unwrap();
    until("Erin has it", 30, || e.texts(refs[2]) == ["one"]).await;
    for p in [b, c, e] {
        p.stop().await;
    }
}

/// Alice invited Carol and went offline. Dave, an admin too, could be reached,
/// but he can do nothing with Carol's answer: it waits for Alice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_answer_to_an_invite_waits_for_who_sent_it() {
    let net = FakeNet::new(0xF15, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let c = Peer::without_node(&net, "Carol", 'c');
    let d = Peer::without_node(&net, "Dave", 'd');
    let (gid, refs) = form_group(&a, &[&d], "Come in").await;
    a.core.set_group_role(refs[0], &d.ik, GroupRole::Admin).unwrap();
    pair(&d, &c);
    let (carol, _) = pair(&a, &c);
    until("quiet", 30, || settled(&net, &[&a, &d], &gid, 2) && c.core.outbox_len().unwrap() == 0).await;
    a.core.invite_to_group(refs[0], &[carol]).unwrap();
    until("the invite arrives", 30, || c.group(&gid).is_some()).await;

    net.set_online(&a.ik, false);
    let gc = c.group(&gid).unwrap().id;
    c.core.accept_group_invite(gc).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(c.group(&gid).unwrap().state, GroupState::Joining);
    net.set_online(&a.ik, true);
    until("Carol is in", 30, || converged(&[&a, &c, &d], &gid, 3)).await;
    for p in [a, c, d] {
        p.stop().await;
    }
}

/// Bob accepted, but Alice's phone lost his answer. When she invites him
/// again, his app answers by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invited_again_after_the_answer_got_lost() {
    let net = FakeNet::new(0xF16, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let b = Peer::without_node(&net, "Bob", 'b');
    let (bob, _) = pair(&a, &b);
    let ga = a.core.create_group("Once more", &[bob]).unwrap();
    let gid = a.core.group(ga).unwrap().group_id;
    until("the invite arrives", 30, || b.group(&gid).is_some() && a.core.outbox_len().unwrap() == 0).await;
    until("Bob's side is quiet", 30, || b.core.outbox_len().unwrap() == 0).await;

    let lost = Arc::new(AtomicBool::new(true));
    let (drop_it, alice) = (lost.clone(), a.core.clone());
    net.set_device(&a.ik, move |env| {
        if !drop_it.load(Ordering::SeqCst)
            && let Err(e) = alice.receive(env)
        {
            eprintln!("receive failed: {e}");
        }
        MsgAck { ok: true, error: String::new() }
    });
    b.core.accept_group_invite(b.group(&gid).unwrap().id).unwrap();
    until("the answer is gone", 30, || b.core.outbox_len().unwrap() == 0).await;
    assert_eq!((b.group(&gid).unwrap().state, a.core.group(ga).unwrap().member_count), (GroupState::Joining, 1));

    lost.store(false, Ordering::SeqCst);
    a.core.invite_to_group(ga, &[bob]).unwrap();
    until("Bob is in", 30, || converged(&[&a, &b], &gid, 2)).await;
    for p in [a, b] {
        p.stop().await;
    }
}

/// When the only one between two members leaves, their messages wait, and go
/// once they have each other as contacts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cut_off_members_need_each_other_as_contacts() {
    let net = FakeNet::new(0xF10, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let b = Peer::without_node(&net, "Bob", 'b');
    let c = Peer::without_node(&net, "Carol", 'c');
    let (gid, refs) = form_group(&a, &[&b, &c], "Without Alice").await;
    until("quiet", 30, || settled(&net, &[&a, &b, &c], &gid, 3)).await;
    a.core.leave_group(refs[0]).unwrap();
    until("Alice left", 30, || converged(&[&b, &c], &gid, 2)).await;
    assert_eq!((b.reach(refs[1], &c), c.reach(refs[2], &b)), (Reach::Nobody, Reach::Nobody));

    let id = b.core.send_group_text(refs[1], "anyone?", None).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.core.message(&id).unwrap().unwrap().status, DeliveryStatus::Queued);
    assert!(c.texts(refs[2]).is_empty());
    pair(&b, &c);
    until("Carol has it", 30, || c.texts(refs[2]) == ["anyone?"]).await;
    assert_eq!(b.reach(refs[1], &c), Reach::Direct);
    for p in [a, b, c] {
        p.stop().await;
    }
}

/// §5.5.2: an app from before refuses a card without a mailbox, so nobody
/// brings one into a group with it.
#[tokio::test]
async fn older_apps_keep_a_group_on_nodes() {
    use mesh_crypto::{DeviceKey, IdentityKey, OlmAccount, encode_qr, sign_card};
    use mesh_proto::{ContactCard, MailboxRef, PROTOCOL_VERSION, card_features};

    let net = FakeNet::new(0xF11, Faults::default());
    let a = Peer::without_node(&net, "Alice", 'a');
    let b = Peer::new(&net, "Bob");
    let ik = IdentityKey::generate();
    let mut olm = OlmAccount::new();
    let fallback = olm.rotate_fallback_key();
    let card = ContactCard {
        version: PROTOCOL_VERSION,
        identity_key: ik.public().to_vec(),
        display_name: "Older".into(),
        device_key: DeviceKey::generate().public().to_vec(),
        olm_curve25519: olm.curve25519().to_vec(),
        olm_ed25519: olm.ed25519().to_vec(),
        fallback_key: fallback.to_vec(),
        locator_secret: vec![3; 32],
        mailboxes: vec![MailboxRef { node_addrs: vec![NODE.into()], inbox_id: vec![1; 32], availability: 0 }],
        issued_at: 1,
        features: card_features::GROUPS | card_features::CHANGES,
        device_addrs: vec![],
        invite_pass: vec![],
    };
    let code = encode_qr(&sign_card(&ik, &card).unwrap());
    let old = a.core.add_contact(&code).unwrap();
    let (bob, _) = pair(&a, &b);
    // Alice took the nodes that came with those cards (D23). Without them:
    for n in a.core.nodes().unwrap() {
        a.core.remove_node(n.id).unwrap();
    }
    assert!(matches!(a.core.create_group("x", &[bob, old]), Err(CoreError::GroupNeedsUpdate)));
    assert!(a.core.groups().unwrap().is_empty(), "nothing created");
    let g = a.core.create_group("x", &[bob]).unwrap();
    assert!(matches!(a.core.invite_to_group(g, &[old]), Err(CoreError::GroupNeedsUpdate)));

    // With a node of our own it works as before.
    let old = b.core.add_contact(&code).unwrap();
    b.core.create_group("y", &[old]).unwrap();
    for p in [a, b] {
        p.stop().await;
    }
}
