//! What happens to a message after it was sent (PROTOCOL.md §5.6): reactions,
//! edits and deleting it for everyone. Also a chat's timer, after which its
//! messages disappear, the photos people send their contacts, and search.
//!
//! Only its author may edit or delete a message, and only for a while: both
//! phones compare the two times the author's phone gave, so a slow delivery
//! doesn't count. A change can overtake the message it is about (sent
//! directly while the message waits in a mailbox); it then waits here.

use std::collections::HashSet;

use mesh_proto::{
    ChatTimer, Delete, Edit, MediaManifest, Mentions, Message, Payload, ProfileUpdate, Reaction, card_features, payload::Body,
};
use mesh_store::{
    ContactId, ContactRow, ContactState, Db, DeliveryStatus, GroupRef, HeldChange, MessageId, MessageKind, MessageRow, US,
};

use crate::core::{Inner, Me, State, card_of, check_direct, enqueue, id16, now_ms, payload, random};
use crate::event::{Event, MessageView};
use crate::groups::Cx;
use crate::mentions::{self, NewMention};
use crate::{CoreError, MeshCore, Result};

/// How long after sending a message its author may still change it.
pub const CHANGE_WINDOW_MS: u64 = 2 * 24 * 3600 * 1000;
/// Longest a message may last before it disappears; the shortest is a minute.
pub const MAX_TIMER_S: u32 = 365 * 24 * 3600;
const MIN_TIMER_S: u32 = 60;
/// Largest photo of a person. It travels inside a payload (≤ 64 KiB).
pub const MAX_PHOTO: usize = 32 * 1024;

/// Longest emoji: a couple with skin tones takes 35 bytes.
const MAX_EMOJI: usize = 64;
/// Changes kept for messages we don't have: this many from one contact, for
/// as long as a mailbox may still hold the message.
const HELD_PER_CONTACT: usize = 200;
const HELD_MS: u64 = 30 * 24 * 3600 * 1000;
/// A file that went out late stays with us this long at least.
const KEEP_FILE_MS: u64 = 3600 * 1000;
/// How far a clock may run ahead for its settings to count as they are.
const DAY_MS: u64 = 24 * 3600 * 1000;
/// Setting: which photo of ours is the current one. Absent if we never had one.
const PHOTO_VERSION: &str = "photo_version";

enum Change {
    /// An emoji, or empty to take the last one back.
    React(String),
    /// What it says now, and whom it means.
    Edit(String, Option<Mentions>),
    Delete,
}

/// The change in a payload, and the message it is about; `None` if the
/// payload is something else.
fn change_in(p: &Payload) -> Result<Option<(MessageId, Change)>> {
    let (id, change) = match &p.body {
        Some(Body::Reaction(r)) => (&r.message_id, Change::React(checked_emoji(&r.emoji)?)),
        Some(Body::Edit(e)) => (&e.message_id, Change::Edit(e.text.clone(), p.mentions.clone())),
        Some(Body::Delete(d)) => (&d.message_id, Change::Delete),
        _ => return Ok(None),
    };
    Ok(Some((id16(id, "changed message_id")?, change)))
}

/// Its field number in `Payload`: one waiting change of each kind is enough.
fn kind_of(c: &Change) -> u32 {
    match c {
        Change::React(_) => 25,
        Change::Edit(..) => 26,
        Change::Delete => 27,
    }
}

/// It is shown next to other people's messages, so nothing one could write
/// words with.
fn checked_emoji(s: &str) -> Result<String> {
    let no_part = |c: char| {
        c.is_control() || c.is_whitespace() || c.is_alphabetic() || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
    };
    if s.len() > MAX_EMOJI || s.chars().any(no_part) {
        return Err(CoreError::Rejected("reaction"));
    }
    Ok(s.to_owned())
}

/// A message's row once it says `text`: a media message's caption, which may
/// be empty. `None` for what has no text.
fn with_text(m: &MessageRow, text: &str) -> Result<Option<Vec<u8>>> {
    Ok(match m.kind {
        MessageKind::Text if !text.trim().is_empty() => Some(text.as_bytes().to_vec()),
        MessageKind::Media => {
            let mut x = MediaManifest::decode(m.body.as_slice())?;
            x.caption = text.to_owned();
            Some(x.encode_to_vec())
        }
        _ => None,
    })
}

fn in_time(m: &MessageRow, at_ms: u64) -> bool {
    at_ms.saturating_sub(m.sent_at_ms) <= CHANGE_WINDOW_MS
}

fn chat_changed(contact: ContactId, group: Option<GroupRef>, message: Option<MessageId>) -> Event {
    Event::ChatChanged { contact: if group.is_some() { 0 } else { contact }, group, message }
}

fn changed(m: &MessageRow) -> Event {
    chat_changed(m.contact_id.unwrap_or(0), m.group, Some(m.id))
}

/// Do to `m` what `who` asked, if it is theirs to ask. Returns whether
/// anything is different now.
fn apply(db: &Db<'_>, who: ContactId, group: Option<GroupRef>, m: &MessageRow, change: &Change, at_ms: u64) -> Result<bool> {
    // They may know the id of a message from another chat.
    let here = match group {
        Some(g) => m.group == Some(g),
        None => m.group.is_none() && m.contact_id == Some(who),
    };
    if !here || !matches!(m.kind, MessageKind::Text | MessageKind::Media) {
        return Ok(false);
    }
    let theirs = !m.outgoing && m.contact_id == Some(who) && in_time(m, at_ms);
    Ok(match change {
        Change::React(emoji) => db.set_reaction(&m.id, who, emoji, at_ms)?,
        Change::Edit(text, who) if theirs => match with_text(m, text)? {
            Some(body) => {
                let who = who.as_ref().filter(|_| group.is_some()).map(|w| mentions::checked(Some(w), text));
                db.edit_message(&m.id, &body, &mentions::stored(who.as_ref()), at_ms)?
            }
            None => false,
        },
        Change::Delete if theirs => db.mark_deleted(&m.id)?,
        Change::Edit(..) | Change::Delete => false,
    })
}

/// Take in what `from` did to a message. False if the payload is no change.
pub(crate) fn take_in(
    db: &Db<'_>,
    from: &ContactRow,
    group: Option<GroupRef>,
    p: &Payload,
    now: u64,
    events: &mut Vec<Event>,
) -> Result<bool> {
    let Some((id, change)) = change_in(p)? else { return Ok(false) };
    match db.message(&id)? {
        Some(m) => {
            // Nothing is shown of a contact we haven't accepted.
            if apply(db, from.id, group, &m, &change, p.sent_at_ms)?
                && (group.is_some() || from.state == ContactState::Accepted)
            {
                events.push(changed(&m));
            }
        }
        None => db.hold_change(
            &HeldChange {
                message_id: id,
                contact: from.id,
                group,
                sent_at_ms: p.sent_at_ms,
                payload: Payload { group: None, ..p.clone() }.encode_to_vec(),
            },
            kind_of(&change),
            now,
            HELD_PER_CONTACT,
        )?,
    }
    Ok(true)
}

/// Message `id` arrived: do to it what was waiting.
pub(crate) fn catch_up(db: &Db<'_>, id: &MessageId) -> Result<()> {
    for held in db.take_changes(id)? {
        let Some(m) = db.message(id)? else { break };
        if let Some((_, change)) = change_in(&Payload::decode(held.payload.as_slice())?)? {
            apply(db, held.contact, held.group, &m, &change, held.sent_at_ms)?;
        }
    }
    Ok(())
}

// ───────────── timers ─────────────

/// The number a chat has in the store: a contact's, or a group's negated.
pub(crate) fn chat_number(contact: ContactId, group: Option<GroupRef>) -> i64 {
    group.map_or(contact, |g| -g)
}

/// How long messages sent to a chat now should last; 0 for good.
pub(crate) fn lasting(db: &Db<'_>, chat: i64) -> Result<u32> {
    Ok(db.timer(chat)?.map_or(0, |(seconds, _)| seconds))
}

/// When a message disappears that lasts `seconds` from `from_ms` on.
pub(crate) fn expiry(seconds: u32, from_ms: u64) -> Option<u64> {
    (seconds > 0).then(|| from_ms + u64::from(seconds.min(MAX_TIMER_S)) * 1000)
}

/// What `expire_after_s` was when a message went out, to send it again.
pub(crate) fn lasted(m: &MessageRow) -> u32 {
    m.expires_at_ms.map_or(0, |t| u32::try_from(t.saturating_sub(m.sent_at_ms) / 1000).unwrap_or(MAX_TIMER_S))
}

/// One of ours goes out. Whoever gets a file still has to fetch its data from
/// us (§8.3), so one that waited until its time was up stays a little longer.
pub(crate) fn leaves(db: &Db<'_>, id: &MessageId, now: u64) -> Result<()> {
    let Some(m) = db.message(id)? else { return Ok(()) };
    let until = now + (u64::from(lasted(&m)) * 1000).min(KEEP_FILE_MS);
    if m.kind == MessageKind::Media && m.expires_at_ms.is_some_and(|at| at < until) {
        db.set_expiry(id, until)?;
    }
    Ok(())
}

/// Whoever joins a group, or restores an old backup, missed when the timer
/// was set. What was written since tells: `seconds` in a message from
/// `sent_at_ms`. In a group, only an admin's.
pub(crate) fn learn_timer(db: &Db<'_>, chat: i64, seconds: u32, sent_at_ms: u64, now: u64) -> Result<()> {
    let news = match db.timer(chat)? {
        None => seconds > 0,
        Some((_, at)) => sent_at_ms >= at && db.timer_in_doubt(chat)?,
    };
    if news && check_timer(seconds).is_ok() {
        db.set_timer(chat, seconds, set_at(sent_at_ms, now))?;
    }
    Ok(())
}

/// When a setting was made, by its author's clock. Not by one that is far
/// ahead: that would make the setting final.
fn set_at(at_ms: u64, now: u64) -> u64 {
    at_ms.min(now + DAY_MS)
}

pub(crate) fn check_timer(seconds: u32) -> Result<u32> {
    if seconds == 0 || (MIN_TIMER_S..=MAX_TIMER_S).contains(&seconds) {
        Ok(seconds)
    } else {
        Err(CoreError::Rejected("how long messages last"))
    }
}

/// "Alice set messages to disappear after 1 day."
pub(crate) fn timer_line(who: &str, seconds: u32) -> String {
    const HOUR: u32 = 3600;
    const DAY: u32 = 24 * HOUR;
    const WEEK: u32 = 7 * DAY;
    if seconds == 0 {
        return format!("{who} turned off disappearing messages");
    }
    let (n, unit) = match seconds {
        s if s % WEEK == 0 => (s / WEEK, "week"),
        s if s % DAY == 0 => (s / DAY, "day"),
        s if s % HOUR == 0 => (s / HOUR, "hour"),
        s => (s.div_ceil(60), "minute"),
    };
    format!("{who} set new messages to disappear after {n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// A line in a 1:1 chat, made here.
fn line(db: &Db<'_>, contact: ContactId, text: String, now: u64) -> Result<()> {
    db.insert_message(&MessageRow {
        id: random(),
        contact_id: Some(contact),
        outgoing: false,
        kind: MessageKind::System,
        body: text.into_bytes(),
        reply_to: None,
        sent_at_ms: now,
        received_at_ms: Some(now),
        status: DeliveryStatus::Read,
        group: None,
        edited_at_ms: None,
        expires_at_ms: None,
        mentions: Vec::new(),
    })?;
    Ok(())
}

/// Someone set a chat's timer at `at_ms`. Returns whether it is another one
/// now; an older setting than ours changes nothing.
pub(crate) fn take_timer(db: &Db<'_>, chat: i64, seconds: u32, at_ms: u64, now: u64) -> Result<bool> {
    let seconds = check_timer(seconds)?;
    let at_ms = set_at(at_ms, now);
    let before = db.timer(chat)?;
    if before.is_some_and(|(_, at)| at > at_ms) {
        return Ok(false);
    }
    // One in doubt may be another one for everybody else.
    let doubt = db.timer_in_doubt(chat)?;
    db.set_timer(chat, seconds, at_ms)?;
    Ok(doubt || before.map_or(0, |(s, _)| s) != seconds)
}

/// We set a chat's timer. Returns what to send, if it is another one now.
/// It is later than the setting before it, also if that was made by a clock
/// that runs ahead: the times are all that tells which one counts.
pub(crate) fn our_timer(db: &Db<'_>, chat: i64, seconds: u32) -> Result<Option<Payload>> {
    let mut p = payload(Body::Timer(ChatTimer { seconds }), None);
    let now = p.sent_at_ms;
    if let Some((_, at)) = db.timer(chat)? {
        p.sent_at_ms = now.max(at + 1);
    }
    Ok(take_timer(db, chat, seconds, p.sent_at_ms, now)?.then_some(p))
}

/// A contact set the timer of our chat with them. It counts, but isn't shown,
/// before we accepted them, just as their messages.
pub(crate) fn on_timer(db: &Db<'_>, c: &ContactRow, seconds: u32, at_ms: u64, now: u64, events: &mut Vec<Event>) -> Result<()> {
    if take_timer(db, c.id, seconds, at_ms, now)? && c.state == ContactState::Accepted {
        line(db, c.id, timer_line(&c.display_name, seconds), now)?;
        events.push(chat_changed(c.id, None, None));
    }
    Ok(())
}

// ───────────── photos ─────────────

fn is_picture(b: &[u8]) -> bool {
    b.starts_with(&[0xFF, 0xD8, 0xFF]) || (b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP"))
}

/// A contact sent their photo; empty means that they have none any more.
/// Returns whether that is new.
pub(crate) fn take_photo(db: &Db<'_>, from: ContactId, photo: &[u8]) -> Result<bool> {
    if photo.is_empty() {
        return Ok(db.set_photo(from, None)?);
    }
    if photo.len() > MAX_PHOTO || !is_picture(photo) {
        return Err(CoreError::Rejected("photo"));
    }
    Ok(db.set_photo(from, Some(photo))?)
}

/// Queue our photo to every contact who hasn't got this one yet. Only people
/// we accepted, and whose app knows what to do with it. True if any.
fn share_photo(db: &Db<'_>, me: &mut Me) -> Result<bool> {
    let Some(version) = db.setting(PHOTO_VERSION)? else { return Ok(false) };
    let photo = db.photo(US)?.unwrap_or_default();
    let mut sent = false;
    for c in db.contacts()? {
        if c.state != ContactState::Accepted || !supports_changes(&c) {
            continue;
        }
        let had = db.photo_sent(c.id)?;
        if had.as_deref() == Some(version.as_str()) {
            continue;
        }
        // Nobody needs to hear that we have no photo, if they never saw one.
        if had.is_some() || !photo.is_empty() {
            let update = ProfileUpdate { photo: Some(photo.clone()), ..Default::default() };
            let r = db.savepoint(|db| enqueue(db, me, &c, payload(Body::Profile(update), None), None));
            if let Err(e) = r {
                tracing::info!(error = %e, contact = c.id, "could not queue our photo");
                continue;
            }
            sent = true;
        }
        db.set_photo_sent(c.id, Some(&version))?;
    }
    Ok(sent)
}

/// A contact may not have our photo after all: a copy on its way to them is
/// gone. They get it again, or hear that there is none any more.
pub(crate) fn share_photo_again(db: &Db<'_>, contact: ContactId) -> Result<()> {
    if db.photo_sent(contact)?.is_some() {
        db.set_photo_sent(contact, Some("0"))?;
    }
    Ok(())
}

fn accepted(db: &Db<'_>) -> Result<HashSet<ContactId>> {
    Ok(db.contacts()?.into_iter().filter(|c| c.state == ContactState::Accepted).map(|c| c.id).collect())
}

/// Whether a contact's app understands what is in this module.
pub(crate) fn supports_changes(c: &ContactRow) -> bool {
    card_of(c).is_ok_and(|card| card.features & card_features::CHANGES != 0)
}

fn require_changes(c: &ContactRow) -> Result<()> {
    check_direct(c)?;
    if supports_changes(c) { Ok(()) } else { Err(CoreError::NoChangeSupport) }
}

impl Inner {
    /// Delete the messages whose time is up. Returns when the next one is due.
    pub(crate) fn expire(&self) -> Option<u64> {
        let now = now_ms();
        let mut st = self.lock();
        let due = st.store.db().next_expiry();
        let next = match due {
            Ok(Some(at)) if at <= now => st.store.write(|db| {
                let chats = db.delete_expired(now)?;
                Ok::<_, CoreError>((chats, db.next_expiry()?))
            }),
            other => other.map(|at| (Vec::new(), at)).map_err(CoreError::from),
        };
        match next {
            Ok((chats, at)) => {
                // Under the lock, so they stay in order with other changes.
                for (contact, group) in chats {
                    let _ = self.events.send(chat_changed(contact.unwrap_or(0), group, None));
                }
                at
            }
            Err(e) => {
                tracing::warn!(error = %e, "deleting expired messages failed");
                None
            }
        }
    }

    /// Part of housekeeping: contacts who don't have our photo yet get it,
    /// and changes nobody waits for go.
    pub(crate) fn tidy_changes(&self, now: u64) {
        let mut st = self.lock();
        let State { store, me, .. } = &mut *st;
        let Some(me) = me.as_mut() else { return };
        let done = store.write(|db| {
            db.prune_held_changes(now.saturating_sub(HELD_MS))?;
            share_photo(db, me)
        });
        drop(st);
        match done {
            Ok(true) => self.wake.notify_one(),
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, "sharing our photo failed"),
        }
    }
}

impl MeshCore {
    /// Change message `id` here with `mine`, and tell the others with `p`.
    fn change(&self, id: &MessageId, p: Payload, mine: impl FnOnce(&Db<'_>, &MessageRow, u64) -> Result<bool>) -> Result<()> {
        let at_ms = p.sent_at_ms;
        let mut events = Vec::new();
        {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                let m = db.message(id)?.ok_or(CoreError::NoSuchMessage)?;
                if !matches!(m.kind, MessageKind::Text | MessageKind::Media) {
                    return Err(CoreError::CannotChange("there is nothing left to change"));
                }
                if !mine(db, &m, at_ms)? {
                    return Ok(());
                }
                match m.group {
                    Some(g) => Cx::new(db, me, groups, &mut events).send_change(g, p)?,
                    None => {
                        let c = db.contact(m.contact_id.ok_or(CoreError::NoSuchContact)?)?.ok_or(CoreError::NoSuchContact)?;
                        require_changes(&c)?;
                        enqueue(db, me, &c, p, None)?;
                    }
                }
                events.push(changed(&m));
                Ok(())
            })?;
            self.emit_all(events);
        }
        self.wake();
        self.retry_held();
        Ok(())
    }

    /// React to a message with an emoji, in place of the last one; an empty
    /// one takes it back.
    pub fn react(&self, id: &MessageId, emoji: &str) -> Result<()> {
        let emoji = checked_emoji(emoji)?;
        let body = Body::Reaction(Reaction { message_id: id.to_vec(), emoji: emoji.clone() });
        self.change(id, payload(body, None), |db, m, at| Ok(db.set_reaction(&m.id, US, &emoji, at)?))
    }

    /// Change what our message says; for media, its caption. Everyone sees
    /// that it was edited.
    pub fn edit(&self, id: &MessageId, text: &str) -> Result<()> {
        self.edit_with(id, text, &[])
    }

    /// [`Self::edit`], with pieces of the text that mean members (§5.5.13).
    /// They replace the ones the message had.
    pub fn edit_with(&self, id: &MessageId, text: &str, mentions: &[NewMention]) -> Result<()> {
        let who = {
            let st = self.inner.lock();
            let me = st.me.as_ref().ok_or(CoreError::NoIdentity)?.ik.public();
            let db = st.store.db();
            match db.message(id)?.and_then(|m| m.group) {
                Some(g) => mentions::ours(&db, &me, g, text, mentions)?,
                None => None,
            }
        };
        let stored = mentions::stored(who.as_ref());
        let means = who.clone().unwrap_or_default().members;
        let body = Body::Edit(Edit { message_id: id.to_vec(), text: text.to_owned() });
        self.change(id, Payload { mentions: who, ..payload(body, None) }, |db, m, at| {
            check_ours(m, at)?;
            let now = with_text(m, text)?.ok_or(CoreError::CannotChange("a message can't be empty"))?;
            // The same words may mean somebody now: a name in a forwarded text
            // didn't. Who has left since is no change.
            let meant = mentions::sent_with(m)?.unwrap_or_default().members;
            let same = now == m.body && means.iter().all(|x| meant.contains(x));
            Ok(!same && db.edit_message(&m.id, &now, &stored, at)?)
        })
    }

    /// Delete our message here and on the phones of everyone who got it.
    /// "This message was deleted" stays in its place.
    pub fn delete_for_everyone(&self, id: &MessageId) -> Result<()> {
        let body = Body::Delete(Delete { message_id: id.to_vec() });
        self.change(id, payload(body, None), |db, m, at| {
            check_ours(m, at)?;
            Ok(db.mark_deleted(&m.id)?)
        })
    }

    /// How long messages last in a chat, in seconds; 0 for good. `chat` is a
    /// contact, or a group's reference negated.
    pub fn timer(&self, chat: i64) -> Result<u32> {
        lasting(&self.inner.lock().store.db(), chat)
    }

    /// Let messages sent from now on, by anyone in the chat, disappear after
    /// `seconds`; 0 keeps them. In a group only admins may.
    pub fn set_timer(&self, chat: i64, seconds: u32) -> Result<()> {
        let seconds = check_timer(seconds)?;
        let mut events = Vec::new();
        {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                if chat < 0 {
                    return Cx::new(db, me, groups, &mut events).set_timer(-chat, seconds);
                }
                let c = db.contact(chat)?.ok_or(CoreError::NoSuchContact)?;
                require_changes(&c)?;
                if let Some(p) = our_timer(db, chat, seconds)? {
                    line(db, chat, timer_line("You", seconds), now_ms())?;
                    enqueue(db, me, &c, p, None)?;
                    events.push(chat_changed(chat, None, None));
                }
                Ok(())
            })?;
            self.emit_all(events);
        }
        self.wake();
        self.retry_held();
        Ok(())
    }

    /// A contact's photo, or ours for 0.
    pub fn photo(&self, of: ContactId) -> Result<Option<Vec<u8>>> {
        Ok(self.inner.lock().store.db().photo(of)?)
    }

    /// Who has a photo; 0 is us. Someone we haven't accepted isn't listed:
    /// what a stranger sends must not show up on its own.
    pub fn with_photo(&self) -> Result<Vec<ContactId>> {
        let st = self.inner.lock();
        let db = st.store.db();
        let shown = accepted(&db)?;
        let mut with = db.with_photo()?;
        with.retain(|c| *c == US || shown.contains(c));
        Ok(with)
    }

    /// Set or remove our photo: a small WebP or JPEG. Every contact we
    /// accepted gets it. People we only share a group with don't.
    pub fn set_my_photo(&self, photo: Option<&[u8]>) -> Result<()> {
        if photo.is_some_and(|p| p.len() > MAX_PHOTO || !is_picture(p)) {
            return Err(CoreError::Rejected("photo"));
        }
        {
            let mut st = self.inner.lock();
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                if db.set_photo(US, photo)? {
                    let version = db.setting(PHOTO_VERSION)?.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + 1;
                    db.set_setting(PHOTO_VERSION, Some(&version.to_string()))?;
                    share_photo(db, me)?;
                }
                Ok::<_, CoreError>(())
            })?;
        }
        self.wake();
        Ok(())
    }

    /// Messages that contain `words`, newest first, in one chat or in all.
    /// Captions and file names count too.
    pub fn search(&self, words: &str, chat: Option<i64>, limit: usize) -> Result<Vec<MessageView>> {
        let words = words.trim().to_lowercase();
        if words.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let st = self.inner.lock();
        let db = st.store.db();
        let shown = accepted(&db)?;
        let mut found = Vec::new();
        db.scan_messages(|m| {
            let visible = m.group.is_some() || m.contact_id.is_some_and(|c| shown.contains(&c));
            let here = chat.is_none_or(|c| c == chat_number(m.contact_id.unwrap_or(0), m.group));
            if visible && here && says(&m).to_lowercase().contains(&words) {
                found.push(m);
            }
            found.len() < limit
        })?;
        found.into_iter().map(|m| crate::media::view(&db, m)).collect()
    }

    /// The newest message of a 1:1 chat, and how many are unread.
    pub fn chat_state(&self, contact: ContactId) -> Result<(Option<MessageView>, u32)> {
        let st = self.inner.lock();
        let db = st.store.db();
        let last = db.last_message(contact)?.map(|m| crate::media::view(&db, m)).transpose()?;
        Ok((last, db.unread_count(contact)?))
    }

    /// Keep a chat at the top of the list. This phone only, like the archive.
    pub fn set_pinned(&self, chat: i64, pinned: bool) -> Result<()> {
        self.with_chat(chat, |db| db.set_pinned(chat, pinned.then(now_ms)))
    }

    /// The pinned chats, the last one pinned first.
    pub fn pinned(&self) -> Result<Vec<i64>> {
        Ok(self.inner.lock().store.db().pinned()?)
    }

    pub fn set_archived(&self, chat: i64, archived: bool) -> Result<()> {
        self.with_chat(chat, |db| {
            if archived {
                db.set_pinned(chat, None)?;
            }
            db.set_archived(chat, archived)
        })
    }

    pub fn archived(&self) -> Result<Vec<i64>> {
        Ok(self.inner.lock().store.db().archived()?)
    }

    /// Run `f` if there is such a chat.
    fn with_chat(&self, chat: i64, f: impl FnOnce(&Db<'_>) -> mesh_store::Result<()>) -> Result<()> {
        self.inner.lock().store.write(|db| {
            if chat < 0 {
                db.group(-chat)?.ok_or(CoreError::NoSuchGroup)?;
            } else {
                db.contact(chat)?.ok_or(CoreError::NoSuchContact)?;
            }
            Ok(f(db)?)
        })
    }
}

fn check_ours(m: &MessageRow, now: u64) -> Result<()> {
    if !m.outgoing {
        return Err(CoreError::CannotChange("only your own messages can be changed"));
    }
    if !in_time(m, now) {
        return Err(CoreError::CannotChange("messages can be changed for two days after sending"));
    }
    Ok(())
}

fn says(m: &MessageRow) -> String {
    match m.kind {
        MessageKind::Media => {
            MediaManifest::decode(m.body.as_slice()).map(|x| format!("{}\n{}", x.caption, x.file_name)).unwrap_or_default()
        }
        _ => String::from_utf8_lossy(&m.body).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mesh_store::Store;

    use super::*;
    use crate::core::Config;
    use crate::MessageBody;

    fn core(name: &str, key: u8) -> MeshCore {
        let store = Store::open_in_memory(&[key; 32]).unwrap();
        let core = MeshCore::open(store, Arc::new(crate::transport::Offline), Config::default()).unwrap();
        core.add_node("/ip4/203.0.113.7/udp/4001/quic-v1/p2p/12D3KooWLRPJAA5o6Z6nYVWDNKN1wFC6ZhnL6p2bXW2t7ZKGRjvm").unwrap();
        core.create_identity(name).unwrap();
        core
    }

    /// Take everything out of the outbox, in order.
    fn queued(from: &MeshCore) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let st = from.inner.lock();
            let db = st.store.db();
            let Some(h) = db.outbox_heads().unwrap().into_iter().next() else { return out };
            db.outbox_remove(h.seq).unwrap();
            out.push(h.envelope);
        }
    }

    fn deliver(from: &MeshCore, to: &MeshCore) {
        for e in queued(from) {
            to.receive(&e).unwrap();
        }
    }

    fn introduced() -> (MeshCore, MeshCore, ContactId, ContactId) {
        let (alice, bob) = (core("Alice", 1), core("Bob", 2));
        let bob_id = alice.add_contact(&bob.my_contact_card_qr().unwrap()).unwrap();
        let alice_id = bob.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        (alice, bob, bob_id, alice_id)
    }

    /// Bob may delete neither Alice's messages nor his own old ones, and a
    /// message that was already read by its id elsewhere stays out of reach.
    #[tokio::test]
    async fn only_the_author_and_only_for_a_while() {
        let (alice, bob, bob_id, alice_id) = introduced();
        let id = alice.send_text(bob_id, "mine", None).unwrap();
        deliver(&alice, &bob);
        assert!(matches!(bob.delete_for_everyone(&id), Err(CoreError::CannotChange(_))));
        assert!(matches!(bob.edit(&id, "yours"), Err(CoreError::CannotChange(_))));

        // An app that sends it anyway gets nowhere.
        let from_bob = |body: Body, at_ms: u64| {
            let st = alice.inner.lock();
            let db = st.store.db();
            let c = db.contact(bob_id).unwrap().unwrap();
            let p = Payload { sent_at_ms: at_ms, ..payload(body, None) };
            let mut events = Vec::new();
            assert!(take_in(&db, &c, None, &p, now_ms(), &mut events).unwrap());
            events.len()
        };
        let delete = |id: &MessageId| Body::Delete(Delete { message_id: id.to_vec() });
        assert_eq!(from_bob(delete(&id), now_ms()), 0);
        assert_eq!(alice.message(&id).unwrap().unwrap().body, MessageBody::Text("mine".into()));

        // His own: in time, and too late.
        let his = bob.send_text(alice_id, "his", None).unwrap();
        deliver(&bob, &alice);
        let sent = alice.message(&his).unwrap().unwrap().sent_at_ms;
        assert_eq!(from_bob(delete(&his), sent + CHANGE_WINDOW_MS + 1), 0);
        assert_eq!(from_bob(delete(&his), sent + CHANGE_WINDOW_MS), 1);
        assert_eq!(alice.message(&his).unwrap().unwrap().body, MessageBody::Deleted);
        // There is nothing left to react to.
        assert_eq!(from_bob(Body::Reaction(Reaction { message_id: his.to_vec(), emoji: "👍".into() }), sent), 0);
        assert!(matches!(alice.react(&his, "👍"), Err(CoreError::CannotChange(_))));
    }

    /// Deleted while the message still lies in a mailbox: it never shows.
    #[tokio::test]
    async fn a_change_can_overtake_its_message() {
        let (alice, bob, bob_id, _) = introduced();
        let gone = alice.send_text(bob_id, "sent too soon", None).unwrap();
        let edited = alice.send_text(bob_id, "teh typo", None).unwrap();
        let slow = queued(&alice);
        alice.delete_for_everyone(&gone).unwrap();
        alice.edit(&edited, "the typo").unwrap();
        alice.react(&edited, "🙈").unwrap();
        deliver(&alice, &bob);
        for e in slow {
            bob.receive(&e).unwrap();
        }
        assert_eq!(bob.message(&gone).unwrap().unwrap().body, MessageBody::Deleted);
        let m = bob.message(&edited).unwrap().unwrap();
        assert_eq!((m.body, m.edited), (MessageBody::Text("the typo".into()), true));
        assert_eq!(m.reactions.iter().map(|r| r.emoji.as_str()).collect::<Vec<_>>(), ["🙈"]);
    }

    #[tokio::test]
    async fn an_older_app_is_not_asked() {
        let (alice, _bob, bob_id, _) = introduced();
        let id = alice.send_text(bob_id, "hi", None).unwrap();
        {
            // As if Bob's card came from an older app.
            let st = alice.inner.lock();
            let db = st.store.db();
            let c = db.contact(bob_id).unwrap().unwrap();
            let mut signed = mesh_proto::SignedContactCard::decode(c.card.as_slice()).unwrap();
            let mut card = card_of(&c).unwrap();
            card.features = card_features::GROUPS;
            signed.card = card.encode_to_vec();
            db.update_contact_card(bob_id, &signed.encode_to_vec(), c.card_issued_at, "Bob").unwrap();
        }
        queued(&alice);
        for r in [alice.react(&id, "👍"), alice.edit(&id, "ho"), alice.delete_for_everyone(&id), alice.set_timer(bob_id, 3600)] {
            assert!(matches!(r, Err(CoreError::NoChangeSupport)), "{r:?}");
        }
        assert_eq!(alice.message(&id).unwrap().unwrap().body, MessageBody::Text("hi".into()), "nor is it changed here");
        assert!(queued(&alice).is_empty());
    }

    #[tokio::test]
    async fn a_timer_holds_for_both_sides() {
        let (alice, bob, bob_id, alice_id) = introduced();
        assert!(alice.set_timer(bob_id, 5).is_err(), "too short to read");
        alice.set_timer(bob_id, 86_400).unwrap();
        let a = alice.send_text(bob_id, "until tomorrow", None).unwrap();
        deliver(&alice, &bob);
        assert_eq!(bob.timer(alice_id).unwrap(), 86_400);
        let b = bob.send_text(alice_id, "me too", None).unwrap();
        deliver(&bob, &alice);
        for (core, id) in [(&alice, &a), (&alice, &b), (&bob, &a), (&bob, &b)] {
            let m = core.message(id).unwrap().unwrap();
            let from = if m.outgoing { m.sent_at_ms } else { m.received_at_ms.unwrap() };
            assert_eq!(m.expires_at_ms, Some(from + 86_400_000));
        }
        let lines = |c: &MeshCore, chat| -> Vec<String> {
            let all = c.messages(chat).unwrap().into_iter();
            all.filter_map(|m| if let MessageBody::System(t) = m.body { Some(t) } else { None }).collect()
        };
        assert_eq!(lines(&alice, bob_id), ["You set new messages to disappear after 1 day"]);
        assert_eq!(lines(&bob, alice_id), ["Alice set new messages to disappear after 1 day"]);
        assert!(bob.first_incoming(alice_id).unwrap().is_some_and(|m| m.id == a), "a line isn't a message from her");
        assert_eq!(bob.chat_state(alice_id).unwrap().1, 1, "nor does it count as unread");

        bob.set_timer(alice_id, 0).unwrap();
        deliver(&bob, &alice);
        assert_eq!(alice.timer(bob_id).unwrap(), 0);
        let c = alice.send_text(bob_id, "stays", None).unwrap();
        assert_eq!(alice.message(&c).unwrap().unwrap().expires_at_ms, None);

        // Time passes: what arrived goes, what still waits for Bob doesn't.
        alice.set_timer(bob_id, 3600).unwrap();
        let waiting = alice.send_text(bob_id, "when you're back", None).unwrap();
        {
            let st = alice.inner.lock();
            let due = st.store.db().delete_expired(now_ms() + 90_000_000).unwrap();
            assert_eq!(due, [(Some(bob_id), None)]);
        }
        assert!(alice.message(&b).unwrap().is_none());
        assert!(alice.message(&waiting).unwrap().is_some() && alice.message(&c).unwrap().is_some());

        // The last setting counts, also after one from a clock that runs ahead.
        deliver(&alice, &bob);
        for (core, chat) in [(&alice, bob_id), (&bob, alice_id)] {
            core.inner.lock().store.db().set_timer(chat, 3600, now_ms() + 600_000).unwrap();
        }
        bob.set_timer(alice_id, 60).unwrap();
        deliver(&bob, &alice);
        assert_eq!(alice.timer(bob_id).unwrap(), 60);
    }

    #[tokio::test]
    async fn messages_tell_what_the_timer_is() {
        let alice = core("Alice", 1);
        let st = alice.inner.lock();
        let db = st.store.db();
        let now = 1_000_000;
        let known = |chat| db.timer(chat).unwrap();
        learn_timer(&db, 1, 0, 500, now).unwrap();
        learn_timer(&db, 1, 5, 500, now).unwrap();
        assert_eq!(known(1), None, "nothing to learn");
        learn_timer(&db, 1, 3600, 500, now).unwrap();
        assert_eq!(known(1), Some((3600, 500)));
        learn_timer(&db, 1, 60, 600, now).unwrap();
        assert_eq!(known(1), Some((3600, 500)), "whoever wrote that may not have heard yet");
        assert!(take_timer(&db, 1, 0, 550, now).unwrap(), "set after the message, though both arrive now");

        // Unless we are the ones who may not have heard.
        db.doubt_timer(None).unwrap();
        learn_timer(&db, 1, 3600, 540, now).unwrap();
        assert_eq!(known(1), Some((0, 550)), "an old message");
        learn_timer(&db, 1, 60, 700, now).unwrap();
        assert_eq!(known(1), Some((60, 700)));
        learn_timer(&db, 1, 3600, 800, now).unwrap();
        assert_eq!(known(1), Some((60, 700)), "no doubt any more");
        db.doubt_timer(Some(1)).unwrap();
        assert!(our_timer(&db, 1, 60).unwrap().is_some(), "the others may have another one");
        assert!(our_timer(&db, 1, 60).unwrap().is_none());
    }

    /// Whoever gets a file late still has to fetch it from us.
    #[tokio::test]
    async fn a_file_that_leaves_late_stays_a_little() {
        let (alice, _bob, bob_id, _) = introduced();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.pdf");
        std::fs::write(&file, [7; 1000]).unwrap();
        alice.set_timer(bob_id, 86_400).unwrap();
        let id = alice.send_media(bob_id, &file, "application/pdf", crate::MediaMeta::default()).unwrap();
        let text = alice.send_text(bob_id, "that was all of it", None).unwrap();
        let st = alice.inner.lock();
        let db = st.store.db();
        let goes = |id: &MessageId| db.message(id).unwrap().unwrap().expires_at_ms.unwrap();
        let (file_goes, text_goes) = (goes(&id), goes(&text));
        leaves(&db, &id, file_goes - 80_000_000).unwrap();
        assert_eq!(goes(&id), file_goes, "in time");
        for id in [&id, &text] {
            leaves(&db, id, file_goes + 500_000_000).unwrap();
        }
        assert_eq!((goes(&id), goes(&text)), (file_goes + 503_600_000, text_goes));
    }

    #[tokio::test]
    async fn photos_reach_accepted_contacts_once() {
        let (alice, bob, bob_id, alice_id) = introduced();
        deliver(&alice, &bob);
        let photo = [b"RIFF\0\0\0\0WEBP".as_slice(), &[7; 500]].concat();
        assert!(alice.set_my_photo(Some(b"no picture")).is_err());
        let large = [photo.as_slice(), &[7; MAX_PHOTO]].concat();
        assert!(alice.set_my_photo(Some(&large)).is_err());
        alice.set_my_photo(Some(&photo)).unwrap();
        deliver(&alice, &bob);
        assert_eq!(bob.photo(alice_id).unwrap().as_deref(), Some(photo.as_slice()));
        assert_eq!((bob.with_photo().unwrap(), alice.with_photo().unwrap()), (vec![alice_id], vec![0]));
        alice.inner.tidy_changes(now_ms());
        assert!(queued(&alice).is_empty(), "once is enough");

        alice.set_my_photo(None).unwrap();
        deliver(&alice, &bob);
        assert_eq!(bob.photo(alice_id).unwrap(), None);
        assert_eq!(alice.photo(bob_id).unwrap(), None);

        // Blocking someone throws away what was on its way to them.
        alice.set_my_photo(Some(&photo)).unwrap();
        alice.block_contact(bob_id).unwrap();
        alice.unblock_contact(bob_id).unwrap();
        alice.inner.tidy_changes(now_ms());
        deliver(&alice, &bob);
        assert_eq!(bob.photo(alice_id).unwrap().as_deref(), Some(photo.as_slice()));
    }

    #[test]
    fn reactions_are_emoji() {
        for ok in ["👍", "❤️", "👩🏽‍❤️‍💋‍👨🏿", "1️⃣", ""] {
            assert!(checked_emoji(ok).is_ok(), "{ok}");
        }
        for no in ["buy now", "ok", "\u{202E}", "👍\n"] {
            assert!(checked_emoji(no).is_err(), "{no:?}");
        }
        assert!(checked_emoji(&"👍".repeat(20)).is_err());
    }

    #[test]
    fn timer_lines_read_well() {
        assert_eq!(timer_line("You", 0), "You turned off disappearing messages");
        assert_eq!(timer_line("Bob", 3600), "Bob set new messages to disappear after 1 hour");
        assert_eq!(timer_line("Bob", 28 * 86_400), "Bob set new messages to disappear after 4 weeks");
        assert_eq!(timer_line("Bob", 90), "Bob set new messages to disappear after 2 minutes");
    }
}
