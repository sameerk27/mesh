//! `MeshCore`: identity, contacts, and the send/receive pipeline.
//!
//! Send: Payload → pad (§5.3) → Olm encrypt → seal (§5.4) → outbox, all in
//! one transaction with the ratchet state. Receive: dedupe by envelope hash →
//! open → pick or create the Olm session → unpad → dedupe by message_id →
//! store, again in one transaction. One mutex guards the store and the Olm
//! account; nothing awaits while holding it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mesh_crypto::{
    DeviceKey, IdentityKey, MAX_DISPLAY_NAME, MailboxKey, MessageType, OlmAccount, OlmSession, decode_qr,
    encode_qr, open_envelope, pad_payload, prekey_info, safety_number, seal_envelope, sign_card, sign_key_update,
    sign_locator, sign_one_time_key, unpad_payload, verify_card,
};
use mesh_proto::{
    ContactCard, ContactIntro, Envelope, KeyUpdate, Locator, MailboxRef, Message, PROTOCOL_VERSION, Payload,
    Receipt, SignedContactCard, SignedOneTimeKey, Text, payload::Body, receipt::Kind,
};
use mesh_store::{
    ContactId, ContactRow, ContactState, Db, DeliveryStatus, IdentityRow, InboxSync, MessageId, MessageKind,
    MessageRow, NewContact, OutboxRow, ReceiptKind, SessionRow, Store, TransferState,
};
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::event::{Event, MessageView};
use crate::transport::{Route, Transport};
use crate::{CoreError, Result};

/// Tunables. Defaults follow PROTOCOL.md.
#[derive(Debug, Clone)]
pub struct Config {
    /// First retry delay (§6.4: 30 s).
    pub retry_base: Duration,
    /// Longest retry delay (§6.4: 1 h).
    pub retry_cap: Duration,
    /// Give up and mark `Failed` after this long (mailbox TTL, §7.3: 30 days).
    pub max_age: Duration,
    /// Broadcast buffer; a slower subscriber sees `Lagged`.
    pub event_capacity: usize,
    /// Most message IDs in one `Receipt` payload (keeps it ≤ 16 KiB bucket).
    pub receipt_batch: usize,
    /// Download incoming media as soon as its manifest arrives. Off by
    /// default: the app applies the user's rules (§8.3 step 4) and calls
    /// [`MeshCore::request_download`].
    pub auto_download: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            retry_base: Duration::from_secs(30),
            retry_cap: Duration::from_secs(3600),
            max_age: Duration::from_secs(30 * 86_400),
            event_capacity: 1024,
            receipt_batch: 256,
            auto_download: false,
        }
    }
}

/// What [`MeshCore::receive`] did with an envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inbound {
    /// Decrypted and processed.
    Accepted,
    /// Already processed (retransmission after a lost ACK).
    Duplicate,
    /// From a blocked contact; discarded.
    Dropped,
}

/// Settings key for the UnifiedPush endpoint.
pub(crate) const PUSH_ENDPOINT: &str = "push_endpoint";

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("OS random number generator failed");
    buf
}

pub(crate) fn id16(bytes: &[u8], what: &'static str) -> Result<MessageId> {
    bytes.try_into().map_err(|_| CoreError::Rejected(what))
}

/// The unlocked identity.
pub(crate) struct Me {
    ik: IdentityKey,
    dk: DeviceKey,
    olm: OlmAccount,
    fallback_key: [u8; 32],
    pickle_key: Zeroizing<[u8; 32]>,
    locator_secret: Zeroizing<[u8; 32]>,
    display_name: String,
}

impl Me {
    fn from_row(row: &IdentityRow) -> Result<Self> {
        Ok(Self {
            ik: IdentityKey::from_secret_bytes(&row.ik_secret),
            dk: DeviceKey::from_secret_bytes(&row.dk_secret),
            olm: OlmAccount::from_pickle(&row.olm_account, &row.pickle_key)?,
            fallback_key: row.fallback_key,
            pickle_key: Zeroizing::new(row.pickle_key),
            locator_secret: Zeroizing::new(row.locator_secret),
            display_name: row.display_name.clone(),
        })
    }

    /// A fresh signed card with one new inbox per enabled node (≤ 3, §7.2),
    /// bound to `contact` when we know who it is for.
    fn make_card(&self, db: &Db<'_>, contact: Option<ContactId>) -> Result<SignedContactCard> {
        let now = now_ms() / 1000;
        let mut mailboxes = Vec::new();
        for node in db.nodes()?.into_iter().filter(|n| n.enabled).take(3) {
            let inbox_id: [u8; 32] = random();
            db.add_inbox(&inbox_id, node.id, now)?;
            if let Some(c) = contact {
                db.bind_inbox(&inbox_id, c)?;
            }
            mailboxes.push(MailboxRef { node_addrs: vec![node.addr], inbox_id: inbox_id.to_vec() });
        }
        if mailboxes.is_empty() {
            return Err(CoreError::NoMailboxNode);
        }
        let card = ContactCard {
            version: PROTOCOL_VERSION,
            identity_key: self.ik.public().to_vec(),
            display_name: self.display_name.clone(),
            device_key: self.dk.public().to_vec(),
            olm_curve25519: self.olm.curve25519().to_vec(),
            olm_ed25519: self.olm.ed25519().to_vec(),
            fallback_key: self.fallback_key.to_vec(),
            locator_secret: self.locator_secret.to_vec(),
            mailboxes,
            issued_at: now,
        };
        Ok(sign_card(&self.ik, &card)?)
    }
}

pub(crate) struct State {
    pub(crate) store: Store,
    pub(crate) me: Option<Me>,
}

/// Shared between the API handle and the outbox worker.
pub(crate) struct Inner {
    state: Mutex<State>,
    pub(crate) transport: Arc<dyn Transport>,
    pub(crate) config: Config,
    pub(crate) wake: Notify,
    /// Media transfers changed (requested, new upload, network change).
    pub(crate) media_wake: Notify,
    pub(crate) events: broadcast::Sender<Event>,
    stopping: AtomicBool,
}

/// Contact card stored with a contact, decoded (it was verified when added).
pub(crate) fn card_of(c: &ContactRow) -> Result<ContactCard> {
    let signed = SignedContactCard::decode(c.card.as_slice())?;
    Ok(ContactCard::decode(signed.card.as_slice())?)
}

fn route_of(c: &ContactRow) -> Result<Route> {
    let card = card_of(c)?;
    Ok(Route {
        identity_key: c.identity_key,
        device_key: card.device_key.as_slice().try_into().map_err(|_| CoreError::Rejected("card device_key"))?,
        locator_secret: card
            .locator_secret
            .as_slice()
            .try_into()
            .map_err(|_| CoreError::Rejected("card locator_secret"))?,
        mailboxes: card.mailboxes,
    })
}

/// Our account on one mailbox node and the inbox changes it still needs (§7.2–7.3).
#[derive(Debug)]
pub struct MailboxAccount {
    pub node_id: i64,
    /// The node's multiaddr, ending in `/p2p/<PeerId>`.
    pub addr: String,
    pub mok: MailboxKey,
    pub registered: bool,
    /// The node said it pushes our endpoint on deposits (§7.5).
    pub push: bool,
    /// Inboxes handed out in cards that the node doesn't know yet.
    pub to_create: Vec<[u8; 32]>,
    /// Inboxes of blocked contacts to delete on the node.
    pub to_delete: Vec<[u8; 32]>,
}

impl Inner {
    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock leaves no half-written state behind
        // (every write is a transaction), so carrying on is safe.
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(crate) fn emit_status(&self, id: MessageId, contact: ContactId, status: DeliveryStatus) {
        let _ = self.events.send(Event::Status { id, contact, status });
    }

    /// Run `f` in a store transaction, logging (not propagating) failures:
    /// used by the background worker, which has no caller to report to.
    pub(crate) fn with_store<T: Default>(&self, f: impl FnOnce(&Db<'_>) -> Result<T>) -> T {
        let mut st = self.lock();
        match st.store.write(f) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "outbox store operation failed");
                T::default()
            }
        }
    }

    pub(crate) fn outbox_heads(&self) -> Vec<OutboxRow> {
        self.with_store(|db| Ok(db.outbox_heads()?))
    }

    pub(crate) fn route(&self, contact: ContactId) -> Option<Route> {
        let st = self.lock();
        let c = st.store.db().contact(contact).ok()??;
        route_of(&c).ok()
    }

    /// Turn owed receipts into sealed `Receipt` payloads in the outbox.
    pub(crate) fn flush_receipts(&self) {
        let batch = self.config.receipt_batch;
        let mut st = self.lock();
        let State { store, me } = &mut *st;
        let Some(me) = me.as_mut() else { return };
        let res: Result<()> = store.write(|db| {
            for (contact, kind) in db.pending_receipt_groups()? {
                let Some(c) = db.contact(contact)? else { continue };
                loop {
                    let ids = db.take_pending_receipts(contact, kind, batch)?;
                    if ids.is_empty() {
                        break;
                    }
                    if c.state != ContactState::Accepted {
                        continue; // owed to someone since blocked: drop them
                    }
                    let kind = match kind {
                        ReceiptKind::Delivered => Kind::Delivered,
                        ReceiptKind::Read => Kind::Read,
                    };
                    let receipt = Receipt { kind: kind as i32, message_ids: ids.iter().map(|i| i.to_vec()).collect() };
                    enqueue(db, me, &c, payload(Body::Receipt(receipt), None), None)?;
                }
            }
            Ok(())
        });
        if let Err(e) = res {
            tracing::warn!(error = %e, "flushing receipts failed");
        }
    }
}

pub(crate) fn payload(body: Body, reply_to: Option<MessageId>) -> Payload {
    Payload {
        message_id: random::<16>().to_vec(),
        sent_at_ms: now_ms(),
        reply_to: reply_to.map(|r| r.to_vec()),
        body: Some(body),
        padding: Vec::new(),
    }
}

fn save_session(db: &Db<'_>, me: &Me, contact: ContactId, session: &OlmSession) -> Result<()> {
    db.upsert_session(&SessionRow {
        session_id: session.session_id(),
        contact_id: contact,
        pickle: session.pickle(&me.pickle_key),
        last_used_ms: now_ms(),
    })?;
    Ok(())
}

/// Encrypt `p` for contact `c` and append it to their outbox queue. A new
/// outbound session opens with our card (`ContactIntro`), so a contact who
/// only has us from a remote link can still learn who we are (§4.2).
pub(crate) fn enqueue(db: &Db<'_>, me: &mut Me, c: &ContactRow, p: Payload, message_id: Option<&MessageId>) -> Result<()> {
    let card = card_of(c)?;
    let mut session = match db.sessions(c.id)?.first() {
        Some(s) => OlmSession::from_pickle(&s.pickle, &me.pickle_key)?,
        None => open_outbound(db, me, c, &card, None)?,
    };
    let env = seal(&mut session, me, &card, p)?;
    db.push_outbox(c.id, message_id, &env, now_ms())?;
    save_session(db, me, c.id, &session)
}

/// Start an outbound session with a claimed one-time key (§7.4) or the
/// card's fallback key, and queue our card as its first message.
fn open_outbound(
    db: &Db<'_>,
    me: &mut Me,
    c: &ContactRow,
    card: &ContactCard,
    one_time_key: Option<&[u8; 32]>,
) -> Result<OlmSession> {
    let key = one_time_key.map_or(card.fallback_key.as_slice(), |k| k.as_slice());
    let mut s = me.olm.create_outbound(&card.olm_curve25519, key)?;
    let intro = ContactIntro { card: Some(me.make_card(db, Some(c.id))?) };
    let env = seal(&mut s, me, card, payload(Body::Intro(intro), None))?;
    db.push_outbox(c.id, None, &env, now_ms())?;
    save_session(db, me, c.id, &s)?;
    Ok(s)
}

fn seal(session: &mut OlmSession, me: &Me, to: &ContactCard, p: Payload) -> Result<Vec<u8>> {
    let padded = Zeroizing::new(pad_payload(p)?);
    let (kind, ct) = session.encrypt(&padded)?;
    Ok(seal_envelope(&to.olm_curve25519, &me.ik.public(), kind, &ct)?.encode_to_vec())
}

/// Find (or create) the session for an incoming Olm message from a known
/// contact and decrypt it. Returns the session, plaintext and whether the
/// Olm account changed (a one-time key was used).
fn decrypt_known(
    db: &Db<'_>,
    me: &mut Me,
    c: &ContactRow,
    kind: MessageType,
    ct: &[u8],
) -> Result<(OlmSession, Vec<u8>, bool)> {
    let card = card_of(c)?;
    let sessions = db.sessions(c.id)?;
    if kind == MessageType::PreKey {
        let info = prekey_info(ct)?;
        if info.sender_curve25519.as_slice() != card.olm_curve25519 {
            return Err(CoreError::Rejected("pre-key sender key does not match contact card"));
        }
        if let Some(s) = sessions.iter().find(|s| s.session_id == info.session_id) {
            let mut session = OlmSession::from_pickle(&s.pickle, &me.pickle_key)?;
            let pt = session.decrypt(kind, ct)?;
            return Ok((session, pt, false));
        }
        let (session, pt) = me.olm.create_inbound(&card.olm_curve25519, ct)?;
        return Ok((session, pt, true));
    }
    for s in &sessions {
        let mut session = OlmSession::from_pickle(&s.pickle, &me.pickle_key)?;
        if let Ok(pt) = session.decrypt(kind, ct) {
            return Ok((session, pt, false));
        }
    }
    Err(CoreError::Crypto(mesh_crypto::CryptoError::Decrypt))
}

/// The public API (§10.1). Create inside a Tokio runtime: it spawns the outbox worker.
pub struct MeshCore {
    pub(crate) inner: Arc<Inner>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl MeshCore {
    /// Start the core on an open store. Loads the identity if there is one.
    pub fn open(store: Store, transport: Arc<dyn Transport>, config: Config) -> Result<Self> {
        let me = store.db().identity()?.as_ref().map(Me::from_row).transpose()?;
        let (events, _) = broadcast::channel(config.event_capacity.max(1));
        let inner = Arc::new(Inner {
            state: Mutex::new(State { store, me }),
            transport,
            config,
            wake: Notify::new(),
            media_wake: Notify::new(),
            events,
            stopping: AtomicBool::new(false),
        });
        let worker = tokio::spawn(crate::outbox::run(inner.clone()));
        Ok(Self { inner, worker: Mutex::new(Some(worker)) })
    }

    /// Stop the outbox worker and wait for it. Queued envelopes stay in the
    /// store and go out after the next `open`.
    pub async fn shutdown(&self) {
        self.inner.stopping.store(true, Ordering::Release);
        self.inner.wake.notify_one();
        let handle = self.worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(h) = handle {
            let _ = h.await;
        }
    }

    /// A new receiver for UI events.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    pub(crate) fn emit(&self, e: Event) {
        let _ = self.inner.events.send(e);
    }

    pub(crate) fn wake(&self) {
        self.inner.wake.notify_one();
    }

    // ───────────── identity and nodes ─────────────

    /// Make a new identity: IK, DK, Olm account with a fallback key, and LS.
    pub fn create_identity(&self, display_name: &str) -> Result<()> {
        if display_name.len() > MAX_DISPLAY_NAME {
            return Err(CoreError::NameTooLong);
        }
        let mut st = self.inner.lock();
        if st.me.is_some() {
            return Err(mesh_store::StoreError::IdentityExists.into());
        }
        let ik = IdentityKey::generate();
        let dk = DeviceKey::generate();
        let mut olm = OlmAccount::new();
        let fallback_key = olm.rotate_fallback_key();
        let pickle_key: [u8; 32] = random();
        let row = IdentityRow {
            ik_secret: *ik.secret_bytes(),
            dk_secret: *dk.secret_bytes(),
            olm_account: olm.pickle(&pickle_key),
            fallback_key,
            pickle_key,
            locator_secret: random(),
            display_name: display_name.to_owned(),
            created_at: now_ms() / 1000,
        };
        st.store.db().insert_identity(&row)?;
        st.me = Some(Me::from_row(&row)?);
        Ok(())
    }

    /// Our IK public key, if an identity exists.
    pub fn identity_key(&self) -> Option<[u8; 32]> {
        self.inner.lock().me.as_ref().map(|m| m.ik.public())
    }

    /// Our display name, if an identity exists.
    pub fn display_name(&self) -> Option<String> {
        self.inner.lock().me.as_ref().map(|m| m.display_name.clone())
    }

    /// Add a community node (multiaddr) to put in our cards.
    pub fn add_node(&self, addr: &str) -> Result<i64> {
        Ok(self.inner.lock().store.db().add_node(addr, now_ms() / 1000)?)
    }

    /// Our inboxes: `(inbox_id, node_id, bound contact)` (§7.2).
    pub fn inboxes(&self) -> Result<Vec<mesh_store::InboxRow>> {
        Ok(self.inner.lock().store.db().inboxes()?)
    }

    pub fn nodes(&self) -> Result<Vec<mesh_store::NodeRow>> {
        Ok(self.inner.lock().store.db().nodes()?)
    }

    /// Forget a node, its mailbox account and the inboxes on it.
    pub fn remove_node(&self, id: i64) -> Result<()> {
        Ok(self.inner.lock().store.db().remove_node(id)?)
    }

    /// Our signed card as a `MESH1:` QR string, with fresh inbox IDs.
    pub fn my_contact_card_qr(&self) -> Result<String> {
        let mut st = self.inner.lock();
        let State { store, me } = &mut *st;
        let me = me.as_ref().ok_or(CoreError::NoIdentity)?;
        let signed = store.write(|db| me.make_card(db, None))?;
        Ok(encode_qr(&signed))
    }

    // ───────────── contacts ─────────────

    /// Add (or refresh) a contact from a scanned `MESH1:` QR or link.
    pub fn add_contact(&self, qr: &str) -> Result<ContactId> {
        let (signed, card) = decode_qr(qr)?;
        let ik: [u8; 32] = card.identity_key.as_slice().try_into().map_err(|_| CoreError::Rejected("identity_key"))?;
        let mut st = self.inner.lock();
        let State { store, me } = &mut *st;
        let me = me.as_ref().ok_or(CoreError::NoIdentity)?;
        if ik == me.ik.public() {
            return Err(CoreError::OwnCard);
        }
        store.write(|db| {
            if let Some(c) = db.contact_by_identity(&ik)? {
                if c.state == ContactState::Blocked {
                    return Err(CoreError::ContactBlocked);
                }
                if card.issued_at > c.card_issued_at {
                    db.update_contact_card(c.id, &signed.encode_to_vec(), card.issued_at, &card.display_name)?;
                }
                db.set_contact_state(c.id, ContactState::Accepted)?;
                return Ok(c.id);
            }
            Ok(db.insert_contact(&NewContact {
                identity_key: ik,
                display_name: card.display_name.clone(),
                card: signed.encode_to_vec(),
                card_issued_at: card.issued_at,
                state: ContactState::Accepted,
                added_at: now_ms() / 1000,
            })?)
        })
    }

    pub fn contacts(&self) -> Result<Vec<ContactRow>> {
        Ok(self.inner.lock().store.db().contacts()?)
    }

    pub fn contact(&self, id: ContactId) -> Result<ContactRow> {
        self.inner.lock().store.db().contact(id)?.ok_or(CoreError::NoSuchContact)
    }

    /// Accept a contact request: its messages may now be shown, and we send
    /// the delivery receipts we held back.
    pub fn accept_contact(&self, id: ContactId) -> Result<()> {
        self.inner.lock().store.write(|db| {
            let c = db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
            if c.state == ContactState::Blocked {
                return Err(CoreError::ContactBlocked);
            }
            db.set_contact_state(id, ContactState::Accepted)?;
            for m in db.incoming_ids(id)? {
                db.add_pending_receipt(id, &m, ReceiptKind::Delivered)?;
            }
            Ok(())
        })?;
        self.wake();
        Ok(())
    }

    /// Block a contact: drop their envelopes and anything queued for them.
    pub fn block_contact(&self, id: ContactId) -> Result<()> {
        self.inner.lock().store.write(|db| {
            db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
            db.set_contact_state(id, ContactState::Blocked)?;
            db.outbox_clear_contact(id)?;
            // Their deposits are refused once the node deletes the inbox (§7.2).
            db.retire_contact_inboxes(id)?;
            Ok(())
        })
    }

    /// Mark a contact verified after an in-person safety-number check (§4.3).
    pub fn set_verified(&self, id: ContactId, verified: bool) -> Result<()> {
        Ok(self.inner.lock().store.db().set_contact_verified(id, verified)?)
    }

    /// The 60-digit safety number with a contact (§4.3).
    pub fn safety_number(&self, id: ContactId) -> Result<String> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?;
        let c = st.store.db().contact(id)?.ok_or(CoreError::NoSuchContact)?;
        Ok(safety_number(&me.ik.public(), &c.identity_key))
    }

    // ───────────── messages ─────────────

    /// Queue a text message. Returns its ID; status starts at `Queued`.
    pub fn send_text(&self, contact: ContactId, text: &str, reply_to: Option<MessageId>) -> Result<MessageId> {
        let p = payload(Body::Text(Text { body: text.to_owned() }), reply_to);
        let id = id16(&p.message_id, "message_id")?;
        {
            let mut st = self.inner.lock();
            let State { store, me } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
                match c.state {
                    ContactState::Accepted => {}
                    ContactState::Blocked => return Err(CoreError::ContactBlocked),
                    ContactState::Request => return Err(CoreError::ContactNotAccepted),
                }
                db.insert_message(&MessageRow {
                    id,
                    contact_id: contact,
                    outgoing: true,
                    kind: MessageKind::Text,
                    body: text.as_bytes().to_vec(),
                    reply_to,
                    sent_at_ms: p.sent_at_ms,
                    received_at_ms: None,
                    status: DeliveryStatus::Queued,
                })?;
                enqueue(db, me, &c, p, Some(&id))
            })?;
        }
        self.emit(Event::Status { id, contact, status: DeliveryStatus::Queued });
        self.wake();
        Ok(id)
    }

    /// Mark incoming messages up to `up_to` read and send a read receipt.
    pub fn mark_read(&self, contact: ContactId, up_to: MessageId) -> Result<()> {
        self.inner.lock().store.write(|db| {
            let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
            for id in db.unread_incoming_up_to(contact, &up_to)? {
                db.advance_status(&id, contact, DeliveryStatus::Read)?;
                if c.state == ContactState::Accepted {
                    db.add_pending_receipt(contact, &id, ReceiptKind::Read)?;
                }
            }
            Ok::<_, CoreError>(())
        })?;
        self.wake();
        Ok(())
    }

    /// A conversation in display order.
    pub fn messages(&self, contact: ContactId) -> Result<Vec<MessageView>> {
        let st = self.inner.lock();
        let db = st.store.db();
        db.messages(contact)?.into_iter().map(|r| crate::media::view(&db, r)).collect()
    }

    pub fn message(&self, id: &MessageId) -> Result<Option<MessageView>> {
        let st = self.inner.lock();
        let db = st.store.db();
        db.message(id)?.map(|r| crate::media::view(&db, r)).transpose()
    }

    /// Envelopes still waiting for a transport ACK.
    pub fn outbox_len(&self) -> Result<u64> {
        Ok(self.inner.lock().store.db().outbox_len()?)
    }

    /// The network changed: retry everything now (§6.4 step 4).
    pub fn on_network_changed(&self) -> Result<()> {
        {
            let st = self.inner.lock();
            st.store.db().outbox_retry_all_now(now_ms())?;
            // Interrupted transfers resume where they stopped (§8.3).
            st.store.db().media_retry_all_now()?;
        }
        self.wake();
        self.inner.media_wake.notify_one();
        Ok(())
    }

    // ───────────── network support (P3) ─────────────

    /// How to reach a contact: keys, locator secret and mailboxes from their card.
    pub fn contact_route(&self, id: ContactId) -> Result<Route> {
        let c = self.contact(id)?;
        route_of(&c)
    }

    /// Our locator for `addrs`, signed by IK, plus LS to seal it with (§6.3).
    pub fn signed_locator(&self, addrs: Vec<String>) -> Result<(Locator, Zeroizing<[u8; 32]>)> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?;
        let loc = sign_locator(&me.ik, &me.dk.public(), addrs, now_ms() / 1000);
        Ok((loc, me.locator_secret.clone()))
    }

    /// Our account on every enabled node, creating MOKs for new nodes.
    pub fn mailbox_accounts(&self) -> Result<Vec<MailboxAccount>> {
        self.inner.lock().store.write(|db| {
            let now = now_ms() / 1000;
            for n in db.nodes()?.into_iter().filter(|n| n.enabled) {
                let seed: [u8; 32] = random();
                db.ensure_mailbox_account(n.id, &seed, now)?;
            }
            db.mailbox_accounts()?
                .into_iter()
                .map(|a| {
                    Ok(MailboxAccount {
                        to_create: db.inboxes_in_state(a.node_id, InboxSync::CreatePending)?,
                        to_delete: db.inboxes_in_state(a.node_id, InboxSync::DeletePending)?,
                        node_id: a.node_id,
                        addr: a.addr,
                        mok: MailboxKey::from_secret_bytes(&a.mok_secret),
                        registered: a.registered,
                        push: a.push,
                    })
                })
                .collect::<Result<Vec<_>>>()
        })
    }

    pub fn set_mailbox_registered(&self, node_id: i64, registered: bool) -> Result<()> {
        Ok(self.inner.lock().store.db().set_mailbox_registered(node_id, registered)?)
    }

    /// `Register` succeeded on this node; `push` is whether it will wake us.
    pub fn set_mailbox_push(&self, node_id: i64, push: bool) -> Result<()> {
        Ok(self.inner.lock().store.db().set_mailbox_push(node_id, push)?)
    }

    /// The UnifiedPush endpoint we give our mailboxes (§7.5), if any.
    pub fn push_endpoint(&self) -> Result<Option<String>> {
        Ok(self.inner.lock().store.db().setting(PUSH_ENDPOINT)?)
    }

    /// Set or clear the UnifiedPush endpoint. When it changes, every mailbox
    /// account is marked for `Register` again so the nodes learn it on the
    /// next sync. Returns whether it changed.
    pub fn set_push_endpoint(&self, endpoint: Option<&str>) -> Result<bool> {
        let endpoint = endpoint.map(str::trim).filter(|e| !e.is_empty());
        if endpoint.is_some_and(|e| e.len() > 2048 || !(e.starts_with("https://") || e.starts_with("http://"))) {
            return Err(CoreError::BadPushEndpoint);
        }
        self.inner.lock().store.write(|db| {
            if db.setting(PUSH_ENDPOINT)?.as_deref() == endpoint {
                return Ok(false);
            }
            db.set_setting(PUSH_ENDPOINT, endpoint)?;
            db.reregister_all()?;
            Ok(true)
        })
    }

    /// The node now has this inbox (or, if it was retired, no longer has it).
    pub fn inbox_synced(&self, inbox_id: &[u8; 32], deleted: bool) -> Result<()> {
        let st = self.inner.lock();
        let db = st.store.db();
        if deleted { db.remove_inbox(inbox_id)? } else { db.set_inbox_sync(inbox_id, InboxSync::Created)? }
        Ok(())
    }

    /// Generate `count` one-time keys signed by IK for a key bundle, plus our
    /// current fallback key (§7.4). The account is saved before returning.
    pub fn one_time_keys_for_upload(&self, count: usize) -> Result<(Vec<SignedOneTimeKey>, KeyUpdate)> {
        let mut st = self.inner.lock();
        let State { store, me } = &mut *st;
        let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
        let keys = me.olm.generate_one_time_keys(count);
        store.db().update_olm_account(&me.olm.pickle(&me.pickle_key))?;
        let signed = keys.iter().map(|k| sign_one_time_key(&me.ik, k)).collect();
        Ok((signed, sign_key_update(&me.ik, &me.fallback_key, now_ms() / 1000)))
    }

    /// Open the outbound session to a contact now, with a one-time key
    /// claimed from their mailbox when we got one (§5.2). No-op if a session
    /// exists. Returns whether a session was opened.
    pub fn establish_session(&self, contact: ContactId, one_time_key: Option<[u8; 32]>) -> Result<bool> {
        let opened = {
            let mut st = self.inner.lock();
            let State { store, me } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
                if c.state != ContactState::Accepted {
                    return Err(CoreError::ContactNotAccepted);
                }
                if !db.sessions(contact)?.is_empty() {
                    return Ok(false);
                }
                let card = card_of(&c)?;
                open_outbound(db, me, &c, &card, one_time_key.as_ref())?;
                Ok(true)
            })?
        };
        if opened {
            self.wake();
        }
        Ok(opened)
    }

    /// A stored media chunk by ID, for `/mesh/chunk` (§8.3).
    pub fn chunk(&self, chunk_id: &[u8; 32]) -> Result<Option<Vec<u8>>> {
        Ok(self.inner.lock().store.db().chunk_data(chunk_id)?)
    }

    // ───────────── receive ─────────────

    /// Process one envelope from the network (direct or fetched from a mailbox).
    pub fn receive(&self, bytes: &[u8]) -> Result<Inbound> {
        let hash: [u8; 32] = blake3::hash(bytes).into();
        let mut events = Vec::new();
        let outcome = {
            let mut st = self.inner.lock();
            let State { store, me } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            if store.db().is_seen(&hash)? {
                return Ok(Inbound::Duplicate);
            }
            let envelope = Envelope::decode(bytes)?;
            let (sender_ik, kind, ct) = open_envelope(&me.olm, &envelope)?;
            let auto = self.inner.config.auto_download;
            store.write(|db| receive_in_tx(db, me, &hash, sender_ik, kind, &ct, auto, &mut events))?
        };
        let media = events.iter().any(|e| matches!(e, Event::Message(m) if matches!(m.body, crate::MessageBody::Media(_))));
        for e in events {
            self.emit(e);
        }
        self.wake();
        if media {
            self.inner.media_wake.notify_one();
        }
        Ok(outcome)
    }
}

impl Drop for MeshCore {
    fn drop(&mut self) {
        self.inner.stopping.store(true, Ordering::Release);
        self.inner.wake.notify_one();
    }
}

#[allow(clippy::too_many_arguments)]
fn receive_in_tx(
    db: &Db<'_>,
    me: &mut Me,
    hash: &[u8; 32],
    sender_ik: [u8; 32],
    kind: MessageType,
    ct: &[u8],
    auto_download: bool,
    events: &mut Vec<Event>,
) -> Result<Inbound> {
    let now = now_ms();
    let (contact, session, plaintext, account_changed) = match db.contact_by_identity(&sender_ik)? {
        Some(c) if c.state == ContactState::Blocked => {
            db.mark_seen(hash, now)?;
            return Ok(Inbound::Dropped);
        }
        Some(c) => {
            let (s, pt, changed) = decrypt_known(db, me, &c, kind, ct)?;
            (c, s, pt, changed)
        }
        None => {
            // First contact: only a pre-key message carrying the sender's card (§4.2).
            if kind != MessageType::PreKey {
                return Err(CoreError::Rejected("normal message from unknown sender"));
            }
            let info = prekey_info(ct)?;
            let (session, pt) = me.olm.create_inbound(&info.sender_curve25519, ct)?;
            let p = unpad_payload(&pt)?;
            let Some(Body::Intro(ContactIntro { card: Some(signed) })) = &p.body else {
                return Err(CoreError::Rejected("first message from unknown sender is not an intro"));
            };
            let card = verify_card(signed)?;
            if card.identity_key != sender_ik || card.olm_curve25519 != info.sender_curve25519 {
                return Err(CoreError::Rejected("intro card does not match sender"));
            }
            let id = db.insert_contact(&NewContact {
                identity_key: sender_ik,
                display_name: card.display_name.clone(),
                card: signed.encode_to_vec(),
                card_issued_at: card.issued_at,
                state: ContactState::Request,
                added_at: now / 1000,
            })?;
            events.push(Event::ContactRequest { contact: id, display_name: card.display_name });
            let c = db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
            (c, session, pt, true)
        }
    };

    save_session(db, me, contact.id, &session)?;
    if account_changed {
        db.update_olm_account(&me.olm.pickle(&me.pickle_key))?;
    }
    db.mark_seen(hash, now)?;
    let p = unpad_payload(&plaintext)?;
    handle_payload(db, &contact, p, now, auto_download, events)?;
    Ok(Inbound::Accepted)
}

fn handle_payload(
    db: &Db<'_>,
    c: &ContactRow,
    p: Payload,
    now: u64,
    auto_download: bool,
    events: &mut Vec<Event>,
) -> Result<()> {
    let reply_to = p.reply_to.as_deref().map(|r| id16(r, "reply_to")).transpose()?;
    let (kind, body) = match p.body {
        Some(Body::Text(t)) => (MessageKind::Text, t.body.into_bytes()),
        Some(Body::Media(m)) => {
            let ids = crate::media::check_manifest(&m)?;
            let id = id16(&p.message_id, "message_id")?;
            let row = incoming(c, id, MessageKind::Media, m.encode_to_vec(), reply_to, p.sent_at_ms, now);
            // Chunk rows first, so the event already carries the transfer state.
            if db.message(&id)?.is_none() {
                db.insert_message(&row)?;
                db.put_chunk_ids(&id, &ids)?;
                let wanted = auto_download && c.state == ContactState::Accepted;
                db.insert_media(&id, if wanted { TransferState::Pending } else { TransferState::Idle })?;
                announce_incoming(db, c, &row, events)?;
            }
            return Ok(());
        }
        Some(Body::Receipt(r)) => {
            let status = match Kind::try_from(r.kind) {
                Ok(Kind::Delivered) => DeliveryStatus::Delivered,
                Ok(Kind::Read) => DeliveryStatus::Read,
                _ => return Err(CoreError::Rejected("receipt kind")),
            };
            for raw in &r.message_ids {
                let id = id16(raw, "receipt message_id")?;
                // It arrived, so there is nothing left to resend.
                db.outbox_remove_message(c.id, &id)?;
                if let Some(s) = db.advance_status(&id, c.id, status)? {
                    events.push(Event::Status { id, contact: c.id, status: s });
                }
            }
            return Ok(());
        }
        Some(Body::Intro(ContactIntro { card: Some(signed) })) => {
            // A known contact re-sent their card (new session); keep the newer one.
            let card = verify_card(&signed)?;
            if card.identity_key == c.identity_key && card.issued_at > c.card_issued_at {
                db.update_contact_card(c.id, &signed.encode_to_vec(), card.issued_at, &card.display_name)?;
            }
            return Ok(());
        }
        // Profile, device, key and mailbox updates arrive in later phases;
        // typing is never stored.
        _ => return Ok(()),
    };
    let id = id16(&p.message_id, "message_id")?;
    let row = incoming(c, id, kind, body, reply_to, p.sent_at_ms, now);
    store_incoming(db, c, &row, events)?;
    Ok(())
}

fn incoming(
    c: &ContactRow,
    id: MessageId,
    kind: MessageKind,
    body: Vec<u8>,
    reply_to: Option<MessageId>,
    sent_at_ms: u64,
    now: u64,
) -> MessageRow {
    MessageRow {
        id,
        contact_id: c.id,
        outgoing: false,
        kind,
        body,
        reply_to,
        sent_at_ms,
        received_at_ms: Some(now),
        status: DeliveryStatus::Delivered,
    }
}

/// Store a displayable message once; returns whether it was new.
fn store_incoming(db: &Db<'_>, c: &ContactRow, row: &MessageRow, events: &mut Vec<Event>) -> Result<bool> {
    if !db.insert_message(row)? {
        return Ok(false);
    }
    announce_incoming(db, c, row, events)?;
    Ok(true)
}

/// Owe a delivery receipt and tell the UI. Requests stay invisible and
/// unacknowledged until accepted (§4.2).
fn announce_incoming(db: &Db<'_>, c: &ContactRow, row: &MessageRow, events: &mut Vec<Event>) -> Result<()> {
    if c.state == ContactState::Accepted {
        db.add_pending_receipt(c.id, &row.id, ReceiptKind::Delivered)?;
        events.push(Event::Message(Box::new(crate::media::view(db, row.clone())?)));
    }
    Ok(())
}
