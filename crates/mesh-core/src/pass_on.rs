//! Groups without a node (PROTOCOL.md §5.5.7): members pass envelopes on for
//! those who can't reach each other.
//!
//! A phone lets in only its owner's contacts, and not every member of a group
//! is one. Without a mailbox either, an envelope for such a member goes to
//! somebody in between, as a `GroupForward`. Whoever added a member is their
//! contact, so that is who we ask first. Only the member can open the
//! envelope; it is sealed for them before it leaves, as for a mailbox.
//!
//! The outbox always has the envelope for the member itself. Whoever is in
//! between gets a copy, wrapped for them, from [`hand_out`]. So we can still
//! get through to the member first, or ask somebody else instead. The entry
//! goes once somebody has a copy who is sure to have a way to the member.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use mesh_crypto::MAX_PAYLOAD;
use mesh_proto::{
    ContactCard, Envelope, GroupForward, GroupRole, Message, PROTOCOL_VERSION, SignedGroupCard, card_features,
    payload::Body,
};
use mesh_store::{ContactId, ContactRow, ContactState, Db, GroupLine, GroupRef, GroupState, MessageId, OutboxRow};

use crate::core::{Me, card_of, payload, route_of, seal_next};
use crate::groups::{invite_key, was_member};
use crate::transport::Route;
use crate::{CoreError, MeshCore, Result};

/// How many members may take an envelope on after the first one.
const HOPS: u32 = 3;
/// The most we keep for others: for each member who asks, and in total.
const MAX_FROM_ONE: u64 = 16 * 1024 * 1024;
const MAX_FROM_ALL: u64 = 64 * 1024 * 1024;
/// The largest envelope we pass on: a full payload, and what sealing adds.
const MAX_ENVELOPE: usize = MAX_PAYLOAD + 4096;
/// How many copies wait for one contact at a time: of ours, and of what each
/// member asked us to pass on. They are on our ratchet with that contact, so
/// what we write to them waits behind these.
const COPIES: usize = 4;
/// Members to ask for a photo that its sender can't give us.
const MAX_HELPERS: usize = 3;

/// Whether an app takes a group card without a mailbox and passes envelopes on.
pub(crate) fn knows_how(card: &ContactCard) -> bool {
    card.features & card_features::PASS_ON != 0
}

/// A member's card in `g`, if they are in it.
pub(crate) fn group_card(db: &Db<'_>, g: GroupRef, ik: &[u8; 32]) -> Result<Option<ContactCard>> {
    let Some(m) = db.group_member(g, ik)? else { return Ok(None) };
    let signed = SignedGroupCard::decode(m.card.as_slice())?;
    Ok(Some(ContactCard::decode(signed.card.as_slice())?))
}

/// Whether we have a way to `c` ourselves: their phone, as they are our
/// contact, or a mailbox. It may still turn out not to work ([`Db::missed`]).
pub(crate) fn reachable(db: &Db<'_>, g: GroupRef, c: &ContactRow) -> Result<bool> {
    Ok(match c.state {
        ContactState::Accepted => true,
        ContactState::Blocked => false,
        ContactState::Request | ContactState::GroupPeer => {
            // The same cards as in `Inner::route`.
            let last = db.group(g)?.map(|g| crate::groups::last_card(db, &g, &c.identity_key)).transpose()?.flatten();
            let card = match last {
                Some(signed) => ContactCard::decode(SignedGroupCard::decode(signed.as_slice())?.card.as_slice())?,
                None if c.state == ContactState::GroupPeer => card_of(c)?,
                None => return Ok(false),
            };
            !card.mailboxes.is_empty()
        }
    })
}

/// Everybody that `ik` came to `g` through, nearest first: who added them, who
/// added that one, and so on, as long as they are all still in the group.
fn added_through(db: &Db<'_>, g: GroupRef, ik: &[u8; 32]) -> Result<Vec<[u8; 32]>> {
    let mut found = Vec::new();
    let mut at = *ik;
    while let Some(by) = db.group_adder(g, &at)? {
        if by == *ik || found.contains(&by) || db.group_member(g, &by)?.is_none() {
            break;
        }
        found.push(by);
        at = by;
    }
    Ok(found)
}

/// The members between us and `member` of `g`, best first. Whoever added a
/// member is their contact, so these have a way to `member`, step by step.
/// None if somebody on the way has left. What others can do, we don't know.
fn on_the_way(db: &Db<'_>, me: &[u8; 32], g: GroupRef, member: &[u8; 32]) -> Result<Vec<[u8; 32]>> {
    let mut theirs = added_through(db, g, member)?;
    // They came through us: whoever is beyond would only ask us.
    if let Some(i) = theirs.iter().position(|ik| ik == me) {
        theirs.truncate(i);
        return Ok(theirs);
    }
    let ours = added_through(db, g, me)?;
    if !ours.iter().any(|ik| ik == member || theirs.contains(ik)) {
        return Ok(Vec::new());
    }
    for ik in ours {
        if ik != *member && !theirs.contains(&ik) {
            theirs.push(ik);
        }
    }
    Ok(theirs)
}

/// Whether the member who took `copy` is sure to have a way to whom it is for.
pub(crate) fn gets_through(db: &Db<'_>, me: &[u8; 32], copy: &OutboxRow) -> Result<bool> {
    let (Some(hop), Some(to), Some(g)) = (db.contact(copy.contact_id)?, db.contact(copy.recipient())?, copy.group)
    else {
        return Ok(false);
    };
    Ok(on_the_way(db, me, g, &to.identity_key)?.contains(&hop.identity_key))
}

/// Who may be able to pass an envelope on to `member` of `g`, best first:
/// those [`on_the_way`], others that one of us came through, and at last any
/// admin. Those we couldn't reach lately come after the others. Not `asker`,
/// who couldn't do it themselves, and only those we have a way to ourselves.
fn between(
    db: &Db<'_>,
    me: &[u8; 32],
    g: GroupRef,
    member: &[u8; 32],
    asker: Option<&[u8; 32]>,
) -> Result<Vec<ContactRow>> {
    let mut order = on_the_way(db, me, g, member)?;
    order.extend(added_through(db, g, member)?);
    order.extend(added_through(db, g, me)?);
    order.extend(db.group_members(g)?.iter().filter(|m| m.role == GroupRole::Admin as i32).map(|m| m.identity_key));
    let (mut found, mut missed): (Vec<ContactRow>, Vec<ContactRow>) = (Vec::new(), Vec::new());
    for ik in &order {
        if ik == me || ik == member || Some(ik) == asker || found.iter().chain(&missed).any(|c| c.identity_key == *ik) {
            continue;
        }
        let Some(card) = group_card(db, g, ik)? else { continue };
        let Some(c) = db.contact_by_identity(ik)? else { continue };
        let able = knows_how(&card) || c.state == ContactState::Accepted && card_of(&c).is_ok_and(|own| knows_how(&own));
        if able && reachable(db, g, &c)? {
            if db.missed(c.id)? { missed.push(c) } else { found.push(c) }
        }
    }
    found.append(&mut missed);
    Ok(found)
}

/// The best of [`between`], if there is anybody.
pub(crate) fn next_hop(
    db: &Db<'_>,
    me: &[u8; 32],
    g: GroupRef,
    member: &[u8; 32],
    asker: Option<&[u8; 32]>,
) -> Result<Option<ContactRow>> {
    Ok(between(db, me, g, member, asker)?.into_iter().next())
}

/// Who should get a copy of what waits in `line`, if anybody has to: a member
/// we have no way to, or a contact of ours whom we couldn't reach lately. If
/// somebody `took` it already who may not get through, only somebody who does.
fn helper(db: &Db<'_>, me: &[u8; 32], line: &GroupLine, took: bool) -> Result<Option<ContactRow>> {
    let (Some(c), Some(g)) = (db.contact(line.member)?, db.group(line.group)?) else { return Ok(None) };
    let asker = match line.passed_from {
        Some(id) => db.contact(id)?.map(|c| c.identity_key),
        None => None,
    };
    if line.passed_from.is_none() {
        // Only members pass on, and only between members. So an invite goes
        // directly, also to somebody who was in the group before, and so does
        // our answer to one.
        let ours = matches!(g.state, GroupState::Joined | GroupState::Left | GroupState::Removed);
        let invited = db.group_member(g.id, &c.identity_key)?.is_none()
            && db.setting(&invite_key(g.id, &c.identity_key))?.is_some();
        if !ours || invited || !was_member(db, &g, &c.identity_key)? {
            return Ok(None);
        }
    }
    // What we keep for others stays here if the member is our contact. It
    // would only wander from one to the next while the member is offline.
    if reachable(db, g.id, &c)? && (line.passed_from.is_some() || !db.missed(c.id)?) {
        return Ok(None);
    }
    let mut found = between(db, me, g.id, &c.identity_key, asker.as_ref())?;
    if took {
        let sure = on_the_way(db, me, g.id, &c.identity_key)?;
        found.retain(|c| sure.contains(&c.identity_key));
    }
    Ok(found.into_iter().next())
}

/// See to it that all that waits for a member we don't get through to has a
/// copy with somebody in between, a few at a time. `busy` are the contacts we
/// are sending to right now.
pub(crate) fn hand_out(db: &Db<'_>, me: &mut Me, busy: &HashSet<ContactId>, now: u64) -> Result<()> {
    let ik = me.ik.public();
    // Whoever had copies waiting may be out of reach, and somebody else not.
    for (hop, line) in db.outbox_copies_stuck()? {
        if !busy.contains(&hop)
            && let Some(better) = helper(db, &ik, &line, false)?
            && better.id != hop
            && !db.missed(better.id)?
        {
            db.outbox_take_back(hop, &line)?;
        }
    }
    db.outbox_ask_again(now)?;

    let mut helpers: HashMap<(GroupLine, bool), Option<ContactRow>> = HashMap::new();
    let mut copies: HashMap<(ContactId, Option<ContactId>), usize> = HashMap::new();
    for (seq, line, took) in db.outbox_group_waiting()? {
        let hop = match helpers.entry((line, took)) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => new.insert(helper(db, &ik, &line, took)?),
        };
        let Some(c) = hop else { continue };
        let waiting = match copies.entry((c.id, line.passed_from)) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => new.insert(db.outbox_copies_waiting(c.id, line.passed_from)?),
        };
        if *waiting >= COPIES {
            continue;
        }
        match db.savepoint(|db| copy(db, me, c, seq, now)) {
            Ok(true) => *waiting += 1,
            Ok(false) => {}
            Err(e) => {
                tracing::info!(error = %e, "could not give a copy to another member");
                *hop = None;
            }
        }
    }
    Ok(())
}

/// Give `hop` a copy of entry `seq`. Returns `false` if it may go no further.
fn copy(db: &Db<'_>, me: &mut Me, hop: &ContactRow, seq: i64, now: u64) -> Result<bool> {
    let Some(row) = db.outbox_entry(seq)? else { return Ok(false) };
    let Some(g) = row.group else { return Ok(false) };
    let hops = match row.passed_from {
        None => HOPS,
        Some(_) if row.hops == 0 => return Ok(false),
        Some(_) => row.hops - 1,
    };
    let group_id = db.group(g)?.ok_or(CoreError::NoSuchGroup)?.group_id.to_vec();
    let to = db.contact(row.contact_id)?.ok_or(CoreError::NoSuchContact)?.identity_key.to_vec();
    let f = GroupForward { group_id, to, envelope: row.envelope.clone(), hops };
    let (wrapped, _) = seal_next(db, me, hop, Some(g), payload(Body::GroupForward(f), None))?;
    db.push_copy(hop.id, &row, &wrapped, now)?;
    Ok(true)
}

/// `from` asks us to pass an envelope on to `member` of `g`. Both are in the
/// group, or were until recently.
pub(crate) fn pass_on(
    db: &Db<'_>,
    me: &[u8; 32],
    g: GroupRef,
    from: &ContactRow,
    member: &ContactRow,
    f: GroupForward,
    now: u64,
) -> Result<()> {
    if f.envelope.len() > MAX_ENVELOPE || Envelope::decode(f.envelope.as_slice())?.version != PROTOCOL_VERSION {
        return Err(CoreError::Rejected("envelope to pass on"));
    }
    let size = f.envelope.len() as u64;
    let (from_one, from_all) = db.passed_on_bytes(from.id)?;
    if from_one + size > MAX_FROM_ONE || from_all + size > MAX_FROM_ALL {
        return Err(CoreError::Rejected("too much waits here to be passed on"));
    }
    let hops = f.hops.min(HOPS);
    // We don't write to somebody we blocked. Others may.
    if member.state == ContactState::Blocked
        && (hops == 0 || next_hop(db, me, g, &member.identity_key, Some(&from.identity_key))?.is_none())
    {
        return Ok(());
    }
    // With nobody further on it waits, until one of us adds the member.
    db.push_passed_on(from.id, member.id, g, hops, &f.envelope, now)?;
    Ok(())
}

impl MeshCore {
    /// Whose phones may have the photo in a group message, besides its
    /// sender's: those the message may have come through, if they have loaded
    /// it themselves (§5.5.8).
    pub(crate) fn chunk_helpers(&self, id: &MessageId) -> Result<Vec<Route>> {
        let st = self.inner.lock();
        let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?.ik.public();
        let db = st.store.db();
        let Some(m) = db.message(id)? else { return Ok(Vec::new()) };
        let (Some(g), Some(author)) = (m.group, m.contact_id) else { return Ok(Vec::new()) };
        let Some(author) = db.contact(author)? else { return Ok(Vec::new()) };
        between(&db, &me, g, &author.identity_key, None)?
            .iter()
            .filter(|c| c.state == ContactState::Accepted) // the others' phones don't let us in
            .take(MAX_HELPERS)
            .map(route_of)
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use mesh_store::Store;

    use super::*;
    use crate::core::{Config, State, enqueue_via, now_ms};
    use crate::transport::{Delivery, Offline};

    /// A phone without a node.
    pub(crate) fn phone(name: &str, letter: &str) -> MeshCore {
        let store = Store::open_in_memory(&[1; 32]).unwrap();
        let core = MeshCore::open(store, Arc::new(Offline), Config::default()).unwrap();
        core.create_identity(name).unwrap();
        core.set_device_onion(Some(&format!("/onion3/{}:4001", letter.repeat(56)))).unwrap();
        core
    }

    /// Send the next envelope, as the outbox worker does: only a contact's
    /// phone takes one. Returns it, with whom it goes to.
    fn next(from: &MeshCore) -> Option<([u8; 32], Vec<u8>)> {
        from.inner.hand_out(&HashSet::new(), now_ms());
        let (head, ik) = from.inner.outbox_heads().into_iter().find_map(|h| {
            let c = from.inner.lock().store.db().contact(h.contact_id).unwrap().unwrap();
            (c.state == ContactState::Accepted).then_some((h, c.identity_key))
        })?;
        from.inner.on_send_result(&head, None, Ok(Delivery::Direct), Duration::ZERO, true);
        Some((ik, head.envelope))
    }

    /// Hand over all that waits anywhere, until nothing does.
    pub(crate) fn deliver(phones: &[&MeshCore]) {
        let mut any = true;
        while any {
            any = false;
            for from in phones {
                while let Some((ik, envelope)) = next(from) {
                    any = true;
                    let to = phones.iter().find(|p| p.identity_key() == Some(ik)).unwrap();
                    to.receive(&envelope).unwrap();
                }
            }
        }
    }

    /// Alice's group with Bob and Carol, who have only her as a contact.
    pub(crate) fn group() -> [MeshCore; 3] {
        let all = [phone("Alice", "a"), phone("Bob", "b"), phone("Carol", "c")];
        let [a, b, c] = &all;
        let mut ids = Vec::new();
        for p in [b, c] {
            p.add_contact(&a.my_contact_card_qr().unwrap()).unwrap();
            ids.push(a.add_contact(&p.my_contact_card_qr().unwrap()).unwrap());
        }
        a.create_group("g", &ids).unwrap();
        deliver(&[a, b, c]);
        for p in [b, c] {
            p.accept_group_invite(p.groups().unwrap()[0].id).unwrap();
            deliver(&[a, b, c]);
        }
        assert!([a, b, c].iter().all(|p| p.groups().unwrap()[0].member_count == 3));
        all
    }

    fn envelope(size: usize) -> Vec<u8> {
        Envelope { version: PROTOCOL_VERSION, sealed: vec![7; size] }.encode_to_vec()
    }

    /// `from` asks `hop` to pass `envelope` on to `to`.
    fn ask(from: &MeshCore, hop: &MeshCore, to: [u8; 32], envelope: Vec<u8>) {
        let hop_ik = hop.identity_key().unwrap();
        {
            let mut st = from.inner.lock();
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().unwrap();
            store
                .write(|db| {
                    let g = db.groups()?.remove(0);
                    let c = db.contact_by_identity(&hop_ik)?.unwrap();
                    let f = GroupForward { group_id: g.group_id.to_vec(), to: to.to_vec(), envelope, hops: HOPS };
                    enqueue_via(db, me, &c, Some(g.id), payload(Body::GroupForward(f), None), None)
                })
                .unwrap();
        }
        while let Some((ik, envelope)) = next(from) {
            assert_eq!(ik, hop_ik);
            hop.receive(&envelope).unwrap();
        }
    }

    /// What this phone has to pass on, and to whom.
    fn waiting(p: &MeshCore) -> Vec<([u8; 32], Vec<u8>)> {
        let st = p.inner.lock();
        let db = st.store.db();
        let rows = db.outbox_heads().unwrap().into_iter().filter(|r| r.passed_from.is_some());
        rows.map(|r| (db.contact(r.contact_id).unwrap().unwrap().identity_key, r.envelope)).collect()
    }

    #[tokio::test]
    async fn passes_on_between_members_only() {
        let [a, b, c] = group();
        let carol = c.identity_key().unwrap();
        let sealed = envelope(100);
        // To somebody who isn't in the group, to Bob himself, to Alice, and
        // something that is no envelope.
        ask(&b, &a, [9; 32], sealed.clone());
        ask(&b, &a, b.identity_key().unwrap(), sealed.clone());
        ask(&b, &a, a.identity_key().unwrap(), sealed.clone());
        ask(&b, &a, carol, b"not an envelope".to_vec());
        assert!(waiting(&a).is_empty());
        ask(&b, &a, carol, sealed.clone());
        assert_eq!(waiting(&a), [(carol, sealed)], "as it came");
    }

    #[tokio::test]
    async fn keeps_only_so_much_for_others() {
        let [a, b, c] = group();
        let (bob, carol) = (b.identity_key().unwrap(), c.identity_key().unwrap());
        let me = a.identity_key().unwrap();
        let mut st = a.inner.lock();
        st.store
            .write(|db| {
                let g = db.groups()?.remove(0).id;
                let (bob, carol) = (db.contact_by_identity(&bob)?.unwrap(), db.contact_by_identity(&carol)?.unwrap());
                let take = |from: &ContactRow, to: &ContactRow, size: usize| {
                    let f = GroupForward { envelope: envelope(size), hops: HOPS, ..Default::default() };
                    pass_on(db, &me, g, from, to, f, 1).is_ok()
                };
                assert!(!take(&bob, &carol, MAX_ENVELOPE), "too large");
                let taken = (0..1000).take_while(|_| take(&bob, &carol, MAX_PAYLOAD)).count() as u64;
                let len = envelope(MAX_PAYLOAD).len() as u64;
                assert_eq!(taken, 1 + (MAX_FROM_ONE - len) / (len + 512));
                assert!(take(&carol, &bob, MAX_PAYLOAD), "each has their own share");
                Ok::<_, CoreError>(())
            })
            .unwrap();
    }

    /// What we write to a contact waits behind only a few copies, however
    /// much there is for others to get through them.
    #[tokio::test]
    async fn only_a_few_copies_wait_at_a_time() {
        let [a, b, c] = group();
        let g = b.groups().unwrap()[0].id;
        let texts: Vec<String> = (0..10).map(|k| format!("{k}")).collect();
        for text in &texts {
            b.send_group_text(g, text, None).unwrap();
        }
        b.inner.hand_out(&HashSet::new(), now_ms());
        b.inner.hand_out(&HashSet::new(), now_ms());
        let alice = b.contacts().unwrap()[0].id;
        assert_eq!(b.inner.lock().store.db().outbox_copies_waiting(alice, None).unwrap(), COPIES);

        deliver(&[&a, &b, &c]);
        for p in [&a, &c] {
            let got = p.group_messages(p.groups().unwrap()[0].id).unwrap();
            let mut got: Vec<String> = got
                .into_iter()
                .filter_map(|m| match m.body {
                    crate::MessageBody::Text(t) => Some(t),
                    _ => None,
                })
                .collect();
            got.sort(); // some were written in the same millisecond
            assert_eq!(got, texts);
        }
        assert!([&a, &b, &c].iter().all(|p| p.outbox_len().unwrap() == 0), "nothing is left");
    }

    /// An invite isn't between members: it waits for whom it is for, even when
    /// somebody else can be reached.
    #[tokio::test]
    async fn invites_go_directly() {
        let [a, b, c] = group();
        let g = a.groups().unwrap()[0].id;
        // Bob can pass on for Alice: he is an admin, too.
        a.set_group_role(g, &b.identity_key().unwrap(), GroupRole::Admin).unwrap();
        let dave = phone("Dave", "d");
        let dave = a.add_contact(&dave.my_contact_card_qr().unwrap()).unwrap();
        a.invite_to_group(g, &[dave]).unwrap();

        let id_of = |p: &MeshCore| {
            let ik = p.identity_key().unwrap();
            a.inner.lock().store.db().contact_by_identity(&ik).unwrap().unwrap().id
        };
        let (bob, carol) = (id_of(&b), id_of(&c));
        let copies_without = |missed: ContactId| {
            a.inner.lock().store.db().set_missed(missed, true).unwrap();
            a.inner.hand_out(&HashSet::new(), now_ms());
            a.inner.lock().store.db().outbox_copies_waiting(bob, None).unwrap()
        };
        assert_eq!(copies_without(dave), 0, "not in the group yet");
        assert!(copies_without(carol) > 0, "she is, and is to hear of Bob's new role");

        // Nor is she any longer once she has to be invited again.
        a.remove_group_member(g, &c.identity_key().unwrap()).unwrap();
        a.invite_to_group(g, &[carol]).unwrap();
        a.inner.lock().store.db().outbox_drop_forwards(bob, None).unwrap();
        assert_eq!(copies_without(carol), 0);
    }

    /// Alice blocked Carol. What Bob asks her to pass on to Carol she gives to
    /// somebody else, or nobody.
    #[tokio::test]
    async fn we_go_to_nobody_we_blocked() {
        let [a, b, c] = group();
        let id_of = |p: &MeshCore| {
            let ik = p.identity_key().unwrap();
            a.inner.lock().store.db().contact_by_identity(&ik).unwrap().unwrap().id
        };
        let (bob, carol) = (id_of(&b), id_of(&c));
        a.block_contact(carol).unwrap();
        let g = a.groups().unwrap()[0].id;
        let head = {
            let st = a.inner.lock();
            let db = st.store.db();
            let seq = db.push_passed_on(bob, carol, g, HOPS, &envelope(100), 1).unwrap();
            db.outbox_entry(seq).unwrap().unwrap()
        };
        assert!(a.inner.route(&head).is_none());
    }

    /// Whoever asks to be our contact chose the addresses in their card. Until
    /// we accept them we connect to none of those: that would show them ours.
    #[tokio::test]
    async fn we_dont_go_where_a_request_says() {
        const NODE: &str = "/dns4/node.example/udp/4001/quic-v1/p2p/12D3KooWExample";
        let [a, b, c] = group();
        let carol = c.identity_key().unwrap();
        // Carol gets a mailbox, one inbox in it for the group and others for
        // her contacts.
        c.add_node(NODE).unwrap();
        c.group_tx(|cx| cx.refresh_own_group_cards()).unwrap();
        deliver(&[&a, &b, &c]);
        let g = b.groups().unwrap()[0].id;
        let row = |ik: &[u8; 32]| b.inner.lock().store.db().contact_by_identity(ik).unwrap().unwrap();
        let of_group = group_card(&b.inner.lock().store.db(), g, &carol).unwrap().unwrap();
        assert_eq!(of_group.mailboxes.len(), 1);
        assert_eq!(row(&carol).state, ContactState::GroupPeer);

        // She scans Bob's code, and so does Dave, whom he doesn't know.
        let d = phone("Dave", "d");
        d.add_node(NODE).unwrap();
        for p in [&c, &d] {
            let id = p.add_contact(&b.my_contact_card_qr().unwrap()).unwrap();
            p.establish_session(id, None).unwrap();
        }
        deliver(&[&a, &b, &c, &d]);
        for p in [&c, &d] {
            let c = row(&p.identity_key().unwrap());
            let card = card_of(&c).unwrap();
            assert_eq!(c.state, ContactState::Request);
            assert!(!card.locator_secret.is_empty() && !card.device_addrs.is_empty() && !card.mailboxes.is_empty());
            let route = b.contact_route(c.id).unwrap();
            assert_eq!((route.locator_secret, route.device_addrs, route.mailboxes), (None, vec![], vec![]));
        }

        // What goes to Carol for the group still does, and only to her inbox
        // for it: also once she is no longer in it, as she has to hear that.
        let head = |ik: &[u8; 32]| {
            let c = row(ik);
            let st = b.inner.lock();
            let db = st.store.db();
            let alice = db.contact_by_identity(&a.identity_key().unwrap()).unwrap().unwrap().id;
            let seq = db.push_passed_on(alice, c.id, g, HOPS, &envelope(100), 1).unwrap();
            db.outbox_entry(seq).unwrap().unwrap()
        };
        let head = head(&carol);
        for there in [true, false] {
            if !there {
                a.remove_group_member(a.groups().unwrap()[0].id, &carol).unwrap();
                deliver(&[&a, &b, &c, &d]);
            }
            assert_eq!(group_card(&b.inner.lock().store.db(), g, &carol).unwrap().is_some(), there);
            let route = b.inner.route(&head).unwrap();
            assert_eq!((route.locator_secret, route.device_addrs), (None, vec![]));
            assert_eq!(route.mailboxes, of_group.mailboxes);
        }

        // Accepted, he goes to all of it.
        let id = row(&carol).id;
        b.accept_contact(id).unwrap();
        let route = b.contact_route(id).unwrap();
        assert!(route.locator_secret.is_some() && !route.device_addrs.is_empty());
        assert!(!route.mailboxes.is_empty() && route.mailboxes != of_group.mailboxes);
    }

    /// Alice added Bob and Carol, and Carol somebody else.
    #[tokio::test]
    async fn who_is_sure_to_get_through() {
        let [a, ..] = group();
        let st = a.inner.lock();
        let db = st.store.db();
        let g = db.groups().unwrap().remove(0).id;
        let me = st.me.as_ref().unwrap().ik.public();
        let others: Vec<[u8; 32]> = db.group_members(g).unwrap().iter().map(|m| m.identity_key).filter(|ik| *ik != me).collect();
        let (bob, carol) = (others[0], others[1]);
        let way = |from: &[u8; 32], to: &[u8; 32]| on_the_way(&db, from, g, to).unwrap();
        assert_eq!(way(&bob, &carol), [me], "Alice knows both");
        assert!(way(&me, &carol).is_empty(), "they would only ask Alice");
        assert!(way(&bob, &me).is_empty());
        // Somebody who isn't in the group (any more), whom Carol added.
        db.set_group_adder(g, &[9; 32], &carol).unwrap();
        assert_eq!(way(&me, &[9; 32]), [carol]);
        assert_eq!(way(&bob, &[9; 32]), [carol, me]);
        assert_eq!(way(&[9; 32], &bob), [me, carol]);
        // Whoever added this one has left.
        db.set_group_adder(g, &[8; 32], &[9; 32]).unwrap();
        assert!(way(&me, &[8; 32]).is_empty());
    }
}
