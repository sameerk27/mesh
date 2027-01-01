//! `MeshCore`: identity, contacts, and the send/receive pipeline.
//!
//! Send: Payload → pad (§5.3) → Olm encrypt → seal (§5.4) → outbox, all in
//! one transaction with the ratchet state. Receive: dedupe by envelope hash →
//! open → pick or create the Olm session → unpad → dedupe by message_id →
//! store, again in one transaction. One mutex guards the store and the Olm
//! account; nothing awaits while holding it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mesh_crypto::{
    DeviceKey, IdentityKey, MAX_DISPLAY_NAME, MailboxKey, MessageType, OlmAccount, OlmSession, decode_text,
    encode_qr, new_invite_pass, open_envelope, open_request, pad_payload, pass_id, prekey_info, request_in, safety_number, seal_envelope, sign_card, sign_group_card,
    sign_key_update, sign_admin_request, sign_friend_proof, sign_locator, sign_one_time_key, unpad_payload,
    verify_card,
};
use mesh_net::{LetterAnswer, Pass};
use mesh_proto::{
    AdminRequest, ContactCard, ContactIntro, Envelope, FriendProof, KeyUpdate, Locator, MailboxRef, Message,
    PROTOCOL_VERSION, Payload, ProfileUpdate, Receipt, SignedContactCard, SignedGroupCard, SignedOneTimeKey, Text, Typing, admin_request,
    availability, card_features, payload::Body, receipt::Kind,
};
use mesh_store::{
    ContactId, ContactRow, ContactState, Db, DeliveryStatus, GroupRef, IdentityRow, InboxSync, InvitePass, InviteState, MessageCursor, MessageId,
    MessageKind, MessageRow, NewContact, NodeKind, NodeRow, OutboxRow, ReceiptKind, SessionRow, Store,
    TransferState,
};
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::changes;
use crate::event::{Event, MessageView};
use crate::groups::{Cx, GroupMemory};
use crate::transport::{BoxFuture, Route, Transport};
use crate::{CoreError, Result};

/// Tunables. Defaults follow PROTOCOL.md.
#[derive(Debug, Clone)]
pub struct Config {
    /// First retry delay (§6.4: 30 s).
    pub retry_base: Duration,
    /// Longest retry delay (§6.4: 1 h).
    pub retry_cap: Duration,
    /// The same for a contact we can only wait for: their phone has an onion
    /// address, and nothing tells us when it comes back online unless it
    /// connects to us (docs/TOR_PLAN.md T7).
    pub retry_cap_onion: Duration,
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
    /// How long the invite pass in a code of ours lets somebody in (§6.7: 7 days).
    pub invite_ttl: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            retry_base: Duration::from_secs(30),
            retry_cap: Duration::from_secs(3600),
            retry_cap_onion: Duration::from_secs(5 * 60),
            max_age: Duration::from_secs(30 * 86_400),
            event_capacity: 1024,
            receipt_batch: 256,
            auto_download: false,
            invite_ttl: Duration::from_secs(7 * 86_400),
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
    /// From someone we can't place yet (a group member whose commit hasn't
    /// arrived, §5.5.2): kept in memory for a while and tried again when a
    /// roster changes. Safe to ACK.
    Held,
}

/// What this app understands, for the `features` of our cards.
pub(crate) const FEATURES: u32 = card_features::GROUPS | card_features::CHANGES | card_features::PASS_ON;
/// Settings key: the `features` in the cards that people have from us.
pub(crate) const FEATURES_SENT: &str = "features_sent";

/// Settings key: this database came from a backup and nobody knows yet (§9).
pub(crate) const RESTORED: &str = "restored";

/// Settings key for the UnifiedPush endpoint.
pub(crate) const PUSH_ENDPOINT: &str = "push_endpoint";
/// Settings keys, set while the user has these turned off.
const READ_RECEIPTS_OFF: &str = "read_receipts_off";
/// Before the name of a setting that is the app's own ([`MeshCore::app_setting`]).
const APP_SETTING: &str = "app:";
const TYPING_OFF: &str = "typing_off";
/// Settings keys: this phone's own onion address, without `/p2p/`, and how
/// often blocking someone replaced it.
const DEVICE_ONION: &str = "device_onion";
const ONION_GENERATION: &str = "onion_generation";

/// Setting: we removed this contact once, and the IDs of the sessions we had
/// with them. Kept when they are added again: they weren't told, and their app
/// may go on sending on those sessions.
fn removed_key(identity_key: &[u8; 32]) -> String {
    use std::fmt::Write;
    identity_key.iter().fold("removed_contact.".to_owned(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// The sessions from before we removed them; `None` if we never did.
fn removed_sessions(db: &Db<'_>, identity_key: &[u8; 32]) -> Result<Option<Vec<String>>> {
    let ids = db.setting(&removed_key(identity_key))?;
    Ok(ids.map(|v| v.split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect()))
}

/// Remember `sessions` for [`removed_sessions`], next to the earlier ones.
fn note_removed_sessions(db: &Db<'_>, identity_key: &[u8; 32], sessions: Vec<String>) -> Result<()> {
    const KEEP: usize = 100;
    let mut ids = removed_sessions(db, identity_key)?.unwrap_or_default();
    for s in sessions {
        if !ids.contains(&s) {
            ids.push(s);
        }
    }
    let skip = ids.len().saturating_sub(KEEP);
    db.set_setting(&removed_key(identity_key), Some(&ids[skip..].join(",")))?;
    Ok(())
}

/// We accepted `contact`: they get our card. It tells their app that we did
/// (§6.7), and if we removed them before, they may only have the one from
/// then, which no longer leads to us.
fn send_card_on_accept(db: &Db<'_>, me: &mut Me, contact: ContactId) -> Result<()> {
    let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
    if !has_address(db)? {
        return Ok(());
    }
    send_new_card(db, me, &c)
}

/// How many of the invite passes we gave out we keep (§6.7).
const KEEP_PASSES: usize = 200;

/// The name our onion service is kept under ([`mesh_net::TorConfig::onion_name`]).
/// A new one after each block, so a new address: the blocked contact knows
/// the old one, as they know the old locator secret (§6.3).
pub(crate) fn onion_name(db: &Db<'_>) -> Result<String> {
    Ok(match onion_generation(db)? {
        0 => mesh_net::ONION_NAME.to_owned(),
        n => format!("{}-{n}", mesh_net::ONION_NAME),
    })
}

fn onion_generation(db: &Db<'_>) -> Result<u64> {
    Ok(db.setting(ONION_GENERATION)?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// `ContactCard.device_addrs` for our cards.
fn device_addrs(db: &Db<'_>) -> Result<Vec<String>> {
    Ok(db.setting(DEVICE_ONION)?.into_iter().collect())
}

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
    pub(crate) ik: IdentityKey,
    dk: DeviceKey,
    pub(crate) olm: OlmAccount,
    fallback_key: [u8; 32],
    pub(crate) pickle_key: Zeroizing<[u8; 32]>,
    locator_secret: Zeroizing<[u8; 32]>,
    display_name: String,
}

impl Me {
    /// Go back to the stored Olm account, after a transaction that used one
    /// of its keys in memory didn't commit.
    fn reload_olm(&mut self, db: &Db<'_>) -> Result<()> {
        let stored = db.identity()?.ok_or(CoreError::NoIdentity)?;
        self.olm = OlmAccount::from_pickle(&stored.olm_account, &self.pickle_key)?;
        Ok(())
    }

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

    /// A signed card on up to 3 nodes picked by [`pick_mailboxes`] (§7.6.6),
    /// with our nodes' current addresses. For a card shown as a QR code
    /// (`contact` = `None`) every inbox is new (§7.2). For a known contact,
    /// each node reuses the inbox already bound to them there, and only a
    /// node they have none on gets a new one: so a contact keeps one inbox
    /// per node, and a card re-sent because a node moved (§7.6.9) changes
    /// only the address.
    ///
    /// `pass` lets one stranger in with a contact request (§6.7), so it is
    /// only for a card that we show or send ourselves.
    fn make_card(&self, db: &Db<'_>, contact: Option<ContactId>, pass: Option<Pass>) -> Result<SignedContactCard> {
        let now = now_ms() / 1000;
        let bound = match contact {
            Some(c) => db.contact_inboxes(c)?,
            None => Vec::new(),
        };
        let mut mailboxes = Vec::new();
        for node in pick_mailboxes(db.nodes()?) {
            let inbox_id = match bound.iter().find(|(_, n)| *n == node.id) {
                Some((id, _)) => *id,
                None => {
                    let id: [u8; 32] = random();
                    db.add_inbox(&id, node.id, now)?;
                    if let Some(c) = contact {
                        db.bind_inbox(&id, c)?;
                    }
                    id
                }
            };
            let availability = if node.always_on() { availability::ALWAYS_ON } else { availability::INTERMITTENT };
            mailboxes.push(MailboxRef { node_addrs: node.addrs(), inbox_id: inbox_id.to_vec(), availability });
        }
        let device_addrs = device_addrs(db)?;
        if mailboxes.is_empty() && device_addrs.is_empty() {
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
            features: FEATURES,
            device_addrs,
            invite_pass: pass.map(Vec::from).unwrap_or_default(),
        };
        Ok(sign_card(&self.ik, &card)?)
    }

    /// Our card for one group (§5.5.2): no locator secret, and one fresh
    /// inbox per mailbox node, used only for this group and deleted when we
    /// leave it.
    pub(crate) fn make_group_card(&self, db: &Db<'_>, group: GroupRef, group_id: &[u8]) -> Result<SignedGroupCard> {
        let now = now_ms() / 1000;
        let mut mailboxes = Vec::new();
        for node in pick_mailboxes(db.nodes()?) {
            let inbox_id: [u8; 32] = random();
            db.add_group_inbox(&inbox_id, node.id, group, now)?;
            let availability = if node.always_on() { availability::ALWAYS_ON } else { availability::INTERMITTENT };
            mailboxes.push(MailboxRef { node_addrs: node.addrs(), inbox_id: inbox_id.to_vec(), availability });
        }
        // Our phone's own address is for contacts, and it lets nobody else in,
        // so it isn't in this card. Without a mailbox either, they pass on what
        // the other members write (§5.5.7). They need that address for it.
        if mailboxes.is_empty() && device_addrs(db)?.is_empty() {
            return Err(CoreError::NoMailboxNode);
        }
        self.group_card_with(group_id, mailboxes, now)
    }

    /// Our card for a group we are in, keeping the group inboxes members
    /// already deposit to: only the keys change (an `update_card` commit,
    /// §5.5.3). Falls back to fresh inboxes when none is left.
    pub(crate) fn current_group_card(&self, db: &Db<'_>, group: GroupRef, group_id: &[u8]) -> Result<SignedGroupCard> {
        let nodes = db.nodes()?;
        let mailboxes: Vec<MailboxRef> = db
            .group_inboxes(group)?
            .into_iter()
            .filter_map(|(inbox_id, node_id)| {
                let node = nodes.iter().find(|n| n.id == node_id)?;
                let availability = if node.always_on() { availability::ALWAYS_ON } else { availability::INTERMITTENT };
                Some(MailboxRef { node_addrs: node.addrs(), inbox_id: inbox_id.to_vec(), availability })
            })
            .collect();
        if mailboxes.is_empty() {
            return self.make_group_card(db, group, group_id);
        }
        self.group_card_with(group_id, mailboxes, now_ms() / 1000)
    }

    fn group_card_with(&self, group_id: &[u8], mailboxes: Vec<MailboxRef>, now: u64) -> Result<SignedGroupCard> {
        let card = ContactCard {
            version: PROTOCOL_VERSION,
            identity_key: self.ik.public().to_vec(),
            display_name: self.display_name.clone(),
            device_key: self.dk.public().to_vec(),
            olm_curve25519: self.olm.curve25519().to_vec(),
            olm_ed25519: self.olm.ed25519().to_vec(),
            fallback_key: self.fallback_key.to_vec(),
            locator_secret: Vec::new(),
            mailboxes,
            issued_at: now,
            features: FEATURES,
            // For contacts only, which not every member is.
            device_addrs: Vec::new(),
            invite_pass: Vec::new(),
        };
        Ok(sign_group_card(&self.ik, group_id, &card)?)
    }
}

pub(crate) struct State {
    pub(crate) store: Store,
    pub(crate) me: Option<Me>,
    /// In-memory group bookkeeping (held envelopes, request rate limits).
    pub(crate) groups: GroupMemory,
}

/// Shared between the API handle and the outbox worker.
pub(crate) struct Inner {
    state: Mutex<State>,
    pub(crate) transport: Arc<dyn Transport>,
    pub(crate) config: Config,
    pub(crate) wake: Notify,
    /// Media transfers changed (requested, new upload, network change).
    pub(crate) media_wake: Notify,
    /// Our locator secret changed: publish under the new one and hide the
    /// records under the old one (§6.3).
    pub(crate) locator_wake: Notify,
    pub(crate) events: broadcast::Sender<Event>,
    stopping: AtomicBool,
    /// When [`Inner::housekeeping`] last ran (ms).
    last_housekeeping: AtomicU64,
    /// Counts [`MeshCore::on_network_changed`]: a send that began before one
    /// and fails after it is tried again soon, like everything else.
    pub(crate) retry_round: AtomicU64,
}

/// One allowlist entry for a phone node (§7.6.4): an IK that may register,
/// and the DK that may reserve a relay slot, when known.
pub type AllowEntry = ([u8; 32], Option<[u8; 32]>);

/// Where message `id` sits in its conversation, if `belongs` says it is
/// in the one being paged: a cursor from another chat would page that chat's
/// timestamps into this one.
pub(crate) fn cursor(db: &Db<'_>, id: &MessageId, belongs: impl Fn(&MessageRow) -> bool) -> Result<MessageCursor> {
    match db.message(id)? {
        Some(m) if belongs(&m) => Ok((m.sent_at_ms, m.id)),
        _ => Err(CoreError::NoSuchMessage),
    }
}

/// Up to three enabled nodes for a card (§7.6.6): always-on nodes first
/// (so there is at least one when we know one), then our own helper, which
/// we can always fetch from, then the rest; within each group the best
/// observed uptime first.
pub(crate) fn pick_mailboxes(nodes: Vec<NodeRow>) -> Vec<NodeRow> {
    let mut nodes: Vec<NodeRow> = nodes.into_iter().filter(|n| n.enabled).collect();
    // Default nodes last (P12-a, D24): they fill a card only while we have
    // fewer than three of our own or our contacts'.
    nodes.sort_by(|a, b| {
        (a.kind == NodeKind::Default)
            .cmp(&(b.kind == NodeKind::Default))
            .then(b.always_on().cmp(&a.always_on()))
            .then((b.kind == NodeKind::Own).cmp(&(a.kind == NodeKind::Own)))
            .then(b.uptime().total_cmp(&a.uptime()))
            .then(a.id.cmp(&b.id))
    });
    nodes.truncate(3);
    nodes
}

/// Every node address in the card of a contact we accepted (§7.6.7), except
/// onion addresses: these are bootstrap candidates, and joining the DHT isn't
/// worth starting Tor for. Not those in a contact request: we would connect to
/// whatever address a stranger wrote there.
pub(crate) fn contact_node_addrs(db: &Db<'_>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for c in db.contacts()? {
        if c.state != ContactState::Accepted {
            continue;
        }
        if let Ok(card) = card_of(&c) {
            for mb in card.mailboxes {
                for a in mb.node_addrs {
                    if !a.starts_with("/onion3/") && !out.contains(&a) {
                        out.push(a);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// A node a contact offers in their card (P12-c): one we may keep a
/// mailbox on, if we choose to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferedNode {
    /// The node's address (ends in `/p2p/<PeerId>`).
    pub addr: String,
    /// `availability` from their card: always-on or intermittent (§7.6.6).
    pub availability: u32,
    /// Our node row for it, when we already use it.
    pub node_id: Option<i64>,
}

/// The nodes `card` offers, each with all its dialable addresses (at least
/// one): mailboxes that announce an availability (old cards say 0 and offer
/// nothing) (§7.6.6, §7.6.7).
fn offers(card: &ContactCard) -> Vec<(Vec<String>, u32)> {
    let mut out: Vec<(Vec<String>, u32)> = Vec::new();
    for mb in &card.mailboxes {
        if mb.availability == availability::UNKNOWN {
            continue;
        }
        let addrs: Vec<String> = mb.node_addrs.iter().filter(|a| a.contains("/p2p/")).cloned().collect();
        if let Some(first) = addrs.first()
            && !out.iter().any(|(a, _)| same_node(&a[0], first))
        {
            out.push((addrs, mb.availability));
        }
    }
    out
}

/// Whether two addresses lead to the same node, by the PeerId at their end.
fn same_node(a: &str, b: &str) -> bool {
    let peer = |addr: &str| addr.rsplit_once("/p2p/").map(|(_, p)| p.to_owned());
    peer(a).is_some_and(|p| peer(b) == Some(p))
}

/// Keep a mailbox on a node `contact`'s card has at `addrs`. The card also
/// tells us from now on when it moves ([`follow_nodes`]).
fn take_node(db: &Db<'_>, contact: ContactId, addrs: &[String], availability: u32) -> Result<i64> {
    let (first, more) = addrs.split_first().ok_or(CoreError::Rejected("a node without an address"))?;
    let known = db.nodes()?.into_iter().find(|n| n.kind == NodeKind::Contact && same_node(&n.addr, first));
    if let Some(n) = known
        && db.move_node(n.id, first, more)?
    {
        db.set_node_from(n.id, contact)?;
        return Ok(n.id);
    }
    let id = db.add_node_with(first, NodeKind::Contact, availability, now_ms() / 1000)?;
    // It may be a node we already had for another reason, under our own care.
    if db.nodes()?.iter().any(|n| n.id == id && n.kind == NodeKind::Contact) {
        db.set_node_more_addrs(id, more)?;
        db.set_node_from(id, contact)?;
    }
    Ok(id)
}

/// Stop using the nodes we have from `contact`, who is about to be removed or
/// blocked: their owner would go on seeing our address and when we are online.
/// One that another contact offers too is from that contact now. Returns
/// whether a node went.
fn leave_nodes_of(db: &Db<'_>, contact: ContactId) -> Result<bool> {
    let mut left = false;
    for n in db.nodes()? {
        if n.kind != NodeKind::Contact || db.node_from(n.id)? != Some(contact) {
            continue;
        }
        let other = db.contacts()?.into_iter().find(|c| {
            c.id != contact
                && c.state == ContactState::Accepted
                && card_of(c).is_ok_and(|card| offers(&card).iter().any(|(a, _)| same_node(&a[0], &n.addr)))
        });
        match other {
            Some(c) => db.set_node_from(n.id, c.id)?,
            None => {
                db.remove_node(n.id)?;
                left = true;
            }
        }
    }
    Ok(left)
}

/// Whether there is an address to put in our card.
fn has_address(db: &Db<'_>) -> Result<bool> {
    Ok(!pick_mailboxes(db.nodes()?).is_empty() || !device_addrs(db)?.is_empty())
}

/// `contact` sent a newer card: the nodes we have from them are where it says
/// now. A helper phone moves with every new Wi-Fi, and our own mailbox on it
/// would be lost to us and to everyone who writes to us there. Only the
/// contact who gave us a node can move it, so nobody else's card can cut us
/// off from it.
fn follow_nodes(db: &Db<'_>, me: &mut Me, contact: ContactId, card: &ContactCard) -> Result<()> {
    let offered = offers(card);
    for n in db.nodes()? {
        if n.kind != NodeKind::Contact || db.node_from(n.id)? != Some(contact) {
            continue;
        }
        let Some((addrs, _)) = offered.iter().find(|(a, _)| same_node(&a[0], &n.addr)) else { continue };
        if n.addrs() != *addrs && db.move_node(n.id, &addrs[0], &addrs[1..])? {
            tracing::info!(node = n.id, "a contact's node moved");
            resend_cards_naming(db, me, n.id)?;
        }
    }
    Ok(())
}

/// Contact card stored with a contact, decoded (it was verified when added).
/// A group peer's row holds a `SignedGroupCard` instead (§5.5.2); its card
/// is field 1 as well, so the same decoding reads both.
pub(crate) fn card_of(c: &ContactRow) -> Result<ContactCard> {
    let signed = SignedContactCard::decode(c.card.as_slice())?;
    Ok(ContactCard::decode(signed.card.as_slice())?)
}

/// 1:1 messages go to accepted contacts only; a group peer is reached only
/// inside the groups we share (§5.5.2).
pub(crate) fn check_direct(c: &ContactRow) -> Result<()> {
    match c.state {
        ContactState::Accepted => Ok(()),
        ContactState::Blocked => Err(CoreError::ContactBlocked),
        ContactState::Request | ContactState::GroupPeer => Err(CoreError::ContactNotAccepted),
    }
}

/// A card's locator secret; group cards have none (D10).
fn locator_secret_of(card: &ContactCard) -> Result<Option<[u8; 32]>> {
    if card.locator_secret.is_empty() {
        return Ok(None);
    }
    Ok(Some(card.locator_secret.as_slice().try_into().map_err(|_| CoreError::Rejected("card locator_secret"))?))
}

/// The route from the card stored with them. Until we accepted them there is
/// next to nothing on it: whoever asks to be a contact chose the addresses in
/// their card, and connecting there would show them ours.
pub(crate) fn route_of(c: &ContactRow) -> Result<Route> {
    let mut card = card_of(c)?;
    if c.state != ContactState::Accepted {
        card.locator_secret.clear();
        card.device_addrs.clear();
        // A group peer's is a group card (§5.5.7).
        if c.state != ContactState::GroupPeer {
            card.mailboxes.clear();
        }
    }
    Ok(Route {
        identity_key: c.identity_key,
        device_key: card.device_key.as_slice().try_into().map_err(|_| CoreError::Rejected("card device_key"))?,
        locator_secret: locator_secret_of(&card)?,
        mailboxes: card.mailboxes,
        device_addrs: card.device_addrs,
        direct_only: false,
        pass: None,
    })
}

/// The route to a member for one group's traffic (§5.5.7): the mailboxes of
/// their group card, so deposits land in their inbox for that group. An
/// accepted contact keeps their locator secret and their phone's own address,
/// so the full §6.4 path still works; a group peer is reached through
/// mailboxes or an existing connection, or else through another member
/// ([`crate::pass_on`]).
fn group_route(c: &ContactRow, signed_group_card: &[u8]) -> Result<Route> {
    let signed = SignedGroupCard::decode(signed_group_card)?;
    let card = ContactCard::decode(signed.card.as_slice())?;
    let own = if c.state == ContactState::Accepted { card_of(c).ok() } else { None };
    let locator_secret = own.as_ref().and_then(|own| locator_secret_of(own).ok().flatten());
    let device_addrs = own.map(|own| own.device_addrs).unwrap_or_default();
    Ok(Route {
        identity_key: c.identity_key,
        device_key: card.device_key.as_slice().try_into().map_err(|_| CoreError::Rejected("card device_key"))?,
        locator_secret,
        mailboxes: card.mailboxes,
        device_addrs,
        direct_only: false,
        pass: None,
    })
}

/// Our account on one mailbox node and the inbox changes it still needs (§7.2–7.3).
#[derive(Debug)]
pub struct MailboxAccount {
    pub node_id: i64,
    /// The node's multiaddrs, ending in `/p2p/<PeerId>`, in the order to try
    /// them. At least one.
    pub addrs: Vec<String>,
    /// Paired and contacts' nodes may be `friends`-scoped (§7.6.4).
    pub kind: NodeKind,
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

    /// How to send one outbox entry. Group traffic goes to the member's inbox
    /// for that group (§5.5.7); who isn't our contact and no longer in that
    /// group (just removed, so they still get the commit) is reached through
    /// any group we share, or the last group card we have. `None` for somebody we
    /// blocked: there is only what others ask us to pass on, and that takes
    /// another way ([`crate::pass_on`]).
    pub(crate) fn route(&self, head: &OutboxRow) -> Option<Route> {
        let st = self.lock();
        let db = st.store.db();
        let c = db.contact(head.contact_id).ok()??;
        if c.state == ContactState::Blocked {
            return None;
        }
        if let Some(g) = head.group
            && let Ok(Some(m)) = db.group_member(g, &c.identity_key)
            && let Ok(r) = group_route(&c, &m.card)
        {
            return Some(r);
        }
        if c.state != ContactState::Accepted {
            for g in db.groups_with_member(&c.identity_key).ok()? {
                if let Ok(Some(m)) = db.group_member(g, &c.identity_key)
                    && let Ok(r) = group_route(&c, &m.card)
                {
                    return Some(r);
                }
            }
            if let Some(g) = head.group
                && let Ok(Some(g)) = db.group(g)
                && let Ok(Some(card)) = crate::groups::last_card(&db, &g, &c.identity_key)
                && let Ok(r) = group_route(&c, &card)
            {
                return Some(r);
            }
        }
        let mut route = route_of(&c).ok()?;
        // Our contact request, which a pass from their code lets in (§6.7).
        if c.invite == Some(InviteState::OnItsWay)
            && let Ok(Some(invite)) = db.invite(c.id)
            && invite.request == Some(head.seq)
        {
            route.pass = Some(invite.pass);
        }
        Some(route)
    }

    /// Their phone couldn't read `row` (§6.4): encrypt its message again, on
    /// the session we write on by now, and keep that in its place. Returns it
    /// with the session's ID, or `None` if the message is gone; then so is
    /// the entry.
    pub(crate) fn seal_again(&self, row: &OutboxRow) -> Result<Option<(Vec<u8>, String)>> {
        let sealed = {
            let mut st = self.lock();
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                let m = row.message_id.as_ref().map(|id| db.message(id)).transpose()?.flatten();
                let (Some(Ok(p)), Some(c)) = (m.map(payload_again), db.contact(row.contact_id)?) else {
                    db.outbox_remove(row.seq)?;
                    return Ok(None);
                };
                let (env, session) = seal_next(db, me, &c, row.group, p)?;
                Ok::<_, CoreError>(db.outbox_reseal(row.seq, &env)?.then_some((env, session)))
            })?
        };
        if sealed.is_none() {
            self.wake.notify_one(); // for what was behind it
        }
        Ok(sealed)
    }

    /// Seal "typing" for a contact, unless something is still queued for
    /// them: that was sealed earlier and has to arrive first, or its key
    /// would be one of the few the receiver keeps for latecomers.
    fn seal_typing(&self, contact: ContactId, active: bool) -> Option<Vec<u8>> {
        let mut st = self.lock();
        let State { store, me, .. } = &mut *st;
        let me = me.as_ref()?;
        let sealed = store.write(|db| {
            let Some(c) = db.contact(contact)? else { return Ok(None) };
            let Some(row) = db.sending_session(contact)? else { return Ok(None) };
            if c.state != ContactState::Accepted || db.outbox_heads()?.iter().any(|h| h.contact_id == contact) {
                return Ok(None);
            }
            let mut session = OlmSession::from_pickle(&row.pickle, &me.pickle_key)?;
            let env = seal(&mut session, me, &card_of(&c)?, payload(Body::Typing(Typing { active }), None))?;
            save_session(db, me, contact, &session)?;
            Ok::<_, CoreError>(Some(env))
        });
        sealed.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "could not seal a typing notice");
            None
        })
    }

    /// Turn owed receipts into sealed `Receipt` payloads in the outbox.
    /// Receipts for group messages go to their author only, carry the
    /// `group_id` and travel by the group route (§5.5.7).
    pub(crate) fn flush_receipts(&self) {
        let batch = self.config.receipt_batch;
        let mut st = self.lock();
        let State { store, me, .. } = &mut *st;
        let Some(me) = me.as_mut() else { return };
        let res: Result<()> = store.write(|db| {
            for (contact, kind) in db.pending_receipt_groups()? {
                let Some(c) = db.contact(contact)? else { continue };
                loop {
                    let ids = db.take_pending_receipts(contact, kind, batch)?;
                    if ids.is_empty() {
                        break;
                    }
                    if c.state == ContactState::Blocked {
                        continue; // owed to someone since blocked: drop them
                    }
                    let kind = match kind {
                        ReceiptKind::Delivered => Kind::Delivered,
                        ReceiptKind::Read => Kind::Read,
                    };
                    let mut by_group: Vec<(Option<GroupRef>, Vec<Vec<u8>>)> = Vec::new();
                    for id in &ids {
                        let g = db.message(id)?.and_then(|m| m.group);
                        match by_group.iter_mut().find(|(x, _)| *x == g) {
                            Some((_, v)) => v.push(id.to_vec()),
                            None => by_group.push((g, vec![id.to_vec()])),
                        }
                    }
                    for (g, message_ids) in by_group {
                        let group_id = match g {
                            Some(g) => match db.group(g)? {
                                Some(row) => row.group_id.to_vec(),
                                None => continue,
                            },
                            // Nothing 1:1 is owed to a group peer, nor to
                            // someone whose request we haven't answered.
                            None if c.state != ContactState::Accepted => continue,
                            None => Vec::new(),
                        };
                        let receipt = Receipt { kind: kind as i32, message_ids, group_id };
                        enqueue_via(db, me, &c, g, payload(Body::Receipt(receipt), None), None)?;
                    }
                }
            }
            Ok(())
        });
        if let Err(e) = res {
            tracing::warn!(error = %e, "flushing receipts failed");
        }
    }

    /// Drop expired group state at most once a minute: retired inbound
    /// Megolm sessions after 30 days and messages that waited 7 days for a
    /// key (§5.5.5).
    pub(crate) fn housekeeping(&self) {
        let now = now_ms();
        let last = self.last_housekeeping.load(Ordering::Relaxed);
        if now.saturating_sub(last) < 60_000 {
            return;
        }
        self.last_housekeeping.store(now, Ordering::Relaxed);
        self.with_store(|db| {
            db.prune_megolm_inbound(now.saturating_sub(crate::groups::INBOUND_KEEP_MS))?;
            db.prune_group_pending(now.saturating_sub(crate::groups::PENDING_KEEP_MS))?;
            Ok(())
        });
        self.expire_invites(now);
        if last == 0 {
            self.send_owed_requests();
        }
        self.tidy_changes(now);
        if let Err(e) = self.settle_after_restore() {
            tracing::warn!(error = %e, "could not tell people about the restored backup; will retry");
        }
        if let Err(e) = self.rotate_fallback_key(false) {
            tracing::warn!(error = %e, "fallback key rotation failed; will retry");
        }
    }

    /// The passes we have from others' codes don't last (§6.7).
    fn expire_invites(&self, now: u64) {
        let mut st = self.lock();
        match st.store.write(|db| Ok::<_, CoreError>(db.expire_invites(now)?)) {
            // Under the lock, so they stay in order with other changes.
            Ok(over) => over.into_iter().for_each(|contact| {
                let _ = self.events.send(Event::ContactChanged { contact });
            }),
            Err(e) => tracing::warn!(error = %e, "could not end the invites that are over"),
        }
    }

    /// The app may have been closed after somebody was added, and before our
    /// request to them was in the queue. Nothing else would send it.
    fn send_owed_requests(&self) {
        let mut st = self.lock();
        let State { store, me, .. } = &mut *st;
        let Some(me) = me.as_mut() else { return };
        let sent = store.write(|db| {
            if !has_address(db)? {
                return Ok(()); // it follows once we have one
            }
            for c in db.contacts()? {
                if c.state == ContactState::Accepted
                    && db.owes_request(c.id)?
                    && let Err(e) = db.savepoint(|db| send_new_card(db, me, &c))
                {
                    tracing::info!(error = %e, contact = c.id, "could not queue a contact request");
                }
            }
            Ok::<_, CoreError>(())
        });
        if let Err(e) = sent {
            tracing::warn!(error = %e, "could not look for contact requests to queue");
        }
    }

    /// Once after a restore (§9). Until we write to them, people go on using
    /// sessions that may have moved on since the backup, and that we then
    /// can't read. So our card goes to every contact now, which opens a new
    /// session with each, and the members of our groups are asked for the
    /// changes we missed.
    fn settle_after_restore(&self) -> Result<()> {
        let mut events = Vec::new();
        let mut st = self.lock();
        let State { store, me, groups } = &mut *st;
        let Some(me) = me.as_mut() else { return Ok(()) };
        if store.db().setting(RESTORED)?.is_none() {
            return Ok(());
        }
        store.write(|db| {
            db.set_setting(RESTORED, None)?;
            send_card_to_contacts(db, me)?;
            Cx::new(db, me, groups, &mut events).ask_for_missed()
        })?;
        for e in events.drain(..) {
            let _ = self.events.send(e);
        }
        Ok(())
    }

    /// §5.2: rotate our fallback key once it is a week old (or now, with
    /// `force`, or when an update taught the app something its cards don't
    /// say yet), and hand the new one to everyone who holds the old:
    /// contacts get our card again, each group an `update_card` commit, and
    /// the mailbox nodes get it with the next key upload (§7.4). vodozemac
    /// keeps the previous key, so a card stays usable for one more week.
    /// Returns whether it rotated.
    pub(crate) fn rotate_fallback_key(&self, force: bool) -> Result<bool> {
        let mut events = Vec::new();
        {
            let mut st = self.lock();
            let State { store, me, groups } = &mut *st;
            let Some(me) = me.as_mut() else { return Ok(false) };
            let now = now_ms();
            let due = store.write(|db| {
                let force = force || db.setting(FEATURES_SENT)?.is_none_or(|f| f != FEATURES.to_string());
                match db.setting(FALLBACK_ROTATED_AT)?.and_then(|v| v.parse::<u64>().ok()) {
                    Some(at) => Ok::<_, CoreError>(force || now.saturating_sub(at) >= FALLBACK_ROTATE_MS),
                    // Start the clock on identities made before rotation existed.
                    None => {
                        db.set_setting(FALLBACK_ROTATED_AT, Some(&now.to_string()))?;
                        Ok(force)
                    }
                }
            })?;
            if !due {
                return Ok(false);
            }
            let previous = me.fallback_key;
            let done = store.write(|db| {
                me.fallback_key = me.olm.rotate_fallback_key();
                db.update_olm_account(&me.olm.pickle(&me.pickle_key))?;
                db.set_fallback_key(&me.fallback_key)?;
                db.set_setting(FALLBACK_ROTATED_AT, Some(&now.to_string()))?;
                db.set_setting(FEATURES_SENT, Some(&FEATURES.to_string()))?;
                send_card_to_contacts(db, me)?;
                Cx::new(db, me, groups, &mut events).refresh_own_group_cards()
            });
            if let Err(e) = done {
                // Memory follows the rolled-back store.
                me.reload_olm(&store.db())?;
                me.fallback_key = previous;
                return Err(e);
            }
            // Under the lock, so they stay in order with other changes.
            for e in events.drain(..) {
                let _ = self.events.send(e);
            }
        }
        tracing::info!("rotated our fallback key");
        self.wake.notify_one();
        Ok(true)
    }
}

/// Settings key: when our fallback key was last rotated (ms).
pub(crate) const FALLBACK_ROTATED_AT: &str = "fallback_rotated_ms";
/// §5.2: the fallback key rotates weekly.
pub(crate) const FALLBACK_ROTATE_MS: u64 = 7 * 24 * 3600 * 1000;

/// Settings key: hex locator secrets we rotated away from, comma-separated,
/// kept only until their DHT records are overwritten (§6.3).
const RETIRED_LOCATOR_SECRETS: &str = "retired_locator_secrets";

fn retired_secrets(db: &Db<'_>) -> Result<Vec<Zeroizing<[u8; 32]>>> {
    let Some(v) = db.setting(RETIRED_LOCATOR_SECRETS)? else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for item in v.split(',').filter(|s| !s.is_empty()) {
        let mut ls = Zeroizing::new([0u8; 32]);
        if item.len() != 64 {
            continue;
        }
        let mut ok = true;
        for (i, b) in ls.iter_mut().enumerate() {
            match u8::from_str_radix(&item[2 * i..2 * i + 2], 16) {
                Ok(x) => *b = x,
                Err(_) => ok = false,
            }
        }
        if ok {
            out.push(ls);
        }
    }
    Ok(out)
}

fn set_retired_secrets(db: &Db<'_>, secrets: &[Zeroizing<[u8; 32]>]) -> Result<()> {
    if secrets.is_empty() {
        db.set_setting(RETIRED_LOCATOR_SECRETS, None)?;
        return Ok(());
    }
    let joined = Zeroizing::new(
        secrets
            .iter()
            .map(|ls| ls.iter().map(|b| format!("{b:02x}")).collect::<String>())
            .collect::<Vec<_>>()
            .join(","),
    );
    db.set_setting(RETIRED_LOCATOR_SECRETS, Some(&joined))?;
    Ok(())
}

/// Queue our current card (`ContactIntro`) for `c`, behind what waits already.
fn enqueue_card(db: &Db<'_>, me: &mut Me, c: &ContactRow) -> Result<()> {
    let card = me.make_card(db, Some(c.id), None)?;
    let (env, _) = seal_next(db, me, c, None, payload(Body::Intro(ContactIntro { card: Some(card) }), None))?;
    queue_card(db, c.id, &env)
}

/// Queue an envelope with our card. If a pass of theirs waits for our contact
/// request (§6.7), this is it.
fn queue_card(db: &Db<'_>, contact: ContactId, envelope: &[u8]) -> Result<()> {
    let seq = db.push_card(contact, envelope, now_ms())?;
    Ok(db.set_invite_request(contact, seq)?)
}

/// Our card changed: `c` gets the new one. While an older one still waits
/// for them, that happens once it has left (`Inner::on_send_result`), so
/// however often our address changes, one card at most waits for a contact
/// who is offline.
pub(crate) fn send_new_card(db: &Db<'_>, me: &mut Me, c: &ContactRow) -> Result<()> {
    if db.owes_request(c.id)? {
        // Their phone takes a contact request only on a new session (§6.7).
        db.retire_contact_sessions(c.id)?;
    }
    if db.sending_session(c.id)?.is_none() {
        // A new session opens with exactly that card.
        open_outbound(db, me, c, None, &card_of(c)?, None)?;
        return Ok(());
    }
    if db.card_changed(c.id)? {
        return Ok(());
    }
    enqueue_card(db, me, c)
}

/// Send our current card to every accepted contact, after something in it
/// changed. One contact with a broken card doesn't stop the rest.
fn send_card_to_contacts(db: &Db<'_>, me: &mut Me) -> Result<()> {
    for c in db.contacts()? {
        if c.state != ContactState::Accepted {
            continue;
        }
        if let Err(e) = db.savepoint(|db| send_new_card(db, me, &c)) {
            tracing::info!(error = %e, contact = c.id, "could not queue our new card");
        }
    }
    Ok(())
}

/// A node moved, so our cards that name it are out of date: send our card
/// again to the contacts who may hold one. Returns whether there were any.
fn resend_cards_naming(db: &Db<'_>, me: &mut Me, node_id: i64) -> Result<bool> {
    let mut sent = false;
    for c in db.contacts()? {
        if c.state != ContactState::Accepted {
            continue;
        }
        // Contacts with an inbox on the node hold a card naming it; so may
        // those with only our QR card, whose inboxes are bound to nobody.
        // Their own card (make_card) keeps their inboxes, new address.
        let bound = db.contact_inboxes(c.id)?;
        if !(bound.is_empty() || bound.iter().any(|(_, node)| *node == node_id)) {
            continue;
        }
        send_new_card(db, me, &c)?;
        sent = true;
    }
    Ok(sent)
}

/// Every default node address this install has ever added (P12-a), one
/// per line, so a default the user removed isn't added back.
const SEEN_DEFAULTS: &str = "default_nodes_seen";

/// The nodes our cards name right now (§7.6.6), as a sorted set of ids.
fn card_nodes(db: &Db<'_>) -> Result<Vec<i64>> {
    let mut ids: Vec<i64> = pick_mailboxes(db.nodes()?).into_iter().map(|n| n.id).collect();
    ids.sort_unstable();
    Ok(ids)
}

/// P12-d: after a change to our node list, contacts get our card again if
/// the nodes it names changed (`before` from [`card_nodes`]), so they stop
/// depositing at a node we dropped and learn of a new one without us
/// showing our code again. Compared only around explicit changes, never on
/// uptime re-ranking, so cards don't churn. True if anything was queued.
fn cards_follow_nodes(db: &Db<'_>, me: Option<&mut Me>, before: &[i64]) -> Result<bool> {
    let Some(me) = me else { return Ok(false) }; // a dedicated node phone has no cards
    if card_nodes(db)? == before {
        return Ok(false);
    }
    send_card_to_contacts(db, me)?;
    Ok(true)
}

/// Most retired secrets remembered; records under older ones expire on
/// their own within the 36 h record TTL.
const MAX_RETIRED_SECRETS: usize = 8;

/// §6.3: pick a new locator secret, remember the old one until its records
/// are hidden, and send every accepted contact a card carrying the new one.
/// Our onion service gets a new address too, at its next start
/// ([`onion_name`]); the cards with that one follow it.
/// Returns the new secret; the caller installs it in `me` after commit.
fn rotate_locator_secret(db: &Db<'_>, me: &mut Me) -> Result<Zeroizing<[u8; 32]>> {
    let fresh = Zeroizing::new(random::<32>());
    db.set_locator_secret(&fresh)?;
    db.set_setting(ONION_GENERATION, Some(&(onion_generation(db)? + 1).to_string()))?;
    // The codes we gave out have the old address.
    db.end_invite_passes()?;
    let mut retired = retired_secrets(db)?;
    retired.push(me.locator_secret.clone());
    let skip = retired.len().saturating_sub(MAX_RETIRED_SECRETS);
    set_retired_secrets(db, &retired[skip..])?;

    // Cards are built from `me`, so build them with the new secret.
    let old = std::mem::replace(&mut me.locator_secret, fresh.clone());
    let sent = send_card_to_contacts(db, me);
    // The caller swaps it in for real once the transaction commits.
    me.locator_secret = old;
    sent?;
    Ok(fresh)
}

/// Whether we tell people that we read their messages (D14).
pub(crate) fn sends_read_receipts(db: &Db<'_>) -> Result<bool> {
    Ok(db.setting(READ_RECEIPTS_OFF)?.is_none())
}

pub(crate) fn payload(body: Body, reply_to: Option<MessageId>) -> Payload {
    Payload {
        message_id: random::<16>().to_vec(),
        sent_at_ms: now_ms(),
        reply_to: reply_to.map(|r| r.to_vec()),
        group: None,
        expire_after_s: 0,
        mentions: None,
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
    enqueue_via(db, me, c, None, p, message_id)
}

/// [`enqueue`], marking the entry as traffic of `group`: it is deposited in
/// the member's inbox for that group, or passed on by another member (§5.5.7).
pub(crate) fn enqueue_via(
    db: &Db<'_>,
    me: &mut Me,
    c: &ContactRow,
    group: Option<GroupRef>,
    p: Payload,
    message_id: Option<&MessageId>,
) -> Result<()> {
    let (env, _) = seal_next(db, me, c, group, p)?;
    db.push_outbox_to(c.id, group, message_id, &env, now_ms())?;
    Ok(())
}

/// Encrypt `p` for contact `c` on the session we write on, or on a new one.
/// Returns the envelope and the session's ID.
pub(crate) fn seal_next(db: &Db<'_>, me: &mut Me, c: &ContactRow, group: Option<GroupRef>, p: Payload) -> Result<(Vec<u8>, String)> {
    let card = card_of(c)?;
    let mut session = match db.sending_session(c.id)? {
        Some(s) => OlmSession::from_pickle(&s.pickle, &me.pickle_key)?,
        None => open_outbound(db, me, c, group, &card, None)?,
    };
    let env = seal(&mut session, me, &card, p)?;
    save_session(db, me, c.id, &session)?;
    Ok((env, session.session_id()))
}

/// What we sent as message `m`, to send it again. The ID stays the same, so
/// whoever has it already shows it once.
fn payload_again(m: MessageRow) -> Result<Payload> {
    let expire_after_s = changes::lasted(&m);
    let body = match m.kind {
        MessageKind::Text => Body::Text(Text {
            body: String::from_utf8(m.body).map_err(|_| CoreError::Rejected("message text"))?,
        }),
        MessageKind::Media => Body::Media(mesh_proto::MediaManifest::decode(m.body.as_slice())?),
        MessageKind::System => return Err(CoreError::CannotRetry("system lines aren't sent")),
        MessageKind::Deleted => return Err(CoreError::CannotRetry("this message was deleted")),
    };
    Ok(Payload {
        message_id: m.id.to_vec(),
        sent_at_ms: m.sent_at_ms,
        reply_to: m.reply_to.map(|r| r.to_vec()),
        group: None,
        expire_after_s,
        mentions: None,
        body: Some(body),
        padding: Vec::new(),
    })
}

/// Start an outbound session with a claimed one-time key (§7.4) or the
/// card's fallback key, and queue our card as its first message. A group
/// peer gets no card: it knows us from the roster (§5.5.2), and our contact
/// card would hand it our locator secret (D10).
fn open_outbound(
    db: &Db<'_>,
    me: &mut Me,
    c: &ContactRow,
    group: Option<GroupRef>,
    card: &ContactCard,
    one_time_key: Option<&[u8; 32]>,
) -> Result<OlmSession> {
    let key = one_time_key.map_or(card.fallback_key.as_slice(), |k| k.as_slice());
    let mut s = me.olm.create_outbound(&card.olm_curve25519, key)?;
    if c.state != ContactState::GroupPeer {
        let intro = ContactIntro { card: Some(me.make_card(db, Some(c.id), None)?) };
        let env = seal(&mut s, me, card, payload(Body::Intro(intro), None))?;
        match group {
            // Leaving the group drops it, and with it the note that a newer
            // card has to follow.
            Some(_) => {
                db.push_outbox_to(c.id, group, None, &env, now_ms())?;
            }
            None => queue_card(db, c.id, &env)?,
        }
    } else if removed_sessions(db, &c.identity_key)?.is_some() {
        // Their app may send its cards on this one too. That is no request:
        // we opened it, for a group.
        note_removed_sessions(db, &c.identity_key, vec![s.session_id()])?;
    }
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

impl Inner {
    /// Whether a device is that of a contact we accepted: only they may
    /// call this phone through Tor. `is_it` tells whether a device key is
    /// the caller's.
    pub(crate) fn is_contacts_device(&self, is_it: impl Fn(&[u8; 32]) -> bool) -> bool {
        let st = self.lock();
        // Nobody gets in on an error.
        let contacts = st.store.db().contacts().unwrap_or_default();
        contacts.iter().filter(|c| c.state == ContactState::Accepted).any(|c| device_key_of(c).is_some_and(|dk| is_it(&dk)))
    }
}

fn device_key_of(c: &ContactRow) -> Option<[u8; 32]> {
    card_of(c).ok()?.device_key.try_into().ok()
}

impl MeshCore {
    /// Start the core on an open store. Loads the identity if there is one.
    pub fn open(store: Store, transport: Arc<dyn Transport>, config: Config) -> Result<Self> {
        let me = store.db().identity()?.as_ref().map(Me::from_row).transpose()?;
        let (events, _) = broadcast::channel(config.event_capacity.max(1));
        let inner = Arc::new(Inner {
            state: Mutex::new(State { store, me, groups: GroupMemory::default() }),
            transport,
            config,
            wake: Notify::new(),
            media_wake: Notify::new(),
            locator_wake: Notify::new(),
            events,
            stopping: AtomicBool::new(false),
            last_housekeeping: AtomicU64::new(0),
            retry_round: AtomicU64::new(0),
        });
        let worker = tokio::spawn(crate::outbox::run(inner.clone()));
        let core = Self { inner, worker: Mutex::new(Some(worker)) };
        // Anything held when the app last stopped gets another try now.
        let held = {
            let mut st = core.inner.lock();
            let held = st.store.db().anything_held()?;
            st.groups.roster_changed |= held;
            held
        };
        if held {
            core.retry_held();
        }
        Ok(core)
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
        st.store.write(|db| {
            db.insert_identity(&row)?;
            db.set_setting(FEATURES_SENT, Some(&FEATURES.to_string()))?;
            db.set_setting(FALLBACK_ROTATED_AT, Some(&(row.created_at * 1000).to_string()))
        })?;
        st.me = Some(Me::from_row(&row)?);
        Ok(())
    }

    /// Our IK public key, if an identity exists.
    pub fn identity_key(&self) -> Option<[u8; 32]> {
        self.inner.lock().me.as_ref().map(|m| m.ik.public())
    }

    /// §4.1: rotate our device key (DK), which is our libp2p PeerId, so
    /// relays and DHT nodes can no longer link our past and future
    /// connections. Contacts get our card again over their sessions and each
    /// group an `update_card` commit; contacts still holding the old card
    /// find the new DK in our locator, or use our mailbox. The running
    /// network keeps the old key until it restarts: the caller (the FFI)
    /// restarts it. Returns the new DK public key.
    pub fn rotate_device_key(&self) -> Result<[u8; 32]> {
        let mut events = Vec::new();
        let fresh = DeviceKey::generate();
        let public = fresh.public();
        {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            let previous = std::mem::replace(&mut me.dk, fresh);
            let done = store.write(|db| {
                db.set_device_key(&me.dk.secret_bytes())?;
                send_card_to_contacts(db, me)?;
                Cx::new(db, me, groups, &mut events).refresh_own_group_cards()
            });
            if let Err(e) = done {
                me.dk = previous;
                return Err(e);
            }
            self.emit_all(events);
        }
        tracing::info!("rotated our device key");
        self.wake();
        Ok(public)
    }

    /// Rename ourselves. Contacts get our card again over their sessions and
    /// each group an `update_card` commit (§5.5.3), so everyone sees the new
    /// name; the name is also in the QR from now on.
    pub fn set_display_name(&self, name: &str) -> Result<()> {
        let name = name.trim();
        if name.len() > MAX_DISPLAY_NAME {
            return Err(CoreError::NameTooLong);
        }
        if name.is_empty() {
            return Err(CoreError::Rejected("display name is empty"));
        }
        let mut events = Vec::new();
        {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            if me.display_name == name {
                return Ok(());
            }
            let previous = std::mem::replace(&mut me.display_name, name.to_owned());
            let done = store.write(|db| {
                db.set_display_name(name)?;
                send_card_to_contacts(db, me)?;
                Cx::new(db, me, groups, &mut events).refresh_own_group_cards()
            });
            if let Err(e) = done {
                me.display_name = previous;
                return Err(e);
            }
            self.emit_all(events);
        }
        self.wake();
        Ok(())
    }

    /// Our display name, if an identity exists.
    pub fn display_name(&self) -> Option<String> {
        self.inner.lock().me.as_ref().map(|m| m.display_name.clone())
    }

    /// Add a community node (multiaddr) to put in our cards. Contacts get
    /// our card again if it now names this node (P12-d).
    pub fn add_node(&self, addr: &str) -> Result<i64> {
        self.change_nodes(|db| Ok(db.add_node(addr, now_ms() / 1000)?))
    }

    /// Add the app's default nodes (P12-a) that this install hasn't added
    /// before. A default the user removed stays removed: we remember every
    /// address ever added. One that the user already has keeps its kind.
    /// Addresses without `/p2p/<PeerId>` are skipped. Returns how many were
    /// added. Contacts get our card if it now names a default (P12-d).
    pub fn seed_default_nodes(&self, addrs: &[&str]) -> Result<usize> {
        if addrs.is_empty() {
            return Ok(0);
        }
        self.change_nodes(|db| {
            let mut seen: Vec<String> =
                db.setting(SEEN_DEFAULTS)?.map(|v| v.lines().map(str::to_owned).collect()).unwrap_or_default();
            let mut added = 0;
            for &addr in addrs {
                if seen.iter().any(|s| s == addr) {
                    continue;
                }
                seen.push(addr.to_owned());
                if !addr.contains("/p2p/") {
                    tracing::warn!(addr, "default node without /p2p/<PeerId>: skipped");
                    continue;
                }
                db.add_node_with(addr, NodeKind::Default, availability::ALWAYS_ON, now_ms() / 1000)?;
                added += 1;
            }
            db.set_setting(SEEN_DEFAULTS, Some(&seen.join("\n")))?;
            Ok(added)
        })
    }

    /// Add our own dedicated phone node after pairing (§7.6.5): always-on,
    /// and we administer it.
    pub fn add_paired_node(&self, addr: &str) -> Result<i64> {
        self.change_nodes(|db| Ok(db.add_node_with(addr, NodeKind::Paired, availability::ALWAYS_ON, now_ms() / 1000)?))
    }

    /// Run a change to our node list in one transaction, then send contacts
    /// our card if the nodes it names changed (P12-d).
    fn change_nodes<T>(&self, f: impl FnOnce(&Db<'_>) -> Result<T>) -> Result<T> {
        let (out, sent) = {
            let mut st = self.inner.lock();
            let State { store, me, .. } = &mut *st;
            store.write(|db| {
                let before = card_nodes(db)?;
                let out = f(db)?;
                let sent = cards_follow_nodes(db, me.as_mut(), &before)?;
                Ok::<_, CoreError>((out, sent))
            })?
        };
        if sent {
            self.wake();
        }
        Ok(out)
    }

    /// The helper node on this phone is at `addrs` (§7.6.1), in the order
    /// contacts should try them. It goes into our cards as an intermittent
    /// mailbox, so contacts can take it.
    ///
    /// When the helper's addresses change (new Wi-Fi, new IP, a relay
    /// instead of a LAN address, Tor on or off), every accepted contact with
    /// an inbox there gets our card again with the new ones (§7.6.9), so
    /// their messages keep reaching it. Old app versions take it like any
    /// newer card.
    pub fn set_own_node<S: AsRef<str>>(&self, addrs: &[S]) -> Result<i64> {
        let mut more: Vec<String> = addrs.iter().map(|a| a.as_ref().to_owned()).collect();
        if more.is_empty() {
            return Err(CoreError::Rejected("the helper node has no address"));
        }
        let addr = more.remove(0);
        let sent = {
            let mut st = self.inner.lock();
            let State { store, me, .. } = &mut *st;
            store.write(|db| {
                let before = db.nodes()?.into_iter().find(|n| n.kind == NodeKind::Own);
                let named = card_nodes(db)?;
                let id = db.upsert_own_node(&addr, &more, now_ms() / 1000)?;
                // The helper's first start puts it in our cards: everyone gets them (P12-d).
                if cards_follow_nodes(db, me.as_mut(), &named)? {
                    return Ok::<_, CoreError>((id, true));
                }
                let moved = before.is_some_and(|n| n.id == id && (n.addr != addr || n.more_addrs != more));
                let sent = match me.as_mut() {
                    Some(me) if moved => resend_cards_naming(db, me, id)?,
                    _ => false,
                };
                Ok::<_, CoreError>((id, sent))
            })?
        };
        if sent.1 {
            self.wake();
        }
        Ok(sent.0)
    }

    /// This phone hosts an onion service at `addr` (no `/p2p/`), or none
    /// (docs/TOR_PLAN.md T7). It goes into the cards our contacts get, and
    /// nobody else's, so they reach this phone on any network with no node
    /// in between. They get our card again when it changes. Returns whether
    /// it did.
    pub fn set_device_onion(&self, addr: Option<&str>) -> Result<bool> {
        {
            let mut st = self.inner.lock();
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            let changed = store.write(|db| {
                if db.setting(DEVICE_ONION)?.as_deref() == addr {
                    return Ok::<_, CoreError>(false);
                }
                db.set_setting(DEVICE_ONION, addr)?;
                send_card_to_contacts(db, me)?;
                Ok(true)
            })?;
            if !changed {
                return Ok(false);
            }
        }
        self.wake();
        Ok(true)
    }

    /// A device connected to us, or we to it. If it is a contact's, send them
    /// now what waits for them, instead of at its next retry: with no node in
    /// between, this is how we learn that they are back online. `is_it` tells
    /// whether a device key is that device's.
    pub fn device_connected(&self, is_it: impl Fn(&[u8; 32]) -> bool) -> Result<()> {
        {
            let st = self.inner.lock();
            let db = st.store.db();
            let mut theirs = None;
            for id in db.contacts_waiting()? {
                let Some(c) = db.contact(id)? else { continue };
                if device_key_of(&c).is_some_and(|dk| is_it(&dk)) {
                    theirs = Some(id);
                    break;
                }
            }
            let Some(id) = theirs else { return Ok(()) };
            db.retry_contact_now(id, now_ms())?;
        }
        self.wake();
        self.inner.media_wake.notify_one();
        Ok(())
    }

    /// Up to `max` contacts to connect to when we come online, the one we
    /// wrote with last first: those whose phone has an onion address. They
    /// may hold mail for us that they couldn't leave anywhere. None once our
    /// cards name an always-on node, where it would be.
    pub(crate) fn contacts_to_greet(&self, max: usize) -> Result<Vec<Route>> {
        let st = self.inner.lock();
        let db = st.store.db();
        let mut out = Vec::new();
        if pick_mailboxes(db.nodes()?).iter().any(NodeRow::always_on) {
            return Ok(out);
        }
        for id in db.contacts_by_last_message()? {
            if out.len() >= max {
                break;
            }
            let Some(c) = db.contact(id)? else { continue };
            // They don't let us in yet, and what brings that about is in the
            // queue. Whoever has our request may have accepted it meanwhile.
            if c.invite == Some(InviteState::OnItsWay) {
                continue;
            }
            out.extend(route_of(&c).ok().filter(|r| !r.device_addrs.is_empty()));
        }
        Ok(out)
    }

    /// Count one mailbox sync against a node's uptime (§7.6.6).
    pub fn record_node_result(&self, node_id: i64, ok: bool) -> Result<()> {
        Ok(self.inner.lock().store.db().record_node_result(node_id, ok, now_ms() / 1000)?)
    }

    /// Prove to `node_peer_id` that our account `mok_public` is ours (§7.6.4).
    pub fn friend_proof(&self, node_peer_id: &[u8], mok_public: &[u8; 32]) -> Result<FriendProof> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?;
        Ok(sign_friend_proof(&me.ik, node_peer_id, mok_public, now_ms() / 1000))
    }

    /// An `/mesh/admin` request signed by our IK (§7.6.5).
    pub fn admin_request(
        &self,
        node_peer_id: &[u8],
        op: admin_request::Op,
        timestamp_ms: u64,
        pair_secret: Option<&[u8]>,
    ) -> Result<AdminRequest> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?;
        Ok(sign_admin_request(&me.ik, node_peer_id, op, timestamp_ms, pair_secret))
    }

    /// Who may use our phone nodes (§7.6.4): us and every accepted contact,
    /// as `(IK, DK)`.
    pub fn allowlist(&self) -> Result<Vec<AllowEntry>> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?;
        let mut out = vec![(me.ik.public(), Some(me.dk.public()))];
        for c in st.store.db().contacts()? {
            if c.state != ContactState::Accepted {
                continue;
            }
            let dk = card_of(&c).ok().and_then(|card| card.device_key.as_slice().try_into().ok());
            out.push((c.identity_key, dk));
        }
        Ok(out)
    }

    /// Node addresses from our contacts' cards: bootstrap candidates that
    /// need no project infrastructure (§7.6.7).
    pub fn contact_node_addrs(&self) -> Result<Vec<String>> {
        contact_node_addrs(&self.inner.lock().store.db())
    }

    /// Our inboxes: `(inbox_id, node_id, bound contact)` (§7.2).
    pub fn inboxes(&self) -> Result<Vec<mesh_store::InboxRow>> {
        Ok(self.inner.lock().store.db().inboxes()?)
    }

    pub fn nodes(&self) -> Result<Vec<mesh_store::NodeRow>> {
        Ok(self.inner.lock().store.db().nodes()?)
    }

    /// The nodes contact `contact` offers in their card, and which we use
    /// (P12-c). Taking one is the user's choice: [`Self::use_offered_node`].
    pub fn offered_nodes(&self, contact: ContactId) -> Result<Vec<OfferedNode>> {
        let st = self.inner.lock();
        let db = st.store.db();
        let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
        let ours = db.nodes()?;
        Ok(offers(&card_of(&c)?)
            .into_iter()
            .map(|(mut addrs, availability)| {
                let addr = addrs.swap_remove(0);
                let node_id = ours.iter().find(|n| n.addr == addr || same_node(&n.addr, &addr)).map(|n| n.id);
                OfferedNode { addr, availability, node_id }
            })
            .collect())
    }

    /// Keep a mailbox on a node contact `contact` offers (P12-c). Only an
    /// address their card offers is accepted, and only from a contact we
    /// accepted. Our cards then name it if it ranks in our top three, and
    /// contacts get them (P12-d). Stop with [`Self::remove_node`].
    pub fn use_offered_node(&self, contact: ContactId, addr: &str) -> Result<i64> {
        self.change_nodes(|db| {
            let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
            if c.state != ContactState::Accepted {
                return Err(CoreError::ContactNotAccepted);
            }
            let (addrs, availability) = offers(&card_of(&c)?)
                .into_iter()
                .find(|(a, _)| a[0] == addr)
                .ok_or(CoreError::Rejected("that node isn't offered by this contact"))?;
            take_node(db, contact, &addrs, availability)
        })
    }

    /// Forget a node, its mailbox account and the inboxes on it. Contacts
    /// get our card again without it, so they stop depositing there (P12-d).
    pub fn remove_node(&self, id: i64) -> Result<()> {
        self.change_nodes(|db| Ok(db.remove_node(id)?))?;
        // Our groups would go on leaving messages there (§5.5.2).
        match self.group_tx(|cx| cx.refresh_own_group_cards()) {
            Err(CoreError::NoIdentity) => Ok(()), // a dedicated node phone
            done => done,
        }
    }

    /// Our signed card as a `MESH1:` QR string, with fresh inbox IDs. If our
    /// phone has an address of its own, also with a fresh invite pass, so that
    /// whoever gets this code can ask us through Tor (§6.7).
    pub fn my_contact_card_qr(&self) -> Result<String> {
        let mut st = self.inner.lock();
        let State { store, me, .. } = &mut *st;
        let me = me.as_ref().ok_or(CoreError::NoIdentity)?;
        let ttl = self.inner.config.invite_ttl.as_millis() as u64;
        let signed = store.write(|db| {
            let pass = if device_addrs(db)?.is_empty() { None } else { Some(new_invite_pass()) };
            if let Some(pass) = &pass {
                let now = now_ms();
                db.add_invite_pass(&pass_id(pass), now + ttl, KEEP_PASSES, now)?;
            }
            me.make_card(db, None, pass)
        })?;
        Ok(encode_qr(&signed))
    }

    /// Whether `code`, one of ours, is still good to show to the next person:
    /// nobody has used its pass, and most of its time is left (§6.7).
    pub fn code_is_fresh(&self, code: &str) -> Result<bool> {
        let (_, card) = decode_text(code)?;
        let Ok(pass) = <Pass>::try_from(card.invite_pass.as_slice()) else { return Ok(true) };
        let most = self.inner.config.invite_ttl.as_millis() as u64 / 7 * 6;
        let pass = self.inner.lock().store.db().invite_pass(&pass_id(&pass), now_ms() + most)?;
        Ok(pass.is_some_and(|p| p.used_by.is_none()))
    }

    // ───────────── contacts ─────────────

    /// Add (or refresh) a contact from a scanned `MESH1:` QR, or from a
    /// message that holds their code (`decode_text`).
    pub fn add_contact(&self, code: &str) -> Result<ContactId> {
        let id = self.add_contact_inner(code)?;
        self.wake();
        Ok(id)
    }

    fn add_contact_inner(&self, code: &str) -> Result<ContactId> {
        let (signed, card) = decode_text(code)?;
        let ik: [u8; 32] = card.identity_key.as_slice().try_into().map_err(|_| CoreError::Rejected("identity_key"))?;
        let mut st = self.inner.lock();
        let State { store, me, .. } = &mut *st;
        let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
        if ik == me.ik.public() {
            return Err(CoreError::OwnCard);
        }
        // Their nodes are offered, not taken (P12-c): see `offered_nodes`.
        // Except with no node at all: then nobody could leave us a message
        // while we are offline, so we use what they offer (D23). It shows on
        // their contact info like any other, where the user can stop using it.
        let take_nodes = |db: &Db<'_>, contact: ContactId| {
            if db.nodes()?.iter().all(|n| !n.enabled) {
                for (addrs, availability) in offers(&card).into_iter().take(3) {
                    take_node(db, contact, &addrs, availability)?;
                }
            }
            Ok::<_, CoreError>(())
        };
        // Whether it is over we only know by our own clock. It can't be older
        // than the moment we got it, so that is late enough.
        let ends_ms = now_ms() + self.inner.config.invite_ttl.as_millis() as u64;
        let pass = <Pass>::try_from(card.invite_pass.as_slice()).ok();
        let keep_pass = |db: &Db<'_>, contact: ContactId| match &pass {
            Some(pass) => db.set_invite(contact, pass, ends_ms),
            None => db.forget_invite(contact).map(drop),
        };
        store.write(|db| {
            if let Some(c) = db.contact_by_identity(&ik)? {
                if c.state == ContactState::Blocked {
                    return Err(CoreError::ContactBlocked);
                }
                // A group peer we now meet in person becomes a contact in
                // place (§5.5.2); its stored group card has no locator secret.
                take_nodes(db, c.id)?;
                let newer = card.issued_at > c.card_issued_at || c.state == ContactState::GroupPeer;
                if newer {
                    db.update_contact_card(c.id, &signed.encode_to_vec(), card.issued_at, &card.display_name)?;
                    follow_nodes(db, me, c.id, &card)?;
                }
                // An older code may still let us in where a newer one didn't.
                let untried = pass.is_some_and(|pass| {
                    c.invite == Some(InviteState::Refused)
                        && matches!(db.invite(c.id), Ok(Some(tried)) if tried.pass != pass)
                });
                // One of us may have removed the other, who then lacks our
                // card or our session. What we send next opens a new session
                // with our card, which shows them that we want to talk. That
                // needs an address to put in the card: without one, the pass
                // waits until we have one (`send_new_card`).
                //
                // Whoever asked us still has us, as far as we know. But they
                // may have removed us since, and then only the pass gets us in.
                let asked_us = c.state == ContactState::Request;
                if (newer && (!asked_us || pass.is_some())) || untried {
                    if has_address(db)? {
                        db.retire_contact_sessions(c.id)?;
                    }
                    keep_pass(db, c.id)?;
                    if !asked_us {
                        db.set_has_us(c.id, false)?;
                    }
                }
                // Scanning someone whose request is waiting accepts it: owe
                // the delivery receipts held back until now, as
                // `accept_contact` does (R14).
                if c.state == ContactState::Request {
                    for m in db.incoming_ids(c.id)? {
                        db.add_pending_receipt(c.id, &m, ReceiptKind::Delivered)?;
                    }
                }
                db.set_contact_state(c.id, ContactState::Accepted)?;
                if c.state == ContactState::Request {
                    send_card_on_accept(db, me, c.id)?;
                }
                return Ok(c.id);
            }
            let id = db.insert_contact(&NewContact {
                identity_key: ik,
                display_name: card.display_name.clone(),
                card: signed.encode_to_vec(),
                card_issued_at: card.issued_at,
                state: ContactState::Accepted,
                added_at: now_ms() / 1000,
            })?;
            take_nodes(db, id)?;
            keep_pass(db, id)?;
            Ok(id)
        })
    }

    /// Contacts for the UI: everyone but group peers, who are reached only
    /// through a group (§5.5.2).
    pub fn contacts(&self) -> Result<Vec<ContactRow>> {
        let all = self.inner.lock().store.db().contacts()?;
        Ok(all.into_iter().filter(|c| c.state != ContactState::GroupPeer).collect())
    }

    pub fn contact(&self, id: ContactId) -> Result<ContactRow> {
        self.inner.lock().store.db().contact(id)?.ok_or(CoreError::NoSuchContact)
    }

    /// Accept a contact request: its messages may now be shown, and we send
    /// our card and the delivery receipts we held back.
    pub fn accept_contact(&self, id: ContactId) -> Result<()> {
        let mut st = self.inner.lock();
        let State { store, me, .. } = &mut *st;
        let me = me.as_mut();
        store.write(|db| {
            let c = db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
            match c.state {
                ContactState::Blocked => return Err(CoreError::ContactBlocked),
                // Only scanning their QR makes a group peer a contact.
                ContactState::GroupPeer => return Err(CoreError::NoSuchContact),
                ContactState::Request | ContactState::Accepted => {}
            }
            db.set_contact_state(id, ContactState::Accepted)?;
            for m in db.incoming_ids(id)? {
                db.add_pending_receipt(id, &m, ReceiptKind::Delivered)?;
            }
            if c.state == ContactState::Request
                && let Some(me) = me
            {
                send_card_on_accept(db, me, id)?;
            }
            Ok(())
        })?;
        drop(st);
        self.wake();
        Ok(())
    }

    /// Block a contact: drop their envelopes and anything queued for them,
    /// and rotate our locator secret so they can no longer find where we
    /// are (§6.3). The other contacts get our new card.
    ///
    /// As when removing them, we stop using nodes we have from them, and our
    /// groups learn it. Returns whether there were any: a running
    /// [`crate::Agent`] keeps to its nodes until it restarts.
    pub fn block_contact(&self, id: ContactId) -> Result<bool> {
        let mut events = Vec::new();
        let left_node = {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me_ref = me.as_mut();
            let mut fresh: Option<Zeroizing<[u8; 32]>> = None;
            let left_node = store.write(|db| {
                let c = db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
                let had_our_card = c.state == ContactState::Accepted;
                // Before the new cards go out, so that they don't name them.
                let left_node = leave_nodes_of(db, id)?;
                db.set_contact_state(id, ContactState::Blocked)?;
                // Nor do they pass anything on for us (§5.5.7).
                db.outbox_drop_forwards(id, None)?;
                db.outbox_clear_contact(id)?;
                changes::share_photo_again(db, id)?;
                // Their deposits are refused once the node deletes the inbox (§7.2).
                db.retire_contact_inboxes(id)?;
                if let Some(me) = me_ref {
                    if had_our_card {
                        fresh = Some(rotate_locator_secret(db, me)?);
                    }
                    if left_node {
                        // Members would go on leaving messages for us there.
                        Cx::new(db, me, groups, &mut events).refresh_own_group_cards()?;
                    }
                }
                Ok::<_, CoreError>(left_node)
            })?;
            // Only once the transaction committed does memory follow.
            if let (Some(ls), Some(me)) = (fresh, me.as_mut()) {
                me.locator_secret = ls;
            }
            self.emit_all(events);
            left_node
        };
        self.inner.locator_wake.notify_one();
        self.wake();
        Ok(left_node)
    }

    /// Remove a contact and our chat with them, on this phone only; they
    /// aren't told. Like blocking, this rotates our locator secret and moves
    /// our onion service (§6.3), so the card they keep no longer finds us.
    /// Unlike blocking it doesn't shut them out for good: if they scan our
    /// code again we get a request, and scanning theirs adds them again.
    /// Whatever their app sends by itself is dropped. Groups we share go on,
    /// with them as a group peer. A blocked contact has to be unblocked
    /// first: removing them would quietly undo the block.
    ///
    /// We also stop using nodes we have from them, and our groups learn it.
    /// Returns whether there were any: a running [`crate::Agent`] keeps to its
    /// nodes until it restarts.
    pub fn remove_contact(&self, id: ContactId) -> Result<bool> {
        let mut events = Vec::new();
        let left_node = {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me_ref = me.as_mut();
            let mut fresh: Option<Zeroizing<[u8; 32]>> = None;
            let left_node = store.write(|db| {
                let c = db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
                match c.state {
                    ContactState::Blocked => return Err(CoreError::ContactBlocked),
                    ContactState::GroupPeer => return Err(CoreError::NoSuchContact),
                    ContactState::Request | ContactState::Accepted => {}
                }
                let left_node = leave_nodes_of(db, id)?;
                crate::groups::withdraw_invites(db, &c)?;
                let sessions = db.sessions(id)?.into_iter().map(|s| s.session_id).collect();
                note_removed_sessions(db, &c.identity_key, sessions)?;
                db.outbox_drop_forwards(id, None)?;
                db.remove_contact(id)?;
                if let Some(me) = me_ref {
                    if c.state == ContactState::Accepted {
                        fresh = Some(rotate_locator_secret(db, me)?);
                    }
                    if left_node {
                        // Members would go on leaving messages for us there.
                        Cx::new(db, me, groups, &mut events).refresh_own_group_cards()?;
                    }
                }
                Ok::<_, CoreError>(left_node)
            })?;
            // Only once the transaction committed does memory follow.
            if let (Some(ls), Some(me)) = (fresh, me.as_mut()) {
                me.locator_secret = ls;
            }
            self.emit_all(events);
            left_node
        };
        self.inner.locator_wake.notify_one();
        self.wake();
        Ok(left_node)
    }

    /// Unblock a contact (P11-d, D19): back to Accepted, and they get our
    /// current card. Blocking rotated our locator secret (§6.3) and retired
    /// their inboxes, so the card carries the new secret and fresh inboxes;
    /// without it they could neither find us nor reach our mailbox.
    pub fn unblock_contact(&self, id: ContactId) -> Result<()> {
        {
            let mut st = self.inner.lock();
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                let c = db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
                if c.state != ContactState::Blocked {
                    return Ok(());
                }
                db.set_contact_state(id, ContactState::Accepted)?;
                let c = db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
                send_new_card(db, me, &c)
            })?;
        }
        self.wake();
        Ok(())
    }

    /// Rotate our fallback key now (normally weekly, from housekeeping, §5.2).
    pub fn rotate_fallback_key_now(&self) -> Result<()> {
        self.inner.rotate_fallback_key(true).map(|_| ())
    }

    /// Locator secrets we stopped using whose DHT records still need hiding.
    pub fn retired_locator_secrets(&self) -> Result<Vec<Zeroizing<[u8; 32]>>> {
        let st = self.inner.lock();
        retired_secrets(&st.store.db())
    }

    /// An empty locator, signed now: published under a retired secret it
    /// replaces our last real one, so whoever still holds that secret finds
    /// no addresses (readers take the newest record, §6.3).
    pub fn tombstone_locator(&self) -> Result<Locator> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?;
        Ok(sign_locator(&me.ik, &me.dk.public(), Vec::new(), now_ms() / 1000))
    }

    /// Records under `ls` have been hidden: forget it.
    pub fn locator_secret_hidden(&self, ls: &[u8; 32]) -> Result<()> {
        self.inner.lock().store.write(|db| {
            let left: Vec<_> = retired_secrets(db)?.into_iter().filter(|r| r.as_slice() != ls).collect();
            set_retired_secrets(db, &left)
        })
    }

    /// Mark a contact verified after an in-person safety-number check (§4.3).
    pub fn set_verified(&self, id: ContactId, verified: bool) -> Result<()> {
        Ok(self.inner.lock().store.db().set_contact_verified(id, verified)?)
    }

    /// Call a contact something else than they call themselves, on this phone
    /// only: nobody is told. An empty name, or their own, ends that.
    pub fn set_nickname(&self, id: ContactId, name: &str) -> Result<()> {
        let name = name.trim();
        if name.len() > MAX_DISPLAY_NAME {
            return Err(CoreError::NameTooLong);
        }
        {
            let st = self.inner.lock();
            let db = st.store.db();
            // Group peers go by the name in their group card.
            let c = db.contact(id)?.filter(|c| c.state != ContactState::GroupPeer).ok_or(CoreError::NoSuchContact)?;
            db.set_contact_nickname(id, (!name.is_empty() && name != c.display_name).then_some(name))?;
        }
        self.emit(Event::ContactChanged { contact: id });
        Ok(())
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
        let mut p = payload(Body::Text(Text { body: text.to_owned() }), reply_to);
        let id = id16(&p.message_id, "message_id")?;
        {
            let mut st = self.inner.lock();
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
                check_direct(&c)?;
                p.expire_after_s = changes::lasting(db, contact)?;
                db.insert_message(&MessageRow {
                    id,
                    contact_id: Some(contact),
                    outgoing: true,
                    kind: MessageKind::Text,
                    body: text.as_bytes().to_vec(),
                    reply_to,
                    sent_at_ms: p.sent_at_ms,
                    received_at_ms: None,
                    status: DeliveryStatus::Queued,
                    group: None,
                    edited_at_ms: None,
                    expires_at_ms: changes::expiry(p.expire_after_s, p.sent_at_ms),
                    mentions: Vec::new(),
                })?;
                enqueue(db, me, &c, p, Some(&id))
            })?;
            // Under the lock: the outbox worker can't send it (and report a
            // later status) before this event is out.
            self.emit(Event::Status { id, contact, status: DeliveryStatus::Queued });
        }
        self.wake();
        Ok(id)
    }

    /// Send a failed message again (P11-d). Same message id and time, so
    /// a contact who did get the first copy keeps one: they drop the second
    /// by id. The old envelope left the outbox when it failed, so this seals
    /// a new one. Media goes out as its manifest again; the encrypted chunks
    /// are still in the store for the contact to fetch.
    pub fn resend(&self, id: &MessageId) -> Result<()> {
        // A group message goes again to the members it failed for.
        let group = self.inner.lock().store.db().message(id)?.ok_or(CoreError::NoSuchMessage)?.group;
        if let Some(g) = group {
            return self.resend_group(g, id);
        }
        {
            let mut st = self.inner.lock();
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            let contact = store.write(|db| {
                let m = db.message(id)?.ok_or(CoreError::NoSuchMessage)?;
                if m.group.is_some() {
                    return Err(CoreError::CannotRetry("not a one-to-one message"));
                }
                if !m.outgoing || m.status != DeliveryStatus::Failed {
                    return Err(CoreError::CannotRetry("only a message that failed to send can be sent again"));
                }
                let contact = m.contact_id.ok_or(CoreError::NoSuchContact)?;
                let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
                check_direct(&c)?;
                let p = payload_again(m)?;
                db.requeue_failed(id)?;
                enqueue(db, me, &c, p, Some(id))?;
                Ok(contact)
            })?;
            // Under the lock, before the outbox worker can move it on.
            self.emit(Event::Status { id: *id, contact, status: DeliveryStatus::Queued });
        }
        self.wake();
        Ok(())
    }

    /// Delete a message on this phone only (P11-d, D18). A copy not sent
    /// yet is not sent. The contact keeps theirs; nothing tells them.
    pub fn delete_message(&self, id: &MessageId) -> Result<()> {
        if self.inner.lock().store.write(|db| db.delete_message(id))? {
            Ok(())
        } else {
            Err(CoreError::NoSuchMessage)
        }
    }

    /// Delete a 1:1 conversation on this phone only; the contact stays.
    pub fn delete_chat(&self, contact: ContactId) -> Result<usize> {
        self.inner.lock().store.write(|db| {
            db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
            Ok::<_, CoreError>(db.delete_conversation(contact)?)
        })
    }

    /// Keep what the user typed in a chat until it is sent; empty drops it.
    /// `chat` is a contact, or a group's reference negated. This phone only.
    pub fn set_draft(&self, chat: i64, text: &str) -> Result<()> {
        self.inner.lock().store.write(|db| {
            if chat < 0 {
                db.group(-chat)?.ok_or(CoreError::NoSuchGroup)?;
            } else {
                db.contact(chat)?.ok_or(CoreError::NoSuchContact)?;
            }
            Ok::<_, CoreError>(db.set_draft(chat, Some(text))?)
        })
    }

    /// Every draft, by chat as in [`MeshCore::set_draft`].
    pub fn drafts(&self) -> Result<Vec<(i64, String)>> {
        Ok(self.inner.lock().store.db().drafts()?)
    }

    /// Whether a contact's messages notify. This phone only; they aren't told.
    pub fn set_contact_muted(&self, id: ContactId, muted: bool) -> Result<()> {
        self.inner.lock().store.write(|db| {
            db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
            Ok::<_, CoreError>(db.set_contact_muted(id, muted)?)
        })
    }

    pub fn muted_contacts(&self) -> Result<Vec<ContactId>> {
        Ok(self.inner.lock().store.db().muted_contacts()?)
    }

    /// A setting that means nothing to the core. The app keeps its own
    /// elsewhere, and leaves a copy here for backups to carry.
    pub fn app_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.inner.lock().store.db().setting(&format!("{APP_SETTING}{key}"))?)
    }

    pub fn set_app_setting(&self, key: &str, value: Option<&str>) -> Result<()> {
        Ok(self.inner.lock().store.db().set_setting(&format!("{APP_SETTING}{key}"), value)?)
    }

    /// Whether people learn that we read their messages, in 1:1 chats and
    /// groups (D14). They always learn that a message arrived.
    pub fn read_receipts(&self) -> Result<bool> {
        sends_read_receipts(&self.inner.lock().store.db())
    }

    /// What was read while this was off is never reported later.
    pub fn set_read_receipts(&self, on: bool) -> Result<()> {
        self.inner.lock().store.write(|db| {
            db.set_setting(READ_RECEIPTS_OFF, (!on).then_some("1"))?;
            if !on {
                db.drop_pending_receipts(ReceiptKind::Read)?;
            }
            Ok::<_, CoreError>(())
        })
    }

    /// Whether we tell contacts when we type, and hear when they do.
    pub fn typing_notices(&self) -> Result<bool> {
        Ok(self.inner.lock().store.db().setting(TYPING_OFF)?.is_none())
    }

    pub fn set_typing_notices(&self, on: bool) -> Result<()> {
        self.inner.lock().store.write(|db| Ok::<_, CoreError>(db.set_setting(TYPING_OFF, (!on).then_some("1"))?))
    }

    /// Tell a contact that we are typing, or stopped. It goes out only if we
    /// are connected to their phone right now, and is never queued; the
    /// future says whether it did.
    pub fn send_typing(&self, contact: ContactId, active: bool) -> Result<BoxFuture<bool>> {
        let route = {
            let st = self.inner.lock();
            let db = st.store.db();
            let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
            check_direct(&c)?;
            if db.setting(TYPING_OFF)?.is_some() {
                return Ok(Box::pin(async { false }));
            }
            route_of(&c)?
        };
        let inner = self.inner.clone();
        Ok(self.inner.transport.send_live(route, Box::new(move || inner.seal_typing(contact, active))))
    }

    /// Mark incoming messages up to `up_to` read and send a read receipt,
    /// unless [`MeshCore::set_read_receipts`] turned those off.
    pub fn mark_read(&self, contact: ContactId, up_to: MessageId) -> Result<()> {
        self.inner.lock().store.write(|db| {
            let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
            let tell = c.state == ContactState::Accepted && sends_read_receipts(db)?;
            for id in db.unread_incoming_up_to(contact, &up_to)? {
                db.advance_status(&id, contact, DeliveryStatus::Read)?;
                if tell {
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

    /// A page of a conversation (P11-a): at most `limit` messages older than
    /// `before`, or the newest without it. Display order.
    pub fn messages_page(&self, contact: ContactId, before: Option<&MessageId>, limit: u32) -> Result<Vec<MessageView>> {
        let st = self.inner.lock();
        let db = st.store.db();
        let at = before.map(|id| cursor(&db, id, |m| m.group.is_none() && m.contact_id == Some(contact))).transpose()?;
        db.messages_before(contact, at, limit)?.into_iter().map(|r| crate::media::view(&db, r)).collect()
    }

    /// A conversation from `from` (inclusive) to its newest message, at most
    /// `limit` (the newest win). The app reloads what it shows with this.
    pub fn messages_from(&self, contact: ContactId, from: &MessageId, limit: u32) -> Result<Vec<MessageView>> {
        let st = self.inner.lock();
        let db = st.store.db();
        let at = cursor(&db, from, |m| m.group.is_none() && m.contact_id == Some(contact))?;
        db.messages_from(contact, at, limit)?.into_iter().map(|r| crate::media::view(&db, r)).collect()
    }

    /// The first message a contact sent us (contact info, screen 12).
    pub fn first_incoming(&self, contact: ContactId) -> Result<Option<MessageView>> {
        let st = self.inner.lock();
        let db = st.store.db();
        db.first_incoming(contact)?.map(|r| crate::media::view(&db, r)).transpose()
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
            self.inner.retry_round.fetch_add(1, Ordering::Relaxed);
            st.store.db().outbox_retry_all_now(now_ms())?;
            // Interrupted transfers resume where they stopped (§8.3).
            st.store.db().media_retry_all_now()?;
        }
        self.wake();
        self.inner.media_wake.notify_one();
        Ok(())
    }

    // ───────────── network support (P3) ─────────────

    /// How to reach a contact: keys, locator secret and mailboxes from their
    /// card. For anybody else, no addresses that they chose.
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
            let nodes = db.nodes()?;
            for n in nodes.iter().filter(|n| n.enabled) {
                let seed: [u8; 32] = random();
                db.ensure_mailbox_account(n.id, &seed, now)?;
            }
            let kinds: std::collections::HashMap<i64, NodeKind> = nodes.iter().map(|n| (n.id, n.kind)).collect();
            db.mailbox_accounts()?
                .into_iter()
                .map(|a| {
                    Ok(MailboxAccount {
                        to_create: db.inboxes_in_state(a.node_id, InboxSync::CreatePending)?,
                        to_delete: db.inboxes_in_state(a.node_id, InboxSync::DeletePending)?,
                        kind: kinds.get(&a.node_id).copied().unwrap_or_default(),
                        node_id: a.node_id,
                        addrs: a.addrs,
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
    /// `endpoint_sent` is the push endpoint that `Register` carried (empty
    /// for none). If ours changed while it was in flight, the node has the
    /// old one: nothing is recorded, so the next sync registers again.
    /// Returns whether it was recorded.
    pub fn set_mailbox_push(&self, node_id: i64, push: bool, endpoint_sent: &str) -> Result<bool> {
        self.inner.lock().store.write(|db| {
            if db.setting(PUSH_ENDPOINT)?.unwrap_or_default() != endpoint_sent {
                return Ok(false);
            }
            db.set_mailbox_push(node_id, push)?;
            Ok(true)
        })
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
        let State { store, me, .. } = &mut *st;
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
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
                if c.state != ContactState::Accepted {
                    return Err(CoreError::ContactNotAccepted);
                }
                if db.sending_session(contact)?.is_some() {
                    // Group traffic may have opened one meanwhile. But their
                    // phone only takes a contact request on a new one (§6.7).
                    if !db.owes_request(contact)? {
                        return Ok(false);
                    }
                    db.retire_contact_sessions(contact)?;
                }
                let card = card_of(&c)?;
                open_outbound(db, me, &c, None, &card, one_time_key.as_ref())?;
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
        let outcome = self.receive_one(bytes, None);
        self.retry_held();
        outcome
    }

    /// [`MeshCore::receive`] without the retry of held envelopes. An envelope
    /// we can't place yet is held in memory (since `held_since`).
    fn receive_one(&self, bytes: &[u8], held_since: Option<u64>) -> Result<Inbound> {
        let hash: [u8; 32] = blake3::hash(bytes).into();
        let mut events = Vec::new();
        let outcome = {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            if store.db().is_seen(&hash)? {
                if held_since.is_some() {
                    store.db().release_envelope(&hash)?;
                }
                return Ok(Inbound::Duplicate);
            }
            let opened = Envelope::decode(bytes).map_err(CoreError::from).and_then(|envelope| {
                open_envelope(&me.olm, &envelope).map_err(CoreError::from)
            });
            let (sender_ik, kind, ct) = match opened {
                Ok(o) => o,
                Err(e) => {
                    if held_since.is_some() {
                        store.db().release_envelope(&hash)?;
                    }
                    return Err(e);
                }
            };
            let auto = self.inner.config.auto_download;
            let outcome =
                match store.write(|db| receive_in_tx(db, me, groups, &hash, sender_ik, kind, &ct, auto, &mut events)) {
                    Ok(o) => o,
                    Err(e) => {
                        // The transaction rolled back, but decrypting a
                        // pre-key message may already have used a one-time
                        // key in memory.
                        me.reload_olm(&store.db())?;
                        // A held envelope that is now rejected for good is
                        // dropped; a local failure leaves it for next time.
                        if held_since.is_some() && !e.is_local() {
                            store.db().release_envelope(&hash)?;
                        }
                        return Err(e);
                    }
                };
            if outcome == Inbound::Held {
                // On disk, so it survives the app being killed (R8).
                let since = held_since.unwrap_or_else(now_ms);
                store.db().hold_envelope(
                    &hash,
                    &sender_ik,
                    since,
                    bytes,
                    crate::groups::HELD_PER_SENDER,
                    crate::groups::MAX_HELD,
                )?;
            } else if held_since.is_some() {
                store.db().release_envelope(&hash)?;
            }
            (outcome, self.emit_all(events))
        };
        let (outcome, media) = outcome;
        self.wake_after(media);
        Ok(outcome)
    }

    /// Whether `pass` is one of the invite passes we gave out (§6.7) and not
    /// over, used or not. `None` if we can't tell.
    pub fn knows_pass(&self, pass: &Pass) -> Option<bool> {
        match self.inner.lock().store.db().invite_pass(&pass_id(pass), now_ms()) {
            Ok(pass) => Some(pass.is_some()),
            Err(e) => {
                tracing::warn!(error = %e, "could not look up an invite pass");
                None
            }
        }
    }

    /// Take in what somebody left in our letterbox with an invite pass
    /// (§6.7): a contact request, and nothing else.
    pub fn receive_letter(&self, pass: &Pass, letter: &[u8]) -> LetterAnswer {
        let answer = self.receive_letter_inner(&pass_id(pass), letter).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "could not take in a letter");
            LetterAnswer::Later
        });
        self.retry_held();
        answer
    }

    /// Fails only for reasons of this phone's own; the pass is still good then.
    fn receive_letter_inner(&self, pass: &[u8; 32], letter: &[u8]) -> Result<LetterAnswer> {
        let hash: [u8; 32] = blake3::hash(letter).into();
        let mut events = Vec::new();
        let mut st = self.inner.lock();
        let State { store, me, groups } = &mut *st;
        let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
        match store.db().invite_pass(pass, now_ms())? {
            None => return Ok(LetterAnswer::No),
            // Their answer got lost, or somebody else has the code too.
            Some(InvitePass { used_by: Some(by) }) => {
                return Ok(if by == hash { LetterAnswer::Taken } else { LetterAnswer::No });
            }
            Some(InvitePass { used_by: None }) => {}
        }
        // It came another way first, such as through a mailbox. That we have
        // seen it isn't enough: we also note what blocked people send, junk
        // in their name included.
        let seen = store.db().is_seen(&hash)?;
        if seen && store.db().is_seen(&request_mark(&hash))? {
            store.db().use_invite_pass(pass, &hash)?;
            return Ok(LetterAnswer::Taken);
        }
        // Before we look at who it says it is from: until it has proven that,
        // the answer mustn't depend on what we know about them.
        let mut copy = OlmAccount::from_pickle(&me.olm.pickle(&me.pickle_key), &me.pickle_key)?;
        let (sender_ik, kind, ct) = match open_request(&mut copy, letter)
            .and_then(|_| open_envelope(&me.olm, &Envelope::decode(letter)?))
        {
            Ok(opened) => opened,
            Err(e) => {
                tracing::info!(error = %e, "refusing a letter that is no contact request");
                store.db().end_invite_pass(pass)?;
                return Ok(LetterAnswer::No);
            }
        };
        if seen {
            store.db().use_invite_pass(pass, &hash)?;
            return Ok(LetterAnswer::Taken);
        }
        let auto = self.inner.config.auto_download;
        let received = store.write(|db| {
            db.use_invite_pass(pass, &hash)?;
            receive_in_tx(db, me, groups, &hash, sender_ik, kind, &ct, auto, &mut events)
        });
        // From here on they always get the same answer, whatever we do with
        // the letter: whoever we blocked would learn that from another one.
        match received {
            Ok(_) => {}
            Err(e) if e.is_local() => {
                me.reload_olm(&store.db())?;
                return Err(e);
            }
            Err(e) => {
                tracing::info!(error = %e, "could not use a contact request");
                events.clear();
                me.reload_olm(&store.db())?;
                store.db().use_invite_pass(pass, &hash)?;
            }
        }
        let media = self.emit_all(events);
        drop(st);
        self.wake_after(media);
        Ok(LetterAnswer::Taken)
    }

    /// Emit the events of a committed transaction. Call it while still
    /// holding the state lock: the lock orders the changes, so emitting
    /// under it keeps events in the same order (a status never goes
    /// backwards, e.g. `Sent` after `Delivered`). Returns whether a media
    /// message arrived, for [`MeshCore::wake_after`].
    pub(crate) fn emit_all(&self, events: Vec<Event>) -> bool {
        let media = events.iter().any(|e| matches!(e, Event::Message(m) if matches!(m.body, crate::MessageBody::Media(_))));
        for e in events {
            self.emit(e);
        }
        media
    }

    /// Wake the workers after a transaction, once the lock is released.
    pub(crate) fn wake_after(&self, media: bool) {
        self.wake();
        if media {
            self.inner.media_wake.notify_one();
        }
    }

    /// A roster changed: try again what we held because its sender wasn't
    /// in a roster yet (a member added by a commit that arrived later, §5.5.2).
    pub(crate) fn retry_held(&self) {
        for _ in 0..8 {
            let mut events = Vec::new();
            let envelopes = {
                let mut st = self.inner.lock();
                let State { store, me, groups } = &mut *st;
                let Some(me) = me.as_mut() else { return };
                if !groups.roster_changed {
                    return;
                }
                groups.roster_changed = false;
                let auto = self.inner.config.auto_download;
                if let Err(e) = store.write(|db| Cx::new(db, me, groups, &mut events).retry_payloads(auto)) {
                    // Rolled back: nothing it reported happened.
                    events.clear();
                    tracing::info!(error = %e, "retrying held group payloads failed");
                }
                let held = match store.db().held_envelopes(now_ms().saturating_sub(crate::groups::HELD_MS)) {
                    Ok(h) => h,
                    Err(e) => {
                        tracing::warn!(error = %e, "could not read held envelopes");
                        Vec::new()
                    }
                };
                (held, self.emit_all(std::mem::take(&mut events)))
            };
            let (envelopes, media) = envelopes;
            self.wake_after(media);
            for (_, since, env) in envelopes {
                if let Err(e) = self.receive_one(&env, Some(since)) {
                    tracing::debug!(error = %e, "held envelope still rejected");
                }
            }
        }
    }
}

impl Drop for MeshCore {
    fn drop(&mut self) {
        self.inner.stopping.store(true, Ordering::Release);
        self.inner.wake.notify_one();
    }
}

/// Next to an envelope's hash in the seen ones: it was a contact request.
fn request_mark(hash: &[u8; 32]) -> [u8; 32] {
    blake3::derive_key("mesh 2026-12-31 seen contact request", hash)
}

/// Note it if `ct`, which opened a new session, was a contact request. It may
/// come again through our letterbox (§6.7), when its one-time key is gone and
/// we can't look any more.
fn note_request(db: &Db<'_>, hash: &[u8; 32], sender: &[u8; 32], ct: &[u8], plaintext: &[u8], now: u64) -> Result<()> {
    let from = prekey_info(ct)?.sender_curve25519;
    if unpad_payload(plaintext).and_then(|p| request_in(p, sender, &from)).is_ok() {
        db.mark_seen(&request_mark(hash), now)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn receive_in_tx(
    db: &Db<'_>,
    me: &mut Me,
    mem: &mut GroupMemory,
    hash: &[u8; 32],
    sender_ik: [u8; 32],
    kind: MessageType,
    ct: &[u8],
    auto_download: bool,
    events: &mut Vec<Event>,
) -> Result<Inbound> {
    let now = now_ms();
    if kind == MessageType::Group {
        return Cx::new(db, me, mem, events).on_group_envelope(hash, sender_ik, ct, auto_download);
    }
    let (contact, session, plaintext, account_changed) = match db.contact_by_identity(&sender_ik)? {
        Some(c) if c.state == ContactState::Blocked => {
            // Opened like anybody's, then dropped. Otherwise a one-time key
            // they used would still be there for their next letter, and the
            // letterbox's answer would tell them that we blocked them.
            match decrypt_known(db, me, &c, kind, ct) {
                Ok((session, pt, changed)) => {
                    save_session(db, me, c.id, &session)?;
                    if changed {
                        db.update_olm_account(&me.olm.pickle(&me.pickle_key))?;
                        note_request(db, hash, &sender_ik, ct, &pt, now)?;
                    }
                }
                Err(e) if e.is_local() => return Err(e),
                Err(_) => me.reload_olm(db)?,
            }
            db.mark_seen(hash, now)?;
            return Ok(Inbound::Dropped);
        }
        Some(c) => match decrypt_known(db, me, &c, kind, ct) {
            Ok((s, pt, changed)) => (c, s, pt, changed),
            // On a session that went when we removed them. Refusing it would
            // hold up everything they write after it for weeks.
            Err(CoreError::Crypto(_)) if removed_sessions(db, &sender_ik)?.is_some() => {
                db.mark_seen(hash, now)?;
                return Ok(Inbound::Dropped);
            }
            Err(e) => return Err(e),
        },
        None => {
            let removed = removed_sessions(db, &sender_ik)?;
            // First contact: only a pre-key message carrying the sender's card (§4.2).
            if kind != MessageType::PreKey {
                if removed.is_some() {
                    // They don't know that we removed them: see above.
                    db.mark_seen(hash, now)?;
                    return Ok(Inbound::Dropped);
                }
                return Err(CoreError::Rejected("normal message from unknown sender"));
            }
            let info = prekey_info(ct)?;
            if removed.as_ref().is_some_and(|ids| ids.contains(&info.session_id)) {
                // A session from before: opened with our fallback key it would
                // open again, and their app's next card pass for a request.
                db.mark_seen(hash, now)?;
                return Ok(Inbound::Dropped);
            }
            let (session, pt) = match me.olm.create_inbound(&info.sender_curve25519, ct) {
                Ok(opened) => opened,
                // For a key that is long gone.
                Err(_) if removed.is_some() => {
                    db.mark_seen(hash, now)?;
                    return Ok(Inbound::Dropped);
                }
                Err(e) => return Err(e.into()),
            };
            let p = unpad_payload(&pt)?;
            let Some(Body::Intro(ContactIntro { card: Some(signed) })) = &p.body else {
                // Perhaps a group member added by a commit we haven't
                // applied yet (§5.5.2): hold it, and undo the in-memory
                // account change so a retry starts from the stored account.
                me.reload_olm(db)?;
                return Ok(Inbound::Held);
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
            db.set_has_us(id, true)?;
            events.push(Event::ContactRequest { contact: id, display_name: card.display_name });
            // Their messages that overtook this intro are held: try them again.
            mem.roster_changed = true;
            let c = db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
            (c, session, pt, true)
        }
    };

    save_session(db, me, contact.id, &session)?;
    if account_changed {
        db.update_olm_account(&me.olm.pickle(&me.pickle_key))?;
        note_request(db, hash, &sender_ik, ct, &plaintext, now)?;
        // They started a new session: perhaps they removed us once and lost
        // our photo, so they get it again.
        db.set_photo_sent(contact.id, None)?;
        // Or their phone came back from a backup, and couldn't read what we
        // wrote on the old one. Now it can (`Inner::seal_again`).
        db.retry_contact_now(contact.id, now)?;
    }
    db.mark_seen(hash, now)?;
    // The ratchet has moved on and is saved. A payload we can't use (bad
    // padding, a field from a newer version) is dropped on its own; failing
    // the whole envelope would roll the session back and lose it.
    let before = events.len();
    let handled = db.savepoint(|db| {
        let p = unpad_payload(&plaintext)?;
        handle_payload(db, me, mem, &contact, p, &session.session_id(), account_changed, now, auto_download, events)
    });
    if let Err(e) = handled {
        events.truncate(before);
        tracing::info!(error = %e, contact = contact.id, "dropping an unusable payload");
        return Ok(Inbound::Dropped);
    }
    Ok(Inbound::Accepted)
}

#[allow(clippy::too_many_arguments)]
fn handle_payload(
    db: &Db<'_>,
    me: &mut Me,
    mem: &mut GroupMemory,
    c: &ContactRow,
    p: Payload,
    session_id: &str,
    new_session: bool,
    now: u64,
    auto_download: bool,
    events: &mut Vec<Event>,
) -> Result<()> {
    let reply_to = p.reply_to.as_deref().map(|r| id16(r, "reply_to")).transpose()?;
    // A group peer isn't a contact: nothing 1:1 from them is shown (§5.5.2).
    let direct = c.state != ContactState::GroupPeer;
    if direct && changes::take_in(db, c, None, &p, now, events)? {
        return Ok(());
    }
    let expires_at_ms = changes::expiry(p.expire_after_s, now);
    let (kind, body) = match p.body {
        Some(Body::Text(t)) if direct => (MessageKind::Text, t.body.into_bytes()),
        Some(Body::Media(m)) if direct => {
            let ids = crate::media::check_manifest(&m)?;
            let id = id16(&p.message_id, "message_id")?;
            let mut row = incoming(c, id, MessageKind::Media, m.encode_to_vec(), reply_to, p.sent_at_ms, now);
            row.expires_at_ms = expires_at_ms;
            // Chunk rows first, so the event already carries the transfer state.
            if db.message(&id)?.is_none() {
                db.insert_message(&row)?;
                db.put_chunk_ids(&id, &ids)?;
                let wanted = auto_download && c.state == ContactState::Accepted;
                db.insert_media(&id, if wanted { TransferState::Pending } else { TransferState::Idle })?;
                changes::learn_timer(db, c.id, p.expire_after_s, p.sent_at_ms, now)?;
                announce_incoming(db, c, &id, events)?;
            }
            return Ok(());
        }
        Some(Body::Receipt(r)) => {
            let status = match Kind::try_from(r.kind) {
                // Whoever doesn't tell others what they read isn't told either.
                Ok(Kind::Read) if sends_read_receipts(db)? => DeliveryStatus::Read,
                Ok(Kind::Delivered | Kind::Read) => DeliveryStatus::Delivered,
                _ => return Err(CoreError::Rejected("receipt kind")),
            };
            for raw in &r.message_ids {
                let id = id16(raw, "receipt message_id")?;
                // It arrived, so there is nothing left to resend.
                db.outbox_remove_message(c.id, &id)?;
                if let Some(s) = db.advance_status(&id, c.id, status)? {
                    // Our group messages have no single contact (§5.5.7).
                    let group = db.message(&id)?.is_some_and(|m| m.group.is_some());
                    events.push(Event::Status { id, contact: if group { 0 } else { c.id }, status: s });
                }
            }
            return Ok(());
        }
        Some(Body::Intro(ContactIntro { card: Some(signed) })) => {
            let card = verify_card(&signed)?;
            if card.identity_key != c.identity_key {
                return Ok(());
            }
            // Nobody's Olm key ever changes (§4.1). Whom we have blocked would
            // notice that we don't take such a card from them (§6.7).
            let ours = card_of(c)?;
            if (&card.olm_curve25519, &card.olm_ed25519) != (&ours.olm_curve25519, &ours.olm_ed25519) {
                tracing::info!(contact = c.id, "ignoring a card with another Olm key");
                return Ok(());
            }
            if c.state == ContactState::GroupPeer {
                // Someone we removed still has us as a contact, so their app
                // sends us its new cards by itself. Only a session they opened
                // since means that they scanned our code again.
                if removed_sessions(db, &c.identity_key)?.is_some_and(|ids| ids.iter().any(|s| s == session_id)) {
                    return Ok(());
                }
                // A group peer added us from our QR: now a contact request (§4.2).
                db.update_contact_card(c.id, &signed.encode_to_vec(), card.issued_at, &card.display_name)?;
                db.set_contact_state(c.id, ContactState::Request)?;
                db.set_has_us(c.id, true)?;
                events.push(Event::ContactRequest { contact: c.id, display_name: card.display_name });
                return Ok(());
            }
            // People send their card only to their contacts, or to ask us: so
            // they have us, and we no longer wait for that (§6.7). Unless our
            // request is still on its way, and this is one from before the
            // code we added them by: they may have removed us since.
            let has_us = c.invite != Some(InviteState::OnItsWay) || card.issued_at >= c.card_issued_at;
            let mut changed = has_us && db.they_have_us(c.id)?;
            if card.issued_at > c.card_issued_at
                || (card.issued_at == c.card_issued_at && signed.encode_to_vec() != c.card)
            {
                // A known contact re-sent their card (new session, or their
                // mailbox moved, §7.6.9); keep the newer one. Cards come over
                // their Olm session in order, so within one second the later wins.
                db.update_contact_card(c.id, &signed.encode_to_vec(), card.issued_at, &card.display_name)?;
                // Their card counts even if ours can't follow it.
                if let Err(e) = db.savepoint(|db| follow_nodes(db, me, c.id, &card)) {
                    tracing::info!(error = %e, contact = c.id, "could not follow a contact's nodes");
                }
                changed = true;
            }
            if changed {
                events.push(Event::ContactChanged { contact: c.id });
            }
            // Perhaps they have added us again, and wait to hear that we have
            // them. On the session they opened, so they don't answer in turn.
            // If a card of ours waits already, this one follows it: that may
            // be on a session from before they removed us, and lost on them.
            if new_session
                && c.state == ContactState::Accepted
                && has_address(db)?
                && let Err(e) = db.savepoint(|db| send_new_card(db, me, c))
            {
                tracing::info!(error = %e, contact = c.id, "could not answer with our card");
            }
            return Ok(());
        }
        Some(
            body @ (Body::GroupInvite(_)
            | Body::GroupJoin(_)
            | Body::GroupCommit(_)
            | Body::GroupKey(_)
            | Body::GroupKeyRequest(_)
            | Body::GroupSync(_)
            | Body::GroupForward(_)),
        ) => {
            // Group control (§5.5.6). A bad commit or key is ignored; the
            // Olm session still moves on.
            if let Err(e) = Cx::new(db, me, mem, events).on_payload(c, body, auto_download) {
                tracing::info!(error = %e, "ignoring group payload");
            }
            return Ok(());
        }
        Some(Body::Typing(t)) => {
            // Never stored. Nor shown before we accepted them.
            if c.state == ContactState::Accepted && db.setting(TYPING_OFF)?.is_none() {
                events.push(Event::Typing { contact: c.id, active: t.active });
            }
            return Ok(());
        }
        Some(Body::Timer(t)) if direct => return changes::on_timer(db, c, t.seconds, p.sent_at_ms, now, events),
        Some(Body::Profile(ProfileUpdate { photo: Some(photo), .. })) if direct => {
            if changes::take_photo(db, c.id, &photo)? && c.state == ContactState::Accepted {
                events.push(Event::ContactChanged { contact: c.id });
            }
            return Ok(());
        }
        // Device, key and mailbox updates arrive in later phases.
        _ => return Ok(()),
    };
    let id = id16(&p.message_id, "message_id")?;
    let mut row = incoming(c, id, kind, body, reply_to, p.sent_at_ms, now);
    row.expires_at_ms = expires_at_ms;
    if db.insert_message(&row)? {
        changes::learn_timer(db, c.id, p.expire_after_s, p.sent_at_ms, now)?;
        announce_incoming(db, c, &id, events)?;
    }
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
        contact_id: Some(c.id),
        outgoing: false,
        kind,
        body,
        reply_to,
        sent_at_ms,
        received_at_ms: Some(now),
        status: DeliveryStatus::Delivered,
        group: None,
        edited_at_ms: None,
        expires_at_ms: None,
        mentions: Vec::new(),
    }
}

/// Owe a delivery receipt and tell the UI. Requests stay invisible and
/// unacknowledged until accepted (§4.2).
fn announce_incoming(db: &Db<'_>, c: &ContactRow, id: &MessageId, events: &mut Vec<Event>) -> Result<()> {
    changes::catch_up(db, id)?;
    if c.state == ContactState::Accepted {
        db.add_pending_receipt(c.id, id, ReceiptKind::Delivered)?;
        let row = db.message(id)?.ok_or(CoreError::NoSuchMessage)?;
        events.push(Event::Message(Box::new(crate::media::view(db, row)?)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use mesh_crypto::decode_qr;

    use super::*;

    fn offline_core(dir: &std::path::Path, name: &str, key: u8) -> MeshCore {
        let store = Store::open(dir.join(format!("{name}.db")), &[key; 32]).unwrap();
        let core = MeshCore::open(store, Arc::new(crate::transport::Offline), Config::default()).unwrap();
        core.add_node("/ip4/203.0.113.7/udp/4001/quic-v1/p2p/12D3KooWLRPJAA5o6Z6nYVWDNKN1wFC6ZhnL6p2bXW2t7ZKGRjvm").unwrap();
        core.create_identity(name).unwrap();
        core
    }

    /// Deliver everything queued at `from` to `to`, returning each outcome.
    fn drain(from: &MeshCore, to: &MeshCore) -> Vec<Result<Inbound>> {
        let mut out = Vec::new();
        loop {
            let heads = from.inner.lock().store.db().outbox_heads().unwrap();
            let Some(h) = heads.into_iter().next() else { return out };
            out.push(to.receive(&h.envelope));
            from.inner.lock().store.db().outbox_remove(h.seq).unwrap();
        }
    }

    fn ls_of(core: &MeshCore) -> [u8; 32] {
        *core.inner.lock().me.as_ref().unwrap().locator_secret
    }

    /// Whoever has our request may have accepted it while we were away: their
    /// answer comes sooner if we connect to them. The rest is up to the queue.
    #[tokio::test]
    async fn greets_those_who_may_let_us_in() {
        let phone = |c: char| {
            let store = Store::open_in_memory(&[1; 32]).unwrap();
            let core = MeshCore::open(store, Arc::new(crate::transport::Offline), Config::default()).unwrap();
            core.create_identity("Phone").unwrap();
            core.set_device_onion(Some(&format!("/onion3/{}:4001", c.to_string().repeat(56)))).unwrap();
            core
        };
        let (alice, bob) = (phone('a'), phone('b'));
        let id = bob.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        let greeted = || bob.contacts_to_greet(5).unwrap().len();
        assert_eq!((bob.contact(id).unwrap().invite, greeted()), (Some(InviteState::OnItsWay), 0));
        for state in [InviteState::Delivered, InviteState::Refused] {
            bob.inner.lock().store.db().set_invite_state(id, state).unwrap();
            assert_eq!(greeted(), 1, "{state:?}");
        }
        bob.inner.lock().store.db().they_have_us(id).unwrap();
        assert_eq!(greeted(), 1);
    }

    /// §6.3 / R5: blocking a contact rotates our locator secret. The other
    /// contacts get a card with the new one; the blocked one gets nothing,
    /// and the old secret is kept only until its DHT records are hidden.
    /// Our onion service lets the blocked one in no more, and moves.
    #[tokio::test]
    async fn blocking_rotates_the_locator_secret() {
        let dir = tempfile::tempdir().unwrap();
        let alice = offline_core(dir.path(), "Alice", 1);
        let bob = offline_core(dir.path(), "Bob", 2);
        let carol = offline_core(dir.path(), "Carol", 3);
        let bob_at_alice = alice.add_contact(&bob.my_contact_card_qr().unwrap()).unwrap();
        let carol_at_alice = alice.add_contact(&carol.my_contact_card_qr().unwrap()).unwrap();
        let alice_at_carol = carol.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        // Carol and Alice have a session going.
        alice.send_text(carol_at_alice, "hi", None).unwrap();
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));
        let old = ls_of(&alice);
        assert_eq!(card_of(&carol.contact(alice_at_carol).unwrap()).unwrap().locator_secret, old);
        let lets_in = |c: &MeshCore| {
            let dk = c.inner.lock().me.as_ref().unwrap().dk.public();
            alice.inner.is_contacts_device(|known| *known == dk)
        };
        let onion = || onion_name(&alice.inner.lock().store.db()).unwrap();
        assert_eq!((lets_in(&bob), lets_in(&carol), onion()), (true, true, "mesh".into()));

        alice.block_contact(bob_at_alice).unwrap();
        assert_eq!((lets_in(&bob), lets_in(&carol), onion()), (false, true, "mesh-1".into()));
        let new = ls_of(&alice);
        assert_ne!(new, old, "a new locator secret");
        let stored = alice.inner.lock().store.db().identity().unwrap().unwrap().locator_secret;
        assert_eq!(stored, new, "and it is on disk");
        let retired = alice.retired_locator_secrets().unwrap();
        assert_eq!(retired.len(), 1);
        assert_eq!(*retired[0], old);
        // Nothing is queued for Bob; Carol gets our new card.
        let heads = alice.inner.lock().store.db().outbox_heads().unwrap();
        assert!(heads.iter().all(|h| h.contact_id != bob_at_alice));
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));
        assert_eq!(card_of(&carol.contact(alice_at_carol).unwrap()).unwrap().locator_secret, new);
        // Our QR now carries the new secret too.
        let (_, card) = decode_qr(&alice.my_contact_card_qr().unwrap()).unwrap();
        assert_eq!(card.locator_secret, new);

        // The tombstone is a valid, empty locator; once published, the old
        // secret is forgotten.
        let t = alice.tombstone_locator().unwrap();
        assert!(t.addrs.is_empty());
        mesh_crypto::verify_locator(&alice.identity_key().unwrap(), &t).unwrap();
        alice.locator_secret_hidden(&old).unwrap();
        assert!(alice.retired_locator_secrets().unwrap().is_empty());

        // Blocking a contact who never had our card (a request) changes nothing.
        let dave = offline_core(dir.path(), "Dave", 4);
        dave.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        let dave_at_dave = dave.contacts().unwrap()[0].id;
        dave.send_text(dave_at_dave, "hello?", None).unwrap();
        assert!(drain(&dave, &alice).iter().all(Result::is_ok));
        let dave_at_alice = alice.contacts().unwrap().into_iter().find(|c| c.display_name == "Dave").unwrap().id;
        assert!(!lets_in(&dave), "not before we accept them");
        alice.block_contact(dave_at_alice).unwrap();
        assert_eq!(ls_of(&alice), new);
    }

    /// §5.2 / R6: rotating the fallback key re-sends our card to contacts,
    /// survives a restart, and keeps the previous key usable for one more
    /// rotation, so a card handed out before it still opens a session.
    #[tokio::test]
    async fn fallback_key_rotation_reaches_contacts_and_keeps_one_previous_key() {
        let dir = tempfile::tempdir().unwrap();
        let alice = offline_core(dir.path(), "Alice", 1);
        let carol = offline_core(dir.path(), "Carol", 3);
        let carol_at_alice = alice.add_contact(&carol.my_contact_card_qr().unwrap()).unwrap();
        let alice_at_carol = carol.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        alice.send_text(carol_at_alice, "hi", None).unwrap();
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));
        let old_qr = alice.my_contact_card_qr().unwrap();
        let fallback_of = |qr: &str| decode_qr(qr).unwrap().1.fallback_key;
        let k0 = fallback_of(&old_qr);

        // Not due yet: a fresh identity starts the weekly clock.
        assert!(!alice.inner.rotate_fallback_key(false).unwrap());
        alice.rotate_fallback_key_now().unwrap();
        let k1 = fallback_of(&alice.my_contact_card_qr().unwrap());
        assert_ne!(k0, k1);
        assert_eq!(alice.inner.lock().store.db().identity().unwrap().unwrap().fallback_key.to_vec(), k1);
        // Carol gets the new card over her session.
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));
        assert_eq!(card_of(&carol.contact(alice_at_carol).unwrap()).unwrap().fallback_key, k1);

        // Someone holding the card from before the rotation still gets through.
        let dave = offline_core(dir.path(), "Dave", 4);
        let alice_at_dave = dave.add_contact(&old_qr).unwrap();
        dave.send_text(alice_at_dave, "old card, one rotation ago", None).unwrap();
        assert!(drain(&dave, &alice).iter().all(Result::is_ok), "the previous fallback key still works");

        // Two rotations later the oldest key is gone, as §5.2 intends.
        alice.rotate_fallback_key_now().unwrap();
        let erin = offline_core(dir.path(), "Erin", 5);
        let alice_at_erin = erin.add_contact(&old_qr).unwrap();
        erin.send_text(alice_at_erin, "too old", None).unwrap();
        assert!(drain(&erin, &alice).iter().any(Result::is_err), "a key two rotations old is refused");

        // A restart loads the rotated key.
        let k2 = fallback_of(&alice.my_contact_card_qr().unwrap());
        drop(alice);
        let store = Store::open(dir.path().join("Alice.db"), &[1; 32]).unwrap();
        let again = MeshCore::open(store, Arc::new(crate::transport::Offline), Config::default()).unwrap();
        assert_eq!(fallback_of(&again.my_contact_card_qr().unwrap()), k2);
    }

    /// Everything queued at `from`, in send order, removed from its outbox.
    fn take_all(from: &MeshCore) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let heads = from.inner.lock().store.db().outbox_heads().unwrap();
            let Some(h) = heads.into_iter().next() else { return out };
            from.inner.lock().store.db().outbox_remove(h.seq).unwrap();
            out.push(h.envelope);
        }
    }

    /// R8: a message that overtakes the sender's intro is held on disk, so
    /// it survives a restart, and the intro (a new contact) retries it.
    #[tokio::test]
    async fn a_message_ahead_of_its_intro_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let alice = offline_core(dir.path(), "Alice", 1);
        let bob = offline_core(dir.path(), "Bob", 2);
        let alice_at_bob = bob.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        bob.send_text(alice_at_bob, "overtook my intro", None).unwrap();
        let envs = take_all(&bob);
        assert_eq!(envs.len(), 2, "intro, then the text");

        assert_eq!(alice.receive(&envs[1]).unwrap(), Inbound::Held);
        drop(alice);
        let store = Store::open(dir.path().join("Alice.db"), &[1; 32]).unwrap();
        let alice = MeshCore::open(store, Arc::new(crate::transport::Offline), Config::default()).unwrap();
        assert!(alice.inner.lock().store.db().anything_held().unwrap(), "still held after the restart");

        assert_eq!(alice.receive(&envs[0]).unwrap(), Inbound::Accepted);
        let bob_at_alice = alice.contacts().unwrap()[0].id;
        let bodies: Vec<_> = alice.messages(bob_at_alice).unwrap().into_iter().map(|m| m.body).collect();
        assert_eq!(bodies, [crate::MessageBody::Text("overtook my intro".into())]);
        assert!(!alice.inner.lock().store.db().anything_held().unwrap(), "released once placed");
        // Delivered again later: a duplicate, not a second copy.
        assert_eq!(alice.receive(&envs[1]).unwrap(), Inbound::Duplicate);
    }

    /// R14: scanning the QR of someone whose request is waiting accepts it
    /// and sends the delivery receipts held back, like `accept_contact`.
    #[tokio::test]
    async fn scanning_a_requester_sends_the_held_receipts() {
        let dir = tempfile::tempdir().unwrap();
        let alice = offline_core(dir.path(), "Alice", 1);
        let bob = offline_core(dir.path(), "Bob", 2);
        let alice_at_bob = bob.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        let id = bob.send_text(alice_at_bob, "hi, it's Bob", None).unwrap();
        assert!(drain(&bob, &alice).iter().all(Result::is_ok));
        let bob_at_alice = alice.contacts().unwrap()[0].id;
        assert_eq!(alice.contact(bob_at_alice).unwrap().state, ContactState::Request);
        // Bob is marked sent by his transport; no delivered tick yet.
        bob.inner.lock().store.write(|db| db.advance_status(&id, alice_at_bob, DeliveryStatus::Sent).map(|_| ())).unwrap();

        // Alice meets Bob and scans his QR instead of tapping accept.
        assert_eq!(alice.add_contact(&bob.my_contact_card_qr().unwrap()).unwrap(), bob_at_alice);
        alice.inner.flush_receipts();
        assert!(drain(&alice, &bob).iter().all(Result::is_ok));
        assert_eq!(bob.message(&id).unwrap().unwrap().status, DeliveryStatus::Delivered);
    }

    /// §4.1 / R6: a DK rotation is stored, survives a restart and reaches
    /// contacts in our card.
    #[tokio::test]
    async fn device_key_rotation_reaches_contacts() {
        let dir = tempfile::tempdir().unwrap();
        let alice = offline_core(dir.path(), "Alice", 1);
        let carol = offline_core(dir.path(), "Carol", 3);
        let carol_at_alice = alice.add_contact(&carol.my_contact_card_qr().unwrap()).unwrap();
        let alice_at_carol = carol.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        alice.send_text(carol_at_alice, "hi", None).unwrap();
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));
        let old = card_of(&carol.contact(alice_at_carol).unwrap()).unwrap().device_key;

        let new = alice.rotate_device_key().unwrap();
        assert_ne!(old, new.to_vec());
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));
        assert_eq!(card_of(&carol.contact(alice_at_carol).unwrap()).unwrap().device_key, new.to_vec());
        assert_eq!(decode_qr(&alice.my_contact_card_qr().unwrap()).unwrap().1.device_key, new.to_vec());
        // Locators are signed for the new DK too.
        let (loc, _) = alice.signed_locator(vec![]).unwrap();
        assert_eq!(loc.device_key, new.to_vec());

        drop(alice);
        let store = Store::open(dir.path().join("Alice.db"), &[1; 32]).unwrap();
        let again = MeshCore::open(store, Arc::new(crate::transport::Offline), Config::default()).unwrap();
        assert_eq!(decode_qr(&again.my_contact_card_qr().unwrap()).unwrap().1.device_key, new.to_vec());
    }

    /// R6: a rename reaches contacts in our card, survives a restart, and
    /// is refused when empty or too long.
    #[tokio::test]
    async fn renaming_reaches_contacts() {
        let dir = tempfile::tempdir().unwrap();
        let alice = offline_core(dir.path(), "Alice", 1);
        let carol = offline_core(dir.path(), "Carol", 3);
        let carol_at_alice = alice.add_contact(&carol.my_contact_card_qr().unwrap()).unwrap();
        let alice_at_carol = carol.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        alice.send_text(carol_at_alice, "hi", None).unwrap();
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));

        assert!(matches!(alice.set_display_name("  "), Err(CoreError::Rejected(_))));
        assert!(matches!(alice.set_display_name(&"x".repeat(MAX_DISPLAY_NAME + 1)), Err(CoreError::NameTooLong)));
        alice.set_display_name(" Alice B. ").unwrap();
        assert_eq!(alice.display_name().as_deref(), Some("Alice B."));
        let mut carol_events = carol.subscribe();
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));
        assert_eq!(carol.contact(alice_at_carol).unwrap().display_name, "Alice B.");
        // Carol's app hears of it: the UI reloads, node allowlists update.
        let mut changed = false;
        while let Ok(e) = carol_events.try_recv() {
            changed |= matches!(e, Event::ContactChanged { contact } if contact == alice_at_carol);
        }
        assert!(changed, "a ContactChanged event");
        assert_eq!(decode_qr(&alice.my_contact_card_qr().unwrap()).unwrap().1.display_name, "Alice B.");
        // Renaming to the same name sends nothing.
        alice.set_display_name("Alice B.").unwrap();
        assert!(take_all(&alice).is_empty());

        drop(alice);
        let store = Store::open(dir.path().join("Alice.db"), &[1; 32]).unwrap();
        let again = MeshCore::open(store, Arc::new(crate::transport::Offline), Config::default()).unwrap();
        assert_eq!(again.display_name().as_deref(), Some("Alice B."));
    }

    /// What we call a contact stays on this phone, whatever they call
    /// themselves meanwhile.
    #[tokio::test]
    async fn nicknames_stay_here() {
        let dir = tempfile::tempdir().unwrap();
        let alice = offline_core(dir.path(), "Alice", 1);
        let carol = offline_core(dir.path(), "Carol", 3);
        let carol_at_alice = alice.add_contact(&carol.my_contact_card_qr().unwrap()).unwrap();
        let alice_at_carol = carol.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        alice.send_text(carol_at_alice, "hi", None).unwrap();
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));
        let named = || {
            let c = carol.contact(alice_at_carol).unwrap();
            (c.name().to_owned(), c.display_name)
        };

        take_all(&carol); // what answers Alice's message
        let mut events = carol.subscribe();
        carol.set_nickname(alice_at_carol, " Sis ").unwrap();
        assert_eq!(named(), ("Sis".into(), "Alice".into()));
        assert!(matches!(events.try_recv(), Ok(Event::ContactChanged { contact }) if contact == alice_at_carol));
        assert!(take_all(&carol).is_empty(), "nobody is told");

        alice.set_display_name("Alice B.").unwrap();
        assert!(drain(&alice, &carol).iter().all(Result::is_ok));
        assert_eq!(named(), ("Sis".into(), "Alice B.".into()));

        assert!(matches!(carol.set_nickname(alice_at_carol, &"x".repeat(MAX_DISPLAY_NAME + 1)), Err(CoreError::NameTooLong)));
        assert!(matches!(carol.set_nickname(99, "Nobody"), Err(CoreError::NoSuchContact)));
        for same in ["  ", "Alice B."] {
            carol.set_nickname(alice_at_carol, "Sis").unwrap();
            carol.set_nickname(alice_at_carol, same).unwrap();
            assert_eq!(carol.contact(alice_at_carol).unwrap().nickname, None, "{same:?}");
        }

        // Whoever is removed and added again is a new contact.
        carol.set_nickname(alice_at_carol, "Sis").unwrap();
        carol.remove_contact(alice_at_carol).unwrap();
        let again = carol.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        assert_eq!(carol.contact(again).unwrap().name(), "Alice B.");
    }

    /// R1: a payload we can't use (here a receipt kind from a newer client)
    /// is dropped on its own. The envelope isn't an error, so the session it
    /// carried is kept and the conversation carries on.
    #[tokio::test]
    async fn an_unusable_payload_is_dropped_without_losing_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let (alice, bob) = (offline_core(dir.path(), "Alice", 1), offline_core(dir.path(), "Bob", 2));
        let bob_at_alice = alice.add_contact(&bob.my_contact_card_qr().unwrap()).unwrap();
        {
            let mut st = alice.inner.lock();
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().unwrap();
            store
                .write(|db| {
                    let c = db.contact(bob_at_alice)?.unwrap();
                    let future = Receipt { kind: 99, message_ids: vec![vec![0; 16]], ..Default::default() };
                    enqueue(db, me, &c, payload(Body::Receipt(future), None), None)
                })
                .unwrap();
        }
        alice.send_text(bob_at_alice, "still here", None).unwrap();
        let outcomes = drain(&alice, &bob);
        assert_eq!(outcomes.len(), 3, "intro, future receipt, text");
        assert!(outcomes.iter().all(Result::is_ok), "{outcomes:?}");
        assert!(matches!(outcomes[1], Ok(Inbound::Dropped)));
        let alice_at_bob = bob.contacts().unwrap()[0].id;
        assert_eq!(bob.inner.lock().store.db().sessions(alice_at_bob).unwrap().len(), 1);
        let texts: Vec<_> = bob.messages(alice_at_bob).unwrap().into_iter().map(|m| m.body).collect();
        assert!(texts.contains(&crate::MessageBody::Text("still here".into())), "{texts:?}");
    }

    fn node(id: i64, kind: NodeKind, availability: u32, ok: u32, fail: u32) -> NodeRow {
        NodeRow {
            id,
            addr: format!("/ip4/10.0.0.{id}/tcp/1"),
            more_addrs: Vec::new(),
            enabled: true,
            added_at: 0,
            kind,
            availability,
            ok_count: ok,
            fail_count: fail,
            last_ok: 0,
        }
    }

    /// §7.6.6: an always-on mailbox first when there is one, then our own
    /// helper, then by uptime.
    #[test]
    fn mailboxes_prefer_always_on_then_uptime() {
        let picked = pick_mailboxes(vec![
            node(1, NodeKind::Contact, 2, 9, 0),
            node(2, NodeKind::Contact, 2, 2, 8),
            node(3, NodeKind::Contact, 2, 5, 5),
            node(4, NodeKind::Paired, 1, 0, 3),
            NodeRow { enabled: false, ..node(5, NodeKind::Added, 0, 9, 0) },
        ]);
        assert_eq!(picked.iter().map(|n| n.id).collect::<Vec<_>>(), [4, 1, 3]);
        let picked = pick_mailboxes(vec![node(1, NodeKind::Contact, 2, 9, 0), node(2, NodeKind::Own, 2, 0, 3)]);
        assert_eq!(picked.iter().map(|n| n.id).collect::<Vec<_>>(), [2, 1]);
    }
}
