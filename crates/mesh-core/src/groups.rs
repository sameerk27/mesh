//! Group chats (PROTOCOL.md §5.5): the membership state machine, Megolm
//! sending and receiving, and the group calls on [`MeshCore`].
//!
//! A group's current state is a [`GroupSnapshot`] kept in `group_states`
//! (the last 16 epochs, for fork rollback and `GroupSync`) and mirrored into
//! `group_members` with the contact or group-peer row of every member. A
//! change is a signed `GroupCommit` from epoch e to e+1. [`apply_changes`]
//! holds the rules of §5.5.3, and every client runs it over the same commits,
//! so all of them reach the same state hash. When two commits compete for
//! one epoch, the smaller commit hash wins everywhere; the loser's author
//! re-issues what is still valid (§5.5.3).
//!
//! Messages are Megolm-encrypted once and sealed for each member (§5.5.6);
//! keys travel pairwise over Olm ahead of the first message under them, in
//! the same per-contact outbox queue (§5.5.5). What is for a member we can't
//! reach goes through another one ([`pass_on`]).
//!
//! Everything here runs inside one store transaction under the core mutex
//! (a [`Cx`]); nothing awaits.

use std::collections::HashMap;

use mesh_crypto::{
    MAX_GROUP_NAME, MAX_PAYLOAD, MegolmInbound, MegolmOutbound, MessageType, commit_hash, group_id_of, new_group_id,
    open_envelope, pad_payload, seal_envelope, sign_commit, state_hash, unpad_payload, verify_commit,
    verify_group_card,
};
use mesh_proto::{
    ContactCard, Envelope, GroupAdder, GroupChange, GroupCiphertext, GroupCommit, GroupForward, GroupInvite, GroupJoin,
    GroupKey, GroupKeyRequest, GroupMember, GroupRole, GroupRoleChange, GroupSnapshot, GroupSync, MAX_GROUP_MEMBERS,
    Message, Payload, SignedGroupCard, Text, card_features, group_change::Change, payload::Body,
};
use mesh_store::{
    ContactId, ContactRow, ContactState, Db, DeliveryStatus, GroupId, GroupMemberRow, GroupRef, GroupRow,
    GroupState, MegolmOutboundRow, MessageId, MessageKind, MessageRow, NewContact, NewGroup,
    PendingGroupMessage, ReceiptKind, TransferState,
};
use zeroize::Zeroizing;

use crate::changes;
use crate::core::{Me, State, card_of, check_direct, enqueue_via, id16, now_ms, payload, random};
use crate::event::{Event, MessageView};
use crate::mentions::{self, NewMention};
use crate::pass_on;
use crate::{CoreError, Inbound, MeshCore, Result};

const DAY_MS: u64 = 86_400_000;
const HOUR_MS: u64 = 3_600_000;
/// Retired inbound sessions are kept this long for late messages (§5.5.5).
pub(crate) const INBOUND_KEEP_MS: u64 = 30 * DAY_MS;
/// Messages wait this long for their key (§5.5.5).
pub(crate) const PENDING_KEEP_MS: u64 = 7 * DAY_MS;
/// States kept for rollback (§5.5.3).
const KEEP_STATES: u64 = 16;
/// Commits kept, applied or waiting (§5.5.9).
const KEEP_COMMITS: u64 = 64;
/// Commits from further ahead that may wait for a gap to fill (§5.5.3).
const MAX_WAITING: u32 = 64;
/// Messages per group waiting for their key (§5.5.5).
const MAX_PENDING: u32 = 1000;
/// Rotate our session after this many messages or this long (§5.5.5).
const ROTATE_MESSAGES: u32 = 100;
const ROTATE_MS: u64 = 7 * DAY_MS;
/// Don't ask one member for the same commits again within this time.
const SYNC_AGAIN_MS: u64 = 30_000;
/// A same-epoch hash mismatch that outlives a sync this long is shown (§5.5.3).
const SPLIT_GRACE_MS: u64 = 60_000;
/// A `GroupSync` answer carries at most this many commits. If there are more,
/// an admin adds a snapshot.
const MAX_SYNC_COMMITS: usize = 32;
/// And at most this many bytes, which leaves some room in the payload.
const MAX_SYNC_BYTES: usize = MAX_PAYLOAD - 1024;
/// Envelopes and payloads held for a roster (or contact) we don't have
/// yet: kept on disk, at most this many per sender and overall, for as
/// long as group messages wait for their key (§5.5.5).
pub(crate) const HELD_PER_SENDER: usize = 32;
pub(crate) const MAX_HELD: usize = 1024;
pub(crate) const HELD_MS: u64 = PENDING_KEEP_MS;

const ADMIN: i32 = GroupRole::Admin as i32;
const MEMBER: i32 = GroupRole::Member as i32;

/// A group as the UI sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupView {
    pub id: GroupRef,
    pub group_id: GroupId,
    pub name: String,
    pub epoch: u64,
    pub state_hash: [u8; 32],
    pub state: GroupState,
    /// Our role; `None` while we aren't a member (invited, joining, left, removed).
    pub role: Option<GroupRole>,
    pub member_count: u32,
    pub muted: bool,
    /// Messages that mean us (§5.5.13) are told though the group is muted.
    pub tell_mentions: bool,
    /// A member's view disagreed with ours after a sync (§5.5.3).
    pub out_of_sync: bool,
    /// The contact who invited us.
    pub invited_by: Option<ContactId>,
    /// Incoming messages not yet read.
    pub unread: u32,
    /// The latest message or system line, for the chats list.
    pub last_message: Option<MessageView>,
    /// Every other member's app knows edits, reactions and the rest of §5.6.
    pub supports_changes: bool,
}

/// One member of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMemberView {
    pub identity_key: [u8; 32],
    /// Their contact or group-peer row; `None` for us, and for members of a
    /// group we are only invited to who aren't our contacts.
    pub contact: Option<ContactId>,
    /// What we call them, or else the name they chose.
    pub display_name: String,
    /// The name they chose, if we call them something else. What we write
    /// about them to others has to say this one.
    pub own_name: Option<String>,
    pub role: GroupRole,
    /// An accepted contact (the "not a contact" marker is `!is_contact && !is_me`).
    pub is_contact: bool,
    pub is_me: bool,
    pub reach: Reach,
}

/// How our messages get to a member of a group we are in (§5.5.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// To their phone or their mailbox. Also for ourselves, and in a group we
    /// aren't in.
    Direct,
    /// This member, by name, passes them on.
    Through(String),
    /// Not at all, until one of us adds the other as a contact.
    Nobody,
}

/// Group bookkeeping that lives only in memory, under the core mutex.
#[derive(Default)]
pub(crate) struct GroupMemory {
    /// Last `GroupKeyRequest` per `(group, sender, session)` (§5.5.5).
    key_requests: HashMap<(GroupRef, [u8; 32], String), u64>,
    /// Last `GroupSync` request per `(group, member)`: `(have_epoch, at)`.
    syncs: HashMap<(GroupRef, [u8; 32]), (u64, u64)>,
    /// A member whose `GroupRef` disagrees with ours: `(epoch, since)`.
    views: HashMap<(GroupRef, [u8; 32]), (u64, u64)>,
    /// When we last said that this contact invites us to a group we are in.
    again: HashMap<(GroupRef, [u8; 32]), u64>,
    /// Our changes that lost a fork, to commit again (§5.5.3).
    reissue: Vec<(GroupRef, Vec<GroupChange>)>,
    /// A roster changed since the held items were last tried.
    pub(crate) roster_changed: bool,
}

// ───────────── the rules (pure) ─────────────

fn bad<T>(what: &'static str) -> Result<T> {
    Err(CoreError::Rejected(what))
}

fn key32(b: &[u8], what: &'static str) -> Result<[u8; 32]> {
    b.try_into().map_err(|_| CoreError::Rejected(what))
}

fn find<'s>(s: &'s GroupSnapshot, ik: &[u8]) -> Option<&'s GroupMember> {
    s.members.iter().find(|m| m.identity_key == ik)
}

/// Whether `m`, from another state of the group, is in `s` too, and was not
/// out in between.
fn still_in(s: &GroupSnapshot, m: &GroupMember) -> bool {
    find(s, &m.identity_key).is_some_and(|now| now.joined_epoch == m.joined_epoch)
}

fn is_admin(s: &GroupSnapshot, ik: &[u8]) -> bool {
    find(s, ik).is_some_and(|m| m.role == ADMIN)
}

fn member_card(m: &GroupMember) -> Result<ContactCard> {
    let signed = m.card.as_ref().ok_or(CoreError::Rejected("member card"))?;
    Ok(ContactCard::decode(signed.card.as_slice())?)
}

fn name_of(m: &GroupMember) -> String {
    member_card(m).map(|c| c.display_name).unwrap_or_default()
}

/// Structural rules every state must meet: sorted unique members within
/// the cap (D9), valid roles, every card signed for this group by the
/// member's own IK, and at least one admin while anyone is left (§5.5.3 rule 4).
pub(crate) fn check_state(s: &GroupSnapshot) -> Result<()> {
    if s.group_id.len() != mesh_crypto::GROUP_ID_LEN {
        return bad("group_id");
    }
    if s.name.len() > MAX_GROUP_NAME {
        return bad("group name too long");
    }
    if s.members.len() > MAX_GROUP_MEMBERS {
        return bad("group too large");
    }
    if s.parent_hash.len() != 32 {
        return bad("parent_hash");
    }
    if s.members.windows(2).any(|w| w[0].identity_key >= w[1].identity_key) {
        return bad("members not sorted or repeated");
    }
    for m in &s.members {
        if m.identity_key.len() != 32 || (m.role != ADMIN && m.role != MEMBER) {
            return bad("group member");
        }
        let signed = m.card.as_ref().ok_or(CoreError::Rejected("member card"))?;
        let card = verify_group_card(signed, &s.group_id)?;
        if card.identity_key != m.identity_key {
            return bad("member card is someone else's");
        }
    }
    if !s.members.is_empty() && !s.members.iter().any(|m| m.role == ADMIN) {
        return bad("no admin left");
    }
    Ok(())
}

/// A snapshot from someone else (invite, sync): structure and hash.
pub(crate) fn verify_snapshot(s: &GroupSnapshot) -> Result<()> {
    check_state(s)?;
    if s.state_hash.as_slice() != state_hash(s).as_slice() {
        return bad("snapshot state hash");
    }
    Ok(())
}

/// The state after `author` makes `changes` on `prev`, or why not (§5.5.3
/// rules 2–4): the author must be a member; an admin may change anything, a
/// member only its own entry (leave, or replace its card).
pub(crate) fn apply_changes(
    prev: &GroupSnapshot,
    author: &[u8],
    epoch: u64,
    changes: &[GroupChange],
) -> Result<GroupSnapshot> {
    let Some(by) = find(prev, author) else { return bad("commit author is not a member") };
    let admin = by.role == ADMIN;
    if changes.is_empty() {
        return bad("empty commit");
    }
    let mut next = prev.clone();
    next.epoch = epoch;
    next.parent_hash = prev.state_hash.clone();
    next.state_hash = Vec::new();
    for ch in changes {
        match ch.change.as_ref().ok_or(CoreError::Rejected("empty change"))? {
            Change::Add(m) => {
                if !admin {
                    return bad("only admins add members");
                }
                if find(&next, &m.identity_key).is_some() {
                    return bad("already a member");
                }
                next.members.push(GroupMember {
                    identity_key: m.identity_key.clone(),
                    role: m.role,
                    card: m.card.clone(),
                    joined_epoch: epoch,
                });
            }
            Change::Remove(ik) => {
                if !admin && ik.as_slice() != author {
                    return bad("members may only remove themselves");
                }
                let i = next
                    .members
                    .iter()
                    .position(|m| &m.identity_key == ik)
                    .ok_or(CoreError::Rejected("removing a non-member"))?;
                next.members.remove(i);
            }
            Change::SetRole(r) => {
                if !admin {
                    return bad("only admins change roles");
                }
                let m = next
                    .members
                    .iter_mut()
                    .find(|m| m.identity_key == r.identity_key)
                    .ok_or(CoreError::Rejected("role for a non-member"))?;
                m.role = r.role;
            }
            Change::Name(n) => {
                if !admin {
                    return bad("only admins rename");
                }
                if n.len() > MAX_GROUP_NAME {
                    return bad("group name too long");
                }
                next.name = n.clone();
            }
            Change::Avatar(a) => {
                if !admin {
                    return bad("only admins change the picture");
                }
                next.avatar = Some(a.clone());
            }
            Change::UpdateCard(card) => {
                let c = ContactCard::decode(card.card.as_slice())?;
                if c.identity_key != author {
                    return bad("a member may only replace its own card");
                }
                let m = next
                    .members
                    .iter_mut()
                    .find(|m| m.identity_key == author)
                    .ok_or(CoreError::Rejected("card for a non-member"))?;
                m.card = Some(card.clone());
            }
        }
    }
    next.members.sort_by(|a, b| a.identity_key.cmp(&b.identity_key));
    check_state(&next)?;
    next.state_hash = state_hash(&next).to_vec();
    Ok(next)
}

/// Apply a received commit to `prev`, checking all five rules of §5.5.3.
pub(crate) fn apply_commit(prev: &GroupSnapshot, c: &GroupCommit) -> Result<GroupSnapshot> {
    if c.group_id != prev.group_id {
        return bad("commit for another group");
    }
    if c.epoch != prev.epoch + 1 || c.parent_hash != prev.state_hash {
        return bad("commit does not follow this state");
    }
    let next = apply_changes(prev, &c.author, c.epoch, &c.changes)?;
    if next.state_hash != c.state_hash {
        return bad("commit state hash");
    }
    Ok(next)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Settings key recording that we invited `ik` (only invitees may join).
pub(crate) fn invite_key(g: GroupRef, ik: &[u8]) -> String {
    format!("group_invite:{g}:{}", hex(ik))
}

/// Take back our open invites to `c`, whom we remove as a contact: those that
/// still wait to go out, and the note that makes us add them when they accept.
pub(crate) fn withdraw_invites(db: &Db<'_>, c: &ContactRow) -> Result<()> {
    for g in db.groups()? {
        let key = invite_key(g.id, &c.identity_key);
        if db.setting(&key)?.is_none() {
            continue;
        }
        db.set_setting(&key, None)?;
        if db.group_member(g.id, &c.identity_key)?.is_none() {
            db.outbox_clear_group_member(g.id, c.id)?;
        }
    }
    Ok(())
}

fn change(c: Change) -> GroupChange {
    GroupChange { change: Some(c) }
}

/// Members may be invited only if they're accepted contacts whose app
/// understands groups (§5.5.2, D11).
fn require_groups(c: &ContactRow) -> Result<()> {
    check_direct(c)?;
    if card_of(c)?.features & card_features::GROUPS == 0 {
        return Err(CoreError::NoGroupSupport);
    }
    Ok(())
}

/// Apps from before groups worked without a node refuse a card that names no
/// mailbox, and with it every later change to the group (§5.5.2). So nobody
/// brings such a card into a group with one of them, or the other way round.
fn check_versions(cards: impl IntoIterator<Item = ContactCard>) -> Result<()> {
    let (mut without, mut old) = (false, false);
    for card in cards {
        without |= card.mailboxes.is_empty();
        old |= !pass_on::knows_how(&card);
    }
    if without && old { Err(CoreError::GroupNeedsUpdate) } else { Ok(()) }
}

/// Whether they are in the group, or were in one of the states we keep: who
/// was just removed is still to hear about it.
pub(crate) fn was_member(db: &Db<'_>, g: &GroupRow, ik: &[u8; 32]) -> Result<bool> {
    Ok(last_card(db, g, ik)?.is_some())
}

/// Their group card, as signed, from the newest state we keep that has them.
pub(crate) fn last_card(db: &Db<'_>, g: &GroupRow, ik: &[u8; 32]) -> Result<Option<Vec<u8>>> {
    if let Some(m) = db.group_member(g.id, ik)? {
        return Ok(Some(m.card));
    }
    for epoch in (g.epoch.saturating_sub(KEEP_STATES)..=g.epoch).rev() {
        if let Some((_, snap)) = db.group_state_at(g.id, epoch)?
            && let Some(card) = find(&GroupSnapshot::decode(snap.as_slice())?, ik).and_then(|m| m.card.as_ref())
        {
            return Ok(Some(card.encode_to_vec()));
        }
    }
    Ok(None)
}

fn member_cards(s: &GroupSnapshot) -> Result<Vec<ContactCard>> {
    s.members.iter().map(member_card).collect()
}

// ───────────── one transaction ─────────────

/// Group work inside one store transaction.
pub(crate) struct Cx<'a, 'c> {
    db: &'a Db<'c>,
    me: &'a mut Me,
    mem: &'a mut GroupMemory,
    events: &'a mut Vec<Event>,
    now: u64,
    /// While retrying held payloads: when they were first held.
    held_since: Option<u64>,
}

impl<'a, 'c> Cx<'a, 'c> {
    pub(crate) fn new(db: &'a Db<'c>, me: &'a mut Me, mem: &'a mut GroupMemory, events: &'a mut Vec<Event>) -> Self {
        Self { db, me, mem, events, now: now_ms(), held_since: None }
    }

    fn my_ik(&self) -> [u8; 32] {
        self.me.ik.public()
    }

    fn changed(&mut self, g: GroupRef) {
        let e = Event::GroupChanged { group: g };
        if !self.events.contains(&e) {
            self.events.push(e);
        }
    }

    fn group(&self, g: GroupRef) -> Result<GroupRow> {
        self.db.group(g)?.ok_or(CoreError::NoSuchGroup)
    }

    fn group_for(&self, group_id: &[u8]) -> Result<Option<GroupRow>> {
        let Ok(id) = group_id_of(group_id) else { return Ok(None) };
        Ok(self.db.group_by_id(&id)?)
    }

    /// A group and its current state.
    fn current(&self, g: GroupRef) -> Result<(GroupRow, GroupSnapshot)> {
        let row = self.group(g)?;
        let (_, snap) = self.db.group_state_at(g, row.epoch)?.ok_or(CoreError::Rejected("group state missing"))?;
        Ok((row, GroupSnapshot::decode(snap.as_slice())?))
    }

    /// Queue a pairwise payload, routed by `g`'s group card when set.
    fn send(&mut self, to: &ContactRow, g: Option<GroupRef>, body: Body) -> Result<()> {
        enqueue_via(self.db, self.me, to, g, payload(body, None), None)
    }

    /// Make `s` the current state: store it, move the head, and mirror the
    /// roster, making group peers of members we don't know (§5.5.2) unless
    /// this is only an invite.
    fn install(&mut self, g: GroupRef, s: &GroupSnapshot, create_peers: bool) -> Result<()> {
        let hash = key32(&s.state_hash, "state_hash")?;
        self.db.put_group_state(g, s.epoch, &hash, &s.encode_to_vec())?;
        self.db.set_group_head(g, s.epoch, &hash, &s.name)?;
        self.db.trim_group_states(g, s.epoch.saturating_sub(KEEP_STATES - 1), s.epoch)?;
        let me = self.my_ik();
        let mut rows = Vec::with_capacity(s.members.len());
        for m in &s.members {
            let ik = key32(&m.identity_key, "identity_key")?;
            let signed = m.card.as_ref().ok_or(CoreError::Rejected("member card"))?;
            let contact_id = if ik == me { None } else { self.peer(ik, signed, create_peers)? };
            rows.push(GroupMemberRow {
                identity_key: ik,
                contact_id,
                role: m.role,
                card: signed.encode_to_vec(),
                joined_epoch: m.joined_epoch,
            });
        }
        self.db.set_group_members(g, &rows)?;
        self.mem.roster_changed = true;
        Ok(())
    }

    /// The contact row of a member, made a group peer if we don't know them.
    fn peer(&mut self, ik: [u8; 32], signed: &SignedGroupCard, create: bool) -> Result<Option<ContactId>> {
        if let Some(c) = self.db.contact_by_identity(&ik)? {
            return Ok(Some(c.id));
        }
        if !create {
            return Ok(None);
        }
        let card = ContactCard::decode(signed.card.as_slice())?;
        Ok(Some(self.db.insert_contact(&NewContact {
            identity_key: ik,
            display_name: card.display_name.clone(),
            card: signed.encode_to_vec(),
            card_issued_at: card.issued_at,
            state: ContactState::GroupPeer,
            added_at: self.now / 1000,
        })?))
    }

    /// A system line in the conversation (§5.5.4 step 8).
    fn line(&mut self, g: GroupRef, text: String) -> Result<()> {
        self.db.insert_message(&MessageRow {
            id: random(),
            contact_id: None,
            outgoing: false,
            kind: MessageKind::System,
            body: text.into_bytes(),
            reply_to: None,
            sent_at_ms: self.now,
            received_at_ms: Some(self.now),
            status: DeliveryStatus::Read,
            group: Some(g),
            edited_at_ms: None,
            expires_at_ms: None,
            mentions: Vec::new(),
        })?;
        Ok(())
    }

    /// Send a payload that isn't a message of its own to everyone in the
    /// group (§5.6). With nobody else in it there is nobody to tell.
    pub(crate) fn send_change(&mut self, g: GroupRef, p: Payload) -> Result<()> {
        let (row, cur) = self.current(g)?;
        if row.state != GroupState::Joined {
            return Err(CoreError::NotInGroup);
        }
        let targets = self.targets(&cur, None)?;
        if !targets.is_empty() {
            let gct = self.megolm_encrypt(&row, &targets, p)?;
            self.seal_to(g, None, &targets, &gct)?;
        }
        Ok(())
    }

    /// Set how long the group's messages last (§5.6); admins only.
    pub(crate) fn set_timer(&mut self, g: GroupRef, seconds: u32) -> Result<()> {
        let (_, cur) = self.current(g)?;
        if !is_admin(&cur, &self.my_ik()) {
            return Err(CoreError::NotGroupAdmin);
        }
        if let Some(p) = changes::our_timer(self.db, -g, seconds)? {
            self.send_change(g, p)?;
            self.line(g, changes::timer_line("You", seconds))?;
            self.changed(g);
        }
        Ok(())
    }

    fn who(&self, prev: &GroupSnapshot, next: &GroupSnapshot, ik: &[u8], subject: bool) -> String {
        if ik == self.my_ik() {
            return if subject { "You" } else { "you" }.into();
        }
        // The lines stay on this phone, so they can say what we call them.
        let row = key32(ik, "identity_key").ok().and_then(|ik| self.db.contact_by_identity(&ik).ok().flatten());
        row.and_then(|c| c.nickname)
            .or_else(|| find(next, ik).or_else(|| find(prev, ik)).map(name_of))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Someone".into())
    }

    fn lines(&mut self, g: GroupRef, prev: &GroupSnapshot, next: &GroupSnapshot, c: &GroupCommit) -> Result<()> {
        let author = self.who(prev, next, &c.author, true);
        for ch in &c.changes {
            let text = match ch.change.as_ref() {
                Some(Change::Add(m)) => format!("{author} added {}", self.who(prev, next, &m.identity_key, false)),
                Some(Change::Remove(ik)) if *ik == c.author => format!("{author} left"),
                Some(Change::Remove(ik)) => format!("{author} removed {}", self.who(prev, next, ik, false)),
                Some(Change::SetRole(r)) => format!(
                    "{author} made {} {}",
                    self.who(prev, next, &r.identity_key, false),
                    if r.role == ADMIN { "an admin" } else { "a member" }
                ),
                Some(Change::Name(n)) => format!("{author} renamed the group to \u{201c}{n}\u{201d}"),
                Some(Change::Avatar(_)) => format!("{author} changed the group picture"),
                Some(Change::UpdateCard(_)) | None => continue,
            };
            self.line(g, text)?;
        }
        Ok(())
    }

    /// The same for a snapshot: what changed, as we don't know who did it.
    fn lines_between(&mut self, g: GroupRef, prev: &GroupSnapshot, next: &GroupSnapshot) -> Result<()> {
        let me = self.my_ik();
        let (is, was) = (|ik: &[u8]| if ik == me { "are" } else { "is" }, |ik: &[u8]| if ik == me { "were" } else { "was" });
        let mut lines = Vec::new();
        for m in prev.members.iter().filter(|m| find(next, &m.identity_key).is_none()) {
            let ik = &m.identity_key;
            lines.push(format!("{} {} no longer in the group", self.who(prev, next, ik, true), is(ik)));
        }
        for m in &next.members {
            let ik = &m.identity_key;
            let who = self.who(prev, next, ik, true);
            match find(prev, ik) {
                None => lines.push(format!("{who} {} added", was(ik))),
                Some(before) if before.role != m.role => {
                    lines.push(format!("{who} {} now {}", is(ik), if m.role == ADMIN { "an admin" } else { "a member" }));
                }
                Some(_) => {}
            }
        }
        if prev.name != next.name {
            lines.push(format!("The group is now called \u{201c}{}\u{201d}", next.name));
        }
        if prev.avatar != next.avatar {
            lines.push("The group picture changed".into());
        }
        for text in lines {
            self.line(g, text)?;
        }
        Ok(())
    }

    // ───────────── commits ─────────────

    /// Commit `changes` as the next epoch, apply it here and fan it out to
    /// every member of the old and the new state (§5.5.3).
    /// Re-issue our own card in every group we are in, keeping our group
    /// inboxes (an `update_card` commit any member may make, §5.5.3): used
    /// when our fallback key rotates. One group failing doesn't stop the rest.
    pub(crate) fn refresh_own_group_cards(&mut self) -> Result<()> {
        let db = self.db;
        for g in db.groups()? {
            if g.state != GroupState::Joined {
                continue;
            }
            let before = self.events.len();
            let r = db.savepoint(|db| {
                let card = self.me.current_group_card(db, g.id, &g.group_id)?;
                self.commit(g.id, vec![GroupChange { change: Some(Change::UpdateCard(card)) }])
            });
            if let Err(e) = r {
                self.events.truncate(before);
                tracing::info!(error = %e, group = g.id, "could not refresh our group card");
            }
        }
        Ok(())
    }

    /// After a restore (§9) our groups may be behind: ask every member for
    /// the commits since the backup, instead of finding out from the next
    /// message. Asking also opens a new session with each of them.
    pub(crate) fn ask_for_missed(&mut self) -> Result<()> {
        let db = self.db;
        let me = self.my_ik();
        for g in db.groups()? {
            if g.state != GroupState::Joined {
                continue;
            }
            let (_, cur) = self.current(g.id)?;
            for m in cur.members.iter().filter(|m| m.identity_key != me) {
                let Some(to) = db.contact_by_identity(&key32(&m.identity_key, "identity_key")?)? else { continue };
                if to.state == ContactState::Blocked {
                    continue;
                }
                if let Err(e) = db.savepoint(|_| self.request_sync(&g, &to, g.epoch)) {
                    tracing::info!(error = %e, group = g.id, "could not ask a member what we missed");
                }
            }
        }
        Ok(())
    }

    pub(crate) fn commit(&mut self, g: GroupRef, mut changes: Vec<GroupChange>) -> Result<()> {
        let (row, cur) = self.current(g)?;
        if row.state != GroupState::Joined {
            return Err(CoreError::NotInGroup);
        }
        let me = self.my_ik();
        let epoch = cur.epoch + 1;
        for ch in &mut changes {
            if let Some(Change::Add(m)) = &mut ch.change {
                m.joined_epoch = epoch;
            }
        }
        let next = apply_changes(&cur, &me, epoch, &changes)?;
        if changes.iter().any(|ch| matches!(ch.change, Some(Change::Add(_) | Change::UpdateCard(_)))) {
            check_versions(member_cards(&next)?)?;
        }
        let mut c = GroupCommit {
            group_id: cur.group_id.clone(),
            epoch,
            parent_hash: cur.state_hash.clone(),
            changes,
            author: me.to_vec(),
            created_at_ms: self.now,
            state_hash: next.state_hash.clone(),
            signature: Vec::new(),
        };
        sign_commit(&self.me.ik, &mut c);
        let hash = commit_hash(&c);
        self.db.put_group_commit(g, &hash, epoch, &c.encode_to_vec(), self.now)?;
        self.applied(&row, &cur, &c, &hash, &next)?;
        let mut iks: Vec<&Vec<u8>> = cur.members.iter().chain(&next.members).map(|m| &m.identity_key).collect();
        iks.sort();
        iks.dedup();
        for ik in iks {
            if ik.as_slice() == me {
                continue;
            }
            let Some(to) = self.db.contact_by_identity(&key32(ik, "identity_key")?)? else { continue };
            if to.state == ContactState::Blocked {
                continue;
            }
            self.send(&to, Some(g), Body::GroupCommit(c.clone()))?;
        }
        Ok(())
    }

    /// A commit from the network (or a `GroupSync` answer).
    fn on_commit(&mut self, g: GroupRef, c: GroupCommit, from: Option<&ContactRow>) -> Result<()> {
        let hash = verify_commit(&c)?;
        let row = self.group(g)?;
        if c.group_id != row.group_id || c.epoch == 0 {
            return bad("commit for another group");
        }
        let body = c.encode_to_vec();
        if c.epoch > row.epoch + 1 {
            // Rule 1: from further ahead. Keep it and ask for the gap.
            if self.db.waiting_commit_count(g)? < MAX_WAITING {
                self.db.put_group_commit(g, &hash, c.epoch, &body, self.now)?;
            }
            if let Some(from) = from {
                self.request_sync(&row, from, row.epoch)?;
            }
            return Ok(());
        }
        if !self.db.put_group_commit(g, &hash, c.epoch, &body, self.now)? {
            return Ok(()); // seen it
        }
        if c.epoch <= row.epoch {
            self.contest(&row, &c, &hash, from)?;
        } else if c.parent_hash != row.state_hash
            && let Some(from) = from
        {
            // Built on a state we don't have: perhaps a commit that beats
            // ours at our epoch. Ask from one epoch further back.
            self.request_sync(&row, from, row.epoch.saturating_sub(1))?;
        }
        self.advance(g)?;
        self.reissue(g)
    }

    /// A commit for an epoch we already filled: if it beats the one we
    /// applied (smaller hash, §5.5.3), roll back and let it in.
    fn contest(&mut self, g: &GroupRow, c: &GroupCommit, hash: &[u8; 32], from: Option<&ContactRow>) -> Result<()> {
        let Some((ours, _)) = self.db.applied_commit_at(g.id, c.epoch)? else { return Ok(()) };
        if *hash >= ours {
            return Ok(());
        }
        match self.db.group_state_at(g.id, c.epoch - 1)? {
            Some((_, snap)) => {
                let parent = GroupSnapshot::decode(snap.as_slice())?;
                if apply_commit(&parent, c).is_ok() {
                    self.rollback(g, &parent)?;
                }
                Ok(())
            }
            // More than 16 epochs back: ask for the commits, or a snapshot.
            None => match from {
                Some(f) => self.request_sync(g, f, c.epoch - 1),
                None => Ok(()),
            },
        }
    }

    /// Go back to `parent` after losing a fork. Our own changes on the
    /// losing branch are re-issued once the winner is in; a Megolm rotation
    /// is never undone (§5.5.3).
    fn rollback(&mut self, g: &GroupRow, parent: &GroupSnapshot) -> Result<()> {
        let me = self.my_ik();
        let (_, losing) = self.current(g.id)?;
        let mut mine = Vec::new();
        for e in parent.epoch + 1..=g.epoch {
            if let Some((_, body)) = self.db.applied_commit_at(g.id, e)? {
                let c = GroupCommit::decode(body.as_slice())?;
                if c.author == me {
                    mine.extend(c.changes);
                }
            }
        }
        self.db.unapply_commits_above(g.id, parent.epoch)?;
        self.install(g.id, parent, true)?;
        // Whoever only the losing branch added has our key: the next message
        // goes under a new one. What waits for them stays, though. They were
        // in the group when we wrote it, and mostly that change is made again
        // right after this, so that they are back.
        if losing.members.iter().any(|m| !still_in(parent, m)) {
            self.db.mark_megolm_rotate(g.id)?;
        }
        match (find(parent, &me).is_some(), g.state) {
            (true, GroupState::Left | GroupState::Removed | GroupState::Joining) => {
                self.db.set_group_state(g.id, GroupState::Joined)?
            }
            (false, GroupState::Joined) => self.db.set_group_state(g.id, GroupState::Joining)?,
            _ => {}
        }
        if !mine.is_empty() {
            self.mem.reissue.push((g.id, mine));
        }
        self.changed(g.id);
        Ok(())
    }

    /// Apply waiting commits that follow the current state, smallest hash
    /// first at each epoch, until none does.
    fn advance(&mut self, g: GroupRef) -> Result<()> {
        loop {
            let (row, cur) = self.current(g)?;
            let mut step = None;
            for (hash, body) in self.db.waiting_commits_at(g, row.epoch + 1)? {
                let c = GroupCommit::decode(body.as_slice())?;
                match apply_commit(&cur, &c) {
                    Ok(next) => {
                        step = Some((hash, c, next));
                        break;
                    }
                    Err(e) => tracing::debug!(error = %e, epoch = c.epoch, "commit does not apply"),
                }
            }
            let Some((hash, c, next)) = step else { return Ok(()) };
            self.applied(&row, &cur, &c, &hash, &next)?;
        }
    }

    /// Our changes that lost a fork, still valid on the new head, as a new commit.
    fn reissue(&mut self, g: GroupRef) -> Result<()> {
        let mut todo = Vec::new();
        self.mem.reissue.retain(|(x, ch)| {
            if *x == g {
                todo.push(ch.clone());
                false
            } else {
                true
            }
        });
        for changes in todo {
            let (row, cur) = self.current(g)?;
            if row.state != GroupState::Joined {
                continue;
            }
            let me = self.my_ik();
            let mut keep: Vec<GroupChange> = Vec::new();
            for ch in changes {
                let mut t = keep.clone();
                t.push(ch);
                if apply_changes(&cur, &me, cur.epoch + 1, &t).is_ok() {
                    keep = t;
                }
            }
            if !keep.is_empty() {
                self.commit(g, keep)?;
            }
        }
        Ok(())
    }

    /// The side effects of moving from `prev` to `next` by commit `c`.
    fn applied(
        &mut self,
        g: &GroupRow,
        prev: &GroupSnapshot,
        c: &GroupCommit,
        hash: &[u8; 32],
        next: &GroupSnapshot,
    ) -> Result<()> {
        let me = self.my_ik();
        self.db.set_group_commit_applied(g.id, hash, true)?;
        self.install(g.id, next, true)?;
        for ch in &c.changes {
            if let Some(Change::Add(m)) = &ch.change {
                let (ik, by) = (key32(&m.identity_key, "identity_key")?, key32(&c.author, "commit author")?);
                self.db.set_group_adder(g.id, &ik, &by)?;
            }
        }
        self.db.trim_group_commits(g.id, next.epoch.saturating_sub(KEEP_COMMITS - 1), next.epoch)?;
        self.roster_moved(g.id, prev, next)?;
        match (find(prev, &me), find(next, &me)) {
            (None, Some(_)) => self.db.set_group_state(g.id, GroupState::Joined)?,
            (Some(_), None) => {
                let left = c.author == me;
                self.db.set_group_state(g.id, if left { GroupState::Left } else { GroupState::Removed })?;
                self.db.retire_group_inboxes(g.id)?;
                self.db.delete_megolm_outbound(g.id)?;
                if left {
                    // §5.5.4 step 6. A removed member keeps what it had, which
                    // can't read anything sent after the removal anyway.
                    for m in &prev.members {
                        self.db.delete_megolm_inbound_from(g.id, &key32(&m.identity_key, "identity_key")?)?;
                    }
                }
            }
            _ => {}
        }
        self.lines(g.id, prev, next, c)?;
        self.changed(g.id);
        Ok(())
    }

    /// What a new roster means for our keys and queues, whether it came by a
    /// commit or in a snapshot.
    fn roster_moved(&mut self, g: GroupRef, prev: &GroupSnapshot, next: &GroupSnapshot) -> Result<()> {
        let me = self.my_ik();
        for m in &prev.members {
            let now = find(next, &m.identity_key);
            if m.identity_key == me {
                // Our own card changed: rotate (§5.5.5).
                if now.is_some_and(|now| now.card != m.card) {
                    self.db.mark_megolm_rotate(g)?;
                }
                continue;
            }
            if still_in(next, m) {
                continue;
            }
            // §5.5.4 step 7: rotate our session before the next send, stop
            // sending to them, and forget their sessions.
            self.db.mark_megolm_rotate(g)?;
            if now.is_some() {
                continue; // out and in again, all in one snapshot
            }
            let ik = key32(&m.identity_key, "identity_key")?;
            if let Some(gone) = self.db.contact_by_identity(&ik)? {
                // Nor do they pass anything on in this group.
                self.db.outbox_drop_forwards(gone.id, Some(g))?;
                self.db.outbox_clear_group_member(g, gone.id)?;
            }
            self.db.delete_megolm_inbound_from(g, &ik)?;
        }
        Ok(())
    }

    // ───────────── pairwise group payloads ─────────────

    /// A group control payload that came over Olm from `c` (§5.5.6).
    pub(crate) fn on_payload(&mut self, c: &ContactRow, body: Body, auto: bool) -> Result<()> {
        match body {
            Body::GroupInvite(i) => self.on_invite(c, i),
            Body::GroupJoin(j) => self.on_join(c, j),
            Body::GroupCommit(cm) => {
                let Some(g) = self.group_for(&cm.group_id)? else { return Ok(()) };
                // A removed member still follows commits: its removal may
                // lose a fork and be undone (§5.5.3).
                if !matches!(g.state, GroupState::Joined | GroupState::Joining | GroupState::Removed) {
                    return Ok(());
                }
                self.on_commit(g.id, cm, Some(c))
            }
            Body::GroupKey(k) => self.on_key(c, k, auto),
            Body::GroupKeyRequest(r) => self.on_key_request(c, r),
            Body::GroupSync(s) => self.on_sync(c, s),
            Body::GroupForward(f) => self.on_forward(c, f),
            _ => Ok(()),
        }
    }

    /// §5.5.7: `c` can't reach a member and asks us to pass an envelope on.
    fn on_forward(&mut self, c: &ContactRow, f: GroupForward) -> Result<()> {
        let Some(g) = self.group_for(&f.group_id)? else { return Ok(()) };
        // Not only while we're in it: this may be what tells somebody else
        // that we left.
        if !matches!(g.state, GroupState::Joined | GroupState::Left | GroupState::Removed) {
            return Ok(());
        }
        let to = key32(&f.to, "member to pass on to")?;
        if to == c.identity_key || to == self.my_ik() {
            return bad("nobody to pass this on to");
        }
        if !was_member(self.db, &g, &c.identity_key)? || !was_member(self.db, &g, &to)? {
            // The commit that added them may still be on its way.
            return self.hold_payload(c.id, Body::GroupForward(f));
        }
        let Some(member) = self.db.contact_by_identity(&to)? else { return Ok(()) };
        pass_on::pass_on(self.db, &self.my_ik(), g.id, c, &member, f, self.now)
    }

    /// Who added the members in `s`, for somebody who didn't see it happen.
    fn adders(&self, g: GroupRef, s: &GroupSnapshot) -> Result<Vec<GroupAdder>> {
        let mut out = Vec::new();
        for m in &s.members {
            if let Some(by) = self.db.group_adder(g, &key32(&m.identity_key, "identity_key")?)? {
                out.push(GroupAdder { identity_key: m.identity_key.clone(), added_by: by.to_vec() });
            }
        }
        Ok(out)
    }

    /// The other end of [`Self::adders`]. It only says whom to ask when we
    /// can't reach a member. A wrong one can keep what we write from them, as
    /// can whoever passes it on, but nobody else gets to read it.
    fn learn_adders(&mut self, g: GroupRef, s: &GroupSnapshot, adders: Vec<GroupAdder>) -> Result<()> {
        for a in adders {
            if find(s, &a.identity_key).is_some() {
                let (ik, by) = (key32(&a.identity_key, "identity_key")?, key32(&a.added_by, "added_by")?);
                self.db.set_group_adder(g, &ik, &by)?;
            }
        }
        Ok(())
    }

    /// Payloads held because their sender wasn't in the roster: try again.
    pub(crate) fn retry_payloads(&mut self, auto: bool) -> Result<()> {
        let held = self.db.take_held_payloads(self.now.saturating_sub(HELD_MS))?;
        for (from, since, bytes) in held {
            let Some(body) = Payload::decode(bytes.as_slice()).ok().and_then(|p| p.body) else { continue };
            let Some(c) = self.db.contact(from)? else { continue };
            if c.state == ContactState::Blocked {
                continue;
            }
            self.held_since = Some(since);
            if let Err(e) = self.on_payload(&c, body, auto) {
                tracing::info!(error = %e, "ignoring held group payload");
            }
        }
        self.held_since = None;
        Ok(())
    }

    fn hold_payload(&mut self, from: ContactId, body: Body) -> Result<()> {
        let since = self.held_since.unwrap_or(self.now);
        let bytes = Payload { body: Some(body), ..Default::default() }.encode_to_vec();
        Ok(self.db.hold_payload(from, since, &bytes, HELD_PER_SENDER, MAX_HELD)?)
    }

    /// §5.5.4 steps 2–3: an admin among our contacts invites us. Nothing is
    /// joined until the user accepts.
    fn on_invite(&mut self, c: &ContactRow, inv: GroupInvite) -> Result<()> {
        if c.state != ContactState::Accepted {
            return Ok(());
        }
        let s = inv.state.ok_or(CoreError::Rejected("invite without a state"))?;
        verify_snapshot(&s)?;
        if !is_admin(&s, &c.identity_key) {
            return bad("invite from someone who isn't an admin");
        }
        if find(&s, &self.my_ik()).is_some() {
            return Ok(());
        }
        let gid = group_id_of(&s.group_id)?;
        let g = match self.db.group_by_id(&gid)? {
            None => self.db.insert_group(&NewGroup {
                group_id: gid,
                name: s.name.clone(),
                epoch: s.epoch,
                state_hash: key32(&s.state_hash, "state_hash")?,
                state: GroupState::Invited,
                invited_by: Some(c.id),
                created_at: self.now / 1000,
            })?,
            Some(g) if g.state == GroupState::Joined => return self.invited_though_in(&g, c, &s),
            Some(g) if g.state == GroupState::Joining => return self.join_again(&g, c, &s, inv.adders),
            Some(g) => {
                // Invited again after leaving or declining: history stays.
                self.db.set_group_state(g.id, GroupState::Invited)?;
                // The answer goes to who invited us now.
                self.db.set_group_invited_by(g.id, c.id)?;
                // Nobody told us about a new timer while we were out.
                self.db.doubt_timer(Some(-g.id))?;
                g.id
            }
        };
        self.install(g, &s, false)?;
        self.learn_adders(g, &s, inv.adders)?;
        self.db.trim_group_states(g, s.epoch, s.epoch)?;
        self.events.push(Event::GroupInvite { group: g, name: s.name, invited_by: c.id });
        Ok(())
    }

    /// Invited to a group that we are in, as far as we know. Perhaps we were
    /// taken out of it and can't catch up any more (§5.5.3). But anybody can
    /// write such an invite, so it changes nothing: we tell the user.
    fn invited_though_in(&mut self, g: &GroupRow, c: &ContactRow, s: &GroupSnapshot) -> Result<()> {
        let key = (g.id, c.identity_key);
        if s.epoch <= g.epoch || self.mem.again.get(&key).is_some_and(|&at| self.now.saturating_sub(at) < DAY_MS) {
            return Ok(());
        }
        self.mem.again.insert(key, self.now);
        let text = format!(
            "{} says you are no longer in this group, and invites you again. If nothing new arrives here, \
             leave the group and ask them for another invite",
            c.name()
        );
        self.line(g.id, text)?;
        self.changed(g.id);
        Ok(())
    }

    /// Invited once more, although the user has accepted: our answer never got
    /// there, or whoever invited us couldn't add us then. So answer again.
    fn join_again(&mut self, g: &GroupRow, c: &ContactRow, s: &GroupSnapshot, adders: Vec<GroupAdder>) -> Result<()> {
        // The user said yes to these, not to somebody who claims to be one.
        let (_, cur) = self.current(g.id)?;
        if g.invited_by != Some(c.id) && !is_admin(&cur, &c.identity_key) {
            return Ok(());
        }
        if s.epoch >= g.epoch {
            self.install(g.id, s, false)?;
            self.learn_adders(g.id, s, adders)?;
            self.db.trim_group_states(g.id, s.epoch, s.epoch)?;
        }
        self.db.set_group_invited_by(g.id, c.id)?;
        self.changed(g.id);
        let card = self.me.current_group_card(self.db, g.id, &g.group_id)?;
        self.accept(g.id, c, card)
    }

    /// Tell `c`, who invited us, that we join, with our card for the group.
    fn accept(&mut self, g: GroupRef, c: &ContactRow, card: SignedGroupCard) -> Result<()> {
        let (row, cur) = self.current(g)?;
        check_versions(member_cards(&cur)?.into_iter().chain([ContactCard::decode(card.card.as_slice())?]))?;
        let j = GroupJoin { group_id: row.group_id.to_vec(), accept: true, card: Some(card), invite_epoch: row.epoch };
        self.send(c, Some(g), Body::GroupJoin(j))
    }

    /// §5.5.4 steps 4–5: an invitee answered us; add them if they accept.
    fn on_join(&mut self, c: &ContactRow, j: GroupJoin) -> Result<()> {
        let Some(g) = self.group_for(&j.group_id)? else { return Ok(()) };
        if g.state != GroupState::Joined {
            return Ok(());
        }
        let key = invite_key(g.id, &c.identity_key);
        if self.db.setting(&key)?.is_none() {
            return Ok(()); // we didn't invite them
        }
        let (_, cur) = self.current(g.id)?;
        if !is_admin(&cur, &self.my_ik()) {
            return Ok(());
        }
        self.db.set_setting(&key, None)?;
        if !j.accept || find(&cur, &c.identity_key).is_some() {
            return Ok(());
        }
        let card = j.card.ok_or(CoreError::Rejected("join without a card"))?;
        let cc = verify_group_card(&card, &g.group_id)?;
        if cc.identity_key != c.identity_key {
            return bad("join card is someone else's");
        }
        // Somebody may have joined since we invited them.
        if check_versions(member_cards(&cur)?.into_iter().chain([cc])).is_err() {
            let text = format!(
                "{} couldn't join: a group with people who use no node needs an up-to-date Mesh on every phone. \
                 Once everyone has it, invite them again",
                c.name()
            );
            self.line(g.id, text)?;
            self.changed(g.id);
            return Ok(());
        }
        let add = GroupMember { identity_key: c.identity_key.to_vec(), role: MEMBER, card: Some(card), joined_epoch: 0 };
        self.commit(g.id, vec![change(Change::Add(add))])
    }

    /// A member's Megolm key (§5.5.5), then the messages that waited for it.
    fn on_key(&mut self, c: &ContactRow, k: GroupKey, auto: bool) -> Result<()> {
        let Some(g) = self.group_for(&k.group_id)? else { return Ok(()) };
        if !matches!(g.state, GroupState::Joined | GroupState::Joining) {
            return Ok(());
        }
        let ik = c.identity_key;
        if self.db.group_member(g.id, &ik)?.is_none() {
            // Their commit may still be on its way.
            return self.hold_payload(c.id, Body::GroupKey(k));
        }
        let sid = String::from_utf8(k.session_id).map_err(|_| CoreError::Rejected("session_id"))?;
        if self.db.megolm_inbound(g.id, &ik, &sid)?.is_some() {
            return Ok(());
        }
        let inb = MegolmInbound::from_session_key(&k.session_key, &sid)?;
        self.db.put_megolm_inbound(g.id, &ik, &sid, &inb.pickle(&self.me.pickle_key), self.now)?;
        self.db.retire_megolm_inbound(g.id, &ik, Some(&sid), self.now)?;
        for p in self.db.take_group_pending(g.id, &ik, &sid)? {
            let Some(pickle) = self.db.megolm_inbound(g.id, &ik, &sid)? else { break };
            if let Err(e) = self.open_group_message(&g, c, &ik, &sid, &pickle, &p.ciphertext, auto) {
                tracing::info!(error = %e, "dropping a group message that waited for its key");
            }
        }
        Ok(())
    }

    /// Re-send the key we gave this member, at the index we gave it (§5.5.5).
    fn on_key_request(&mut self, c: &ContactRow, r: GroupKeyRequest) -> Result<()> {
        let Some(g) = self.group_for(&r.group_id)? else { return Ok(()) };
        if g.state != GroupState::Joined || self.db.group_member(g.id, &c.identity_key)?.is_none() {
            return Ok(());
        }
        let sid = String::from_utf8(r.session_id).map_err(|_| CoreError::Rejected("session_id"))?;
        let Some(key) = self.db.megolm_share(g.id, &sid, &c.identity_key)? else { return Ok(()) };
        let k = GroupKey { group_id: g.group_id.to_vec(), session_id: sid.into_bytes(), session_key: key, epoch: g.epoch };
        self.send(c, Some(g.id), Body::GroupKey(k))
    }

    /// `GroupSync` (§5.5.3): a request (`have_epoch` only) or an answer.
    fn on_sync(&mut self, c: &ContactRow, s: GroupSync) -> Result<()> {
        let Some(g) = self.group_for(&s.group_id)? else { return Ok(()) };
        if s.commits.is_empty() && s.snapshot.is_none() {
            if g.state != GroupState::Joined {
                return Ok(());
            }
            let (g, cur) = self.current(g.id)?;
            let known = find(&cur, &c.identity_key).is_some()
                || self
                    .db
                    .group_state_at(g.id, s.have_epoch)?
                    .and_then(|(_, b)| GroupSnapshot::decode(b.as_slice()).ok())
                    .is_some_and(|old| find(&old, &c.identity_key).is_some());
            if !known {
                return Ok(());
            }
            if s.have_epoch > g.epoch {
                // They are ahead of us.
                return self.request_sync(&g, c, g.epoch);
            }
            let commits = self
                .db
                .applied_commits_after(g.id, s.have_epoch)?
                .iter()
                .map(|b| GroupCommit::decode(b.as_slice()).map_err(CoreError::from))
                .collect::<Result<Vec<_>>>()?;
            let whole = commits.len() as u64 == g.epoch - s.have_epoch
                && commits.first().is_none_or(|x| x.epoch == s.have_epoch + 1);
            // With its tag and length.
            let size = |x: &GroupCommit| x.encoded_len() + 8;
            let mut answer = GroupSync { group_id: s.group_id, have_epoch: s.have_epoch, ..Default::default() };
            let all = whole && commits.len() <= MAX_SYNC_COMMITS && commits.iter().map(size).sum::<usize>() < MAX_SYNC_BYTES;
            // Nobody takes a snapshot from a member who is no admin.
            if !all && is_admin(&cur, &self.my_ik()) {
                answer.adders = self.adders(g.id, &cur)?;
                answer.snapshot = Some(cur);
            }
            if whole {
                // These prove themselves. They may be what makes us an admin
                // for them, which the snapshot needs.
                let mut room = MAX_SYNC_BYTES.saturating_sub(answer.encoded_len());
                for x in commits.into_iter().take(MAX_SYNC_COMMITS) {
                    let Some(left) = room.checked_sub(size(&x)) else { break };
                    room = left;
                    answer.commits.push(x);
                }
            }
            if answer.commits.is_empty() && answer.snapshot.is_none() {
                return Ok(());
            }
            return self.send(c, Some(g.id), Body::GroupSync(answer));
        }
        if !matches!(g.state, GroupState::Joined | GroupState::Joining) {
            return Ok(());
        }
        let (full, theirs) = (s.commits.len() >= MAX_SYNC_COMMITS, s.snapshot.as_ref().map(|x| x.epoch));
        let mut commits = s.commits;
        commits.sort_by_key(|x| x.epoch);
        for cm in commits {
            if let Err(e) = self.on_commit(g.id, cm, Some(c)) {
                tracing::debug!(error = %e, "ignoring synced commit");
            }
        }
        if let Some(snap) = s.snapshot {
            self.on_snapshot(g.id, c, snap, s.adders)?;
        }
        // There is more than fitted in. Only if this brought us further, so
        // that it comes to an end.
        let now = self.group(g.id)?;
        if now.epoch > g.epoch && theirs.map_or(full, |epoch| epoch > now.epoch) {
            self.request_sync(&now, c, now.epoch)?;
        }
        Ok(())
    }

    /// A snapshot in a `GroupSync` answer, when we were too far behind for
    /// all the commits. It proves nothing by itself: anybody can write one
    /// that makes them an admin. So it is taken only from an admin of the
    /// group as we know it, who could change all of that anyway, and still is
    /// one.
    fn on_snapshot(&mut self, g: GroupRef, from: &ContactRow, s: GroupSnapshot, adders: Vec<GroupAdder>) -> Result<()> {
        verify_snapshot(&s)?;
        let (row, prev) = self.current(g)?;
        if s.group_id != row.group_id || s.epoch <= row.epoch {
            return Ok(());
        }
        if !is_admin(&prev, &from.identity_key) || !is_admin(&s, &from.identity_key) {
            tracing::info!(group = g, "ignoring a snapshot from somebody who is no admin here");
            return Ok(());
        }
        self.install(g, &s, true)?;
        self.roster_moved(g, &prev, &s)?;
        self.learn_adders(g, &s, adders)?;
        let me = self.my_ik();
        match (find(&s, &me).is_some(), row.state) {
            (true, _) => self.db.set_group_state(g, GroupState::Joined)?,
            (false, GroupState::Joined) => {
                self.db.set_group_state(g, GroupState::Removed)?;
                self.db.retire_group_inboxes(g)?;
                self.db.delete_megolm_outbound(g)?;
            }
            _ => {}
        }
        self.lines_between(g, &prev, &s)?;
        self.advance(g)?;
        self.changed(g);
        Ok(())
    }

    /// Ask `to` for what follows `have_epoch`, at most once per 30 s.
    fn request_sync(&mut self, g: &GroupRow, to: &ContactRow, have_epoch: u64) -> Result<()> {
        let key = (g.id, to.identity_key);
        if let Some(&(e, at)) = self.mem.syncs.get(&key)
            && e == have_epoch
            && self.now.saturating_sub(at) < SYNC_AGAIN_MS
        {
            return Ok(());
        }
        self.mem.syncs.insert(key, (have_epoch, self.now));
        let s = GroupSync { group_id: g.group_id.to_vec(), have_epoch, ..Default::default() };
        self.send(to, Some(g.id), Body::GroupSync(s))
    }

    /// At most one `GroupKeyRequest` per session per hour (§5.5.5).
    fn request_key(&mut self, g: &GroupRow, to: &ContactRow, sid: &str) -> Result<()> {
        let key = (g.id, to.identity_key, sid.to_owned());
        if self.mem.key_requests.get(&key).is_some_and(|&at| self.now.saturating_sub(at) < HOUR_MS) {
            return Ok(());
        }
        self.mem.key_requests.insert(key, self.now);
        let r = GroupKeyRequest { group_id: g.group_id.to_vec(), session_id: sid.as_bytes().to_vec() };
        self.send(to, Some(g.id), Body::GroupKeyRequest(r))
    }

    /// Compare the sender's `GroupRef` with ours (§5.5.3 split views).
    fn check_view(&mut self, g: &GroupRow, author: &ContactRow, r: &mesh_proto::GroupRef) -> Result<()> {
        let key = (g.id, author.identity_key);
        if r.epoch == g.epoch {
            if r.state_hash.as_slice() == g.state_hash.as_slice() {
                self.mem.views.remove(&key);
                if g.out_of_sync {
                    self.db.set_group_out_of_sync(g.id, false)?;
                    self.changed(g.id);
                }
                return Ok(());
            }
            match self.mem.views.get(&key).copied() {
                Some((e, since)) if e == g.epoch => {
                    if self.now.saturating_sub(since) >= SPLIT_GRACE_MS && !g.out_of_sync {
                        self.db.set_group_out_of_sync(g.id, true)?;
                        self.changed(g.id);
                    }
                    Ok(())
                }
                _ => {
                    self.mem.views.insert(key, (g.epoch, self.now));
                    // Their commit at this epoch may beat ours: fetch it.
                    self.request_sync(g, author, g.epoch.saturating_sub(1))
                }
            }
        } else if r.epoch > g.epoch {
            self.request_sync(g, author, g.epoch)
        } else {
            // They are behind. After an hour, nudge them: our request tells
            // them our epoch, and they ask us for the rest.
            let (e, since) = *self.mem.views.entry(key).or_insert((r.epoch, self.now));
            if e == r.epoch && self.now.saturating_sub(since) >= HOUR_MS {
                self.mem.views.insert(key, (r.epoch, self.now));
                let s = GroupSync { group_id: g.group_id.to_vec(), have_epoch: g.epoch, ..Default::default() };
                self.send(author, Some(g.id), Body::GroupSync(s))?;
            } else if e != r.epoch {
                self.mem.views.insert(key, (r.epoch, self.now));
            }
            Ok(())
        }
    }

    // ───────────── Megolm messages ─────────────

    /// An envelope of type 2 (§5.5.6).
    pub(crate) fn on_group_envelope(
        &mut self,
        hash: &[u8; 32],
        sender_ik: [u8; 32],
        ct: &[u8],
        auto: bool,
    ) -> Result<Inbound> {
        let gct = GroupCiphertext::decode(ct)?;
        let gid = group_id_of(&gct.group_id)?;
        let Some(g) = self.db.group_by_id(&gid)? else { return Ok(Inbound::Held) };
        if !matches!(g.state, GroupState::Joined | GroupState::Joining) {
            self.db.mark_seen(hash, self.now)?;
            return Ok(Inbound::Dropped);
        }
        let Some(m) = self.db.group_member(g.id, &sender_ik)? else {
            // Added by a commit we haven't applied yet, or removed (then it
            // expires unread, §5.5.4 step 7).
            return Ok(Inbound::Held);
        };
        let author = match m.contact_id {
            Some(id) => self.db.contact(id)?.ok_or(CoreError::NoSuchContact)?,
            None => return bad("group message from ourselves"),
        };
        self.db.mark_seen(hash, self.now)?;
        if author.state == ContactState::Blocked {
            return Ok(Inbound::Dropped);
        }
        let sid = String::from_utf8(gct.session_id).map_err(|_| CoreError::Rejected("session_id"))?;
        match self.db.megolm_inbound(g.id, &sender_ik, &sid)? {
            Some(pickle) => self.open_group_message(&g, &author, &sender_ik, &sid, &pickle, &gct.ciphertext, auto)?,
            None => {
                // The key is behind it: wait (§5.5.5).
                if self.db.group_pending_count(g.id)? < MAX_PENDING {
                    self.db.put_group_pending(
                        g.id,
                        &PendingGroupMessage {
                            hash: *hash,
                            sender_ik,
                            session_id: sid.clone(),
                            ciphertext: gct.ciphertext,
                            received_ms: self.now,
                        },
                    )?;
                }
                self.request_key(&g, &author, &sid)?;
            }
        }
        Ok(Inbound::Accepted)
    }

    /// Decrypt a Megolm message with a stored session and store it.
    #[allow(clippy::too_many_arguments)]
    fn open_group_message(
        &mut self,
        g: &GroupRow,
        author: &ContactRow,
        sender_ik: &[u8; 32],
        sid: &str,
        pickle: &str,
        ct: &[u8],
        auto: bool,
    ) -> Result<()> {
        let mut inb = MegolmInbound::from_pickle(pickle, &self.me.pickle_key)?;
        let (pt, index) = inb.decrypt(ct)?;
        let pt = Zeroizing::new(pt);
        // §5.5.5: each index opens once. Only the sender can make a valid
        // Megolm message, so a second copy is a replay (e.g. resealed by a
        // member, or arriving after the user deleted the first): drop it.
        if !self.db.mark_megolm_index(g.id, sender_ik, sid, index)? {
            return Ok(());
        }
        self.db.update_megolm_inbound(g.id, sender_ik, sid, &inb.pickle(&self.me.pickle_key))?;
        let p = unpad_payload(&pt)?;
        // The store can't hold such a time. That would look like a fault of
        // this phone, and the envelope would come back again and again.
        if i64::try_from(p.sent_at_ms).is_err() {
            return bad("sent_at_ms");
        }
        let r = p.group.clone().ok_or(CoreError::Rejected("group message without its group"))?;
        if r.group_id != g.group_id {
            return bad("group message for another group");
        }
        self.check_view(g, author, &r)?;
        let by_admin = self.db.group_member(g.id, sender_ik)?.is_some_and(|m| m.role == ADMIN);
        if let Some(Body::Timer(t)) = &p.body {
            if by_admin {
                if changes::take_timer(self.db, -g.id, t.seconds, p.sent_at_ms, self.now)? {
                    self.line(g.id, changes::timer_line(author.name(), t.seconds))?;
                    self.changed(g.id);
                }
            } else if r.epoch > g.epoch {
                // Maybe an admin since a change we haven't got yet. Then the
                // next message from one tells.
                self.db.doubt_timer(Some(-g.id))?;
            }
            return Ok(());
        }
        if changes::take_in(self.db, author, Some(g.id), &p, self.now, self.events)? {
            return Ok(());
        }
        let expires_at_ms = changes::expiry(p.expire_after_s, self.now);
        if by_admin {
            changes::learn_timer(self.db, -g.id, p.expire_after_s, p.sent_at_ms, self.now)?;
        }
        let id = id16(&p.message_id, "message_id")?;
        let reply_to = p.reply_to.as_deref().map(|x| id16(x, "reply_to")).transpose()?;
        let (kind, body, mentions, chunks) = match p.body {
            Some(Body::Text(t)) => {
                let who = mentions::checked(p.mentions.as_ref(), &t.body);
                (MessageKind::Text, t.body.into_bytes(), who, None)
            }
            Some(Body::Media(m)) => {
                let ids = crate::media::check_manifest(&m)?;
                let who = mentions::checked(p.mentions.as_ref(), &m.caption);
                (MessageKind::Media, m.encode_to_vec(), who, Some(ids))
            }
            // Control traffic is pairwise, never Megolm (§5.5.6).
            _ => return Ok(()),
        };
        let row = MessageRow {
            id,
            contact_id: Some(author.id),
            outgoing: false,
            kind,
            body,
            reply_to,
            sent_at_ms: p.sent_at_ms,
            received_at_ms: Some(self.now),
            status: DeliveryStatus::Delivered,
            group: Some(g.id),
            edited_at_ms: None,
            expires_at_ms,
            mentions: mentions.encode_to_vec(),
        };
        if !self.db.insert_message(&row)? {
            return Ok(()); // a duplicate (§5.3)
        }
        if let Some(ids) = chunks {
            self.db.put_chunk_ids(&id, &ids)?;
            self.db.insert_media(&id, if auto { TransferState::Pending } else { TransferState::Idle })?;
        }
        changes::catch_up(self.db, &id)?;
        let row = self.db.message(&id)?.ok_or(CoreError::NoSuchMessage)?;
        // Receipts go to the author only (§5.5.7).
        self.db.add_pending_receipt(author.id, &id, ReceiptKind::Delivered)?;
        self.events.push(Event::Message(Box::new(crate::media::view(self.db, row)?)));
        Ok(())
    }

    /// Our sending session, rotated first when due (§5.5.5).
    fn outbound(&mut self, g: &GroupRow) -> Result<(MegolmOutbound, MegolmOutboundRow)> {
        if let Some(row) = self.db.megolm_outbound(g.id)? {
            let due = row.rotate
                || row.sent_count >= ROTATE_MESSAGES
                || self.now.saturating_sub(row.created_ms) >= ROTATE_MS;
            if !due {
                return Ok((MegolmOutbound::from_pickle(&row.pickle, &self.me.pickle_key)?, row));
            }
        }
        let out = MegolmOutbound::new();
        let row = MegolmOutboundRow {
            session_id: out.session_id(),
            pickle: out.pickle(&self.me.pickle_key),
            created_ms: self.now,
            sent_count: 0,
            rotate: false,
        };
        self.db.put_megolm_outbound(g.id, &row)?;
        Ok((out, row))
    }

    /// Send `p` to the group (§5.5.6–5.5.7): share our key with members who
    /// don't have it, encrypt once, seal and queue per member, and store the
    /// message as `kind`/`body`. Returns its ID.
    pub(crate) fn send_message(&mut self, g: GroupRef, mut p: Payload, kind: MessageKind, body: Vec<u8>) -> Result<MessageId> {
        let (row, cur) = self.current(g)?;
        if row.state != GroupState::Joined {
            return Err(CoreError::NotInGroup);
        }
        let targets = self.targets(&cur, None)?;
        if targets.is_empty() {
            return Err(CoreError::GroupEmpty);
        }
        let id = id16(&p.message_id, "message_id")?;
        let reply_to = p.reply_to.as_deref().map(|x| id16(x, "reply_to")).transpose()?;
        let sent_at_ms = p.sent_at_ms;
        let mentions = mentions::stored(p.mentions.as_ref());
        p.expire_after_s = changes::lasting(self.db, -g)?;
        let expires_at_ms = changes::expiry(p.expire_after_s, sent_at_ms);
        let gct = self.megolm_encrypt(&row, &targets, p)?;
        self.db.insert_message(&MessageRow {
            id,
            contact_id: None,
            outgoing: true,
            kind,
            body,
            reply_to,
            sent_at_ms,
            received_at_ms: None,
            status: DeliveryStatus::Queued,
            group: Some(g),
            edited_at_ms: None,
            expires_at_ms,
            mentions,
        })?;
        let recipients = self.seal_to(g, Some(&id), &targets, &gct)?;
        self.db.init_group_status(&id, &recipients)?;
        Ok(id)
    }

    /// Send our group message `id` again to the members whose copy failed
    /// (P11-d), and only those still in the group. Same message id and time,
    /// so a member who did get it keeps one; a fresh Megolm encryption under
    /// the current session, since the old envelopes are gone.
    pub(crate) fn resend_message(&mut self, g: GroupRef, id: &MessageId) -> Result<()> {
        let m = self.db.message(id)?.ok_or(CoreError::NoSuchMessage)?;
        if !m.outgoing || m.group != Some(g) {
            return Err(CoreError::CannotRetry("only a message you sent can be sent again"));
        }
        let (row, cur) = self.current(g)?;
        if row.state != GroupState::Joined {
            return Err(CoreError::NotInGroup);
        }
        let failed = self.db.group_failed_members(id)?;
        if failed.is_empty() {
            return Err(CoreError::CannotRetry("only a message that failed to send can be sent again"));
        }
        let targets = self.targets(&cur, Some(&failed))?;
        if targets.is_empty() {
            return Err(CoreError::CannotRetry("the members it failed for have left the group"));
        }
        let expire_after_s = changes::lasted(&m);
        let mentions = mentions::sent_with(&m)?;
        let body = match m.kind {
            MessageKind::Text => {
                Body::Text(Text { body: String::from_utf8(m.body).map_err(|_| CoreError::Rejected("message text"))? })
            }
            MessageKind::Media => Body::Media(mesh_proto::MediaManifest::decode(m.body.as_slice())?),
            MessageKind::System => return Err(CoreError::CannotRetry("system lines aren't sent")),
            MessageKind::Deleted => return Err(CoreError::CannotRetry("this message was deleted")),
        };
        let p = Payload {
            message_id: id.to_vec(),
            sent_at_ms: m.sent_at_ms,
            reply_to: m.reply_to.map(|r| r.to_vec()),
            group: None,
            expire_after_s,
            mentions,
            body: Some(body),
            padding: Vec::new(),
        };
        let gct = self.megolm_encrypt(&row, &targets, p)?;
        let recipients = self.seal_to(g, Some(id), &targets, &gct)?;
        self.db.requeue_group_members(id, &recipients)?;
        Ok(())
    }

    /// The members to send to: everyone else in the roster we can reach,
    /// or only those in `only`. A blocked member gets nothing (§5.5.7).
    fn targets(&self, cur: &GroupSnapshot, only: Option<&[ContactId]>) -> Result<Vec<(ContactRow, ContactCard, [u8; 32])>> {
        let me = self.my_ik();
        let mut targets = Vec::new();
        for m in &cur.members {
            if m.identity_key == me {
                continue;
            }
            let ik = key32(&m.identity_key, "identity_key")?;
            let Some(c) = self.db.contact_by_identity(&ik)? else { continue };
            if c.state == ContactState::Blocked || only.is_some_and(|o| !o.contains(&c.id)) {
                continue;
            }
            targets.push((c, member_card(m)?, ik));
        }
        Ok(targets)
    }

    /// Encrypt `p` once with our Megolm session (§5.5.5), sharing the session
    /// key first with any target that lacks it, ahead of the message in the
    /// same queue. Returns the `GroupCiphertext`; the session is saved.
    fn megolm_encrypt(&mut self, row: &GroupRow, targets: &[(ContactRow, ContactCard, [u8; 32])], mut p: Payload) -> Result<Vec<u8>> {
        let g = row.id;
        let (mut out, mut session) = self.outbound(row)?;
        let sid = out.session_id();
        let shared = self.db.megolm_shared_with(g, &sid)?;
        let key = out.session_key();
        for (c, _, ik) in targets {
            if shared.contains(ik) {
                continue;
            }
            let k = GroupKey {
                group_id: row.group_id.to_vec(),
                session_id: sid.as_bytes().to_vec(),
                session_key: key.clone(),
                epoch: row.epoch,
            };
            self.send(c, Some(g), Body::GroupKey(k))?;
            self.db.put_megolm_share(g, &sid, ik, &key)?;
        }
        p.group = Some(mesh_proto::GroupRef {
            group_id: row.group_id.to_vec(),
            epoch: row.epoch,
            state_hash: row.state_hash.to_vec(),
        });
        let padded = Zeroizing::new(pad_payload(p)?);
        let gct = GroupCiphertext {
            group_id: row.group_id.to_vec(),
            session_id: sid.as_bytes().to_vec(),
            ciphertext: out.encrypt(&padded),
        }
        .encode_to_vec();
        session.pickle = out.pickle(&self.me.pickle_key);
        session.sent_count += 1;
        self.db.put_megolm_outbound(g, &session)?;
        Ok(gct)
    }

    /// Seal the group ciphertext to each target and queue it in their group
    /// inbox (§5.5.7). Returns who it went to.
    fn seal_to(&mut self, g: GroupRef, id: Option<&MessageId>, targets: &[(ContactRow, ContactCard, [u8; 32])], gct: &[u8]) -> Result<Vec<ContactId>> {
        let me = self.my_ik();
        let mut recipients = Vec::with_capacity(targets.len());
        for (c, card, _) in targets {
            let env = seal_envelope(&card.olm_curve25519, &me, MessageType::Group, gct)?.encode_to_vec();
            self.db.push_outbox_to(c.id, Some(g), id, &env, now_ms())?;
            recipients.push(c.id);
        }
        Ok(recipients)
    }

    // ───────────── our own changes ─────────────

    /// §5.5.4 step 1, then an invite to each of `members`.
    pub(crate) fn create(&mut self, name: &str, members: &[ContactId]) -> Result<GroupRef> {
        if name.len() > MAX_GROUP_NAME {
            return Err(CoreError::GroupNameTooLong);
        }
        if members.len() + 1 > MAX_GROUP_MEMBERS {
            return Err(CoreError::GroupFull);
        }
        let mut invitees = Vec::with_capacity(members.len());
        for &id in members {
            let c = self.db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
            require_groups(&c)?;
            invitees.push(c);
        }
        let gid = new_group_id();
        let g = self.db.insert_group(&NewGroup {
            group_id: gid,
            name: name.to_owned(),
            epoch: 0,
            state_hash: [0; 32],
            state: GroupState::Joined,
            invited_by: None,
            created_at: self.now / 1000,
        })?;
        let card = self.me.make_group_card(self.db, g, &gid)?;
        let ours = ContactCard::decode(card.card.as_slice())?;
        let theirs = invitees.iter().map(card_of).collect::<Result<Vec<_>>>()?;
        check_versions(theirs.into_iter().chain([ours]))?;
        let mut s = GroupSnapshot {
            group_id: gid.to_vec(),
            epoch: 0,
            name: name.to_owned(),
            avatar: None,
            members: vec![GroupMember {
                identity_key: self.my_ik().to_vec(),
                role: ADMIN,
                card: Some(card),
                joined_epoch: 0,
            }],
            parent_hash: vec![0; 32],
            state_hash: Vec::new(),
        };
        s.state_hash = state_hash(&s).to_vec();
        self.install(g, &s, true)?;
        self.line(g, "You created the group".into())?;
        for c in &invitees {
            self.invite(g, c)?;
        }
        self.changed(g);
        Ok(g)
    }

    /// §5.5.4 step 2 (admins only, D11).
    pub(crate) fn invite(&mut self, g: GroupRef, c: &ContactRow) -> Result<()> {
        require_groups(c)?;
        let (row, cur) = self.current(g)?;
        if row.state != GroupState::Joined {
            return Err(CoreError::NotInGroup);
        }
        if !is_admin(&cur, &self.my_ik()) {
            return Err(CoreError::NotGroupAdmin);
        }
        if find(&cur, &c.identity_key).is_some() {
            return Ok(());
        }
        if cur.members.len() >= MAX_GROUP_MEMBERS {
            return Err(CoreError::GroupFull);
        }
        check_versions(member_cards(&cur)?.into_iter().chain([card_of(c)?]))?;
        self.db.set_setting(&invite_key(g, &c.identity_key), Some("1"))?;
        let adders = self.adders(g, &cur)?;
        self.send(c, Some(g), Body::GroupInvite(GroupInvite { state: Some(cur), adders }))
    }

    /// §5.5.4 step 4: make our inboxes and card and answer the inviter.
    pub(crate) fn answer_invite(&mut self, g: GroupRef, accept: bool) -> Result<()> {
        let row = self.group(g)?;
        if row.state != GroupState::Invited {
            return bad("no pending invite");
        }
        let inviter = match row.invited_by {
            Some(id) => self.db.contact(id)?,
            None => None,
        };
        if !accept && !inviter.as_ref().is_some_and(|c| check_direct(c).is_ok()) {
            // Blocked or removed since: there is nobody to answer.
            self.db.set_group_state(g, GroupState::Declined)?;
            self.changed(g);
            return Ok(());
        }
        let inviter = inviter.ok_or(CoreError::NoSuchContact)?;
        check_direct(&inviter)?;
        if accept {
            let card = self.me.make_group_card(self.db, g, &row.group_id)?;
            self.accept(g, &inviter, card)?;
        } else {
            let j = GroupJoin { group_id: row.group_id.to_vec(), accept, card: None, invite_epoch: row.epoch };
            self.send(&inviter, Some(g), Body::GroupJoin(j))?;
        }
        self.db.set_group_state(g, if accept { GroupState::Joining } else { GroupState::Declined })?;
        self.changed(g);
        Ok(())
    }

    /// §5.5.4 step 6. The last admin promotes someone in the same commit.
    pub(crate) fn leave(&mut self, g: GroupRef) -> Result<()> {
        let (row, cur) = self.current(g)?;
        if row.state != GroupState::Joined {
            return Err(CoreError::NotInGroup);
        }
        let me = self.my_ik();
        let mut changes = Vec::new();
        let other_admin = cur.members.iter().any(|m| m.identity_key != me && m.role == ADMIN);
        if is_admin(&cur, &me)
            && !other_admin
            && let Some(m) = cur.members.iter().find(|m| m.identity_key != me)
        {
            changes.push(change(Change::SetRole(GroupRoleChange { identity_key: m.identity_key.clone(), role: ADMIN })));
        }
        changes.push(change(Change::Remove(me.to_vec())));
        self.commit(g, changes)
    }

    /// Admin changes (§5.5.4 step 7, roles, name): checked here for a clear
    /// error, then by [`apply_changes`] like everyone else's.
    pub(crate) fn admin_commit(&mut self, g: GroupRef, member: Option<&[u8; 32]>, c: Change) -> Result<()> {
        let (row, cur) = self.current(g)?;
        if row.state != GroupState::Joined {
            return Err(CoreError::NotInGroup);
        }
        if !is_admin(&cur, &self.my_ik()) {
            return Err(CoreError::NotGroupAdmin);
        }
        if let Some(ik) = member
            && find(&cur, ik).is_none()
        {
            return Err(CoreError::NoSuchMember);
        }
        self.commit(g, vec![change(c)])
    }
}

// ───────────── views ─────────────

fn group_view(db: &Db<'_>, me: &[u8; 32], g: GroupRow) -> Result<GroupView> {
    let members = db.group_members(g.id)?;
    let role = members
        .iter()
        .find(|m| &m.identity_key == me)
        .map(|m| GroupRole::try_from(m.role).unwrap_or(GroupRole::Member));
    let last_message = db.last_group_message(g.id)?.map(|m| crate::media::view(db, m)).transpose()?;
    let supports_changes = members.iter().filter(|m| &m.identity_key != me).all(|m| {
        SignedGroupCard::decode(m.card.as_slice())
            .and_then(|s| ContactCard::decode(s.card.as_slice()))
            .is_ok_and(|c| c.features & card_features::CHANGES != 0)
    });
    Ok(GroupView {
        id: g.id,
        group_id: g.group_id,
        name: g.name,
        epoch: g.epoch,
        state_hash: g.state_hash,
        state: g.state,
        role,
        member_count: members.len() as u32,
        muted: g.muted,
        tell_mentions: g.tell_mentions,
        out_of_sync: g.out_of_sync,
        invited_by: g.invited_by,
        unread: db.group_unread_count(g.id)?,
        last_message,
        supports_changes,
    })
}

fn reach(db: &Db<'_>, me: &[u8; 32], g: GroupRef, c: &ContactRow) -> Result<Reach> {
    // We don't write to somebody we blocked.
    if c.state == ContactState::Blocked || pass_on::reachable(db, g, c)? {
        return Ok(Reach::Direct);
    }
    let Some(hop) = pass_on::next_hop(db, me, g, &c.identity_key, None)? else { return Ok(Reach::Nobody) };
    // As in the roster: a group peer goes by the name in their group card.
    let card = if hop.state == ContactState::GroupPeer { pass_on::group_card(db, g, &hop.identity_key)? } else { None };
    Ok(Reach::Through(card.map_or_else(|| hop.name().to_owned(), |card| card.display_name)))
}

impl MeshCore {
    /// Run `f` in one transaction, then emit its events, wake the workers and
    /// retry anything held for a roster that may have changed.
    pub(crate) fn group_tx<T>(&self, f: impl FnOnce(&mut Cx<'_, '_>) -> Result<T>) -> Result<T> {
        let mut events = Vec::new();
        let out = {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            let out = store.write(|db| f(&mut Cx::new(db, me, groups, &mut events)))?;
            (out, self.emit_all(events))
        };
        let (out, media) = out;
        self.wake_after(media);
        self.retry_held();
        Ok(out)
    }

    /// Create a group (§5.5.4): epoch 0 with us as its only admin, then an
    /// invite to each of `members`, who must be accepted contacts with the
    /// groups feature bit. They join when they accept.
    pub fn create_group(&self, name: &str, members: &[ContactId]) -> Result<GroupRef> {
        self.group_tx(|cx| cx.create(name, members))
    }

    /// Invite more contacts (admins only).
    pub fn invite_to_group(&self, group: GroupRef, members: &[ContactId]) -> Result<()> {
        self.group_tx(|cx| {
            for &id in members {
                let c = cx.db.contact(id)?.ok_or(CoreError::NoSuchContact)?;
                cx.invite(group, &c)?;
            }
            Ok(())
        })
    }

    /// Join a group we were invited to. Our IK, name and mailboxes become
    /// visible to every member once the admin adds us.
    pub fn accept_group_invite(&self, group: GroupRef) -> Result<()> {
        self.group_tx(|cx| cx.answer_invite(group, true))
    }

    pub fn decline_group_invite(&self, group: GroupRef) -> Result<()> {
        self.group_tx(|cx| cx.answer_invite(group, false))
    }

    /// Leave a group. History stays on this device.
    pub fn leave_group(&self, group: GroupRef) -> Result<()> {
        self.group_tx(|cx| cx.leave(group))
    }

    /// Remove a member (admins only). Use [`MeshCore::leave_group`] for ourselves.
    pub fn remove_group_member(&self, group: GroupRef, member: &[u8; 32]) -> Result<()> {
        if self.identity_key().as_ref() == Some(member) {
            return self.leave_group(group);
        }
        self.group_tx(|cx| cx.admin_commit(group, Some(member), Change::Remove(member.to_vec())))
    }

    /// Make a member an admin or a plain member (admins only).
    pub fn set_group_role(&self, group: GroupRef, member: &[u8; 32], role: GroupRole) -> Result<()> {
        if role == GroupRole::Unspecified {
            return Err(CoreError::Rejected("group role"));
        }
        let change = Change::SetRole(GroupRoleChange { identity_key: member.to_vec(), role: role as i32 });
        self.group_tx(|cx| cx.admin_commit(group, Some(member), change))
    }

    /// Rename a group (admins only).
    pub fn rename_group(&self, group: GroupRef, name: &str) -> Result<()> {
        if name.len() > MAX_GROUP_NAME {
            return Err(CoreError::GroupNameTooLong);
        }
        self.group_tx(|cx| cx.admin_commit(group, None, Change::Name(name.to_owned())))
    }

    /// Muting is local: no notifications, traffic as usual (§5.5.7).
    pub fn set_group_muted(&self, group: GroupRef, muted: bool) -> Result<()> {
        let st = self.inner.lock();
        let db = st.store.db();
        db.group(group)?.ok_or(CoreError::NoSuchGroup)?;
        Ok(db.set_group_muted(group, muted)?)
    }

    /// Whether a message that means us (§5.5.13) is told though the group is
    /// muted. Local, like muting.
    pub fn set_group_tell_mentions(&self, group: GroupRef, tell: bool) -> Result<()> {
        let st = self.inner.lock();
        let db = st.store.db();
        db.group(group)?.ok_or(CoreError::NoSuchGroup)?;
        Ok(db.set_group_tell_mentions(group, tell)?)
    }

    /// Send a text to a group. Status starts at `Queued` and shows the lowest
    /// over the members (§5.5.7).
    pub fn send_group_text(&self, group: GroupRef, text: &str, reply_to: Option<MessageId>) -> Result<MessageId> {
        self.send_group_text_with(group, text, reply_to, &[])
    }

    /// [`Self::send_group_text`], with pieces of the text that mean members
    /// (§5.5.13). One that doesn't fit the text or the group is only text.
    pub fn send_group_text_with(
        &self,
        group: GroupRef,
        text: &str,
        reply_to: Option<MessageId>,
        mentions: &[NewMention],
    ) -> Result<MessageId> {
        let mut p = payload(Body::Text(Text { body: text.to_owned() }), reply_to);
        let body = text.as_bytes().to_vec();
        let mut events = Vec::new();
        let id = {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            let id = store.write(|db| {
                p.mentions = mentions::ours(db, &me.ik.public(), group, text, mentions)?;
                Cx::new(db, me, groups, &mut events).send_message(group, p, MessageKind::Text, body)
            })?;
            // Under the lock, before the outbox worker can move it on.
            self.emit(Event::Status { id, contact: 0, status: DeliveryStatus::Queued });
            (id, self.emit_all(events))
        };
        let (id, media) = id;
        self.wake_after(media);
        self.retry_held();
        Ok(id)
    }

    /// Send a group message again to the members whose copy failed (P11-d).
    pub(crate) fn resend_group(&self, group: GroupRef, id: &MessageId) -> Result<()> {
        let mut events = Vec::new();
        let media = {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| Cx::new(db, me, groups, &mut events).resend_message(group, id))?;
            // Under the lock, before the outbox worker can move it on.
            self.emit(Event::Status { id: *id, contact: 0, status: DeliveryStatus::Queued });
            self.emit_all(events)
        };
        self.wake_after(media);
        Ok(())
    }

    /// Mark a group's incoming messages up to `up_to` read; their authors get
    /// read receipts (§5.5.7, D14).
    pub fn mark_group_read(&self, group: GroupRef, up_to: MessageId) -> Result<()> {
        self.inner.lock().store.write(|db| {
            db.group(group)?.ok_or(CoreError::NoSuchGroup)?;
            let tell = crate::core::sends_read_receipts(db)?;
            for (id, author) in db.unread_group_incoming_up_to(group, &up_to)? {
                db.advance_status(&id, author, DeliveryStatus::Read)?;
                if tell && db.contact(author)?.is_some_and(|c| matches!(c.state, ContactState::Accepted | ContactState::GroupPeer)) {
                    db.add_pending_receipt(author, &id, ReceiptKind::Read)?;
                }
            }
            Ok::<_, CoreError>(())
        })?;
        self.wake();
        Ok(())
    }

    /// Every group, including pending invites, oldest first.
    pub fn groups(&self) -> Result<Vec<GroupView>> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?.ik.public();
        let db = st.store.db();
        db.groups()?.into_iter().map(|g| group_view(&db, &me, g)).collect()
    }

    pub fn group(&self, group: GroupRef) -> Result<GroupView> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?.ik.public();
        let db = st.store.db();
        let g = db.group(group)?.ok_or(CoreError::NoSuchGroup)?;
        group_view(&db, &me, g)
    }

    /// The roster, by identity key. For a pending invite: who is in the group
    /// we'd join (§5.5.4 step 3).
    pub fn group_members(&self, group: GroupRef) -> Result<Vec<GroupMemberView>> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?.ik.public();
        let db = st.store.db();
        let joined = db.group(group)?.ok_or(CoreError::NoSuchGroup)?.state == GroupState::Joined;
        db.group_members(group)?
            .into_iter()
            .map(|m| {
                let card = SignedGroupCard::decode(m.card.as_slice())
                    .ok()
                    .and_then(|s| ContactCard::decode(s.card.as_slice()).ok());
                let contact = match m.contact_id {
                    Some(id) => db.contact(id)?,
                    None => None,
                };
                let known = contact.as_ref().filter(|c| c.state != ContactState::GroupPeer);
                let own_name = known.filter(|c| c.nickname.is_some()).map(|c| c.display_name.clone());
                let display_name = known
                    .map(|c| c.name().to_owned())
                    .or_else(|| card.map(|c| c.display_name))
                    .unwrap_or_default();
                Ok(GroupMemberView {
                    identity_key: m.identity_key,
                    contact: m.contact_id,
                    display_name,
                    own_name,
                    role: GroupRole::try_from(m.role).unwrap_or(GroupRole::Member),
                    is_contact: contact.as_ref().is_some_and(|c| c.state == ContactState::Accepted),
                    is_me: m.identity_key == me,
                    reach: match &contact {
                        Some(c) if joined => reach(&db, &me, group, c)?,
                        _ => Reach::Direct,
                    },
                })
            })
            .collect()
    }

    /// A group conversation in display order, system lines included.
    pub fn group_messages(&self, group: GroupRef) -> Result<Vec<MessageView>> {
        let st = self.inner.lock();
        let db = st.store.db();
        db.group_messages(group)?.into_iter().map(|r| crate::media::view(&db, r)).collect()
    }

    /// [`MeshCore::messages_page`] for a group, system lines included.
    pub fn group_messages_page(&self, group: GroupRef, before: Option<&MessageId>, limit: u32) -> Result<Vec<MessageView>> {
        let st = self.inner.lock();
        let db = st.store.db();
        let at = before.map(|id| crate::core::cursor(&db, id, |m| m.group == Some(group))).transpose()?;
        db.group_messages_before(group, at, limit)?.into_iter().map(|r| crate::media::view(&db, r)).collect()
    }

    /// [`MeshCore::messages_from`] for a group.
    pub fn group_messages_from(&self, group: GroupRef, from: &MessageId, limit: u32) -> Result<Vec<MessageView>> {
        let st = self.inner.lock();
        let db = st.store.db();
        let at = crate::core::cursor(&db, from, |m| m.group == Some(group))?;
        db.group_messages_from(group, at, limit)?.into_iter().map(|r| crate::media::view(&db, r)).collect()
    }

    /// Delete a group's messages on this phone only; the group stays.
    pub fn delete_group_chat(&self, group: GroupRef) -> Result<usize> {
        self.inner.lock().store.write(|db| {
            db.group(group)?.ok_or(CoreError::NoSuchGroup)?;
            Ok::<_, CoreError>(db.delete_group_conversation(group)?)
        })
    }

    /// Per-member status of one of our group messages (§5.5.7 info sheet).
    pub fn message_receipts(&self, id: &MessageId) -> Result<Vec<(ContactId, DeliveryStatus)>> {
        Ok(self.inner.lock().store.db().group_status(id)?)
    }

    /// Test support: a member's card in the group.
    #[doc(hidden)]
    pub fn debug_group_card(&self, group: GroupRef, member: &[u8; 32]) -> Result<Option<ContactCard>> {
        pass_on::group_card(&self.inner.lock().store.db(), group, member)
    }

    /// Test support: open an envelope addressed to us and return its
    /// `GroupCiphertext` bytes if it is a group message. Changes nothing.
    #[doc(hidden)]
    pub fn debug_open_group_envelope(&self, envelope: &[u8]) -> Result<Option<Vec<u8>>> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?;
        let (_, kind, ct) = open_envelope(&me.olm, &Envelope::decode(envelope)?)?;
        Ok((kind == MessageType::Group).then_some(ct))
    }

    /// Test support: whether our stored inbound session `session_id` from
    /// `sender` decrypts the Megolm ciphertext in `group_ciphertext`
    /// (whatever session that names). Changes nothing.
    #[doc(hidden)]
    pub fn debug_decrypt_group(
        &self,
        group: GroupRef,
        sender: &[u8; 32],
        session_id: &str,
        group_ciphertext: &[u8],
    ) -> Result<bool> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?;
        let gct = GroupCiphertext::decode(group_ciphertext)?;
        let Some(pickle) = st.store.db().megolm_inbound(group, sender, session_id)? else { return Ok(false) };
        let mut inb = MegolmInbound::from_pickle(&pickle, &me.pickle_key)?;
        Ok(inb.decrypt(&gct.ciphertext).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use mesh_crypto::{IdentityKey, sign_group_card};
    use mesh_proto::{MailboxRef, PROTOCOL_VERSION};

    use super::*;

    fn card(ik: &IdentityKey, gid: &[u8]) -> SignedGroupCard {
        let c = ContactCard {
            version: PROTOCOL_VERSION,
            identity_key: ik.public().to_vec(),
            display_name: "x".into(),
            device_key: vec![1; 32],
            olm_curve25519: vec![2; 32],
            olm_ed25519: vec![3; 32],
            fallback_key: vec![4; 32],
            locator_secret: vec![],
            mailboxes: vec![MailboxRef { node_addrs: vec!["/ip4/1.2.3.4/tcp/1".into()], inbox_id: vec![6; 32], availability: 1 }],
            issued_at: 1,
            features: card_features::GROUPS,
            device_addrs: vec![],
            invite_pass: vec![],
        };
        sign_group_card(ik, gid, &c).unwrap()
    }

    fn member(ik: &IdentityKey, gid: &[u8], role: i32) -> GroupMember {
        GroupMember { identity_key: ik.public().to_vec(), role, card: Some(card(ik, gid)), joined_epoch: 0 }
    }

    fn genesis(admin: &IdentityKey) -> GroupSnapshot {
        let gid = vec![7; 16];
        let mut s = GroupSnapshot {
            group_id: gid.clone(),
            epoch: 0,
            name: "g".into(),
            avatar: None,
            members: vec![member(admin, &gid, ADMIN)],
            parent_hash: vec![0; 32],
            state_hash: vec![],
        };
        s.state_hash = state_hash(&s).to_vec();
        s
    }

    fn commit(by: &IdentityKey, prev: &GroupSnapshot, changes: Vec<GroupChange>) -> GroupCommit {
        let next = apply_changes(prev, &by.public(), prev.epoch + 1, &changes).unwrap();
        let mut c = GroupCommit {
            group_id: prev.group_id.clone(),
            epoch: prev.epoch + 1,
            parent_hash: prev.state_hash.clone(),
            changes,
            created_at_ms: 1,
            state_hash: next.state_hash,
            ..Default::default()
        };
        sign_commit(by, &mut c);
        c
    }

    #[test]
    fn admins_change_anything_members_only_themselves() {
        let (a, b, c) = (IdentityKey::generate(), IdentityKey::generate(), IdentityKey::generate());
        let s0 = genesis(&a);
        let add_b = change(Change::Add(member(&b, &s0.group_id, MEMBER)));
        let c1 = commit(&a, &s0, vec![add_b]);
        let s1 = apply_commit(&s0, &c1).unwrap();
        assert_eq!(s1.members.len(), 2);
        assert_eq!(s1.parent_hash, s0.state_hash);

        // A member can't add, rename or remove others…
        let add_c = change(Change::Add(member(&c, &s0.group_id, MEMBER)));
        for ch in [add_c.clone(), change(Change::Name("x".into())), change(Change::Remove(a.public().to_vec()))] {
            assert!(apply_changes(&s1, &b.public(), 2, &[ch]).is_err());
        }
        // …but may leave.
        assert!(apply_changes(&s1, &b.public(), 2, &[change(Change::Remove(b.public().to_vec()))]).is_ok());
        // A non-member can't commit at all.
        assert!(apply_changes(&s1, &c.public(), 2, &[change(Change::Name("x".into()))]).is_err());
        // The last admin can't leave others without an admin…
        assert!(apply_changes(&s1, &a.public(), 2, &[change(Change::Remove(a.public().to_vec()))]).is_err());
        // …unless it promotes someone in the same commit.
        let promote = change(Change::SetRole(GroupRoleChange { identity_key: b.public().to_vec(), role: ADMIN }));
        assert!(apply_changes(&s1, &a.public(), 2, &[promote, change(Change::Remove(a.public().to_vec()))]).is_ok());
        // A card signed for another group is refused.
        let foreign = GroupMember { card: Some(card(&c, &[9; 16])), ..member(&c, &s0.group_id, MEMBER) };
        assert!(apply_changes(&s1, &a.public(), 2, &[change(Change::Add(foreign))]).is_err());
    }

    #[test]
    fn commits_must_follow_and_hash_right() {
        let (a, b) = (IdentityKey::generate(), IdentityKey::generate());
        let s0 = genesis(&a);
        let c1 = commit(&a, &s0, vec![change(Change::Add(member(&b, &s0.group_id, MEMBER)))]);
        let s1 = apply_commit(&s0, &c1).unwrap();
        // Replayed on the wrong state.
        assert!(apply_commit(&s1, &c1).is_err());
        // Wrong state hash.
        let mut bad_hash = c1.clone();
        bad_hash.state_hash = vec![0; 32];
        assert!(apply_commit(&s0, &bad_hash).is_err());
        // Same changes, same result everywhere.
        assert_eq!(apply_commit(&s0, &c1).unwrap(), s1);
    }

    #[test]
    fn group_size_is_capped() {
        let a = IdentityKey::generate();
        let mut s = genesis(&a);
        let keys: Vec<IdentityKey> = (0..MAX_GROUP_MEMBERS).map(|_| IdentityKey::generate()).collect();
        let adds: Vec<GroupChange> =
            keys.iter().map(|k| change(Change::Add(member(k, &s.group_id, MEMBER)))).collect();
        assert!(apply_changes(&s, &a.public(), 1, &adds).is_err());
        s = apply_changes(&s, &a.public(), 1, &adds[..MAX_GROUP_MEMBERS - 1]).unwrap();
        assert_eq!(s.members.len(), MAX_GROUP_MEMBERS);
        verify_snapshot(&s).unwrap();
    }

    use crate::pass_on::tests::{deliver, group, phone};

    type Key = [u8; 32];

    /// The only group on this phone, as it is there.
    fn at(p: &MeshCore) -> (GroupRow, GroupSnapshot) {
        p.group_tx(|cx| cx.current(cx.db.groups()?.remove(0).id)).unwrap()
    }

    fn state_at(p: &MeshCore, epoch: u64) -> GroupSnapshot {
        let g = at(p).0.id;
        let (_, snap) = p.inner.lock().store.db().group_state_at(g, epoch).unwrap().unwrap();
        GroupSnapshot::decode(snap.as_slice()).unwrap()
    }

    /// `from` hands `to` a snapshot, whether or not that one asked.
    fn hand(from: Key, to: &MeshCore, s: GroupSnapshot) {
        let sync = GroupSync { group_id: s.group_id.clone(), snapshot: Some(s), ..Default::default() };
        to.group_tx(|cx| {
            let c = cx.db.contact_by_identity(&from)?.unwrap();
            cx.on_sync(&c, sync)
        })
        .unwrap();
    }

    /// `s` some epochs on, with `ik` as an admin and without `gone`.
    fn forged(mut s: GroupSnapshot, ik: Key, gone: &[Key]) -> GroupSnapshot {
        s.members.retain(|m| !gone.iter().any(|g| m.identity_key == g));
        s.members.iter_mut().find(|m| m.identity_key == ik).unwrap().role = ADMIN;
        s.epoch += 5;
        s.state_hash = state_hash(&s).to_vec();
        verify_snapshot(&s).unwrap();
        s
    }

    fn notes(p: &MeshCore) -> Vec<String> {
        let all = p.group_messages(at(p).0.id).unwrap().into_iter();
        all.filter_map(|m| if let crate::MessageBody::System(t) = m.body { Some(t) } else { None }).collect()
    }

    /// A member with an app of their own making says that they are an admin,
    /// and that Alice, who is, isn't there any more.
    #[tokio::test]
    async fn no_member_makes_themselves_an_admin() {
        let [a, b, c] = group();
        let [alice, _, carol] = [&a, &b, &c].map(|p| p.identity_key().unwrap());
        for (victim, gone) in [(&b, vec![alice]), (&b, vec![]), (&a, vec![]), (&a, vec![alice])] {
            let before = (at(victim), notes(victim));
            hand(carol, victim, forged(at(&c).1, carol, &gone));
            assert_eq!((at(victim), notes(victim)), before);
        }
    }

    /// Nor does somebody come back who was removed.
    #[tokio::test]
    async fn nobody_brings_themselves_back() {
        let [a, b, c] = group();
        let carol = c.identity_key().unwrap();
        let was = at(&c).1;
        a.remove_group_member(at(&a).0.id, &carol).unwrap();
        deliver(&[&a, &b, &c]);
        assert_eq!(at(&c).0.state, GroupState::Removed);
        let before = at(&b);
        assert!(find(&before.1, &carol).is_none());
        hand(carol, &b, forged(was, carol, &[]));
        assert_eq!(at(&b), before);
    }

    /// Bob was away while Alice changed the group, and gets the outcome from
    /// her in one piece. That means the same for his keys and what he has
    /// queued as each change would have, and he sees what is new.
    #[tokio::test]
    async fn a_snapshot_counts_like_its_commits() {
        let [a, b, c] = group();
        let [alice, bob, carol] = [&a, &b, &c].map(|p| p.identity_key().unwrap());
        let (at_a, at_b) = (at(&a).0.id, at(&b).0.id);
        for p in [&b, &c] {
            p.send_group_text(at(p).0.id, "hi", None).unwrap();
        }
        deliver(&[&a, &b, &c]);
        let session = || b.inner.lock().store.db().megolm_outbound(at_b).unwrap().unwrap();
        let for_carol = || {
            let id = b.inner.lock().store.db().contact_by_identity(&carol).unwrap().unwrap().id;
            // Clearing it again says how much there was.
            b.inner.lock().store.db().outbox_clear_group_member(at_b, id).unwrap()
        };
        let old = session();
        assert!(!old.rotate);

        // Alice removes her, and Bob doesn't hear of it.
        a.remove_group_member(at_a, &carol).unwrap();
        a.rename_group(at_a, "h").unwrap();
        a.set_group_role(at_a, &bob, GroupRole::Admin).unwrap();
        b.send_group_text(at_b, "to Carol too", None).unwrap();
        let seen = notes(&b).len();
        hand(alice, &b, at(&a).1);
        assert_eq!(at(&b).1, at(&a).1);
        assert_eq!(for_carol(), 0, "nothing goes to her any more");
        assert!(session().rotate);
        // They have the same time, so any order will do.
        let mut new = notes(&b).split_off(seen);
        new.sort();
        assert_eq!(
            new,
            ["Carol is no longer in the group", "The group is now called \u{201c}h\u{201d}", "You are now an admin"]
        );
        b.send_group_text(at_b, "without Carol", None).unwrap();
        assert_ne!(session().session_id, old.session_id, "a key that she doesn't have");
        assert_eq!(for_carol(), 0);

        // And Bob himself, out of the group in one step.
        a.remove_group_member(at_a, &bob).unwrap();
        hand(alice, &b, at(&a).1);
        assert_eq!(at(&b).0.state, GroupState::Removed);
        assert!(notes(&b).contains(&"You are no longer in the group".into()));
        assert!(b.inner.lock().store.db().megolm_outbound(at_b).unwrap().is_none());
    }

    /// Put `p` back to `s`, as from a backup, with nothing from after it.
    fn put_back(p: &MeshCore, s: &GroupSnapshot) {
        let g = at(p).0;
        p.group_tx(|cx| {
            cx.rollback(&g, s)?;
            cx.mem.reissue.clear();
            Ok(cx.db.trim_group_commits(g.id, g.epoch + 1, g.epoch)?)
        })
        .unwrap();
        assert_eq!(at(p).1, *s);
    }

    /// Alice, the only admin, made Bob one too. Her phone then breaks, and her
    /// backup is from before that and more than one answer holds. She is still
    /// an admin, so she gets there: the commits tell her that Bob is one.
    #[tokio::test]
    async fn an_old_backup_catches_up() {
        for before in [0, 40] {
            let [a, b, c] = group();
            let (at_a, at_b) = (at(&a).0.id, at(&b).0.id);
            let old = at(&a).1;
            for n in 0..before {
                a.rename_group(at_a, &format!("a{n}")).unwrap();
            }
            a.set_group_role(at_a, &b.identity_key().unwrap(), GroupRole::Admin).unwrap();
            deliver(&[&a, &b, &c]);
            for n in before..50 {
                b.rename_group(at_b, &format!("b{n}")).unwrap();
            }
            deliver(&[&a, &b, &c]);
            assert_eq!(at(&b).1.epoch - old.epoch, 51);

            put_back(&a, &old);
            a.group_tx(|cx| cx.ask_for_missed()).unwrap();
            deliver(&[&a, &b, &c]);
            assert_eq!(at(&a).1, at(&b).1, "{before} changes before Bob was an admin");
        }
    }

    /// Bob is told of a group he thinks he is in that he isn't any more. That
    /// may be true, or not: so it changes nothing, but he hears of it, once.
    /// If he leaves, he can be invited again.
    #[tokio::test]
    async fn an_invite_to_a_group_we_are_in() {
        let [a, b, _c] = group();
        let (alice, bob) = (a.identity_key().unwrap(), b.identity_key().unwrap());
        let at_b = at(&b).0.id;
        let invite = |s: GroupSnapshot| {
            b.group_tx(|cx| {
                let from = cx.db.contact_by_identity(&alice)?.unwrap();
                cx.on_invite(&from, GroupInvite { state: Some(s), ..Default::default() })
            })
            .unwrap();
        };
        let told = || notes(&b).iter().filter(|t| t.starts_with("Alice says you are no longer in this group")).count();
        let before = at(&b);
        a.remove_group_member(at(&a).0.id, &bob).unwrap();
        for _ in 0..3 {
            invite(at(&a).1);
            assert_eq!((at(&b), told()), (before.clone(), 1));
        }
        b.leave_group(at_b).unwrap();
        invite(at(&a).1);
        assert_eq!((at(&b).0.state, told()), (GroupState::Invited, 1));
    }

    /// Dave has just been added when Bob, who hadn't heard of it, changes the
    /// group, and that counts. Alice adds Dave again by herself. What Carol
    /// wrote to him in between still gets there.
    #[tokio::test]
    async fn a_lost_change_loses_no_messages() {
        let ([a, b, c], d) = (group(), phone("Dave", "d"));
        let (at_a, at_b) = (at(&a).0.id, at(&b).0.id);
        a.set_group_role(at_a, &b.identity_key().unwrap(), GroupRole::Admin).unwrap();
        deliver(&[&a, &b, &c]);
        let before = at(&b).1;

        d.add_contact(&a.my_contact_card_qr().unwrap()).unwrap();
        let dave = a.add_contact(&d.my_contact_card_qr().unwrap()).unwrap();
        a.invite_to_group(at_a, &[dave]).unwrap();
        deliver(&[&a, &b, &c, &d]);
        d.accept_group_invite(at(&d).0.id).unwrap();
        deliver(&[&a, &b, &c, &d]);
        assert!([&a, &b, &c, &d].iter().all(|p| at(p).1.members.len() == 4));
        c.send_group_text(at(&c).0.id, "hi Dave", None).unwrap();

        // The change with the smaller hash counts (§5.5.3).
        let first = |p: &MeshCore| p.inner.lock().store.db().applied_commit_at(at_b, before.epoch + 1).unwrap().unwrap().0;
        let added = first(&b);
        for n in 0.. {
            put_back(&b, &before);
            b.rename_group(at_b, &format!("g{n}")).unwrap();
            if first(&b) < added {
                break;
            }
        }
        // Carol hears of all that before her message leaves.
        deliver(&[&b, &a, &c, &d]);
        let now = at(&a).1;
        assert!(now.members.len() == 4 && now.name.starts_with('g') && now.epoch == before.epoch + 2);
        assert!([&b, &c, &d].iter().all(|p| at(p).1 == now));
        let got = d.group_messages(at(&d).0.id).unwrap();
        assert!(got.iter().any(|m| m.body == crate::MessageBody::Text("hi Dave".into())), "{got:?}");
    }

    /// Two admins changed the group at once, and the change that added Carol
    /// lost. She was in it for a moment, and has a key from then.
    #[tokio::test]
    async fn who_a_lost_change_added_gets_nothing_new() {
        let [a, _b, c] = group();
        let carol = c.identity_key().unwrap();
        let g = at(&a).0;
        a.send_group_text(g.id, "hi", None).unwrap();
        let rotate = || a.inner.lock().store.db().megolm_outbound(g.id).unwrap().unwrap().rotate;
        assert!(!rotate());
        let before = state_at(&a, g.epoch - 1);
        assert!(find(&before, &carol).is_none(), "she came last");
        a.group_tx(|cx| cx.rollback(&g, &before)).unwrap();
        assert!(rotate());
        let for_carol = || {
            let id = a.inner.lock().store.db().contact_by_identity(&carol).unwrap().unwrap().id;
            a.inner.lock().store.db().outbox_clear_group_member(g.id, id).unwrap()
        };
        assert!(for_carol() > 0, "what was for her stays");
        a.send_group_text(g.id, "without her", None).unwrap();
        assert!(!rotate(), "under a new key");
        assert_eq!(for_carol(), 0);
    }
}
