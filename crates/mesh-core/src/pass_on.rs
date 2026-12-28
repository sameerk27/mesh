//! Groups without a node (PROTOCOL.md §5.5.7): members pass envelopes on for
//! those who can't reach each other.
//!
//! A phone lets in only its owner's contacts, and not every member of a group
//! is one. Without a mailbox either, an envelope for such a member goes to
//! somebody in between, as a `GroupForward`. Whoever added a member is their
//! contact, so that is who we ask first. Only the member can open the
//! envelope; it is sealed for them before it leaves, as for a mailbox.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use mesh_crypto::MAX_PAYLOAD;
use mesh_proto::{
    ContactCard, Envelope, GroupForward, GroupRole, Message, PROTOCOL_VERSION, SignedGroupCard, card_features,
    payload::Body,
};
use mesh_store::{ContactRow, ContactState, Db, GroupRef, MessageId, OutboxRow};

use crate::core::{Me, card_of, now_ms, payload, route_of, seal_next};
use crate::transport::Route;
use crate::{CoreError, MeshCore, Result};

/// How many members may take an envelope on after the first one.
const HOPS: u32 = 3;
/// The most we keep for others: for each member who asks, and in total.
const MAX_FROM_ONE: u64 = 16 * 1024 * 1024;
const MAX_FROM_ALL: u64 = 64 * 1024 * 1024;
/// The largest envelope we pass on: a full payload, and what sealing adds.
const MAX_ENVELOPE: usize = MAX_PAYLOAD + 4096;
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
/// contact, or a mailbox. It may still turn out not to work ([`try_others`]).
pub(crate) fn reachable(db: &Db<'_>, g: GroupRef, c: &ContactRow) -> Result<bool> {
    Ok(match c.state {
        ContactState::Accepted => true,
        ContactState::Blocked => false,
        ContactState::Request | ContactState::GroupPeer => {
            let card = match group_card(db, g, &c.identity_key)? {
                Some(card) => card,
                None => card_of(c)?, // no longer in the group
            };
            !card.mailboxes.is_empty()
        }
    })
}

/// Who can pass an envelope on to `member` of `g`, best first: whoever added
/// them, as those two are contacts, or who added that one, and so on; then who
/// added us, and at last any admin. Not `asker`, who couldn't do it
/// themselves. At most `most`, and only those we reach ourselves.
fn between(
    db: &Db<'_>,
    me: &[u8; 32],
    g: GroupRef,
    member: &[u8; 32],
    asker: Option<&[u8; 32]>,
    most: usize,
) -> Result<Vec<ContactRow>> {
    let mut order: Vec<[u8; 32]> = Vec::new();
    let mut at = *member;
    while let Some(by) = db.group_adder(g, &at)? {
        if order.contains(&by) {
            break;
        }
        order.push(by);
        at = by;
    }
    order.extend(db.group_adder(g, me)?);
    order.extend(db.group_members(g)?.iter().filter(|m| m.role == GroupRole::Admin as i32).map(|m| m.identity_key));
    let mut found: Vec<ContactRow> = Vec::new();
    for ik in &order {
        if found.len() >= most {
            break;
        }
        if ik == me || ik == member || Some(ik) == asker || found.iter().any(|c| c.identity_key == *ik) {
            continue;
        }
        let Some(card) = group_card(db, g, ik)? else { continue };
        let Some(c) = db.contact_by_identity(ik)? else { continue };
        let able = knows_how(&card) || c.state == ContactState::Accepted && card_of(&c).is_ok_and(|own| knows_how(&own));
        if able && reachable(db, g, &c)? {
            found.push(c);
        }
    }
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
    Ok(between(db, me, g, member, asker, 1)?.pop())
}

/// Encrypt `envelope`, which is for `member`, for the one who passes it on.
fn wrap(db: &Db<'_>, me: &mut Me, g: GroupRef, hop: &ContactRow, member: &[u8; 32], envelope: Vec<u8>, hops: u32) -> Result<Vec<u8>> {
    let group_id = db.group(g)?.ok_or(CoreError::NoSuchGroup)?.group_id.to_vec();
    let f = GroupForward { group_id, to: member.to_vec(), envelope, hops };
    Ok(seal_next(db, me, hop, Some(g), payload(Body::GroupForward(f), None))?.0)
}

/// Queue an envelope sealed for member `c` of `g`: for them, or for somebody
/// who passes it on if we can't reach them.
pub(crate) fn queue(
    db: &Db<'_>,
    me: &mut Me,
    g: GroupRef,
    c: &ContactRow,
    message_id: Option<&MessageId>,
    envelope: Vec<u8>,
) -> Result<()> {
    if !reachable(db, g, c)?
        && let Some(hop) = next_hop(db, &me.ik.public(), g, &c.identity_key, None)?
    {
        let wrapped = wrap(db, me, g, &hop, &c.identity_key, envelope, HOPS)?;
        db.push_forward(hop.id, c.id, g, message_id, &wrapped, now_ms())?;
        return Ok(());
    }
    // With nobody in between it waits, until one of us adds the other.
    db.push_outbox_to(c.id, Some(g), message_id, &envelope, now_ms())?;
    Ok(())
}

/// We don't get through to a member, although we thought we would: they are
/// offline, or don't have us as a contact (any more). Give a copy of all that
/// waits for them to somebody who may reach them sooner. Returns whether
/// there is somebody.
pub(crate) fn try_others(db: &Db<'_>, me: &mut Me, row: &OutboxRow) -> Result<bool> {
    let Some(c) = db.contact(row.contact_id)? else { return Ok(false) };
    let mut hops: HashMap<GroupRef, Option<ContactRow>> = HashMap::new();
    let mut copied = false;
    for waiting in db.outbox_group_waiting(c.id)? {
        let Some(g) = waiting.group else { continue };
        let hop = match hops.entry(g) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => {
                // An invite is for somebody who isn't in the group yet.
                let member = db.group_member(g, &c.identity_key)?.is_some() || db.group_adder(g, &c.identity_key)?.is_some();
                new.insert(if member { next_hop(db, &me.ik.public(), g, &c.identity_key, None)? } else { None })
            }
        };
        let Some(hop) = hop else { continue };
        let wrapped = wrap(db, me, g, hop, &c.identity_key, waiting.envelope.clone(), HOPS)?;
        db.push_copy(hop.id, &waiting, g, &wrapped, now_ms())?;
        copied |= waiting.seq == row.seq;
    }
    Ok(copied)
}

/// `from` asks us to pass an envelope on to `member` of `g`. Both are in the
/// group, or were until recently.
pub(crate) fn pass_on(db: &Db<'_>, me: &mut Me, g: GroupRef, from: &ContactRow, member: &ContactRow, f: GroupForward) -> Result<()> {
    if f.envelope.len() > MAX_ENVELOPE || Envelope::decode(f.envelope.as_slice())?.version != PROTOCOL_VERSION {
        return Err(CoreError::Rejected("envelope to pass on"));
    }
    let size = f.envelope.len() as u64;
    let (from_one, from_all) = db.passed_on_bytes(from.id)?;
    if from_one + size > MAX_FROM_ONE || from_all + size > MAX_FROM_ALL {
        return Err(CoreError::Rejected("too much waits here to be passed on"));
    }
    if !reachable(db, g, member)? {
        let hops = f.hops.min(HOPS);
        let next = if hops > 0 {
            next_hop(db, &me.ik.public(), g, &member.identity_key, Some(&from.identity_key))?
        } else {
            None
        };
        if let Some(hop) = next {
            let wrapped = wrap(db, me, g, &hop, &member.identity_key, f.envelope, hops - 1)?;
            db.push_passed_on(from.id, member.id, Some(hop.id), g, &wrapped, now_ms())?;
            return Ok(());
        }
        if member.state == ContactState::Blocked {
            return Ok(());
        }
    }
    db.push_passed_on(from.id, member.id, None, g, &f.envelope, now_ms())?;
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
        between(&db, &me, g, &author.identity_key, None, MAX_HELPERS)?
            .iter()
            .filter(|c| c.state == ContactState::Accepted) // the others' phones don't let us in
            .map(route_of)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mesh_store::Store;

    use super::*;
    use crate::core::{Config, State, enqueue_via};
    use crate::transport::Offline;

    /// A phone without a node.
    fn phone(name: &str, letter: &str) -> MeshCore {
        let store = Store::open_in_memory(&[1; 32]).unwrap();
        let core = MeshCore::open(store, Arc::new(Offline), Config::default()).unwrap();
        core.create_identity(name).unwrap();
        core.set_device_onion(Some(&format!("/onion3/{}:4001", letter.repeat(56)))).unwrap();
        core
    }

    /// Take the next envelope out of the outbox, with whom it goes to.
    fn next(from: &MeshCore) -> Option<([u8; 32], Vec<u8>)> {
        let st = from.inner.lock();
        let db = st.store.db();
        let head = db.outbox_heads().unwrap().into_iter().next()?;
        db.outbox_remove(head.seq).unwrap();
        Some((db.contact(head.contact_id).unwrap().unwrap().identity_key, head.envelope))
    }

    /// Hand over all that waits anywhere, until nothing does.
    fn deliver(phones: &[&MeshCore]) {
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
    fn group() -> [MeshCore; 3] {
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
        let mut st = a.inner.lock();
        let State { store, me, .. } = &mut *st;
        let me = me.as_mut().unwrap();
        store
            .write(|db| {
                let g = db.groups()?.remove(0).id;
                let (bob, carol) = (db.contact_by_identity(&bob)?.unwrap(), db.contact_by_identity(&carol)?.unwrap());
                let mut take = |from: &ContactRow, to: &ContactRow, size: usize| {
                    let f = GroupForward { envelope: envelope(size), hops: HOPS, ..Default::default() };
                    pass_on(db, me, g, from, to, f).is_ok()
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
}
