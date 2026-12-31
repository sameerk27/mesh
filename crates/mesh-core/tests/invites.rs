//! Adding somebody with one code (PROTOCOL.md §6.7), over the in-memory fake
//! network: phones without a node, whose door is closed to strangers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use mesh_core::fake::{FakeNet, Faults};
use mesh_core::*;
use mesh_crypto::{IdentityKey, OlmAccount, OlmSession, pad_payload, seal_envelope, sign_card, verify_card};
use mesh_net::{LetterAnswer, Pass};
use mesh_proto::payload::Body;
use mesh_proto::{ContactCard, ContactIntro, MailboxRef, Message, PROTOCOL_VERSION, Payload, SignedContactCard, Text};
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

fn onion(c: char) -> String {
    format!("/onion3/{}:4001", c.to_string().repeat(56))
}

type Letters = Arc<Mutex<Vec<(Pass, Vec<u8>)>>>;

/// A phone without a node.
struct Phone {
    core: Arc<MeshCore>,
    ik: [u8; 32],
    events: broadcast::Receiver<Event>,
    pump: JoinHandle<()>,
    /// What came through the letterbox.
    letters: Letters,
    /// While set, the letterbox can't take anything.
    asleep: Arc<AtomicBool>,
}

impl Phone {
    fn new(net: &FakeNet, name: &str, address: char) -> Self {
        Self::open(net, name, address, Store::open_in_memory(&[0x5A; 32]).unwrap(), fast())
    }

    fn open(net: &FakeNet, name: &str, address: char, store: Store, config: Config) -> Self {
        let us = Arc::new(OnceLock::new());
        let core = Arc::new(MeshCore::open(store, net.transport_of(us.clone()), config).unwrap());
        let events = core.subscribe();
        if core.identity_key().is_none() {
            core.create_identity(name).unwrap();
        }
        let ik = core.identity_key().unwrap();
        us.set(ik).unwrap();
        let mut rx = net.register(ik, false);
        core.set_device_onion(Some(&onion(address))).unwrap();
        net.set_address(&ik, &onion(address));

        let (letters, asleep) = (Arc::<Mutex<Vec<(Pass, Vec<u8>)>>>::default(), Arc::new(AtomicBool::new(false)));
        let (door, desk, kept, sleeps) = (core.clone(), core.clone(), letters.clone(), asleep.clone());
        net.set_door(
            &ik,
            move |who| door.contacts().unwrap().iter().any(|c| c.identity_key == *who && c.state == ContactState::Accepted),
            move |pass, letter| {
                if sleeps.load(Ordering::Relaxed) || desk.knows_pass(pass).is_none() {
                    return LetterAnswer::Later;
                }
                if desk.knows_pass(pass) == Some(false) {
                    return LetterAnswer::No;
                }
                kept.lock().unwrap().push((*pass, letter.to_vec()));
                desk.receive_letter(pass, letter)
            },
        );
        let c = core.clone();
        let pump = tokio::spawn(async move {
            while let Some(env) = rx.recv().await {
                if let Err(e) = c.receive(&env) {
                    eprintln!("receive failed: {e}");
                }
            }
        });
        Self { core, ik, events, pump, letters, asleep }
    }

    fn code(&self) -> String {
        self.core.my_contact_card_qr().unwrap()
    }

    /// As the app does.
    fn add(&self, code: &str) -> ContactId {
        let id = self.core.add_contact(code).unwrap();
        self.core.establish_session(id, None).unwrap();
        id
    }

    fn invite(&self, contact: ContactId) -> Option<InviteState> {
        self.core.contact(contact).unwrap().invite
    }

    fn has_us(&self, contact: ContactId) -> bool {
        self.core.contact(contact).unwrap().has_us
    }

    /// Who asked us, and isn't accepted yet.
    fn requests(&self) -> Vec<ContactId> {
        self.core.contacts().unwrap().iter().filter(|c| c.state == ContactState::Request).map(|c| c.id).collect()
    }

    fn texts(&self, contact: ContactId) -> Vec<String> {
        let texts = self.core.messages(contact).unwrap().into_iter().filter(|m| !m.outgoing);
        texts.filter_map(|m| if let MessageBody::Text(t) = m.body { Some(t) } else { None }).collect()
    }

    fn drain_events(&mut self) -> Vec<Event> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }

    async fn stop(self) {
        self.pump.abort();
        self.core.shutdown().await;
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Cards carry whole seconds, and only a newer one counts.
async fn next_second() {
    tokio::time::sleep(Duration::from_millis(1_100)).await;
}

fn card_in(code: &str) -> ContactCard {
    mesh_crypto::decode_qr(code).unwrap().1
}

fn pass_in(code: &str) -> Pass {
    card_in(code).invite_pass.try_into().expect("a pass")
}

/// Somebody with an app of their own making, who may send anything.
struct Stranger {
    ik: IdentityKey,
    olm: OlmAccount,
    card: ContactCard,
}

impl Stranger {
    fn new(name: &str) -> Self {
        let (ik, mut olm) = (IdentityKey::generate(), OlmAccount::new());
        let card = ContactCard {
            version: PROTOCOL_VERSION,
            identity_key: ik.public().to_vec(),
            display_name: name.into(),
            device_key: vec![1; 32],
            olm_curve25519: olm.curve25519().to_vec(),
            olm_ed25519: olm.ed25519().to_vec(),
            fallback_key: olm.rotate_fallback_key().to_vec(),
            locator_secret: vec![5; 32],
            device_addrs: vec![onion('z')],
            issued_at: 1,
            ..Default::default()
        };
        Self { ik, olm, card }
    }

    fn session(&self, to: &ContactCard) -> OlmSession {
        self.olm.create_outbound(&to.olm_curve25519, &to.fallback_key).unwrap()
    }

    /// `body` as a first message to the owner of `to`, in the name of `from`.
    fn seal(&self, to: &ContactCard, from: &[u8; 32], body: Body) -> Vec<u8> {
        seal_on(&mut self.session(to), to, from, Payload { body: Some(body), ..Default::default() })
    }

    fn signed_card(&self) -> SignedContactCard {
        sign_card(&self.ik, &self.card).unwrap()
    }

    fn intro(&self) -> Body {
        Body::Intro(ContactIntro { card: Some(self.signed_card()) })
    }

    /// A proper contact request.
    fn request(&self, to: &ContactCard) -> Vec<u8> {
        self.seal(to, &self.ik.public(), self.intro())
    }
}

fn seal_on(session: &mut OlmSession, to: &ContactCard, from: &[u8; 32], p: Payload) -> Vec<u8> {
    let p = Payload { message_id: vec![1; 16], sent_at_ms: 1, ..p };
    let (kind, ct) = session.encrypt(&pad_payload(p).unwrap()).unwrap();
    let to: [u8; 32] = to.olm_curve25519.as_slice().try_into().unwrap();
    seal_envelope(&to, from, kind, &ct).unwrap().encode_to_vec()
}

/// P13-f: Alice sends her code once. Bob adds it and writes. Alice sees his
/// request and accepts it. She never needs a code of his, and neither has a
/// node.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_code_is_enough() {
    let net = FakeNet::new(61, Faults { drop: 0.3, lost_ack: 0.3, reorder: 0.0 });
    let mut alice = Phone::new(&net, "Alice", 'a');
    let mut bob = Phone::new(&net, "Bob", 'b');
    let code = alice.code();
    net.set_online(&alice.ik, false);
    let alice_id = bob.core.add_contact(&code).unwrap();
    // Written before the session is there, which only the app's own call opens.
    let hi = bob.core.send_text(alice_id, "hi, it's Bob", None).unwrap();
    bob.core.establish_session(alice_id, None).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(bob.invite(alice_id), Some(InviteState::OnItsWay), "she is offline");

    net.set_online(&alice.ik, true);
    bob.core.on_network_changed().unwrap();
    until("Bob's request", || alice.requests().len() == 1).await;
    until("Bob's app knows it is there", || bob.invite(alice_id) == Some(InviteState::Delivered)).await;
    assert!(bob.drain_events().iter().any(|e| matches!(e, Event::ContactChanged { contact } if *contact == alice_id)));
    let bob_id = alice.requests()[0];
    assert_eq!(alice.core.contact(bob_id).unwrap().display_name, "Bob");
    assert!(alice.has_us(bob_id) && !bob.has_us(alice_id), "only he has added somebody");
    let asked = alice.drain_events();
    assert_eq!(asked.iter().filter(|e| matches!(e, Event::ContactRequest { .. })).count(), 1, "{asked:?}");

    // His message waits on his phone: until she accepts, she gets nothing but the request.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(alice.texts(bob_id).is_empty());
    assert_eq!(bob.core.message(&hi).unwrap().unwrap().status, DeliveryStatus::Queued);

    alice.core.accept_contact(bob_id).unwrap();
    until("Bob learns that she accepted", || bob.invite(alice_id).is_none()).await;
    assert!(bob.has_us(alice_id));
    until("Bob's message", || alice.texts(bob_id) == ["hi, it's Bob"]).await;
    alice.core.send_text(bob_id, "hello Bob", None).unwrap();
    until("Alice's reply", || bob.texts(alice_id) == ["hello Bob"]).await;
    until("all is told", || {
        bob.core.message(&hi).unwrap().unwrap().status == DeliveryStatus::Delivered
            && [&alice, &bob].iter().all(|p| p.core.outbox_len().unwrap() == 0)
    })
    .await;
    alice.stop().await;
    bob.stop().await;
}

/// Whoever comes second with the same code learns that it no longer works, and
/// gets in with the next one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_works_once() {
    let net = FakeNet::new(62, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    let mut carol = Phone::new(&net, "Carol", 'c');
    let code = alice.code();
    let at_bob = bob.add(&code);
    until("Bob's request", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;

    let at_carol = carol.add(&code);
    carol.core.send_text(at_carol, "it's me", None).unwrap();
    until("Carol is refused", || carol.invite(at_carol) == Some(InviteState::Refused)).await;
    assert!(carol.drain_events().iter().any(|e| matches!(e, Event::ContactChanged { contact } if *contact == at_carol)));
    assert_eq!(alice.requests().len(), 1);

    // The very letter again, as when the answer to it got lost. Another one
    // with that pass stays out.
    let (pass, letter) = alice.letters.lock().unwrap()[0].clone();
    assert_eq!(alice.core.receive_letter(&pass, &letter), LetterAnswer::Taken);
    let mallory = Stranger::new("Mallory");
    assert_eq!(alice.core.receive_letter(&pass, &mallory.request(&card_in(&code))), LetterAnswer::No);
    assert_eq!(alice.core.receive_letter(&pass, &letter), LetterAnswer::Taken, "that didn't change anything");
    assert_eq!(alice.requests().len(), 1);

    next_second().await;
    assert_eq!(carol.add(&alice.code()), at_carol);
    until("Carol's request", || alice.requests().len() == 2).await;
    let carol_id = alice.requests()[1];
    alice.core.accept_contact(carol_id).unwrap();
    until("Carol's message", || alice.texts(carol_id) == ["it's me"]).await;
    // Her message may overtake the card that tells her.
    until("Carol knows", || carol.invite(at_carol).is_none()).await;
    for p in [alice, bob, carol] {
        p.stop().await;
    }
}

/// Refused, Bob can send Alice his own code instead: then both have added each
/// other, and what waited gets through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_request_gets_in_once_they_add_us() {
    let net = FakeNet::new(63, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    let code = alice.code();
    let mallory = Stranger::new("Mallory");
    assert_eq!(alice.core.receive_letter(&pass_in(&code), &mallory.request(&card_in(&code))), LetterAnswer::Taken);

    let at_bob = bob.add(&code);
    bob.core.send_text(at_bob, "hi", None).unwrap();
    until("Bob is refused", || bob.invite(at_bob) == Some(InviteState::Refused)).await;
    let at_alice = alice.add(&bob.code());
    until("Bob's message", || alice.texts(at_alice) == ["hi"]).await;
    until("nobody waits any more", || bob.invite(at_bob).is_none() && alice.invite(at_alice).is_none()).await;
    alice.stop().await;
    bob.stop().await;
}

/// Nothing but a contact request gets in, and a pass that came with anything
/// else is over.
#[tokio::test]
async fn only_a_contact_request_gets_in() {
    let net = FakeNet::new(64, Faults::default());
    let mut alice = Phone::new(&net, "Alice", 'a');
    let (mallory, carol) = (Stranger::new("Mallory"), Stranger::new("Carol"));
    let me = mallory.ik.public();
    let code = alice.code();
    let to = card_in(&code);
    assert_eq!(alice.core.receive_letter(&[7; 16], &mallory.request(&to)), LetterAnswer::No, "not her pass");
    assert_eq!(alice.core.knows_pass(&[7; 16]), Some(false));

    let text = Body::Text(Text { body: "hi".into() });
    let to_key: [u8; 32] = to.olm_curve25519.as_slice().try_into().unwrap();
    let letters = [
        ("nothing", Vec::new()),
        ("junk", vec![9; 500]),
        ("a message", mallory.seal(&to, &me, text.clone())),
        ("a card without a card", mallory.seal(&to, &me, Body::Intro(ContactIntro { card: None }))),
        ("somebody else's card", mallory.seal(&to, &me, Body::Intro(ContactIntro { card: Some(carol.signed_card()) }))),
        (
            "in somebody else's name",
            mallory.seal(&to, &carol.ik.public(), Body::Intro(ContactIntro { card: Some(carol.signed_card()) })),
        ),
        ("a group message", seal_envelope(&to_key, &me, mesh_crypto::MessageType::Group, &[3; 200]).unwrap().encode_to_vec()),
        ("for somebody else", mallory.request(&carol.card)),
    ];
    for (what, letter) in letters {
        let pass = pass_in(&alice.code());
        assert_eq!(alice.core.receive_letter(&pass, &letter), LetterAnswer::No, "{what}");
        assert_eq!(alice.core.receive_letter(&pass, &letter), LetterAnswer::No, "{what}, again");
        assert_eq!(alice.core.knows_pass(&pass), Some(false), "{what}: the pass is over");
        assert_eq!(alice.core.receive_letter(&pass, &mallory.request(&to)), LetterAnswer::No, "{what}, then a request");
    }
    assert!(alice.core.contacts().unwrap().is_empty());
    let seen = alice.drain_events();
    assert!(!seen.iter().any(|e| matches!(e, Event::ContactRequest { .. } | Event::Message(_))), "{seen:?}");

    // All of that did no harm: the first code still works, and her keys do.
    assert_eq!(alice.core.receive_letter(&pass_in(&code), &mallory.request(&to)), LetterAnswer::Taken);
    assert_eq!(alice.requests().len(), 1);
    // Another request from them, with another pass, changes nothing.
    assert_eq!(alice.core.receive_letter(&pass_in(&alice.code()), &mallory.request(&to)), LetterAnswer::Taken);
    assert_eq!(alice.core.contacts().unwrap().len(), 1);
    alice.stop().await;
}

/// The letterbox answers somebody whom Alice blocked as it does anybody else,
/// also if somebody only says that it is them.
#[tokio::test]
async fn nobody_learns_whom_we_blocked() {
    let net = FakeNet::new(65, Faults::default());
    let mut alice = Phone::new(&net, "Alice", 'a');
    let (bob, carol, mallory) = (Stranger::new("Bob"), Stranger::new("Carol"), Stranger::new("Mallory"));
    for who in [&bob, &carol] {
        let code = alice.code();
        assert_eq!(alice.core.receive_letter(&pass_in(&code), &who.request(&card_in(&code))), LetterAnswer::Taken);
    }
    let [bob_id, carol_id] = alice.requests()[..] else { panic!("two requests") };
    alice.core.accept_contact(bob_id).unwrap();
    alice.core.block_contact(bob_id).unwrap();
    // She removed Carol, whom she had accepted.
    alice.core.accept_contact(carol_id).unwrap();
    alice.core.remove_contact(carol_id).unwrap();
    alice.drain_events();

    let to = card_in(&alice.code());
    let text = Body::Text(Text { body: "hi".into() });
    let nobody = [8; 32];
    for named in [bob.ik.public(), carol.ik.public(), nobody] {
        let to_key: [u8; 32] = to.olm_curve25519.as_slice().try_into().unwrap();
        for kind in [mesh_crypto::MessageType::PreKey, mesh_crypto::MessageType::Normal, mesh_crypto::MessageType::Group] {
            let garbage = seal_envelope(&to_key, &named, kind, &[3; 200]).unwrap().encode_to_vec();
            assert_eq!(alice.core.receive_letter(&pass_in(&alice.code()), &garbage), LetterAnswer::No);
        }
        let letter = mallory.seal(&to, &named, text.clone());
        assert_eq!(alice.core.receive_letter(&pass_in(&alice.code()), &letter), LetterAnswer::No);
    }
    assert_eq!(alice.core.receive_letter(&pass_in(&alice.code()), &bob.seal(&to, &bob.ik.public(), text)), LetterAnswer::No);

    let (pass, letter) = (pass_in(&alice.code()), bob.request(&to));
    assert_eq!(alice.core.receive_letter(&pass, &letter), LetterAnswer::Taken, "as if he weren't blocked");
    assert_eq!(alice.core.receive_letter(&pass, &letter), LetterAnswer::Taken);
    assert_eq!(alice.core.receive_letter(&pass, &bob.request(&to)), LetterAnswer::No, "his pass is used");
    assert_eq!(alice.core.contact(bob_id).unwrap().state, ContactState::Blocked);
    let seen = alice.drain_events();
    assert!(!seen.iter().any(|e| matches!(e, Event::ContactRequest { .. })), "{seen:?}");

    // Whom she only removed may ask again.
    assert_eq!(alice.core.receive_letter(&pass_in(&alice.code()), &carol.request(&to)), LetterAnswer::Taken);
    assert_eq!(alice.requests().len(), 1);
    alice.stop().await;
}

/// Letters that are proper requests, or nearly, but made to go wrong once
/// somebody uses them: those say no more about whom Alice blocked.
#[tokio::test]
async fn nobody_learns_whom_we_blocked_from_odd_requests() {
    let net = FakeNet::new(73, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let mut answers = Vec::new();
    for state in ["unknown", "a request", "accepted", "removed", "blocked"] {
        let who = Stranger::new(state);
        let to = card_in(&alice.code());
        let me = who.ik.public();
        let post = |letter: &[u8]| {
            let pass = pass_in(&alice.code());
            // Twice, and then a good one with the same pass.
            [letter, letter, &who.request(&to)].map(|l| alice.core.receive_letter(&pass, l))
        };
        let mut session = who.session(&to);
        let start = session.pickle(&[1; 32]);
        let request = Payload { body: Some(who.intro()), ..Default::default() };
        if state != "unknown" {
            assert_eq!(post(&seal_on(&mut session, &to, &me, request.clone()))[0], LetterAnswer::Taken);
            let id = *alice.requests().last().unwrap();
            if state != "a request" {
                alice.core.accept_contact(id).unwrap();
            }
            if state == "removed" {
                alice.core.remove_contact(id).unwrap();
            } else if state == "blocked" {
                alice.core.block_contact(id).unwrap();
            }
        }
        // The key for this was used for the first letter.
        let mut again = OlmSession::from_pickle(&start, &[1; 32]).unwrap();
        let again = seal_on(&mut again, &to, &me, Payload { sent_at_ms: 2, ..request.clone() });
        let answering = |id: Vec<u8>| Payload { reply_to: Some(id), ..request.clone() };
        let mut late = ContactCard { issued_at: u64::MAX, ..who.card.clone() }.encode_to_vec();
        let signature = who.ik.sign(b"mesh/card/v1", &late).to_vec();
        let late = SignedContactCard { card: std::mem::take(&mut late), signature };
        let intro = |card| Body::Intro(ContactIntro { card: Some(card) });
        answers.push((
            state,
            [
                post(&again),
                post(&seal_on(&mut who.session(&to), &to, &me, answering(vec![1; 16]))),
                post(&seal_on(&mut who.session(&to), &to, &me, answering(vec![1; 3]))),
                post(&who.seal(&to, &me, intro(late))),
            ],
        ));
    }
    let (taken, no) = (LetterAnswer::Taken, LetterAnswer::No);
    for (state, answers) in answers {
        assert_eq!(answers, [[taken, taken, no], [no; 3], [no; 3], [no; 3]], "{state}");
    }
    alice.stop().await;
}

/// Nor does it help to send something through a mailbox first, and then to ask
/// the letterbox.
#[tokio::test]
async fn nobody_learns_whom_we_blocked_by_mail() {
    let net = FakeNet::new(76, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let mut answers = Vec::new();
    for state in ["unknown", "a request", "accepted", "removed", "blocked"] {
        let who = Stranger::new(state);
        let me = who.ik.public();
        let to = card_in(&alice.code());
        if state != "unknown" {
            assert_eq!(alice.core.receive_letter(&pass_in(&alice.code()), &who.request(&to)), LetterAnswer::Taken);
            let id = *alice.requests().last().unwrap();
            if state != "a request" {
                alice.core.accept_contact(id).unwrap();
            }
            if state == "removed" {
                alice.core.remove_contact(id).unwrap();
            } else if state == "blocked" {
                alice.core.block_contact(id).unwrap();
            }
        }
        // Twice, and then a good one with the same pass.
        let post = |letter: &[u8]| {
            let pass = pass_in(&alice.code());
            [letter, letter, &who.request(&to)].map(|l| alice.core.receive_letter(&pass, l))
        };
        let by_mail = |letter: &[u8]| {
            let _ = alice.core.receive(letter);
        };

        // Junk in their name, which anybody can send.
        let to_key: [u8; 32] = to.olm_curve25519.as_slice().try_into().unwrap();
        let kinds = [mesh_crypto::MessageType::PreKey, mesh_crypto::MessageType::Normal, mesh_crypto::MessageType::Group];
        let junk = kinds.map(|kind| {
            let junk = seal_envelope(&to_key, &me, kind, &[3; 200]).unwrap().encode_to_vec();
            by_mail(&junk);
            post(&junk)
        });
        // A message of their own.
        let text = who.seal(&to, &me, Body::Text(Text { body: "hi".into() }));
        by_mail(&text);
        let text = post(&text);

        // Two requests for the same one-time key.
        let (keys, _) = alice.core.one_time_keys_for_upload(1).unwrap();
        let key = mesh_crypto::verify_one_time_key(&alice.ik, &keys[0]).unwrap();
        let on_key = || {
            let mut session = who.olm.create_outbound(&to.olm_curve25519, &key).unwrap();
            seal_on(&mut session, &to, &me, Payload { body: Some(who.intro()), ..Default::default() })
        };
        let (first, second) = (on_key(), on_key());
        by_mail(&first);
        answers.push((state, junk, text, post(&second), post(&first)));
    }
    let (taken, no) = (LetterAnswer::Taken, LetterAnswer::No);
    for (state, junk, text, second, first) in answers {
        assert_eq!(junk, [[no; 3]; 3], "{state}");
        assert_eq!(text, [no; 3], "{state}");
        assert_eq!(second, [no; 3], "{state}: the key is used");
        assert_eq!(first, [taken, taken, no], "{state}: that was the one");
    }
    alice.stop().await;
}

/// Nor does a second key of their own help. A newer card that names one isn't
/// taken from anybody, so all letters from it get the same answers.
#[tokio::test]
async fn nobody_learns_whom_we_blocked_with_another_key() {
    let net = FakeNet::new(78, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    for state in ["a request", "accepted", "blocked"] {
        let who = Stranger::new(state);
        let me = who.ik.public();
        let to = card_in(&alice.code());
        assert_eq!(alice.core.receive_letter(&pass_in(&alice.code()), &who.request(&to)), LetterAnswer::Taken);
        let id = *alice.requests().last().unwrap();
        if state != "a request" {
            alice.core.accept_contact(id).unwrap();
        }
        if state == "blocked" {
            alice.core.block_contact(id).unwrap();
        }
        let olm = OlmAccount::new();
        let card = ContactCard {
            display_name: "somebody else".into(),
            olm_curve25519: olm.curve25519().to_vec(),
            olm_ed25519: olm.ed25519().to_vec(),
            issued_at: 2,
            ..who.card.clone()
        };
        let signed = sign_card(&who.ik, &card).unwrap();
        let by_mail = who.seal(&to, &me, Body::Intro(ContactIntro { card: Some(signed) }));
        let _ = alice.core.receive(&by_mail);
        assert_eq!(alice.core.contact(id).unwrap().display_name, state);

        let other = Stranger { ik: who.ik, olm, card };
        let (keys, _) = alice.core.one_time_keys_for_upload(1).unwrap();
        let key = mesh_crypto::verify_one_time_key(&alice.ik, &keys[0]).unwrap();
        let on_key = || {
            let mut session = other.olm.create_outbound(&to.olm_curve25519, &key).unwrap();
            seal_on(&mut session, &to, &me, Payload { body: Some(other.intro()), ..Default::default() })
        };
        let (first, second) = (on_key(), on_key());
        let _ = alice.core.receive(&first);
        for letter in [second, first] {
            let pass = pass_in(&alice.code());
            let answers = [&letter, &letter, &other.request(&to)].map(|l| alice.core.receive_letter(&pass, l));
            assert_eq!(answers, [LetterAnswer::Taken, LetterAnswer::Taken, LetterAnswer::No], "{state}");
        }
    }
    alice.stop().await;
}

/// Bob writes to Alice while he is blocked. Once she unblocks him, his next
/// message gets through, on the session he opened meanwhile.
#[tokio::test]
async fn an_unblocked_contact_gets_through() {
    let net = FakeNet::new(77, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Stranger::new("Bob");
    let to = card_in(&alice.code());
    assert_eq!(alice.core.receive_letter(&pass_in(&alice.code()), &bob.request(&to)), LetterAnswer::Taken);
    let id = alice.requests()[0];
    alice.core.accept_contact(id).unwrap();
    alice.core.block_contact(id).unwrap();
    let (keys, _) = alice.core.one_time_keys_for_upload(1).unwrap();
    let key = mesh_crypto::verify_one_time_key(&alice.ik, &keys[0]).unwrap();
    let mut session = bob.olm.create_outbound(&to.olm_curve25519, &key).unwrap();
    let mut write = |n: u8, text: &str| {
        let p = Payload { message_id: vec![n; 16], sent_at_ms: 1, body: Some(Body::Text(Text { body: text.into() })), ..Default::default() };
        let (kind, ct) = session.encrypt(&pad_payload(p).unwrap()).unwrap();
        let to: [u8; 32] = to.olm_curve25519.as_slice().try_into().unwrap();
        seal_envelope(&to, &bob.ik.public(), kind, &ct).unwrap().encode_to_vec()
    };
    alice.core.receive(&write(2, "are you there?")).unwrap();
    assert!(alice.texts(id).is_empty());
    alice.core.unblock_contact(id).unwrap();
    alice.core.receive(&write(3, "hello again")).unwrap();
    assert_eq!(alice.texts(id), ["hello again"]);
    alice.stop().await;
}

/// Alice accepts Bob while he is away. By then he has added her once more, and
/// perhaps removed her before: he still learns that she has him.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_answer_counts() {
    for (seed, removes) in [(74, false), (75, true)] {
        let net = FakeNet::new(seed, Faults::default());
        let alice = Phone::new(&net, "Alice", 'a');
        let bob = Phone::new(&net, "Bob", 'b');
        let at_bob = bob.add(&alice.code());
        until("Bob's request", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;
        net.set_online(&bob.ik, false);
        next_second().await;
        alice.core.accept_contact(alice.requests()[0]).unwrap();
        next_second().await;
        if removes {
            bob.core.remove_contact(at_bob).unwrap();
        }
        let at_bob = bob.add(&alice.code());
        until("his second request", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;
        assert!(!bob.has_us(at_bob));
        net.set_online(&bob.ik, true);
        alice.core.on_network_changed().unwrap();
        until("Bob knows", || bob.has_us(at_bob) && bob.invite(at_bob).is_none()).await;
        alice.core.send_text(alice.core.contacts().unwrap()[0].id, "hi", None).unwrap();
        until("Alice's message", || bob.texts(at_bob) == ["hi"]).await;
        alice.stop().await;
        bob.stop().await;
    }
}

/// Bob asked Alice and then removed her, which she can't know. She scans his
/// code: that gets her in with a request of her own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adding_somebody_who_asked_uses_their_pass() {
    let net = FakeNet::new(76, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    let at_bob = bob.add(&alice.code());
    until("Bob's request", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;
    bob.core.remove_contact(at_bob).unwrap();
    net.set_address(&bob.ik, &onion('d'));
    bob.core.set_device_onion(Some(&onion('d'))).unwrap();
    next_second().await;
    let at_alice = alice.add(&bob.code());
    assert_eq!(at_alice, alice.core.contacts().unwrap()[0].id);
    until("Alice's request", || bob.requests().len() == 1).await;
    until("she knows it is there", || alice.invite(at_alice) == Some(InviteState::Delivered)).await;
    assert!(!alice.has_us(at_alice), "that he asked her once no longer counts");
    bob.core.accept_contact(bob.requests()[0]).unwrap();
    until("she knows he accepted", || alice.invite(at_alice).is_none()).await;
    assert!(alice.has_us(at_alice));
    alice.stop().await;
    bob.stop().await;
}

/// The app was closed between adding somebody and asking them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_is_made_up_for() {
    let dir = tempfile::tempdir().unwrap();
    let store = || Store::open(dir.path().join("bob.db"), &[0x42; 32]).unwrap();
    let net = FakeNet::new(77, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::open(&net, "Bob", 'b', store(), fast());
    // Once the first look for such requests is over.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let at_bob = bob.core.add_contact(&alice.code()).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!((bob.invite(at_bob), bob.core.outbox_len().unwrap()), (Some(InviteState::OnItsWay), 0));
    bob.stop().await;
    let bob = Phone::open(&net, "Bob", 'b', store(), fast());
    until("Bob's request", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;
    assert_eq!(alice.requests().len(), 1);
    alice.stop().await;
    bob.stop().await;
}

/// Tor hasn't started yet when Bob adds Alice, so he has no address she could
/// answer to. The request follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_waits_for_our_address() {
    let net = FakeNet::new(78, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    bob.core.set_device_onion(None).unwrap();
    let at_bob = bob.core.add_contact(&alice.code()).unwrap();
    assert!(matches!(bob.core.establish_session(at_bob, None), Err(CoreError::NoMailboxNode)));
    assert_eq!(bob.invite(at_bob), Some(InviteState::OnItsWay));
    // Again with a newer code: that is the one to use then.
    next_second().await;
    let code = alice.code();
    assert_eq!(bob.core.add_contact(&code).unwrap(), at_bob);
    bob.core.set_device_onion(Some(&onion('b'))).unwrap();
    until("Bob's request", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;
    assert_eq!(alice.letters.lock().unwrap()[0].0, pass_in(&code));
    // The same once they have a session going: the request needs a new one.
    alice.core.accept_contact(alice.requests()[0]).unwrap();
    until("she accepted", || bob.invite(at_bob).is_none()).await;
    until("all is told", || [&alice, &bob].iter().all(|p| p.core.outbox_len().unwrap() == 0)).await;
    bob.core.set_device_onion(None).unwrap();
    next_second().await;
    let code = alice.code();
    bob.core.add_contact(&code).unwrap();
    assert_eq!((bob.invite(at_bob), bob.has_us(at_bob)), (Some(InviteState::OnItsWay), false), "she may have removed him");
    bob.core.set_device_onion(Some(&onion('b'))).unwrap();
    until("her answer", || bob.invite(at_bob).is_none()).await;
    let letters = alice.letters.lock().unwrap().clone();
    assert_eq!((letters.len(), letters[1].0), (2, pass_in(&code)));
    assert_eq!(alice.core.knows_pass(&pass_in(&code)), Some(true));
    assert_eq!(alice.core.receive_letter(&letters[1].0, &letters[1].1), LetterAnswer::Taken, "that was the one");
    alice.stop().await;
    bob.stop().await;
}

/// A code that somebody else has used doesn't spoil an older one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_code_may_still_work() {
    let net = FakeNet::new(79, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    let older = alice.code();
    next_second().await;
    let newer = alice.code();
    let mallory = Stranger::new("Mallory");
    assert_eq!(alice.core.receive_letter(&pass_in(&newer), &mallory.request(&card_in(&newer))), LetterAnswer::Taken);
    let at_bob = bob.add(&newer);
    until("Bob is refused", || bob.invite(at_bob) == Some(InviteState::Refused)).await;
    bob.add(&newer);
    assert_eq!(bob.invite(at_bob), Some(InviteState::Refused), "nothing new about that one");
    bob.add(&older);
    until("Bob's request", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;
    assert_eq!(alice.requests().len(), 2);
    assert_eq!(card_in(&newer).issued_at, bob.core.contact(at_bob).unwrap().card_issued_at, "the newer card stays");
    alice.stop().await;
    bob.stop().await;
}

/// Refused with the pass, Bob's request still gets to Alice another way: here
/// through a mailbox she has since.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_request_can_still_arrive() {
    let net = FakeNet::new(80, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    alice.core.add_node(NODE).unwrap();
    net.set_address(&alice.ik, &onion('x')); // the one in her code no longer leads to her
    let code = alice.code();
    let mallory = Stranger::new("Mallory");
    assert_eq!(alice.core.receive_letter(&pass_in(&code), &mallory.request(&card_in(&code))), LetterAnswer::Taken);
    let at_bob = bob.add(&code);
    until("Bob is refused", || bob.invite(at_bob) == Some(InviteState::Refused)).await;
    net.set_online(&alice.ik, false); // her letterbox is, but the node isn't
    net.set_mailbox(&alice.ik, true);
    until("the node has it", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;
    alice.stop().await;
    bob.stop().await;
}

/// A code on the screen is to be renewed once somebody used it, or after a day.
#[tokio::test]
async fn a_code_goes_stale() {
    let net = FakeNet::new(81, Faults::default());
    let mut alice = Phone::new(&net, "Alice", 'a');
    let bob = Stranger::new("Bob");
    let (used, other) = (alice.code(), alice.code());
    let fresh = |alice: &Phone, code: &str| alice.core.code_is_fresh(code).unwrap();
    assert!(fresh(&alice, &used) && fresh(&alice, &other));
    assert_eq!(alice.core.receive_letter(&pass_in(&used), &bob.request(&card_in(&used))), LetterAnswer::Taken);
    assert!(!fresh(&alice, &used) && fresh(&alice, &other));
    // She has moved, so it doesn't lead to her any more.
    alice.core.accept_contact(alice.requests()[0]).unwrap();
    alice.core.block_contact(alice.core.contacts().unwrap()[0].id).unwrap();
    assert!(!fresh(&alice, &other));
    // One without a pass is good for as long as her nodes are.
    alice.core.set_device_onion(None).unwrap();
    alice.core.add_node(NODE).unwrap();
    assert!(fresh(&alice, &alice.code()));
    assert!(alice.core.code_is_fresh("hello").is_err());
    alice.drain_events();

    let day = Config { invite_ttl: Duration::from_millis(700), ..fast() };
    let late = Phone::open(&net, "Late", 'l', Store::open_in_memory(&[0x5A; 32]).unwrap(), day);
    let code = late.code();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!fresh(&late, &code), "a seventh of its time is over");
    assert_eq!(late.core.knows_pass(&pass_in(&code)), Some(true), "but it still works");
    alice.stop().await;
    late.stop().await;
}

/// A pass is over after a while, and with the address it leads to.
#[tokio::test]
async fn passes_end() {
    let net = FakeNet::new(66, Faults::default());
    let store = || Store::open_in_memory(&[0x5A; 32]).unwrap();
    let late = Phone::open(&net, "Late", 'l', store(), Config { invite_ttl: Duration::ZERO, ..fast() });
    let bob = Stranger::new("Bob");
    let code = late.code();
    assert_eq!(late.core.knows_pass(&pass_in(&code)), Some(false));
    assert_eq!(late.core.receive_letter(&pass_in(&code), &bob.request(&card_in(&code))), LetterAnswer::No);
    assert!(late.requests().is_empty());

    let alice = Phone::new(&net, "Alice", 'a');
    let ask = |who: &Stranger| {
        let code = alice.code();
        assert_eq!(alice.core.receive_letter(&pass_in(&code), &who.request(&card_in(&code))), LetterAnswer::Taken);
        alice.requests()[0]
    };
    let waits = pass_in(&alice.code());
    alice.core.remove_contact(ask(&bob)).unwrap();
    alice.core.block_contact(ask(&bob)).unwrap();
    assert_eq!(alice.core.knows_pass(&waits), Some(true), "declining somebody doesn't move her");
    for block in [true, false] {
        let waits = pass_in(&alice.code());
        let id = ask(&Stranger::new("Somebody"));
        alice.core.accept_contact(id).unwrap();
        if block { alice.core.block_contact(id) } else { alice.core.remove_contact(id) }.unwrap();
        assert_eq!(alice.core.knows_pass(&waits), Some(false), "they know the address, so it changes");
    }

    // Without an address of its own a phone has no letterbox.
    assert_eq!(pass_in(&alice.code()).len(), 16);
    alice.core.set_device_onion(None).unwrap();
    alice.core.add_node(NODE).unwrap();
    assert!(card_in(&alice.code()).invite_pass.is_empty());
    alice.stop().await;
    late.stop().await;
}

/// The cards that contacts get by themselves let nobody else in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_our_codes_have_a_pass() {
    let net = FakeNet::new(67, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    let at_bob = bob.add(&alice.code());
    until("Bob's request", || alice.requests().len() == 1).await;
    let bob_id = alice.requests()[0];
    alice.core.accept_contact(bob_id).unwrap();
    until("her card", || bob.invite(at_bob).is_none()).await;
    for (p, id) in [(&alice, bob_id), (&bob, at_bob)] {
        let signed = SignedContactCard::decode(p.core.contact(id).unwrap().card.as_slice()).unwrap();
        assert!(verify_card(&signed).unwrap().invite_pass.is_empty());
    }
    alice.stop().await;
    bob.stop().await;
}

/// The card in a request can name any address. Alice's phone connects to none
/// of them before she accepts.
#[tokio::test]
async fn nothing_in_a_request_is_dialled() {
    let net = FakeNet::new(68, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let mut mallory = Stranger::new("Mallory");
    mallory.card.mailboxes = vec![MailboxRef { node_addrs: vec![NODE.into()], inbox_id: vec![2; 32], availability: 0 }];
    let code = alice.code();
    assert_eq!(alice.core.receive_letter(&pass_in(&code), &mallory.request(&card_in(&code))), LetterAnswer::Taken);
    assert!(alice.core.contact_node_addrs().unwrap().is_empty());
    alice.core.accept_contact(alice.requests()[0]).unwrap();
    assert_eq!(alice.core.contact_node_addrs().unwrap(), [NODE]);
    alice.stop().await;
}

/// Alice's code names a helper phone too. What Bob wrote waits there while hers
/// is off, and his request doesn't hold it up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_helper_phone_takes_it_all_meanwhile() {
    let net = FakeNet::new(69, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    alice.core.add_node(NODE).unwrap();
    net.set_mailbox(&alice.ik, true);
    net.set_intermittent(&alice.ik, true);
    net.set_online(&alice.ik, false);
    let at_bob = bob.add(&alice.code());
    let hi = bob.core.send_text(at_bob, "hi", None).unwrap();
    until("the helper has his message", || bob.core.message(&hi).unwrap().unwrap().status == DeliveryStatus::Mailbox).await;
    assert_eq!(bob.invite(at_bob), Some(InviteState::OnItsWay), "that phone may be unplugged");

    alice.asleep.store(true, Ordering::Relaxed);
    net.set_online(&alice.ik, true);
    until("she fetches both", || alice.requests().first().is_some_and(|&id| alice.texts(id) == ["hi"])).await;
    // Now her own phone gets the request again, straight from his.
    alice.asleep.store(false, Ordering::Relaxed);
    until("it is there", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;
    assert_eq!(alice.core.contacts().unwrap().len(), 1);
    let (pass, _) = alice.letters.lock().unwrap()[0].clone();
    let mallory = Stranger::new("Mallory");
    assert_eq!(alice.core.receive_letter(&pass, &mallory.request(&card_in(&alice.code()))), LetterAnswer::No, "used");
    alice.stop().await;
    bob.stop().await;
}

/// Bob adds Alice again with a new code while she still has him: nobody has to
/// accept anything, and his app learns that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn somebody_who_has_us_already_answers_by_themselves() {
    let net = FakeNet::new(70, Faults::default());
    let mut alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    let at_bob = bob.add(&alice.code());
    until("Bob's request", || alice.requests().len() == 1).await;
    let bob_id = alice.requests()[0];
    alice.core.accept_contact(bob_id).unwrap();
    until("she accepted", || bob.invite(at_bob).is_none()).await;
    until("all is told", || [&alice, &bob].iter().all(|p| p.core.outbox_len().unwrap() == 0)).await;

    bob.core.remove_contact(at_bob).unwrap();
    net.set_address(&bob.ik, &onion('d'));
    bob.core.set_device_onion(Some(&onion('d'))).unwrap();
    next_second().await;
    alice.drain_events();
    let at_bob = bob.add(&alice.code());
    until("his new request is answered", || bob.invite(at_bob).is_none()).await;
    assert!(alice.requests().is_empty());
    bob.core.send_text(at_bob, "back again", None).unwrap();
    until("Bob's message", || alice.texts(bob_id) == ["back again"]).await;
    alice.core.send_text(bob_id, "good", None).unwrap();
    until("Alice's reply", || bob.texts(at_bob) == ["good"]).await;
    // Their cards don't go back and forth.
    until("quiet", || [&alice, &bob].iter().all(|p| p.core.outbox_len().unwrap() == 0)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = net.stats().attempts;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(net.stats().attempts, before);
    alice.stop().await;
    bob.stop().await;
}

/// In a group together, Bob hears from Alice before she has his request. That
/// is not her answer to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_traffic_is_no_answer() {
    let net = FakeNet::new(71, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    let bob = Phone::new(&net, "Bob", 'b');
    let carol = Phone::new(&net, "Carol", 'c');
    let mut at_carol = Vec::new();
    for p in [&alice, &bob] {
        p.add(&carol.code());
        until("a request", || carol.requests().len() == 1).await;
        let id = carol.requests()[0];
        carol.core.accept_contact(id).unwrap();
        at_carol.push(id);
    }
    until("both know", || [&alice, &bob].iter().all(|p| p.core.contacts().unwrap()[0].invite.is_none())).await;
    let g = carol.core.create_group("Hikers", &at_carol).unwrap();
    let gid = carol.core.group(g).unwrap().group_id;
    let group = |p: &Phone| p.core.groups().unwrap().into_iter().find(|g| g.group_id == gid);
    for p in [&alice, &bob] {
        until("the invite", || group(p).is_some()).await;
        p.core.accept_group_invite(group(p).unwrap().id).unwrap();
    }
    until("both joined", || [&alice, &bob, &carol].iter().all(|p| group(p).is_some_and(|g| g.member_count == 3 && g.state == GroupState::Joined))).await;

    alice.asleep.store(true, Ordering::Relaxed);
    let at_bob = bob.add(&alice.code());
    let (at_alice_group, at_bob_group) = (group(&alice).unwrap().id, group(&bob).unwrap().id);
    alice.core.send_group_text(at_alice_group, "hello all", None).unwrap();
    until("Alice's group message", || bob.core.group_messages(at_bob_group).unwrap().iter().any(|m| !m.outgoing)).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(bob.invite(at_bob), Some(InviteState::OnItsWay));

    alice.asleep.store(false, Ordering::Relaxed);
    until("Bob's request", || alice.requests().len() == 1).await;
    alice.core.accept_contact(alice.requests()[0]).unwrap();
    until("she accepted", || bob.invite(at_bob).is_none()).await;
    for p in [alice, bob, carol] {
        p.stop().await;
    }
}

/// The request and its pass survive a restart, and the pass doesn't last
/// forever on Bob's side either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_survives_a_restart_and_ends() {
    let dir = tempfile::tempdir().unwrap();
    let store = |name: &str| Store::open(dir.path().join(name), &[0x42; 32]).unwrap();
    let net = FakeNet::new(72, Faults::default());
    let alice = Phone::new(&net, "Alice", 'a');
    net.set_online(&alice.ik, false);
    let bob = Phone::open(&net, "Bob", 'b', store("bob.db"), fast());
    let short = Config { invite_ttl: Duration::from_millis(1), ..fast() };
    let carol = Phone::open(&net, "Carol", 'c', store("carol.db"), short.clone());
    let (at_bob, at_carol) = (bob.add(&alice.code()), carol.add(&alice.code()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    bob.stop().await;
    carol.stop().await;

    let bob = Phone::open(&net, "Bob", 'b', store("bob.db"), fast());
    let carol = Phone::open(&net, "Carol", 'c', store("carol.db"), short);
    until("Carol's pass is over", || carol.invite(at_carol) == Some(InviteState::Refused)).await;
    assert_eq!(bob.invite(at_bob), Some(InviteState::OnItsWay));
    net.set_online(&alice.ik, true);
    bob.core.on_network_changed().unwrap();
    until("Bob's request", || bob.invite(at_bob) == Some(InviteState::Delivered)).await;
    assert_eq!(alice.requests().len(), 1);
    for p in [alice, bob, carol] {
        p.stop().await;
    }
}
