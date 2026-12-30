//! What is added to messages and chats later (PROTOCOL.md §5.6): reactions,
//! edits, deletions for everyone, timers, photos, and what the user pinned or
//! put in the archive. Who may do what is mesh-core's business.

use rusqlite::{OptionalExtension, params};

use crate::Result;
use crate::db::{Db, MESSAGE_COLS, finish_message, message_row};
use crate::types::*;

/// Settings keys, each followed by a chat: a contact's id, or a group's
/// negated, as for drafts.
const PINNED: &str = "pinned.";
const ARCHIVED: &str = "archived.";
/// `<seconds>:<when it was set, ms>`, then `?` while it may be outdated.
const TIMER: &str = "timer.";
/// Followed by a contact's id: which of our photos they were sent.
const PHOTO_SENT: &str = "photo_sent.";

/// Not one of ours that somebody still gets from us: queued (0) or failed (5),
/// kept for another try, or a file being copied (1) to their mailbox.
const LEFT: &str = "(outgoing = 0 OR (status NOT IN (0, 5)
    AND NOT EXISTS (SELECT 1 FROM outbox WHERE outbox.message_id = messages.id)
    AND NOT EXISTS (SELECT 1 FROM media WHERE media.message_id = messages.id AND media.upload = 1)))";

/// Whose photo: [`US`] or a contact's.
pub const US: ContactId = 0;

impl Db<'_> {
    // ───────────── reactions, edits, deletions ─────────────

    /// `contact`'s reaction to a message ([`US`] for our own); an empty
    /// `emoji` takes it back. An older one than we have changes nothing.
    pub fn set_reaction(&self, id: &MessageId, contact: ContactId, emoji: &str, at_ms: u64) -> Result<bool> {
        Ok(self.conn.execute(
            "INSERT INTO reactions (message_id, contact_id, emoji, at_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(message_id, contact_id) DO UPDATE SET emoji = excluded.emoji, at_ms = excluded.at_ms
             WHERE excluded.at_ms >= reactions.at_ms",
            params![id, contact, emoji, at_ms],
        )? == 1)
    }

    /// The reactions to a message, oldest first.
    pub fn reactions(&self, id: &MessageId) -> Result<Vec<ReactionRow>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT contact_id, emoji FROM reactions WHERE message_id = ?1 AND emoji != '' ORDER BY at_ms, contact_id",
        )?;
        let rows = stmt.query_map([id], |r| Ok(ReactionRow { contact: r.get(0)?, emoji: r.get(1)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Replace what a message says and whom it means, unless a later edit already did.
    pub fn edit_message(&self, id: &MessageId, body: &[u8], mentions: &[u8], at_ms: u64) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE messages SET body = ?2, edited_at_ms = ?3, mentions = ?6
             WHERE id = ?1 AND ifnull(edited_at_ms, 0) <= ?3 AND kind IN (?4, ?5)",
            params![id, body, at_ms, MessageKind::Text.code(), MessageKind::Media.code(), mentions],
        )? == 1)
    }

    /// Its author deleted a message for everyone: only the fact that there
    /// was one stays, so a late copy doesn't bring it back. False if it is
    /// already so, or a system line.
    pub fn mark_deleted(&self, id: &MessageId) -> Result<bool> {
        // One of ours that never left has nothing to wait for any more: as
        // queued or failed it would show as unsent, and never disappear.
        let gone = self.conn.execute(
            "UPDATE messages SET kind = ?2, body = x'', reply_to = NULL, edited_at_ms = NULL, mentions = x'',
                 status = CASE WHEN status IN (?5, ?6) THEN ?7 ELSE status END
             WHERE id = ?1 AND kind IN (?3, ?4)",
            params![
                id,
                MessageKind::Deleted.code(),
                MessageKind::Text.code(),
                MessageKind::Media.code(),
                DeliveryStatus::Queued.code(),
                DeliveryStatus::Failed.code(),
                DeliveryStatus::Sent.code(),
            ],
        )? == 1;
        if gone {
            // Copies that haven't left yet don't need to.
            self.conn.execute("DELETE FROM outbox WHERE message_id = ?1", [id])?;
            self.conn.execute("DELETE FROM media WHERE message_id = ?1", [id])?;
            self.conn.execute("DELETE FROM chunks WHERE message_id = ?1", [id])?;
            self.conn.execute("DELETE FROM reactions WHERE message_id = ?1", [id])?;
        }
        Ok(gone)
    }

    /// Keep a change to a message we don't have (yet). `kind` tells changes
    /// apart: of one kind, only the author's latest is kept. At most
    /// `per_contact` from one contact; the oldest go.
    pub fn hold_change(&self, c: &HeldChange, kind: u32, since_ms: u64, per_contact: usize) -> Result<()> {
        self.conn.execute(
            "INSERT INTO held_changes (message_id, contact_id, kind, group_ref, sent_at_ms, since_ms, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(message_id, contact_id, kind) DO UPDATE SET group_ref = excluded.group_ref,
                 sent_at_ms = excluded.sent_at_ms, since_ms = excluded.since_ms, payload = excluded.payload
             WHERE excluded.sent_at_ms >= held_changes.sent_at_ms",
            params![c.message_id, c.contact, kind, c.group, c.sent_at_ms, since_ms, c.payload],
        )?;
        self.conn.execute(
            "DELETE FROM held_changes WHERE contact_id = ?1 AND (message_id, kind) IN (
                 SELECT message_id, kind FROM held_changes WHERE contact_id = ?1
                 ORDER BY since_ms DESC, message_id, kind LIMIT -1 OFFSET ?2)",
            params![c.contact, per_contact as i64],
        )?;
        Ok(())
    }

    /// Take what waited for a message, in the order it was sent.
    pub fn take_changes(&self, id: &MessageId) -> Result<Vec<HeldChange>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT message_id, contact_id, group_ref, sent_at_ms, payload FROM held_changes
             WHERE message_id = ?1 ORDER BY sent_at_ms, kind",
        )?;
        let out = stmt
            .query_map([id], |r| {
                Ok(HeldChange {
                    message_id: r.get(0)?,
                    contact: r.get(1)?,
                    group: r.get(2)?,
                    sent_at_ms: r.get(3)?,
                    payload: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !out.is_empty() {
            self.conn.execute("DELETE FROM held_changes WHERE message_id = ?1", [id])?;
        }
        Ok(out)
    }

    /// Forget changes whose message never came.
    pub fn prune_held_changes(&self, min_since_ms: u64) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM held_changes WHERE since_ms < ?1", [min_since_ms])?)
    }

    // ───────────── messages that disappear ─────────────

    /// How long a chat's messages last, in seconds (0: for good), and when
    /// that was set. `None` if nobody ever set it.
    pub fn timer(&self, chat: i64) -> Result<Option<(u32, u64)>> {
        Ok(self.setting(&format!("{TIMER}{chat}"))?.and_then(|v| {
            let (seconds, at) = v.trim_end_matches('?').split_once(':')?;
            Some((seconds.parse().ok()?, at.parse().ok()?))
        }))
    }

    /// The timer of `chat`, or of all, may have changed without our noticing.
    /// It stays until somebody tells, or [`Db::set_timer`].
    pub fn doubt_timer(&self, chat: Option<i64>) -> Result<()> {
        self.conn.execute(
            "UPDATE settings SET value = value || '?'
             WHERE substr(key, 1, length(?1)) = ?1 AND (?2 IS NULL OR key = ?1 || ?2) AND value NOT LIKE '%?'",
            params![TIMER, chat],
        )?;
        Ok(())
    }

    pub fn timer_in_doubt(&self, chat: i64) -> Result<bool> {
        Ok(self.setting(&format!("{TIMER}{chat}"))?.is_some_and(|v| v.ends_with('?')))
    }

    pub fn set_timer(&self, chat: i64, seconds: u32, at_ms: u64) -> Result<()> {
        self.set_setting(&format!("{TIMER}{chat}"), Some(&format!("{seconds}:{at_ms}")))
    }

    /// Delete the messages whose time is up, as [`Db::delete_message`] does.
    /// Not ours that haven't left yet: whoever is out of reach for longer
    /// than that would never get them. Returns the chats they were in.
    pub fn delete_expired(&self, now_ms: u64) -> Result<Vec<(Option<ContactId>, Option<GroupRef>)>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT id, contact_id, group_ref FROM messages WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= ?1 AND {LEFT}"
        ))?;
        let due = stmt
            .query_map([now_ms], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<(MessageId, Option<ContactId>, Option<GroupRef>)>>>()?;
        let mut chats = Vec::new();
        for (id, contact, group) in due {
            self.delete_message(&id)?;
            // In a group the author doesn't tell which chat it is.
            let chat = (if group.is_some() { None } else { contact }, group);
            if !chats.contains(&chat) {
                chats.push(chat);
            }
        }
        Ok(chats)
    }

    /// Let a message disappear at another time than it was going to.
    pub fn set_expiry(&self, id: &MessageId, at_ms: u64) -> Result<()> {
        self.conn.execute("UPDATE messages SET expires_at_ms = ?2 WHERE id = ?1", params![id, at_ms])?;
        Ok(())
    }

    /// When the next message's time is up.
    pub fn next_expiry(&self) -> Result<Option<u64>> {
        Ok(self
            .conn
            .prepare_cached(&format!("SELECT min(expires_at_ms) FROM messages WHERE expires_at_ms IS NOT NULL AND {LEFT}"))?
            .query_row([], |r| r.get(0))?)
    }

    // ───────────── the chats list ─────────────

    /// The latest message of a 1:1 chat.
    pub fn last_message(&self, contact: ContactId) -> Result<Option<MessageRow>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {MESSAGE_COLS} FROM messages WHERE contact_id = ?1 AND group_ref IS NULL
                     ORDER BY sent_at_ms DESC, id DESC LIMIT 1"
                ),
                [contact],
                message_row,
            )
            .optional()?
            .map(finish_message)
            .transpose()
    }

    /// Unread incoming messages in a 1:1 chat.
    pub fn unread_count(&self, contact: ContactId) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM messages WHERE contact_id = ?1 AND group_ref IS NULL AND outgoing = 0 AND status != ?2",
            params![contact, DeliveryStatus::Read.code()],
            |r| r.get(0),
        )?)
    }

    /// Pin a chat to the top of the list, since `at_ms`; `None` unpins it.
    pub fn set_pinned(&self, chat: i64, at_ms: Option<u64>) -> Result<()> {
        self.set_setting(&format!("{PINNED}{chat}"), at_ms.map(|t| t.to_string()).as_deref())
    }

    /// The pinned chats, the last one pinned first.
    pub fn pinned(&self) -> Result<Vec<i64>> {
        let mut chats: Vec<(u64, i64)> =
            self.settings_by_chat(PINNED)?.into_iter().map(|(chat, at)| (at.parse().unwrap_or(0), chat)).collect();
        chats.sort_unstable_by(|a, b| b.cmp(a));
        Ok(chats.into_iter().map(|(_, chat)| chat).collect())
    }

    pub fn set_archived(&self, chat: i64, archived: bool) -> Result<()> {
        self.set_setting(&format!("{ARCHIVED}{chat}"), archived.then_some("1"))
    }

    pub fn archived(&self) -> Result<Vec<i64>> {
        Ok(self.settings_by_chat(ARCHIVED)?.into_iter().map(|(chat, _)| chat).collect())
    }

    /// Everything kept about a chat besides its messages: its draft, its
    /// timer, and where the user put it.
    pub fn forget_chat(&self, chat: i64) -> Result<()> {
        self.set_draft(chat, None)?;
        for key in [PINNED, ARCHIVED, TIMER] {
            self.set_setting(&format!("{key}{chat}"), None)?;
        }
        Ok(())
    }

    /// Go through text and media messages of every chat, newest first, until
    /// `f` returns false. For search: no index holds what they say.
    pub fn scan_messages(&self, mut f: impl FnMut(MessageRow) -> bool) -> Result<()> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {MESSAGE_COLS} FROM messages INDEXED BY messages_by_time WHERE kind IN (?1, ?2) ORDER BY sent_at_ms DESC"
        ))?;
        let rows = stmt.query_map(params![MessageKind::Text.code(), MessageKind::Media.code()], message_row)?;
        for row in rows {
            if !f(finish_message(row?)?) {
                break;
            }
        }
        Ok(())
    }

    // ───────────── photos ─────────────

    /// A person's photo ([`US`] for our own).
    pub fn photo(&self, who: ContactId) -> Result<Option<Vec<u8>>> {
        Ok(self.conn.query_row("SELECT image FROM photos WHERE contact_id = ?1", [who], |r| r.get(0)).optional()?)
    }

    /// Returns whether it is another one than before.
    pub fn set_photo(&self, who: ContactId, image: Option<&[u8]>) -> Result<bool> {
        if self.photo(who)?.as_deref() == image {
            return Ok(false);
        }
        match image {
            Some(i) => self.conn.execute(
                "INSERT INTO photos (contact_id, image) VALUES (?1, ?2)
                 ON CONFLICT(contact_id) DO UPDATE SET image = excluded.image",
                params![who, i],
            )?,
            None => self.conn.execute("DELETE FROM photos WHERE contact_id = ?1", [who])?,
        };
        Ok(true)
    }

    /// Who has a photo, [`US`] included.
    pub fn with_photo(&self) -> Result<Vec<ContactId>> {
        let mut stmt = self.conn.prepare("SELECT contact_id FROM photos ORDER BY contact_id")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Which of our photos `contact` was sent last.
    pub fn photo_sent(&self, contact: ContactId) -> Result<Option<String>> {
        self.setting(&format!("{PHOTO_SENT}{contact}"))
    }

    pub fn set_photo_sent(&self, contact: ContactId, version: Option<&str>) -> Result<()> {
        self.set_setting(&format!("{PHOTO_SENT}{contact}"), version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn store() -> Store {
        Store::open_in_memory(&[7; 32]).unwrap()
    }

    fn contact(db: &Db<'_>, n: u8) -> ContactId {
        db.insert_contact(&NewContact {
            identity_key: [n; 32],
            display_name: format!("c{n}"),
            card: vec![n],
            card_issued_at: 1,
            state: ContactState::Accepted,
            added_at: 2,
        })
        .unwrap()
    }

    fn msg(id: u8, contact: ContactId, outgoing: bool, sent_at_ms: u64) -> MessageRow {
        MessageRow {
            id: [id; 16],
            contact_id: Some(contact),
            outgoing,
            kind: MessageKind::Text,
            body: format!("m{id}").into_bytes(),
            reply_to: None,
            sent_at_ms,
            received_at_ms: (!outgoing).then_some(sent_at_ms + 1),
            status: if outgoing { DeliveryStatus::Queued } else { DeliveryStatus::Delivered },
            group: None,
            edited_at_ms: None,
            expires_at_ms: None,
            mentions: Vec::new(),
        }
    }

    fn held(id: u8, contact: ContactId, sent_at_ms: u64, payload: &[u8]) -> HeldChange {
        HeldChange { message_id: [id; 16], contact, group: None, sent_at_ms, payload: payload.to_vec() }
    }

    #[test]
    fn the_latest_reaction_counts() {
        let s = store();
        let db = s.db();
        let c = contact(&db, 1);
        db.insert_message(&msg(1, c, true, 10)).unwrap();
        let id = [1; 16];
        assert!(db.set_reaction(&id, c, "👍", 20).unwrap());
        assert!(db.set_reaction(&id, US, "🎉", 21).unwrap());
        assert!(!db.set_reaction(&id, c, "👎", 19).unwrap(), "an older one arrives late");
        let of = |who: ContactId, emoji: &str| ReactionRow { contact: who, emoji: emoji.into() };
        assert_eq!(db.reactions(&id).unwrap(), [of(c, "👍"), of(US, "🎉")]);
        // Taken back, and the reaction it takes back arrives after it.
        assert!(db.set_reaction(&id, c, "", 30).unwrap());
        assert!(!db.set_reaction(&id, c, "👍", 20).unwrap());
        assert_eq!(db.reactions(&id).unwrap(), [of(US, "🎉")]);
        db.delete_message(&id).unwrap();
        assert!(db.reactions(&id).unwrap().is_empty());
    }

    #[test]
    fn edits_apply_in_the_order_they_were_made() {
        let s = store();
        let db = s.db();
        let c = contact(&db, 1);
        db.insert_message(&msg(1, c, false, 10)).unwrap();
        assert!(db.edit_message(&[1; 16], b"second", b"who", 30).unwrap());
        assert!(!db.edit_message(&[1; 16], b"first", b"", 20).unwrap());
        let m = db.message(&[1; 16]).unwrap().unwrap();
        assert_eq!((m.body.as_slice(), m.edited_at_ms, m.sent_at_ms), (b"second".as_slice(), Some(30), 10));
        assert_eq!(m.mentions, b"who");
        assert!(db.mark_deleted(&m.id).unwrap());
        assert_eq!(db.message(&m.id).unwrap().unwrap().mentions, b"", "nor whom it meant");
    }

    #[test]
    fn a_message_deleted_for_everyone_leaves_only_its_place() {
        let s = store();
        let db = s.db();
        let c = contact(&db, 1);
        let id = [1; 16];
        db.insert_message(&MessageRow { kind: MessageKind::Media, reply_to: Some([9; 16]), ..msg(1, c, true, 10) }).unwrap();
        db.put_chunk_ids(&id, &[[3; 32]]).unwrap();
        db.insert_media(&id, TransferState::Done).unwrap();
        db.push_outbox(c, Some(&id), b"envelope", 10).unwrap();
        db.set_reaction(&id, c, "👍", 20).unwrap();
        assert!(db.mark_deleted(&id).unwrap());
        assert!(!db.mark_deleted(&id).unwrap());
        let m = db.message(&id).unwrap().unwrap();
        assert_eq!((m.kind, m.body.len(), m.reply_to), (MessageKind::Deleted, 0, None));
        assert_eq!(db.outbox_len().unwrap(), 0);
        assert!(db.media(&id).unwrap().is_none() && db.reactions(&id).unwrap().is_empty());
        assert!(!db.edit_message(&id, b"back", b"", 99).unwrap());
        assert!(!db.insert_message(&msg(1, c, true, 10)).unwrap(), "a late copy doesn't bring it back");
        assert_eq!(m.status, DeliveryStatus::Sent, "it never left, and isn't waiting to");

        // Its place goes when the message would have.
        db.insert_message(&MessageRow { expires_at_ms: Some(100), ..msg(2, c, true, 10) }).unwrap();
        assert!(db.mark_deleted(&[2; 16]).unwrap());
        assert_eq!(db.delete_expired(100).unwrap(), [(Some(c), None)]);
        assert!(db.message(&[2; 16]).unwrap().is_none());
    }

    #[test]
    fn changes_wait_for_their_message() {
        let s = store();
        let db = s.db();
        let (a, b) = (contact(&db, 1), contact(&db, 2));
        db.hold_change(&held(1, a, 20, b"edit 2"), 26, 100, 10).unwrap();
        db.hold_change(&held(1, a, 10, b"edit 1"), 26, 101, 10).unwrap();
        db.hold_change(&held(1, b, 15, b"reaction"), 25, 102, 10).unwrap();
        db.hold_change(&held(2, b, 15, b"old"), 25, 90, 10).unwrap();
        assert_eq!(db.prune_held_changes(95).unwrap(), 1);
        let taken = db.take_changes(&[1; 16]).unwrap();
        assert_eq!(taken, [held(1, b, 15, b"reaction"), held(1, a, 20, b"edit 2")]);
        assert!(db.take_changes(&[1; 16]).unwrap().is_empty());

        for n in 1..=5 {
            db.hold_change(&held(n, a, 1, b"x"), 25, u64::from(n), 3).unwrap();
        }
        let left: Vec<bool> = (1..=5).map(|n| !db.take_changes(&[n; 16]).unwrap().is_empty()).collect();
        assert_eq!(left, [false, false, true, true, true], "nobody can fill the disk with these");
    }

    #[test]
    fn messages_disappear_when_their_time_is_up() {
        let s = store();
        let db = s.db();
        let (a, b) = (contact(&db, 1), contact(&db, 2));
        let lasting = |id: u8, c: ContactId, until: u64| MessageRow { expires_at_ms: Some(until), ..msg(id, c, false, 10) };
        db.insert_message(&lasting(1, a, 100)).unwrap();
        db.insert_message(&lasting(2, a, 100)).unwrap();
        db.insert_message(&lasting(3, b, 200)).unwrap();
        db.insert_message(&msg(4, b, true, 10)).unwrap();
        assert_eq!(db.next_expiry().unwrap(), Some(100));
        assert!(db.delete_expired(99).unwrap().is_empty());
        assert_eq!(db.delete_expired(100).unwrap(), [(Some(a), None)]);
        assert_eq!(db.next_expiry().unwrap(), Some(200));
        assert_eq!(db.delete_expired(500).unwrap(), [(Some(b), None)]);
        assert_eq!(db.next_expiry().unwrap(), None);
        assert_eq!(db.messages(b).unwrap().len(), 1);

        // Ours only once it has left.
        db.insert_message(&MessageRow { outgoing: true, status: DeliveryStatus::Queued, ..lasting(5, a, 100) }).unwrap();
        assert!(db.next_expiry().unwrap().is_none() && db.delete_expired(500).unwrap().is_empty());
        db.advance_status(&[5; 16], a, DeliveryStatus::Failed).unwrap();
        assert!(db.next_expiry().unwrap().is_none());
        db.insert_message(&MessageRow { outgoing: true, status: DeliveryStatus::Queued, ..lasting(6, a, 100) }).unwrap();
        db.advance_status(&[6; 16], a, DeliveryStatus::Sent).unwrap();
        assert_eq!(db.delete_expired(500).unwrap(), [(Some(a), None)]);
        assert!(db.message(&[5; 16]).unwrap().is_some() && db.message(&[6; 16]).unwrap().is_none());
    }

    #[test]
    fn what_somebody_still_gets_from_us_stays() {
        let s = store();
        let db = s.db();
        let a = contact(&db, 1);
        let file = MessageRow { kind: MessageKind::Media, expires_at_ms: Some(100), ..msg(1, a, true, 10) };
        db.insert_message(&file).unwrap();
        db.insert_media(&[1; 16], TransferState::Done).unwrap();
        db.set_upload(&[1; 16], TransferState::Pending).unwrap();
        db.insert_message(&MessageRow { expires_at_ms: Some(100), ..msg(2, a, true, 10) }).unwrap();
        db.push_outbox(a, Some(&[2; 16]), b"held for a direct try", 10).unwrap();
        for id in [[1; 16], [2; 16]] {
            db.advance_status(&id, a, DeliveryStatus::Mailbox).unwrap();
        }
        // Both answer alike, or the outbox worker would spin.
        assert_eq!(db.next_expiry().unwrap(), None);
        assert!(db.delete_expired(500).unwrap().is_empty());

        db.set_upload(&[1; 16], TransferState::Done).unwrap();
        db.outbox_remove_message(a, &[2; 16]).unwrap();
        db.set_expiry(&[2; 16], 600).unwrap();
        assert_eq!(db.next_expiry().unwrap(), Some(100));
        db.delete_expired(500).unwrap();
        assert!(db.message(&[1; 16]).unwrap().is_none() && db.message(&[2; 16]).unwrap().is_some());
        assert_eq!(db.next_expiry().unwrap(), Some(600));
    }

    #[test]
    fn a_timer_can_be_in_doubt() {
        let s = store();
        let db = s.db();
        assert_eq!(db.timer(1).unwrap(), None);
        for chat in [1, 11, -1] {
            db.set_timer(chat, 3600, 5).unwrap();
        }
        assert_eq!((db.timer(1).unwrap(), db.timer(2).unwrap()), (Some((3600, 5)), None));
        db.set_pinned(1, Some(9)).unwrap();
        let doubted = || [1, 11, -1].map(|chat| db.timer_in_doubt(chat).unwrap());
        db.doubt_timer(Some(1)).unwrap();
        db.doubt_timer(Some(2)).unwrap();
        assert_eq!(doubted(), [true, false, false]);
        db.doubt_timer(None).unwrap();
        assert_eq!(doubted(), [true; 3]);
        assert_eq!((db.timer(1).unwrap(), db.pinned().unwrap()), (Some((3600, 5)), vec![1]), "the rest stays as it is");
        db.set_timer(1, 0, 6).unwrap();
        assert_eq!((doubted(), db.timer(1).unwrap()), ([false, true, true], Some((0, 6))));
    }

    #[test]
    fn chats_are_pinned_archived_and_counted() {
        let s = store();
        let db = s.db();
        let (a, b) = (contact(&db, 1), contact(&db, 2));
        db.set_pinned(a, Some(10)).unwrap();
        db.set_pinned(-3, Some(20)).unwrap();
        db.set_pinned(b, Some(15)).unwrap();
        assert_eq!(db.pinned().unwrap(), [-3, b, a]);
        db.set_pinned(b, None).unwrap();
        db.set_archived(b, true).unwrap();
        assert_eq!((db.pinned().unwrap(), db.archived().unwrap()), (vec![-3, a], vec![b]));
        db.forget_chat(a).unwrap();
        db.set_archived(b, false).unwrap();
        assert_eq!((db.pinned().unwrap(), db.archived().unwrap()), (vec![-3], vec![]));

        assert!(db.last_message(a).unwrap().is_none());
        for (id, out, at) in [(1, false, 10), (2, false, 30), (3, true, 20)] {
            db.insert_message(&msg(id, a, out, at)).unwrap();
        }
        assert_eq!(db.last_message(a).unwrap().unwrap().id, [2; 16]);
        assert_eq!((db.unread_count(a).unwrap(), db.unread_count(b).unwrap()), (2, 0));
    }

    #[test]
    fn messages_are_searched_newest_first() {
        let s = store();
        let db = s.db();
        let (a, b) = (contact(&db, 1), contact(&db, 2));
        db.insert_message(&msg(1, a, false, 10)).unwrap();
        db.insert_message(&msg(2, b, true, 30)).unwrap();
        db.insert_message(&msg(3, a, true, 20)).unwrap();
        db.insert_message(&MessageRow { kind: MessageKind::System, ..msg(4, a, false, 40) }).unwrap();
        let seen = |n: usize| {
            let mut ids = Vec::new();
            db.scan_messages(|m| {
                ids.push(m.id[0]);
                ids.len() < n
            })
            .unwrap();
            ids
        };
        assert_eq!(seen(10), [2, 3, 1]);
        assert_eq!(seen(2), [2, 3]);
    }

    #[test]
    fn photos_go_with_their_contact() {
        let s = store();
        let db = s.db();
        let c = contact(&db, 1);
        assert!(db.set_photo(c, Some(b"face")).unwrap());
        assert!(!db.set_photo(c, Some(b"face")).unwrap());
        assert!(db.set_photo(US, Some(b"mine")).unwrap());
        assert_eq!(db.with_photo().unwrap(), [US, c]);
        db.set_photo_sent(c, Some("3")).unwrap();
        db.remove_contact(c).unwrap();
        assert_eq!((db.with_photo().unwrap(), db.photo_sent(c).unwrap()), (vec![US], None));
        assert!(db.set_photo(US, None).unwrap());
        assert_eq!(db.photo(US).unwrap(), None);
    }
}
