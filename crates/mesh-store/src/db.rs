//! All queries, grouped by table.

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::types::*;
use crate::{Result, StoreError};

/// Settings keys, each followed by a node's id: its addresses after the
/// first, one per line, and the contact whose card we have it from.
/// Settings and not columns, because a new schema version would lock a
/// phone that tried an experimental build out of every older one.
const NODE_MORE_ADDRS: &str = "node_more_addrs.";
const NODE_FROM: &str = "node_from.";
/// What the user typed in a chat and hasn't sent, by chat (see [`Db::set_draft`]).
const DRAFT: &str = "draft.";
/// Contacts whose messages don't notify.
const MUTED: &str = "muted.";
/// Setting: the highest contact id a removed contact had.
const LAST_CONTACT_ID: &str = "last_contact_id";

/// A node's addresses, given its row's and its [`NODE_MORE_ADDRS`].
fn more_addrs(setting: Option<String>) -> Vec<String> {
    setting.unwrap_or_default().lines().map(str::to_owned).collect()
}

fn all_addrs(first: String, more: Option<String>) -> Vec<String> {
    std::iter::once(first).chain(more_addrs(more)).collect()
}

/// Query surface over a connection or an open transaction.
pub struct Db<'c> {
    pub(crate) conn: &'c Connection,
}

fn status(code: i64) -> Result<DeliveryStatus> {
    DeliveryStatus::from_code(code).ok_or(StoreError::Corrupt("message status"))
}

fn contact_row(r: &Row<'_>) -> rusqlite::Result<(ContactRow, i64)> {
    Ok((
        ContactRow {
            id: r.get(0)?,
            identity_key: r.get(1)?,
            display_name: r.get(2)?,
            card: r.get(3)?,
            card_issued_at: r.get(4)?,
            state: ContactState::Request, // fixed up by `finish_contact`
            verified: r.get(6)?,
            added_at: r.get(7)?,
            invite: r.get::<_, Option<i64>>(8)?.and_then(InviteState::from_code),
            has_us: r.get(9)?,
            nickname: r.get(10)?,
        },
        r.get(5)?,
    ))
}

fn finish_contact((mut c, state): (ContactRow, i64)) -> Result<ContactRow> {
    c.state = ContactState::from_code(state).ok_or(StoreError::Corrupt("contact state"))?;
    Ok(c)
}

const CONTACT_COLS: &str =
    "id, identity_key, display_name, card, card_issued_at, state, verified, added_at,
     (SELECT state FROM invites WHERE contact_id = contacts.id), has_us, nickname";

pub(crate) fn message_row(r: &Row<'_>) -> rusqlite::Result<(MessageRow, i64, i64)> {
    Ok((
        MessageRow {
            id: r.get(0)?,
            contact_id: r.get(1)?,
            outgoing: r.get(2)?,
            kind: MessageKind::Text, // fixed up by `finish_message`
            body: r.get(4)?,
            reply_to: r.get(5)?,
            sent_at_ms: r.get(6)?,
            received_at_ms: r.get(7)?,
            status: DeliveryStatus::Queued, // fixed up by `finish_message`
            group: r.get(9)?,
            edited_at_ms: r.get(10)?,
            expires_at_ms: r.get(11)?,
            mentions: r.get(12)?,
        },
        r.get(3)?,
        r.get(8)?,
    ))
}

pub(crate) fn finish_message((mut m, kind, st): (MessageRow, i64, i64)) -> Result<MessageRow> {
    m.kind = MessageKind::from_code(kind).ok_or(StoreError::Corrupt("message kind"))?;
    m.status = status(st)?;
    Ok(m)
}

/// Which conversation a page is read from.
#[derive(Clone, Copy)]
enum Conversation {
    Contact(ContactId),
    Group(GroupRef),
}

pub(crate) const MESSAGE_COLS: &str = "id, contact_id, outgoing, kind, body, reply_to, sent_at_ms, received_at_ms, \
     status, group_ref, edited_at_ms, expires_at_ms, mentions";

fn outbox_row(r: &Row<'_>) -> rusqlite::Result<OutboxRow> {
    Ok(OutboxRow {
        seq: r.get(0)?,
        contact_id: r.get(1)?,
        message_id: r.get(2)?,
        envelope: r.get(3)?,
        attempts: r.get(4)?,
        next_attempt_ms: r.get(5)?,
        created_ms: r.get(6)?,
        last_error: r.get(7)?,
        held: r.get::<_, i64>(8)? == 1,
        copied: r.get::<_, i64>(8)? > 1,
        group: r.get(9)?,
        outdated: r.get(10)?,
        member: r.get(11)?,
        passed_from: r.get(12)?,
        copy_of: r.get(13)?,
        hops: r.get(14)?,
    })
}

const MEDIA_SELECT: &str = "SELECT x.message_id, m.contact_id, m.outgoing, x.download, x.upload, x.attempts,
    x.next_attempt_ms, x.last_error FROM media x JOIN messages m ON m.id = x.message_id";

fn media_row(r: &Row<'_>) -> rusqlite::Result<(MediaRow, i64, i64)> {
    Ok((
        MediaRow {
            message_id: r.get(0)?,
            contact_id: r.get(1)?,
            outgoing: r.get(2)?,
            download: TransferState::Idle, // fixed up by `finish_media`
            upload: TransferState::Idle,
            attempts: r.get(5)?,
            next_attempt_ms: r.get(6)?,
            last_error: r.get(7)?,
        },
        r.get(3)?,
        r.get(4)?,
    ))
}

fn finish_media((mut m, d, u): (MediaRow, i64, i64)) -> Result<MediaRow> {
    m.download = TransferState::from_code(d).ok_or(StoreError::Corrupt("media download state"))?;
    m.upload = TransferState::from_code(u).ok_or(StoreError::Corrupt("media upload state"))?;
    Ok(m)
}

const OUTBOX_COLS: &str =
    "seq, contact_id, message_id, envelope, attempts, next_attempt_ms, created_ms, last_error, held, group_ref, card = 2, \
     member, passed_from, copy_of, hops";

impl<'c> Db<'c> {
    pub(crate) fn new(conn: &'c Connection) -> Self {
        Self { conn }
    }

    /// Run `f` inside a savepoint of the current transaction: its writes are
    /// undone if it fails, while the enclosing transaction carries on.
    pub fn savepoint<T, E: From<StoreError>>(&self, f: impl FnOnce(&Db<'c>) -> std::result::Result<T, E>) -> std::result::Result<T, E> {
        self.conn.execute_batch("SAVEPOINT mesh_sp").map_err(StoreError::from)?;
        match f(self) {
            Ok(v) => {
                self.conn.execute_batch("RELEASE mesh_sp").map_err(StoreError::from)?;
                Ok(v)
            }
            Err(e) => {
                self.conn.execute_batch("ROLLBACK TO mesh_sp; RELEASE mesh_sp").map_err(StoreError::from)?;
                Err(e)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn conn(&self) -> &Connection {
        self.conn
    }

    /// Flush the WAL into the main file.
    pub fn checkpoint(&self) -> Result<()> {
        self.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    // ───────────── identity ─────────────

    pub fn identity(&self) -> Result<Option<IdentityRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT ik_secret, dk_secret, olm_account, fallback_key, pickle_key,
                        locator_secret, display_name, created_at FROM identity WHERE id = 1",
                [],
                |r| {
                    Ok(IdentityRow {
                        ik_secret: r.get(0)?,
                        dk_secret: r.get(1)?,
                        olm_account: r.get(2)?,
                        fallback_key: r.get(3)?,
                        pickle_key: r.get(4)?,
                        locator_secret: r.get(5)?,
                        display_name: r.get(6)?,
                        created_at: r.get(7)?,
                    })
                },
            )
            .optional()?)
    }

    /// Store the identity. Fails with [`StoreError::IdentityExists`] if one is there.
    pub fn insert_identity(&self, id: &IdentityRow) -> Result<()> {
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO identity
               (id, ik_secret, dk_secret, olm_account, fallback_key, pickle_key,
                locator_secret, display_name, created_at)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id.ik_secret,
                id.dk_secret,
                id.olm_account,
                id.fallback_key,
                id.pickle_key,
                id.locator_secret,
                id.display_name,
                id.created_at
            ],
        )?;
        if n == 0 { Err(StoreError::IdentityExists) } else { Ok(()) }
    }

    /// Save a new Olm account pickle (after a one-time key is used, etc.).
    /// Replace our device key (§4.1: rotated on demand; it is our PeerId).
    pub fn set_device_key(&self, dk_secret: &[u8; 32]) -> Result<()> {
        self.conn.execute("UPDATE identity SET dk_secret = ?1 WHERE id = 1", [dk_secret.as_slice()])?;
        Ok(())
    }

    /// Rename ourselves (the name in our cards).
    pub fn set_display_name(&self, name: &str) -> Result<()> {
        self.conn.execute("UPDATE identity SET display_name = ?1 WHERE id = 1", [name])?;
        Ok(())
    }

    /// Replace the fallback key we put in our cards (§5.2: rotated weekly).
    pub fn set_fallback_key(&self, key: &[u8; 32]) -> Result<()> {
        self.conn.execute("UPDATE identity SET fallback_key = ?1 WHERE id = 1", [key.as_slice()])?;
        Ok(())
    }

    /// Replace our locator secret (§6.3: rotated when a contact is blocked).
    pub fn set_locator_secret(&self, ls: &[u8; 32]) -> Result<()> {
        self.conn.execute("UPDATE identity SET locator_secret = ?1 WHERE id = 1", [ls.as_slice()])?;
        Ok(())
    }

    pub fn update_olm_account(&self, pickle: &str) -> Result<()> {
        self.conn.execute("UPDATE identity SET olm_account = ?1 WHERE id = 1", [pickle])?;
        Ok(())
    }

    // ───────────── contacts ─────────────

    /// Never gives out a removed contact's id again: work still under way for
    /// it (a video being prepared, say) must not reach whoever is added next.
    pub fn insert_contact(&self, c: &NewContact) -> Result<ContactId> {
        self.conn.execute(
            "INSERT INTO contacts (id, identity_key, display_name, card, card_issued_at, state, added_at)
             VALUES (1 + max(
                 coalesce((SELECT max(id) FROM contacts), 0),
                 coalesce((SELECT CAST(value AS INTEGER) FROM settings WHERE key = ?7), 0)
             ), ?1, ?2, ?3, ?4, ?5, ?6)",
            params![c.identity_key, c.display_name, c.card, c.card_issued_at, c.state.code(), c.added_at, LAST_CONTACT_ID],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn contact(&self, id: ContactId) -> Result<Option<ContactRow>> {
        self.conn
            .query_row(&format!("SELECT {CONTACT_COLS} FROM contacts WHERE id = ?1"), [id], contact_row)
            .optional()?
            .map(finish_contact)
            .transpose()
    }

    pub fn contact_by_identity(&self, identity_key: &[u8; 32]) -> Result<Option<ContactRow>> {
        self.conn
            .query_row(
                &format!("SELECT {CONTACT_COLS} FROM contacts WHERE identity_key = ?1"),
                [identity_key],
                contact_row,
            )
            .optional()?
            .map(finish_contact)
            .transpose()
    }

    /// The row of whoever has this identity key. Cheap: showing a chat may ask
    /// for thousands (§5.5.13).
    pub fn contact_id_by_identity(&self, identity_key: &[u8; 32]) -> Result<Option<ContactId>> {
        let mut stmt = self.conn.prepare_cached("SELECT id FROM contacts WHERE identity_key = ?1")?;
        Ok(stmt.query_row([identity_key], |r| r.get(0)).optional()?)
    }

    pub fn contacts(&self) -> Result<Vec<ContactRow>> {
        let mut stmt = self.conn.prepare(&format!("SELECT {CONTACT_COLS} FROM contacts ORDER BY id"))?;
        let rows = stmt.query_map([], contact_row)?;
        rows.map(|r| finish_contact(r?)).collect()
    }

    pub fn set_contact_state(&self, id: ContactId, state: ContactState) -> Result<()> {
        self.conn.execute("UPDATE contacts SET state = ?2 WHERE id = ?1", params![id, state.code()])?;
        Ok(())
    }

    pub fn set_contact_verified(&self, id: ContactId, verified: bool) -> Result<()> {
        self.conn.execute("UPDATE contacts SET verified = ?2 WHERE id = ?1", params![id, verified])?;
        Ok(())
    }

    /// What the user calls them on this phone; `None` for the name in their card.
    pub fn set_contact_nickname(&self, id: ContactId, name: Option<&str>) -> Result<()> {
        self.conn.execute("UPDATE contacts SET nickname = ?2 WHERE id = ?1", params![id, name])?;
        Ok(())
    }

    /// Remove a contact: their 1:1 chat, sessions and inboxes, and whatever
    /// waits for them. Someone a group still needs, because they are in it,
    /// wrote in it or are still to hear about a change in it, stays as a group
    /// peer (deleting the row would take their group messages along) with the
    /// card that group has of them.
    pub fn remove_contact(&self, id: ContactId) -> Result<()> {
        let Some(c) = self.contact(id)? else { return Ok(()) };
        self.delete_conversation(id)?;
        self.set_contact_muted(id, false)?;
        self.forget_chat(id)?;
        self.set_photo(id, None)?;
        self.set_photo_sent(id, None)?;
        // Whoever removes them also decides about the nodes we have from them;
        // any left is nobody's.
        self.conn.execute(
            "DELETE FROM settings WHERE substr(key, 1, length(?1)) = ?1 AND value = ?2",
            params![NODE_FROM, id.to_string()],
        )?;
        let mut groups = self.groups_with_member(&c.identity_key)?;
        // Not those we left or declined.
        let gone: Vec<GroupRef> = self
            .groups()?
            .into_iter()
            .filter(|g| matches!(g.state, GroupState::Left | GroupState::Declined))
            .map(|g| g.id)
            .collect();
        groups.retain(|g| !gone.contains(g));
        let needed: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE contact_id = ?1 AND group_ref IS NOT NULL)
                 OR EXISTS(SELECT 1 FROM outbox WHERE contact_id = ?1 AND group_ref IS NOT NULL)
                 OR EXISTS(SELECT 1 FROM outbox WHERE ?1 IN (member, passed_from))",
            [id],
            |r| r.get(0),
        )?;
        if groups.is_empty() && !needed {
            // Before the row goes: that unbinds the inboxes.
            self.retire_contact_inboxes(id)?;
            self.conn.execute("DELETE FROM contacts WHERE id = ?1", [id])?;
            let last = self.setting(LAST_CONTACT_ID)?.and_then(|v| v.parse::<ContactId>().ok()).unwrap_or(0);
            return self.set_setting(LAST_CONTACT_ID, Some(&last.max(id).to_string()));
        }
        self.conn.execute(
            "UPDATE inboxes SET sync_state = ?2 WHERE contact_id = ?1 AND group_ref IS NULL",
            params![id, InboxSync::DeletePending.code()],
        )?;
        self.conn.execute("DELETE FROM outbox WHERE contact_id = ?1 AND group_ref IS NULL", [id])?;
        if let Some(&g) = groups.first()
            && let Some(m) = self.group_member(g, &c.identity_key)?
        {
            self.conn.execute("UPDATE contacts SET card = ?2 WHERE id = ?1", params![id, m.card])?;
        }
        self.set_contact_verified(id, false)?;
        self.set_contact_nickname(id, None)?;
        self.forget_invite(id)?;
        self.set_has_us(id, false)?;
        self.set_contact_state(id, ContactState::GroupPeer)
    }

    /// Replace the stored card (a newer one arrived).
    pub fn update_contact_card(&self, id: ContactId, card: &[u8], issued_at: u64, display_name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE contacts SET card = ?2, card_issued_at = ?3, display_name = ?4 WHERE id = ?1",
            params![id, card, issued_at, display_name],
        )?;
        Ok(())
    }

    // ───────────── sessions ─────────────

    /// A contact's sessions, most recently used first.
    pub fn sessions(&self, contact: ContactId) -> Result<Vec<SessionRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, contact_id, pickle, last_used_ms FROM sessions
             WHERE contact_id = ?1 ORDER BY last_used_ms DESC, rowid DESC",
        )?;
        let rows = stmt.query_map([contact], |r| {
            Ok(SessionRow { session_id: r.get(0)?, contact_id: r.get(1)?, pickle: r.get(2)?, last_used_ms: r.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ───────────── held for later (§5.5.2) ─────────────

    /// Hold a sealed envelope we can't place yet. Keeps the first `since`
    /// of an envelope held again. At most `per_sender` per claimed sender
    /// and `total` overall, dropping the oldest, so one noisy sender mostly
    /// evicts its own.
    pub fn hold_envelope(
        &self,
        hash: &[u8; 32],
        sender: &[u8; 32],
        since_ms: u64,
        envelope: &[u8],
        per_sender: usize,
        total: usize,
    ) -> Result<()> {
        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO held_envelopes (hash, sender, since_ms, envelope) VALUES (?1, ?2, ?3, ?4)",
            params![hash, sender, since_ms as i64, envelope],
        )?;
        if inserted == 0 {
            return Ok(());
        }
        self.conn.execute(
            "DELETE FROM held_envelopes WHERE hash IN (
                SELECT hash FROM held_envelopes WHERE sender = ?1 ORDER BY since_ms DESC LIMIT -1 OFFSET ?2)",
            params![sender, per_sender as i64],
        )?;
        self.conn.execute(
            "DELETE FROM held_envelopes WHERE hash IN (
                SELECT hash FROM held_envelopes ORDER BY since_ms DESC LIMIT -1 OFFSET ?1)",
            params![total as i64],
        )?;
        Ok(())
    }

    /// Held envelopes held since at least `min_since_ms`, oldest first; older
    /// ones are deleted. Rows stay until [`Db::release_envelope`].
    pub fn held_envelopes(&self, min_since_ms: u64) -> Result<Vec<HeldEnvelope>> {
        self.conn.execute("DELETE FROM held_envelopes WHERE since_ms < ?1", [min_since_ms as i64])?;
        let mut stmt = self.conn.prepare("SELECT hash, since_ms, envelope FROM held_envelopes ORDER BY since_ms")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A held envelope was placed (or turned out bad): forget it.
    pub fn release_envelope(&self, hash: &[u8; 32]) -> Result<()> {
        self.conn.execute("DELETE FROM held_envelopes WHERE hash = ?1", [hash])?;
        Ok(())
    }

    /// Hold a decrypted payload from `contact` (same caps as envelopes).
    pub fn hold_payload(&self, contact: ContactId, since_ms: u64, payload: &[u8], per_sender: usize, total: usize) -> Result<()> {
        self.conn.execute(
            "INSERT INTO held_payloads (contact_id, since_ms, payload) VALUES (?1, ?2, ?3)",
            params![contact, since_ms as i64, payload],
        )?;
        self.conn.execute(
            "DELETE FROM held_payloads WHERE id IN (
                SELECT id FROM held_payloads WHERE contact_id = ?1 ORDER BY since_ms DESC, id DESC LIMIT -1 OFFSET ?2)",
            params![contact, per_sender as i64],
        )?;
        self.conn.execute(
            "DELETE FROM held_payloads WHERE id IN (
                SELECT id FROM held_payloads ORDER BY since_ms DESC, id DESC LIMIT -1 OFFSET ?1)",
            params![total as i64],
        )?;
        Ok(())
    }

    /// Take every held payload held since at least `min_since_ms`, oldest
    /// first, deleting them all; within one transaction, so re-holding what
    /// is still waiting is atomic with taking it.
    pub fn take_held_payloads(&self, min_since_ms: u64) -> Result<Vec<(ContactId, u64, Vec<u8>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT contact_id, since_ms, payload FROM held_payloads WHERE since_ms >= ?1 ORDER BY since_ms, id",
        )?;
        let rows = stmt
            .query_map([min_since_ms as i64], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        self.conn.execute("DELETE FROM held_payloads", [])?;
        Ok(rows)
    }

    /// Whether anything is held at all (checked at start-up).
    pub fn anything_held(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM held_envelopes) OR EXISTS(SELECT 1 FROM held_payloads)",
            [],
            |r| r.get(0),
        )?)
    }

    /// The newest session we may encrypt with: not one restored from a
    /// backup (see [`Db::retire_sessions_for_sending`]).
    pub fn sending_session(&self, contact: ContactId) -> Result<Option<SessionRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT session_id, contact_id, pickle, last_used_ms FROM sessions
                 WHERE contact_id = ?1 AND receive_only = 0 ORDER BY last_used_ms DESC, rowid DESC LIMIT 1",
                [contact],
                |r| Ok(SessionRow { session_id: r.get(0)?, contact_id: r.get(1)?, pickle: r.get(2)?, last_used_ms: r.get(3)? }),
            )
            .optional()?)
    }

    /// Mark every stored session receive-only. Called after a restore: the
    /// old phone may already have sent on these chains, and sending again
    /// would reuse message keys. Returns how many sessions were retired.
    pub fn retire_sessions_for_sending(&self) -> Result<usize> {
        Ok(self.conn.execute("UPDATE sessions SET receive_only = 1 WHERE receive_only = 0", [])?)
    }

    /// Start a new sender session in every group before the next message.
    /// Called after a restore, for the same reason; and members drop a
    /// message index they have seen before.
    pub fn retire_group_senders(&self) -> Result<usize> {
        Ok(self.conn.execute("UPDATE megolm_outbound SET rotate = 1", [])?)
    }

    /// The same for one contact: what we send next opens a new session, with
    /// our card in it. Late messages on the old ones can still be read.
    pub fn retire_contact_sessions(&self, contact: ContactId) -> Result<()> {
        self.conn.execute("UPDATE sessions SET receive_only = 1 WHERE contact_id = ?1", [contact])?;
        Ok(())
    }

    pub fn upsert_session(&self, s: &SessionRow) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions (session_id, contact_id, pickle, last_used_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (session_id) DO UPDATE SET pickle = excluded.pickle, last_used_ms = excluded.last_used_ms",
            params![s.session_id, s.contact_id, s.pickle, s.last_used_ms],
        )?;
        Ok(())
    }

    // ───────────── messages ─────────────

    /// Insert a message; returns `false` (and changes nothing) if its ID exists.
    pub fn insert_message(&self, m: &MessageRow) -> Result<bool> {
        let n = self.conn.execute(
            &format!("INSERT OR IGNORE INTO messages ({MESSAGE_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"),
            params![
                m.id,
                m.contact_id,
                m.outgoing,
                m.kind.code(),
                m.body,
                m.reply_to,
                m.sent_at_ms,
                m.received_at_ms,
                m.status.code(),
                m.group,
                m.edited_at_ms,
                m.expires_at_ms,
                m.mentions
            ],
        )?;
        Ok(n == 1)
    }

    pub fn message(&self, id: &MessageId) -> Result<Option<MessageRow>> {
        self.conn
            .query_row(&format!("SELECT {MESSAGE_COLS} FROM messages WHERE id = ?1"), [id], message_row)
            .optional()?
            .map(finish_message)
            .transpose()
    }

    /// A group conversation in display order.
    pub fn group_messages(&self, group: GroupRef) -> Result<Vec<MessageRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {MESSAGE_COLS} FROM messages WHERE group_ref = ?1 ORDER BY sent_at_ms, id"
        ))?;
        let rows = stmt.query_map([group], message_row)?;
        rows.map(|r| finish_message(r?)).collect()
    }

    /// The latest message of a group, for the chats list.
    pub fn last_group_message(&self, group: GroupRef) -> Result<Option<MessageRow>> {
        self.conn
            .query_row(
                &format!("SELECT {MESSAGE_COLS} FROM messages WHERE group_ref = ?1 ORDER BY sent_at_ms DESC, id DESC LIMIT 1"),
                [group],
                message_row,
            )
            .optional()?
            .map(finish_message)
            .transpose()
    }

    /// Incoming messages of a group up to `up_to` that are not yet read,
    /// with their authors.
    pub fn unread_group_incoming_up_to(&self, group: GroupRef, up_to: &MessageId) -> Result<Vec<(MessageId, ContactId)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.contact_id FROM messages m, messages u
             WHERE u.id = ?2 AND u.group_ref = ?1 AND m.group_ref = ?1 AND m.outgoing = 0 AND m.contact_id IS NOT NULL
               AND m.status != ?3 AND m.kind != ?4 AND (m.sent_at_ms, m.id) <= (u.sent_at_ms, u.id)
             ORDER BY m.sent_at_ms, m.id",
        )?;
        let rows = stmt.query_map(
            params![group, up_to, DeliveryStatus::Read.code(), MessageKind::System.code()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Unread incoming messages in a group.
    pub fn group_unread_count(&self, group: GroupRef) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM messages WHERE group_ref = ?1 AND outgoing = 0 AND status != ?2 AND kind != ?3",
            params![group, DeliveryStatus::Read.code(), MessageKind::System.code()],
            |r| r.get(0),
        )?)
    }

    /// A 1:1 conversation in display order `(sent_at_ms, id)` (§5.3).
    pub fn messages(&self, contact: ContactId) -> Result<Vec<MessageRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {MESSAGE_COLS} FROM messages WHERE contact_id = ?1 AND group_ref IS NULL ORDER BY sent_at_ms, id"
        ))?;
        let rows = stmt.query_map([contact], message_row)?;
        rows.map(|r| finish_message(r?)).collect()
    }

    /// A page of a 1:1 conversation (P11-a): at most `limit` messages older
    /// than `before`, or the newest ones without it. Display order.
    pub fn messages_before(&self, contact: ContactId, before: Option<MessageCursor>, limit: u32) -> Result<Vec<MessageRow>> {
        self.page(Conversation::Contact(contact), before, None, limit)
    }

    /// A 1:1 conversation from `from` (inclusive) to the newest message, at
    /// most `limit` of them (the newest win). Display order. The app reloads
    /// what it has on screen with this.
    pub fn messages_from(&self, contact: ContactId, from: MessageCursor, limit: u32) -> Result<Vec<MessageRow>> {
        self.page(Conversation::Contact(contact), None, Some(from), limit)
    }

    /// [`Db::messages_before`] for a group.
    pub fn group_messages_before(&self, group: GroupRef, before: Option<MessageCursor>, limit: u32) -> Result<Vec<MessageRow>> {
        self.page(Conversation::Group(group), before, None, limit)
    }

    /// [`Db::messages_from`] for a group.
    pub fn group_messages_from(&self, group: GroupRef, from: MessageCursor, limit: u32) -> Result<Vec<MessageRow>> {
        self.page(Conversation::Group(group), None, Some(from), limit)
    }

    /// The first message a contact sent us in a 1:1 chat, if any.
    pub fn first_incoming(&self, contact: ContactId) -> Result<Option<MessageRow>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {MESSAGE_COLS} FROM messages WHERE contact_id = ?1 AND group_ref IS NULL AND outgoing = 0 AND kind != ?2
                     ORDER BY sent_at_ms, id LIMIT 1"
                ),
                params![contact, MessageKind::System.code()],
                message_row,
            )
            .optional()?
            .map(finish_message)
            .transpose()
    }

    /// Newest first in SQL, so each bound is an index range on
    /// `messages_by_conversation` / `messages_by_group` and the page costs
    /// O(limit), not O(history). The conditions are spelled out per case so
    /// SQLite sees plain range constraints.
    fn page(&self, conv: Conversation, before: Option<MessageCursor>, from: Option<MessageCursor>, limit: u32) -> Result<Vec<MessageRow>> {
        let (scope, key) = match conv {
            Conversation::Contact(c) => ("contact_id = ?1 AND group_ref IS NULL", c),
            Conversation::Group(g) => ("group_ref = ?1", g),
        };
        let (bound, at) = match (before, from) {
            (Some(b), _) => ("AND (sent_at_ms, id) < (?3, ?4)", Some(b)),
            (None, Some(f)) => ("AND (sent_at_ms, id) >= (?3, ?4)", Some(f)),
            (None, None) => ("", None),
        };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {MESSAGE_COLS} FROM messages WHERE {scope} {bound} ORDER BY sent_at_ms DESC, id DESC LIMIT ?2"
        ))?;
        let rows = match at {
            Some((ms, id)) => stmt.query_map(params![key, limit, ms as i64, id], message_row)?.collect::<Vec<_>>(),
            None => stmt.query_map(params![key, limit], message_row)?.collect(),
        };
        let mut out = rows.into_iter().map(|r| finish_message(r?)).collect::<Result<Vec<_>>>()?;
        out.reverse();
        Ok(out)
    }

    /// A failed 1:1 message goes back to `Queued` to be sent again (P11-d).
    /// Not through [`Db::advance_status`]: receipts must never move a
    /// message backwards, but the user may. False if it isn't ours, isn't
    /// 1:1, or hasn't failed.
    pub fn requeue_failed(&self, id: &MessageId) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE messages SET status = ?2 WHERE id = ?1 AND outgoing = 1 AND group_ref IS NULL AND status = ?3",
            params![id, DeliveryStatus::Queued.code(), DeliveryStatus::Failed.code()],
        )? == 1)
    }

    /// Delete one message on this phone (P11-d, D18): its media, chunks and
    /// per-member status go with it (foreign keys), and so do envelopes not
    /// sent yet and receipts we still owe for it. Nothing is sent to anyone.
    pub fn delete_message(&self, id: &MessageId) -> Result<bool> {
        self.conn.execute("DELETE FROM outbox WHERE message_id = ?1", [id])?;
        self.conn.execute("DELETE FROM pending_receipts WHERE message_id = ?1", [id])?;
        Ok(self.conn.execute("DELETE FROM messages WHERE id = ?1", [id])? == 1)
    }

    /// Delete a whole 1:1 conversation on this phone, as [`Db::delete_message`]
    /// does for one. The contact stays. Returns how many messages went.
    pub fn delete_conversation(&self, contact: ContactId) -> Result<usize> {
        self.set_draft(contact, None)?;
        self.delete_where("contact_id = ?1 AND group_ref IS NULL", contact)
    }

    /// [`Db::delete_conversation`] for a group; the group itself stays.
    pub fn delete_group_conversation(&self, group: GroupRef) -> Result<usize> {
        self.set_draft(-group, None)?;
        self.delete_where("group_ref = ?1", group)
    }

    fn delete_where(&self, scope: &str, key: i64) -> Result<usize> {
        let ids = format!("SELECT id FROM messages WHERE {scope}");
        self.conn.execute(&format!("DELETE FROM outbox WHERE message_id IN ({ids})"), [key])?;
        self.conn.execute(&format!("DELETE FROM pending_receipts WHERE message_id IN ({ids})"), [key])?;
        Ok(self.conn.execute(&format!("DELETE FROM messages WHERE {scope}"), [key])?)
    }

    /// Advance a message's status if the state machine allows it. Returns the
    /// new status when it changed. `contact` must match, so one contact's
    /// receipt can't touch another conversation.
    ///
    /// For our own group messages `contact` is one member: their status is
    /// tracked in `group_status`, and the message shows the lowest status
    /// over every member it was sent to (§5.5.7).
    pub fn advance_status(&self, id: &MessageId, contact: ContactId, to: DeliveryStatus) -> Result<Option<DeliveryStatus>> {
        let group_outgoing: Option<bool> = self
            .conn
            .query_row(
                "SELECT outgoing FROM messages WHERE id = ?1 AND group_ref IS NOT NULL",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        if group_outgoing == Some(true) {
            return self.advance_group_status(id, contact, to);
        }
        let current: Option<i64> = self
            .conn
            .query_row(
                "SELECT status FROM messages WHERE id = ?1 AND contact_id = ?2",
                params![id, contact],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else { return Ok(None) };
        if !status(current)?.can_advance_to(to) {
            return Ok(None);
        }
        self.conn.execute("UPDATE messages SET status = ?2 WHERE id = ?1", params![id, to.code()])?;
        Ok(Some(to))
    }

    /// Incoming messages in `contact` up to and including `up_to` (display
    /// order) that are not yet read.
    pub fn unread_incoming_up_to(&self, contact: ContactId, up_to: &MessageId) -> Result<Vec<MessageId>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id FROM messages m, messages u
             WHERE u.id = ?2 AND u.contact_id = ?1 AND m.contact_id = ?1 AND m.outgoing = 0
               AND m.group_ref IS NULL AND u.group_ref IS NULL AND m.status != ?3 AND (m.sent_at_ms, m.id) <= (u.sent_at_ms, u.id)
             ORDER BY m.sent_at_ms, m.id",
        )?;
        let rows = stmt.query_map(params![contact, up_to, DeliveryStatus::Read.code()], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// IDs of all incoming messages from a contact.
    pub fn incoming_ids(&self, contact: ContactId) -> Result<Vec<MessageId>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM messages WHERE contact_id = ?1 AND outgoing = 0 AND group_ref IS NULL ORDER BY sent_at_ms, id")?;
        let rows = stmt.query_map([contact], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ───────────── outbox ─────────────

    pub fn push_outbox(&self, contact: ContactId, message_id: Option<&MessageId>, envelope: &[u8], now_ms: u64) -> Result<i64> {
        self.push_outbox_to(contact, None, message_id, envelope, now_ms)
    }

    /// Queue an envelope; with `group`, it goes to the member's inbox for that group.
    pub fn push_outbox_to(
        &self,
        contact: ContactId,
        group: Option<GroupRef>,
        message_id: Option<&MessageId>,
        envelope: &[u8],
        now_ms: u64,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO outbox (contact_id, message_id, envelope, next_attempt_ms, created_ms, group_ref)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
            params![contact, message_id, envelope, now_ms, group],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Our card changed. If one still waits to be sent to `contact`, note on
    /// it that the new one has to follow, and return true: a card for every
    /// change would only hold up what is queued behind them.
    ///
    /// The one that waits stays, although it is out of date. What is behind it
    /// may need it, and the receiver keeps the keys of only few envelopes that
    /// never came.
    pub fn card_changed(&self, contact: ContactId) -> Result<bool> {
        Ok(self.conn.execute("UPDATE outbox SET card = 2 WHERE contact_id = ?1 AND card > 0 AND held = 0", [contact])? > 0)
    }

    /// Queue an envelope with our card. Older ones that a mailbox has already
    /// needn't be tried directly any more, except the first: what is behind it
    /// may need it. And except the one that is our contact request.
    pub fn push_card(&self, contact: ContactId, envelope: &[u8], now_ms: u64) -> Result<i64> {
        self.conn.execute(
            "DELETE FROM outbox WHERE contact_id = ?1 AND card > 0 AND held = 1
               AND seq > (SELECT min(seq) FROM outbox WHERE contact_id = ?1 AND card > 0)
               AND seq IS NOT (SELECT request FROM invites WHERE contact_id = ?1)",
            [contact],
        )?;
        let seq = self.push_outbox(contact, None, envelope, now_ms)?;
        self.conn.execute("UPDATE outbox SET card = 1 WHERE seq = ?1", [seq])?;
        Ok(seq)
    }

    /// Queue an envelope that `from` asked us to pass on to `member` of
    /// `group` (§5.5.7). At most `hops` others may do so after us.
    pub fn push_passed_on(
        &self,
        from: ContactId,
        member: ContactId,
        group: GroupRef,
        hops: u32,
        envelope: &[u8],
        now_ms: u64,
    ) -> Result<i64> {
        let seq = self.push_outbox_to(member, Some(group), None, envelope, now_ms)?;
        self.conn.execute("UPDATE outbox SET passed_from = ?2, hops = ?3 WHERE seq = ?1", params![seq, from, hops])?;
        Ok(seq)
    }

    /// Queue a copy of `original` for `to`, who passes it on to the member it
    /// is for: `envelope` is the one for `to`. The original stays, as we may
    /// get through to the member first, or have to ask somebody else. Until
    /// then it no longer holds up what is behind it.
    pub fn push_copy(&self, to: ContactId, original: &OutboxRow, envelope: &[u8], now_ms: u64) -> Result<i64> {
        let seq = self.push_outbox_to(to, original.group, original.message_id.as_ref(), envelope, now_ms)?;
        // As old as the original, so that both expire together.
        self.conn.execute(
            "UPDATE outbox SET member = ?2, passed_from = ?3, copy_of = ?4, created_ms = ?5 WHERE seq = ?1",
            params![seq, original.contact_id, original.passed_from, original.seq, original.created_ms],
        )?;
        self.conn.execute("UPDATE outbox SET held = 2 WHERE seq = ?1", [original.seq])?;
        Ok(seq)
    }

    /// The bytes waiting here to be passed on: for `from`, and for everyone.
    /// Each entry counts a little more than its envelope.
    pub fn passed_on_bytes(&self, from: ContactId) -> Result<(u64, u64)> {
        Ok(self.conn.query_row(
            // The index has all but the lengths, so no envelope is read.
            "SELECT coalesce(sum((length(o.envelope) + 512) * (i.passed_from = ?1)), 0),
                    coalesce(sum(length(o.envelope) + 512), 0)
             FROM outbox i JOIN outbox o ON o.seq = i.seq WHERE i.passed_from IS NOT NULL AND i.member IS NULL",
            [from],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// The group entries that somebody in between might have to pass on, as
    /// they are for somebody who isn't our contact or whom we couldn't reach
    /// lately. Oldest first; not those that somebody has a copy of. With
    /// `true` for one that somebody took who may not get through to them.
    pub fn outbox_group_waiting(&self) -> Result<Vec<(i64, GroupLine, bool)>> {
        let mut stmt = self.conn.prepare(
            "SELECT o.seq, o.contact_id, o.group_ref, o.passed_from, o.unsure
             FROM outbox o JOIN contacts c ON c.id = o.contact_id
             WHERE (o.held = 0 OR (o.held = 3 AND o.unsure != 0)) AND o.member IS NULL AND o.group_ref IS NOT NULL
               AND (c.missed != 0 OR c.state != ?1)
             ORDER BY +o.seq", // so that it goes by the index, and reads no envelope
        )?;
        let rows = stmt.query_map([ContactState::Accepted.code()], |r| {
            Ok((r.get(0)?, GroupLine { member: r.get(1)?, group: r.get(2)?, passed_from: r.get(3)? }, r.get(4)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// How many copies wait for `to` to take them, of ours or of what `from`
    /// asked us to pass on.
    pub fn outbox_copies_waiting(&self, to: ContactId, from: Option<ContactId>) -> Result<usize> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM outbox WHERE contact_id = ?1 AND held = 0 AND member IS NOT NULL AND passed_from IS ?2",
            params![to, from],
            |r| r.get(0),
        )?)
    }

    /// Copies that wait for somebody we couldn't reach lately: for whom, and
    /// of what. Not when another one has a copy already: this one was asked as
    /// they surely get through.
    pub fn outbox_copies_stuck(&self) -> Result<Vec<(ContactId, GroupLine)>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT o.contact_id, o.member, o.group_ref, o.passed_from
             FROM outbox o JOIN contacts c ON c.id = o.contact_id
             WHERE o.held = 0 AND o.member IS NOT NULL AND c.missed != 0
               AND NOT EXISTS (SELECT 1 FROM outbox original WHERE original.seq = o.copy_of AND original.unsure != 0)",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get(0)?, GroupLine { member: r.get(1)?, group: r.get(2)?, passed_from: r.get(3)? }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Drop those copies of `line` that are stuck at `to`. Their originals
    /// wait for somebody again.
    pub fn outbox_take_back(&self, to: ContactId, line: &GroupLine) -> Result<()> {
        self.take_back(
            "contact_id = ?1 AND held = 0 AND member = ?2 AND group_ref = ?3 AND passed_from IS ?4
             AND copy_of NOT IN (SELECT seq FROM outbox WHERE unsure != 0)",
            &[&to, &line.member, &line.group, &line.passed_from],
        )
    }

    /// `contact` won't pass anything on for us any more, in `group` or (with
    /// `None`) in any: as [`Db::outbox_take_back`], for all they have.
    pub fn outbox_drop_forwards(&self, contact: ContactId, group: Option<GroupRef>) -> Result<()> {
        self.take_back("contact_id = ?1 AND member IS NOT NULL AND (?2 IS NULL OR group_ref = ?2)", &[&contact, &group])
    }

    fn take_back(&self, which: &str, params: &[&dyn rusqlite::ToSql]) -> Result<()> {
        self.conn.execute(
            &format!(
                "UPDATE outbox SET held = iif(unsure, 3, 0)
                 WHERE held = 2 AND seq IN (SELECT copy_of FROM outbox WHERE {which})"
            ),
            params,
        )?;
        self.conn.execute(&format!("DELETE FROM outbox WHERE {which}"), params)?;
        Ok(())
    }

    /// The copy of `original` is with somebody who passes it on, but may not
    /// be `sure` to get through. We still try it directly.
    pub fn outbox_copy_taken(&self, original: i64, sure: bool) -> Result<()> {
        self.conn
            .execute("UPDATE outbox SET held = 3, unsure = ?2 WHERE seq = ?1 AND held = 2", params![original, !sure])?;
        Ok(())
    }

    /// The copy of `original` didn't make it. At `retry_ms` somebody gets
    /// another one ([`Db::outbox_ask_again`]).
    pub fn outbox_copy_lost(&self, original: i64, retry_ms: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE outbox SET attempts = attempts + 1, next_attempt_ms = ?2 WHERE seq = ?1 AND held = 2",
            params![original, retry_ms],
        )?;
        Ok(())
    }

    /// Entries whose copy was lost and that are due wait for somebody again.
    pub fn outbox_ask_again(&self, now_ms: u64) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE outbox SET held = iif(unsure, 3, 0)
             WHERE seq IN (SELECT seq FROM outbox WHERE held = 2) AND next_attempt_ms <= ?1
               AND NOT EXISTS (SELECT 1 FROM outbox copy WHERE copy.copy_of = outbox.seq)",
            [now_ms],
        )?)
    }

    /// Whether somebody still has to take a copy of `original`.
    pub fn outbox_has_copy(&self, original: i64) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS(SELECT 1 FROM outbox WHERE copy_of = ?1)", [original], |r| r.get(0))?)
    }

    /// `original` arrived by itself: nobody needs to pass it on.
    pub fn outbox_drop_copies(&self, original: i64) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM outbox WHERE copy_of = ?1", [original])?)
    }

    /// Note whether we got through to `contact`, or failed to a few times.
    pub fn set_missed(&self, contact: ContactId, missed: bool) -> Result<()> {
        self.conn.execute("UPDATE contacts SET missed = ?2 WHERE id = ?1 AND missed != ?2", params![contact, missed])?;
        Ok(())
    }

    /// Whether we couldn't reach `contact` the last few times.
    pub fn missed(&self, contact: ContactId) -> Result<bool> {
        let missed = self.conn.query_row("SELECT missed FROM contacts WHERE id = ?1", [contact], |r| r.get(0));
        Ok(missed.optional()?.unwrap_or(false))
    }

    /// The oldest entry of every contact's queue, plus entries that a mailbox
    /// holds (§7.6.6). Only heads are ever sent, so envelopes leave in ratchet
    /// order; one that is held already left once, so it no longer blocks the
    /// ones behind it.
    ///
    /// A contact request that an invite pass is for (§6.7) goes first: until
    /// it is there, their phone takes nothing else from us.
    ///
    /// Queues of their own have the entries that another member has a copy of,
    /// and those we pass on, one for each contact they came from: they are not
    /// on our ratchet, and mustn't hold up what is. For the same reason, what
    /// we pass on comes last.
    pub fn outbox_heads(&self) -> Result<Vec<OutboxRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {OUTBOX_COLS} FROM outbox WHERE seq IN (
                 SELECT seq FROM outbox WHERE held = 1
                 UNION ALL
                 SELECT coalesce(max(CASE WHEN seq = request AND state = 1 THEN seq END), min(seq))
                 FROM outbox LEFT JOIN invites USING (contact_id) WHERE held != 1
                 GROUP BY contact_id, held > 0, CASE WHEN member IS NULL THEN passed_from END)
             ORDER BY member IS NULL AND passed_from IS NOT NULL, next_attempt_ms, seq"
        ))?;
        let rows = stmt.query_map([], outbox_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn outbox_entry(&self, seq: i64) -> Result<Option<OutboxRow>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {OUTBOX_COLS} FROM outbox WHERE seq = ?1"), [seq], outbox_row)
            .optional()?)
    }

    pub fn outbox_len(&self) -> Result<u64> {
        Ok(self.conn.query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))?)
    }

    /// Remove an entry (ACKed, expired or abandoned). Returns whether it existed.
    pub fn outbox_remove(&self, seq: i64) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM outbox WHERE seq = ?1", [seq])? == 1)
    }

    /// Remove the entries that carry `message_id` to `contact`, also through
    /// another member, e.g. once a receipt proves it arrived.
    pub fn outbox_remove_message(&self, contact: ContactId, message_id: &MessageId) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM outbox WHERE coalesce(member, contact_id) = ?1 AND message_id = ?2",
            params![contact, message_id],
        )?)
    }

    /// Remove all that waits for `contact`, also what somebody else would pass
    /// on to them for us.
    pub fn outbox_clear_contact(&self, contact: ContactId) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM outbox WHERE contact_id = ?1 OR (member = ?1 AND passed_from IS NULL)",
            [contact],
        )?)
    }

    /// Record a failed attempt and when to try again.
    pub fn outbox_retry_later(&self, seq: i64, next_attempt_ms: u64, error: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE outbox SET attempts = attempts + 1, next_attempt_ms = ?2, last_error = ?3 WHERE seq = ?1",
            params![seq, next_attempt_ms, error],
        )?;
        Ok(())
    }

    /// Put a new envelope in the place of one the recipient couldn't read. If
    /// the old one waits in a mailbox ([`Db::outbox_hold`]), this one doesn't
    /// yet. Returns whether the entry still existed.
    pub fn outbox_reseal(&self, seq: i64, envelope: &[u8]) -> Result<bool> {
        Ok(self.conn.execute("UPDATE outbox SET envelope = ?2, held = 0 WHERE seq = ?1", params![seq, envelope])? == 1)
    }

    /// Only an intermittent mailbox took this entry: keep it, retry it
    /// directly from `next_attempt_ms` on (§7.6.6). It no longer counts as
    /// waiting, so if it is an outdated card, the caller sends the new one.
    pub fn outbox_hold(&self, seq: i64, next_attempt_ms: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE outbox SET held = 1, attempts = attempts + 1, next_attempt_ms = ?2, last_error = NULL,
                 card = min(card, 1) WHERE seq = ?1",
            params![seq, next_attempt_ms],
        )?;
        Ok(())
    }

    /// Make every entry due now (the network changed, §6.4 step 4). Whom we
    /// couldn't reach on the old one, we may on this one.
    pub fn outbox_retry_all_now(&self, now_ms: u64) -> Result<usize> {
        self.conn.execute("UPDATE contacts SET missed = 0 WHERE missed != 0", [])?;
        Ok(self.conn.execute("UPDATE outbox SET next_attempt_ms = ?1 WHERE next_attempt_ms > ?1", [now_ms])?)
    }

    /// Accepted contacts, the one we wrote with last first.
    pub fn contacts_by_last_message(&self) -> Result<Vec<ContactId>> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id FROM contacts c LEFT JOIN messages m ON m.contact_id = c.id WHERE c.state = ?1
             GROUP BY c.id ORDER BY max(coalesce(max(m.sent_at_ms), 0), c.added_at * 1000) DESC, c.id",
        )?;
        let rows = stmt.query_map([ContactState::Accepted.code()], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The contacts something waits for: a queued envelope or an unfinished
    /// transfer. And those we couldn't reach lately, as they may be needed to
    /// pass something on.
    pub fn contacts_waiting(&self) -> Result<Vec<ContactId>> {
        let mut stmt = self.conn.prepare(
            "SELECT contact_id FROM outbox UNION
             SELECT id FROM contacts WHERE missed != 0 UNION
             SELECT m.contact_id FROM media x JOIN messages m ON m.id = x.message_id
             WHERE (x.download = 1 OR x.upload = 1) AND m.contact_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Make a contact's queue and their unfinished transfers due now: they
    /// just connected to us.
    pub fn retry_contact_now(&self, contact: ContactId, now_ms: u64) -> Result<()> {
        self.set_missed(contact, false)?;
        self.conn.execute(
            "UPDATE outbox SET next_attempt_ms = ?2 WHERE contact_id = ?1 AND next_attempt_ms > ?2",
            params![contact, now_ms],
        )?;
        self.conn.execute(
            "UPDATE media SET next_attempt_ms = 0 WHERE (download = 1 OR upload = 1)
             AND message_id IN (SELECT id FROM messages WHERE contact_id = ?1)",
            [contact],
        )?;
        Ok(())
    }

    // ───────────── receipts ─────────────

    pub fn add_pending_receipt(&self, contact: ContactId, message_id: &MessageId, kind: ReceiptKind) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO pending_receipts (contact_id, message_id, kind) VALUES (?1, ?2, ?3)",
            params![contact, message_id, kind.code()],
        )?;
        Ok(())
    }

    /// `(contact, kind)` pairs with receipts waiting.
    pub fn pending_receipt_groups(&self) -> Result<Vec<(ContactId, ReceiptKind)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT contact_id, kind FROM pending_receipts ORDER BY contact_id, kind")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        rows.map(|r| {
            let (c, k) = r?;
            Ok((c, ReceiptKind::from_code(k).ok_or(StoreError::Corrupt("receipt kind"))?))
        })
        .collect()
    }

    /// Remove and return up to `limit` pending receipts of one kind for a contact.
    pub fn take_pending_receipts(&self, contact: ContactId, kind: ReceiptKind, limit: usize) -> Result<Vec<MessageId>> {
        let ids: Vec<MessageId> = {
            let mut stmt = self.conn.prepare(
                "SELECT message_id FROM pending_receipts WHERE contact_id = ?1 AND kind = ?2
                 ORDER BY message_id LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![contact, kind.code(), limit as i64], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut del =
            self.conn.prepare("DELETE FROM pending_receipts WHERE contact_id = ?1 AND kind = ?2 AND message_id = ?3")?;
        for id in &ids {
            del.execute(params![contact, kind.code(), id])?;
        }
        Ok(ids)
    }

    /// Drop every receipt of one kind that wasn't sent yet.
    pub fn drop_pending_receipts(&self, kind: ReceiptKind) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM pending_receipts WHERE kind = ?1", [kind.code()])?)
    }

    // ───────────── seen envelopes ─────────────

    /// Record an envelope hash. Returns `false` if it was already seen.
    pub fn mark_seen(&self, hash: &[u8; 32], now_ms: u64) -> Result<bool> {
        Ok(self
            .conn
            .execute("INSERT OR IGNORE INTO seen_envelopes (hash, seen_ms) VALUES (?1, ?2)", params![hash, now_ms])?
            == 1)
    }

    pub fn is_seen(&self, hash: &[u8; 32]) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM seen_envelopes WHERE hash = ?1", [hash], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Forget hashes older than `before_ms` (past the mailbox TTL a replay is
    /// no longer possible from an honest node).
    pub fn prune_seen(&self, before_ms: u64) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM seen_envelopes WHERE seen_ms < ?1", [before_ms])?)
    }

    // ───────────── media chunks ─────────────

    /// Record the chunk list of a media message (from its manifest).
    pub fn put_chunk_ids(&self, message_id: &MessageId, chunk_ids: &[[u8; 32]]) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("INSERT OR IGNORE INTO chunks (message_id, idx, chunk_id) VALUES (?1, ?2, ?3)")?;
        for (i, id) in chunk_ids.iter().enumerate() {
            stmt.execute(params![message_id, i as i64, id])?;
        }
        Ok(())
    }

    /// Store a chunk's (still encrypted) bytes.
    pub fn store_chunk(&self, message_id: &MessageId, idx: u32, data: &[u8]) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE chunks SET data = ?3 WHERE message_id = ?1 AND idx = ?2",
            params![message_id, idx, data],
        )? == 1)
    }

    /// Chunks still to fetch, in order: `(idx, chunk_id)`. Drives resume (§8.3).
    pub fn missing_chunks(&self, message_id: &MessageId) -> Result<Vec<(u32, [u8; 32])>> {
        let mut stmt = self
            .conn
            .prepare("SELECT idx, chunk_id FROM chunks WHERE message_id = ?1 AND data IS NULL ORDER BY idx")?;
        let rows = stmt.query_map([message_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Bytes of a chunk we hold, by chunk ID (to serve `/mesh/chunk`).
    pub fn chunk_data(&self, chunk_id: &[u8; 32]) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT data FROM chunks WHERE chunk_id = ?1 AND data IS NOT NULL LIMIT 1",
                [chunk_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Store all chunks of an outgoing file we encrypted: `(chunk_id, ciphertext)` in order.
    pub fn put_chunks(&self, message_id: &MessageId, chunks: &[([u8; 32], Vec<u8>)]) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("INSERT INTO chunks (message_id, idx, chunk_id, data) VALUES (?1, ?2, ?3, ?4)")?;
        for (i, (id, data)) in chunks.iter().enumerate() {
            stmt.execute(params![message_id, i as i64, id, data])?;
        }
        Ok(())
    }

    /// Ciphertext of chunk `idx` of a message, if we hold it.
    pub fn chunk_at(&self, message_id: &MessageId, idx: u32) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row("SELECT data FROM chunks WHERE message_id = ?1 AND idx = ?2", params![message_id, idx], |r| {
                r.get::<_, Option<Vec<u8>>>(0)
            })
            .optional()?
            .flatten())
    }

    pub fn chunk_progress(&self, message_id: &MessageId) -> Result<ChunkProgress> {
        Ok(self.conn.query_row(
            "SELECT count(*), count(data), coalesce(sum(uploaded), 0) FROM chunks WHERE message_id = ?1",
            [message_id],
            |r| Ok(ChunkProgress { total: r.get(0)?, have: r.get(1)?, uploaded: r.get(2)? }),
        )?)
    }

    /// Outgoing chunks not yet in the recipient's mailbox: `(idx, chunk_id)`.
    pub fn chunks_to_upload(&self, message_id: &MessageId) -> Result<Vec<(u32, [u8; 32])>> {
        let mut stmt = self.conn.prepare(
            "SELECT idx, chunk_id FROM chunks WHERE message_id = ?1 AND uploaded = 0 AND data IS NOT NULL ORDER BY idx",
        )?;
        let rows = stmt.query_map([message_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_uploaded(&self, message_id: &MessageId, idx: u32) -> Result<()> {
        self.conn
            .execute("UPDATE chunks SET uploaded = 1 WHERE message_id = ?1 AND idx = ?2", params![message_id, idx])?;
        Ok(())
    }

    // ───────────── media transfers (§8.3) ─────────────

    /// Start tracking a media message. No-op if it is tracked already.
    pub fn insert_media(&self, message_id: &MessageId, download: TransferState) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO media (message_id, download) VALUES (?1, ?2)",
            params![message_id, download.code()],
        )?;
        Ok(())
    }

    pub fn media(&self, message_id: &MessageId) -> Result<Option<MediaRow>> {
        self.conn
            .query_row(&format!("{MEDIA_SELECT} WHERE x.message_id = ?1"), [message_id], media_row)
            .optional()?
            .map(finish_media)
            .transpose()
    }

    /// Transfers with work left (download or upload pending), due by `now_ms`.
    pub fn media_due(&self, now_ms: u64) -> Result<Vec<MediaRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "{MEDIA_SELECT} WHERE (x.download = 1 OR x.upload = 1) AND x.next_attempt_ms <= ?1 ORDER BY m.sent_at_ms"
        ))?;
        let rows = stmt.query_map([now_ms], media_row)?;
        rows.map(|r| finish_media(r?)).collect()
    }

    /// Earliest `next_attempt_ms` of any pending transfer.
    pub fn media_next_due(&self) -> Result<Option<u64>> {
        Ok(self.conn.query_row(
            "SELECT min(next_attempt_ms) FROM media WHERE download = 1 OR upload = 1",
            [],
            |r| r.get(0),
        )?)
    }

    /// Set the download state. Asking again (`Pending`) clears the backoff.
    pub fn set_download(&self, message_id: &MessageId, state: TransferState) -> Result<()> {
        self.conn.execute(
            "UPDATE media SET download = ?2, attempts = 0, next_attempt_ms = 0, last_error = NULL WHERE message_id = ?1",
            params![message_id, state.code()],
        )?;
        Ok(())
    }

    pub fn set_upload(&self, message_id: &MessageId, state: TransferState) -> Result<()> {
        self.conn.execute(
            "UPDATE media SET upload = ?2, attempts = 0, next_attempt_ms = 0, last_error = NULL WHERE message_id = ?1",
            params![message_id, state.code()],
        )?;
        Ok(())
    }

    /// Back off after a transfer attempt that left work to do. `progressed`
    /// resets the attempt count, so a slow but moving transfer retries fast.
    pub fn media_retry_later(&self, message_id: &MessageId, progressed: bool, next_attempt_ms: u64, error: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE media SET attempts = CASE WHEN ?2 THEN 0 ELSE attempts + 1 END,
                 next_attempt_ms = ?3, last_error = ?4 WHERE message_id = ?1",
            params![message_id, progressed, next_attempt_ms, error],
        )?;
        Ok(())
    }

    /// Retry every pending transfer now (the network changed, §8.3 resume).
    pub fn media_retry_all_now(&self) -> Result<usize> {
        Ok(self.conn.execute("UPDATE media SET next_attempt_ms = 0 WHERE download = 1 OR upload = 1", [])?)
    }

    // ───────────── nodes and inboxes ─────────────

    /// Our mailbox account on the node that holds `inbox_id`: the node's
    /// addresses and the MOK seed.
    pub fn account_for_inbox(&self, inbox_id: &[u8]) -> Result<Option<(Vec<String>, [u8; 32])>> {
        Ok(self
            .conn
            .query_row(
                "SELECT n.addr, s.value, a.mok_secret FROM inboxes i JOIN nodes n ON n.id = i.node_id
                 JOIN mailbox_accounts a ON a.node_id = i.node_id
                 LEFT JOIN settings s ON s.key = ?2 || n.id WHERE i.inbox_id = ?1",
                params![inbox_id, NODE_MORE_ADDRS],
                |r| Ok((all_addrs(r.get(0)?, r.get(1)?), r.get(2)?)),
            )
            .optional()?)
    }

    /// Add a node (or return the existing one with that address).
    pub fn add_node(&self, addr: &str, now: u64) -> Result<i64> {
        self.add_node_with(addr, NodeKind::Added, 0, now)
    }

    /// Add a node, or upgrade an existing one: a paired node stays paired,
    /// and a known availability replaces an unknown one.
    pub fn add_node_with(&self, addr: &str, kind: NodeKind, availability: u32, now: u64) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO nodes (addr, added_at, kind, availability) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(addr) DO UPDATE SET
                 kind = CASE WHEN nodes.kind = 1 OR excluded.kind = 1 THEN 1 ELSE nodes.kind END,
                 availability = CASE WHEN excluded.availability != 0 THEN excluded.availability ELSE nodes.availability END",
            params![addr, now, kind.code(), availability],
        )?;
        Ok(self.conn.query_row("SELECT id FROM nodes WHERE addr = ?1", [addr], |r| r.get(0))?)
    }

    pub fn nodes(&self) -> Result<Vec<NodeRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT n.id, n.addr, n.enabled, n.added_at, n.kind, n.availability, n.ok_count, n.fail_count, n.last_ok,
                 s.value FROM nodes n LEFT JOIN settings s ON s.key = ?1 || n.id ORDER BY n.id",
        )?;
        let rows = stmt.query_map([NODE_MORE_ADDRS], |r| {
            Ok(NodeRow {
                id: r.get(0)?,
                addr: r.get(1)?,
                more_addrs: more_addrs(r.get(9)?),
                enabled: r.get(2)?,
                added_at: r.get(3)?,
                kind: NodeKind::from_code(r.get(4)?),
                availability: r.get(5)?,
                ok_count: r.get(6)?,
                fail_count: r.get(7)?,
                last_ok: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Point our own helper node's row at `addr`, with `more` to try after it
    /// (§7.6.1), keeping its id, account and inboxes when only addresses
    /// changed.
    pub fn upsert_own_node(&self, addr: &str, more: &[String], now: u64) -> Result<i64> {
        let id = self.own_node_at(addr, now)?;
        self.set_node_more_addrs(id, more)?;
        Ok(id)
    }

    /// Replace the addresses to try after a node's first.
    pub fn set_node_more_addrs(&self, id: i64, more: &[String]) -> Result<()> {
        self.set_setting(&format!("{NODE_MORE_ADDRS}{id}"), (!more.is_empty()).then(|| more.join("\n")).as_deref())
    }

    /// A node moved: `addr` is its first address now, `more` the others.
    /// False, and nothing changes, if another node is already at `addr`.
    pub fn move_node(&self, id: i64, addr: &str, more: &[String]) -> Result<bool> {
        if self.conn.execute("UPDATE OR IGNORE nodes SET addr = ?2 WHERE id = ?1", params![id, addr])? == 0 {
            return Ok(false);
        }
        self.set_node_more_addrs(id, more)?;
        Ok(true)
    }

    /// Remember that we have this node from `contact`'s card, so that card
    /// may also tell us where it moved.
    pub fn set_node_from(&self, id: i64, contact: ContactId) -> Result<()> {
        self.set_setting(&format!("{NODE_FROM}{id}"), Some(&contact.to_string()))
    }

    /// The contact whose card we have this node from.
    pub fn node_from(&self, id: i64) -> Result<Option<ContactId>> {
        Ok(self.setting(&format!("{NODE_FROM}{id}"))?.and_then(|v| v.parse().ok()))
    }

    fn own_node_at(&self, addr: &str, now: u64) -> Result<i64> {
        let own: Option<i64> = self
            .conn
            .query_row("SELECT id FROM nodes WHERE kind = 3 ORDER BY id LIMIT 1", [], |r| r.get(0))
            .optional()?;
        let taken: Option<i64> =
            self.conn.query_row("SELECT id FROM nodes WHERE addr = ?1", [addr], |r| r.get(0)).optional()?;
        match (own, taken) {
            (Some(id), None) => {
                self.conn.execute("UPDATE nodes SET addr = ?2, enabled = 1 WHERE id = ?1", params![id, addr])?;
                Ok(id)
            }
            (Some(id), Some(t)) if id == t => Ok(id),
            (_, Some(t)) => {
                self.conn.execute("UPDATE nodes SET kind = 3, availability = 2 WHERE id = ?1", [t])?;
                Ok(t)
            }
            (None, None) => self.add_node_with(addr, NodeKind::Own, 2, now),
        }
    }

    /// Count one mailbox sync against the node. Counts are halved past 64,
    /// so uptime follows the last few days rather than all time.
    pub fn record_node_result(&self, id: i64, ok: bool, now: u64) -> Result<()> {
        let sql = if ok {
            "UPDATE nodes SET ok_count = ok_count + 1, last_ok = ?2 WHERE id = ?1"
        } else {
            "UPDATE nodes SET fail_count = fail_count + 1 WHERE id = ?1 AND ?2 >= 0"
        };
        self.conn.execute(sql, params![id, now])?;
        self.conn.execute(
            "UPDATE nodes SET ok_count = ok_count / 2, fail_count = fail_count / 2
             WHERE id = ?1 AND ok_count + fail_count > 64",
            [id],
        )?;
        Ok(())
    }

    pub fn set_node_enabled(&self, id: i64, enabled: bool) -> Result<()> {
        self.conn.execute("UPDATE nodes SET enabled = ?2 WHERE id = ?1", params![id, enabled])?;
        Ok(())
    }

    pub fn remove_node(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM nodes WHERE id = ?1", [id])?;
        // SQLite may give the id to the next node.
        self.set_node_more_addrs(id, &[])?;
        self.set_setting(&format!("{NODE_FROM}{id}"), None)
    }

    pub fn add_inbox(&self, inbox_id: &[u8; 32], node_id: i64, now: u64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO inboxes (inbox_id, node_id, created_at) VALUES (?1, ?2, ?3)",
            params![inbox_id, node_id, now],
        )?;
        Ok(())
    }

    /// Bind an inbox handed out in a card to the contact who used it.
    pub fn bind_inbox(&self, inbox_id: &[u8; 32], contact: ContactId) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE inboxes SET contact_id = ?2 WHERE inbox_id = ?1 AND contact_id IS NULL",
            params![inbox_id, contact],
        )? == 1)
    }

    /// `(inbox_id, node_id, contact)` of every inbox; `contact` once bound.
    pub fn inboxes(&self) -> Result<Vec<InboxRow>> {
        let mut stmt = self.conn.prepare("SELECT inbox_id, node_id, contact_id FROM inboxes ORDER BY created_at")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ───────────── mailbox accounts (§7.2–7.3) ─────────────

    /// Create the account row for a node with this MOK unless one exists.
    pub fn ensure_mailbox_account(&self, node_id: i64, mok_secret: &[u8; 32], now: u64) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO mailbox_accounts (node_id, mok_secret, created_at) VALUES (?1, ?2, ?3)",
            params![node_id, mok_secret, now],
        )?;
        Ok(())
    }

    /// Accounts on enabled nodes.
    pub fn mailbox_accounts(&self) -> Result<Vec<MailboxAccountRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.node_id, n.addr, a.mok_secret, a.registered, a.push, s.value FROM mailbox_accounts a
             JOIN nodes n ON n.id = a.node_id LEFT JOIN settings s ON s.key = ?1 || n.id
             WHERE n.enabled = 1 ORDER BY a.node_id",
        )?;
        let rows = stmt.query_map([NODE_MORE_ADDRS], |r| {
            Ok(MailboxAccountRow {
                node_id: r.get(0)?,
                addrs: all_addrs(r.get(1)?, r.get(5)?),
                mok_secret: r.get(2)?,
                registered: r.get(3)?,
                push: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_mailbox_registered(&self, node_id: i64, registered: bool) -> Result<()> {
        self.conn
            .execute("UPDATE mailbox_accounts SET registered = ?2 WHERE node_id = ?1", params![node_id, registered])?;
        Ok(())
    }

    /// Record a successful `Register` and whether the node will push (§7.5).
    pub fn set_mailbox_push(&self, node_id: i64, push: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE mailbox_accounts SET registered = 1, push = ?2 WHERE node_id = ?1",
            params![node_id, push],
        )?;
        Ok(())
    }

    /// Register again everywhere (`Register` is an upsert), e.g. to hand
    /// every node a new push endpoint.
    pub fn reregister_all(&self) -> Result<()> {
        self.conn.execute("UPDATE mailbox_accounts SET registered = 0", [])?;
        Ok(())
    }

    // ───────────── drafts and mutes ─────────────

    /// Keep the text typed in a chat until it is sent; `None` or empty drops
    /// it. `chat` is a contact, or a group's reference negated.
    pub fn set_draft(&self, chat: i64, text: Option<&str>) -> Result<()> {
        self.set_setting(&format!("{DRAFT}{chat}"), text.filter(|t| !t.is_empty()))
    }

    /// Every draft, by chat as in [`Db::set_draft`].
    pub fn drafts(&self) -> Result<Vec<(i64, String)>> {
        self.settings_by_chat(DRAFT)
    }

    pub fn set_contact_muted(&self, id: ContactId, muted: bool) -> Result<()> {
        self.set_setting(&format!("{MUTED}{id}"), muted.then_some("1"))
    }

    pub fn muted_contacts(&self) -> Result<Vec<ContactId>> {
        Ok(self.settings_by_chat(MUTED)?.into_iter().map(|(id, _)| id).collect())
    }

    /// The settings named `prefix` and a chat's number.
    pub(crate) fn settings_by_chat(&self, prefix: &str) -> Result<Vec<(i64, String)>> {
        let mut st = self.conn.prepare("SELECT key, value FROM settings WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key")?;
        let rows = st.query_map([prefix], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (key, value) = row?;
            if let Some(chat) = key.strip_prefix(prefix).and_then(|n| n.parse().ok()) {
                out.push((chat, value));
            }
        }
        Ok(out)
    }

    // ───────────── settings ─────────────

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    /// Set `key`, or remove it with `None`.
    pub fn set_setting(&self, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(v) => self.conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, v],
            )?,
            None => self.conn.execute("DELETE FROM settings WHERE key = ?1", [key])?,
        };
        Ok(())
    }

    /// Inboxes on `node_id` in sync state `state`.
    pub fn inboxes_in_state(&self, node_id: i64, state: InboxSync) -> Result<Vec<[u8; 32]>> {
        let mut stmt = self
            .conn
            .prepare("SELECT inbox_id FROM inboxes WHERE node_id = ?1 AND sync_state = ?2 ORDER BY created_at")?;
        let rows = stmt.query_map(params![node_id, state.code()], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_inbox_sync(&self, inbox_id: &[u8; 32], state: InboxSync) -> Result<()> {
        self.conn
            .execute("UPDATE inboxes SET sync_state = ?2 WHERE inbox_id = ?1", params![inbox_id, state.code()])?;
        Ok(())
    }

    pub fn remove_inbox(&self, inbox_id: &[u8; 32]) -> Result<()> {
        self.conn.execute("DELETE FROM inboxes WHERE inbox_id = ?1", [inbox_id])?;
        Ok(())
    }

    /// Mark every inbox bound to `contact` for deletion on its node (blocking, §7.2).
    pub fn retire_contact_inboxes(&self, contact: ContactId) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE inboxes SET sync_state = ?2 WHERE contact_id = ?1",
            params![contact, InboxSync::DeletePending.code()],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn store() -> Store {
        Store::open_in_memory(&[7; 32]).unwrap()
    }

    fn identity() -> IdentityRow {
        IdentityRow {
            ik_secret: [1; 32],
            dk_secret: [2; 32],
            olm_account: "acct".into(),
            fallback_key: [3; 32],
            pickle_key: [4; 32],
            locator_secret: [5; 32],
            display_name: "Me".into(),
            created_at: 100,
        }
    }

    fn contact(db: &Db<'_>, ik: u8) -> ContactId {
        db.insert_contact(&NewContact {
            identity_key: [ik; 32],
            display_name: format!("c{ik}"),
            card: vec![ik; 10],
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

    #[test]
    fn identity_is_single_row() {
        let s = store();
        let db = s.db();
        assert!(db.identity().unwrap().is_none());
        db.insert_identity(&identity()).unwrap();
        assert!(matches!(db.insert_identity(&identity()), Err(StoreError::IdentityExists)));
        db.update_olm_account("acct2").unwrap();
        let got = db.identity().unwrap().unwrap();
        assert_eq!(got.olm_account, "acct2");
        assert_eq!(got.ik_secret, [1; 32]);
    }

    #[test]
    fn contacts_crud_and_unique_identity() {
        let s = store();
        let db = s.db();
        let a = contact(&db, 1);
        let b = contact(&db, 2);
        assert!(db
            .insert_contact(&NewContact {
                identity_key: [1; 32],
                display_name: "dup".into(),
                card: vec![],
                card_issued_at: 0,
                state: ContactState::Request,
                added_at: 0
            })
            .is_err());
        assert_eq!(db.contact_by_identity(&[2; 32]).unwrap().unwrap().id, b);
        assert!(db.contact_by_identity(&[9; 32]).unwrap().is_none());
        assert_eq!([2, 9].map(|k| db.contact_id_by_identity(&[k; 32]).unwrap()), [Some(b), None]);
        db.set_contact_state(a, ContactState::Blocked).unwrap();
        db.set_contact_verified(a, true).unwrap();
        db.update_contact_card(a, &[8; 4], 50, "Alice").unwrap();
        let c = db.contact(a).unwrap().unwrap();
        assert_eq!((c.state, c.verified, c.card_issued_at, c.display_name.as_str()), (ContactState::Blocked, true, 50, "Alice"));
        assert_eq!(c.card, vec![8; 4]);
        assert_eq!(db.contacts().unwrap().len(), 2);
        assert!(db.contact(99).unwrap().is_none());
    }

    #[test]
    fn savepoint_undoes_only_its_own_writes() {
        let mut s = store();
        let out: Result<()> = s.write(|db| {
            db.add_node("/dns4/kept", 1)?;
            let inner: Result<()> = db.savepoint(|db| {
                db.add_node("/dns4/undone", 1)?;
                Err(StoreError::Corrupt("boom"))
            });
            assert!(inner.is_err());
            Ok(())
        });
        out.unwrap();
        let nodes = s.db().nodes().unwrap();
        assert_eq!(nodes.len(), 1);
    }

    #[test]
    fn held_envelopes_are_capped_per_sender_and_overall() {
        let s = store();
        let db = s.db();
        let (a, b) = ([1u8; 32], [2u8; 32]);
        for i in 0..5u8 {
            db.hold_envelope(&[i; 32], &a, u64::from(i), b"env", 3, 4).unwrap();
        }
        // Per sender: a keeps its 3 newest.
        let held: Vec<u64> = db.held_envelopes(0).unwrap().into_iter().map(|(_, t, _)| t).collect();
        assert_eq!(held, [2, 3, 4]);
        // Holding the same envelope again keeps its first time.
        db.hold_envelope(&[4; 32], &a, 99, b"env", 3, 4).unwrap();
        assert_eq!(db.held_envelopes(0).unwrap().last().unwrap().1, 4);
        // Overall: b's two push out a's oldest.
        db.hold_envelope(&[10; 32], &b, 10, b"env", 3, 4).unwrap();
        db.hold_envelope(&[11; 32], &b, 11, b"env", 3, 4).unwrap();
        let held: Vec<u64> = db.held_envelopes(0).unwrap().into_iter().map(|(_, t, _)| t).collect();
        assert_eq!(held, [3, 4, 10, 11]);
        // Expired ones go; released ones go.
        assert_eq!(db.held_envelopes(4).unwrap().len(), 3);
        db.release_envelope(&[10; 32]).unwrap();
        assert_eq!(db.held_envelopes(0).unwrap().len(), 2);
        assert!(db.anything_held().unwrap());
    }

    #[test]
    fn a_removed_contact_leaves_nothing_behind() {
        let s = store();
        let db = s.db();
        let (a, b) = (contact(&db, 1), contact(&db, 2));
        for (id, c) in [(1, a), (2, b)] {
            db.insert_message(&msg(id, c, true, 10)).unwrap();
            db.push_outbox(c, Some(&[id; 16]), b"env", 0).unwrap();
        }
        let node = db.add_node("/ip4/1.2.3.4/tcp/1/p2p/x", 0).unwrap();
        db.set_node_from(node, a).unwrap();
        db.add_inbox(&[9; 32], node, 0).unwrap();
        assert!(db.bind_inbox(&[9; 32], a).unwrap());

        db.remove_contact(a).unwrap();
        assert!(db.contact(a).unwrap().is_none());
        assert!(db.message(&[1; 16]).unwrap().is_none());
        assert_eq!(db.outbox_heads().unwrap().iter().map(|r| r.contact_id).collect::<Vec<_>>(), [b]);
        assert_eq!(db.node_from(node).unwrap(), None);
        assert_eq!(db.inboxes_in_state(node, InboxSync::DeletePending).unwrap(), [[9; 32]], "the node is told to drop it");
        assert!(db.message(&[2; 16]).unwrap().is_some(), "the others stay");

        db.remove_contact(b).unwrap();
        let c = contact(&db, 3);
        assert!(c > a && c > b, "nobody gets a removed contact's id");
    }

    #[test]
    fn held_payloads_are_taken_once_and_go_with_their_contact() {
        let s = store();
        let db = s.db();
        let c = contact(&db, 1);
        db.hold_payload(c, 5, b"p1", 2, 10).unwrap();
        db.hold_payload(c, 6, b"p2", 2, 10).unwrap();
        db.hold_payload(c, 7, b"p3", 2, 10).unwrap();
        let taken = db.take_held_payloads(6).unwrap();
        assert_eq!(taken.iter().map(|(_, t, p)| (*t, p.clone())).collect::<Vec<_>>(), [(6, b"p2".to_vec()), (7, b"p3".to_vec())]);
        assert!(db.take_held_payloads(0).unwrap().is_empty());
        db.hold_payload(c, 8, b"p4", 2, 10).unwrap();
        db.conn.execute("DELETE FROM contacts WHERE id = ?1", [c]).unwrap();
        assert!(!db.anything_held().unwrap());
    }

    #[test]
    fn restored_sessions_are_never_used_for_sending() {
        let s = store();
        let db = s.db();
        let c = contact(&db, 1);
        db.upsert_session(&SessionRow { session_id: "old".into(), contact_id: c, pickle: "p".into(), last_used_ms: 10 })
            .unwrap();
        assert_eq!(db.sending_session(c).unwrap().unwrap().session_id, "old");
        assert_eq!(db.retire_sessions_for_sending().unwrap(), 1);
        assert!(db.sending_session(c).unwrap().is_none());
        // Still there for decrypting late messages, even after use.
        db.upsert_session(&SessionRow { session_id: "old".into(), contact_id: c, pickle: "p2".into(), last_used_ms: 99 })
            .unwrap();
        assert_eq!(db.sessions(c).unwrap().len(), 1);
        assert!(db.sending_session(c).unwrap().is_none());
        db.upsert_session(&SessionRow { session_id: "new".into(), contact_id: c, pickle: "n".into(), last_used_ms: 5 })
            .unwrap();
        assert_eq!(db.sending_session(c).unwrap().unwrap().session_id, "new");
    }

    #[test]
    fn sessions_ordered_by_last_use_and_upserted() {
        let s = store();
        let db = s.db();
        let c = contact(&db, 1);
        for (id, t) in [("s1", 10), ("s2", 30), ("s3", 20)] {
            db.upsert_session(&SessionRow { session_id: id.into(), contact_id: c, pickle: id.into(), last_used_ms: t })
                .unwrap();
        }
        let order: Vec<_> = db.sessions(c).unwrap().into_iter().map(|s| s.session_id).collect();
        assert_eq!(order, ["s2", "s3", "s1"]);
        db.upsert_session(&SessionRow { session_id: "s1".into(), contact_id: c, pickle: "new".into(), last_used_ms: 40 })
            .unwrap();
        let first = &db.sessions(c).unwrap()[0];
        assert_eq!((first.session_id.as_str(), first.pickle.as_str()), ("s1", "new"));
    }

    #[test]
    fn messages_dedupe_order_and_status_machine() {
        let s = store();
        let db = s.db();
        let a = contact(&db, 1);
        let b = contact(&db, 2);
        assert!(db.insert_message(&msg(3, a, false, 300)).unwrap());
        assert!(db.insert_message(&msg(1, a, true, 100)).unwrap());
        assert!(db.insert_message(&msg(2, a, false, 100)).unwrap());
        assert!(!db.insert_message(&msg(1, a, true, 999)).unwrap(), "duplicate id accepted");
        let ids: Vec<_> = db.messages(a).unwrap().iter().map(|m| m.id[0]).collect();
        assert_eq!(ids, [1, 2, 3]); // (sent_at_ms, id)

        let id = [1; 16];
        assert_eq!(db.advance_status(&id, a, DeliveryStatus::Mailbox).unwrap(), Some(DeliveryStatus::Mailbox));
        assert_eq!(db.advance_status(&id, b, DeliveryStatus::Read).unwrap(), None, "other contact");
        assert_eq!(db.advance_status(&id, a, DeliveryStatus::Read).unwrap(), Some(DeliveryStatus::Read));
        assert_eq!(db.advance_status(&id, a, DeliveryStatus::Delivered).unwrap(), None);
        assert_eq!(db.advance_status(&[9; 16], a, DeliveryStatus::Sent).unwrap(), None);
        assert_eq!(db.message(&id).unwrap().unwrap().status, DeliveryStatus::Read);
        assert!(db.message(&[9; 16]).unwrap().is_none());

        assert_eq!(db.unread_incoming_up_to(a, &[2; 16]).unwrap(), vec![[2; 16]]);
        assert_eq!(db.unread_incoming_up_to(a, &[3; 16]).unwrap(), vec![[2; 16], [3; 16]]);
        assert!(db.unread_incoming_up_to(b, &[3; 16]).unwrap().is_empty());
        assert_eq!(db.incoming_ids(a).unwrap(), vec![[2; 16], [3; 16]]);

        // Corrupt rows are reported, not mis-read.
        db.conn.execute("UPDATE messages SET status = 42 WHERE id = ?1", [[2u8; 16]]).unwrap();
        assert!(matches!(db.message(&[2; 16]), Err(StoreError::Corrupt(_))));
    }

    /// A message with a 4-byte counter id, for long conversations.
    fn numbered(n: u32, contact: ContactId, sent_at_ms: u64) -> MessageRow {
        let mut id = [0; 16];
        id[..4].copy_from_slice(&n.to_be_bytes());
        MessageRow { id, ..msg(0, contact, n.is_multiple_of(2), sent_at_ms) }
    }

    #[test]
    fn pages_cover_a_conversation_without_gaps_or_repeats() {
        let s = store();
        let db = s.db();
        let a = contact(&db, 1);
        let b = contact(&db, 2);
        // 25 messages, three per millisecond: ties are broken by id (§5.3).
        for n in 0..25u32 {
            db.insert_message(&numbered(n, a, u64::from(n / 3))).unwrap();
        }
        db.insert_message(&numbered(99, b, 5)).unwrap();
        let all: Vec<_> = db.messages(a).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(all.len(), 25);

        // Newest page, then older pages from the oldest message held.
        let mut pages = vec![db.messages_before(a, None, 10).unwrap()];
        loop {
            let first = &pages.last().unwrap()[0];
            let older = db.messages_before(a, Some((first.sent_at_ms, first.id)), 10).unwrap();
            if older.is_empty() {
                break;
            }
            pages.push(older);
        }
        assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [10, 10, 5]);
        let paged: Vec<_> = pages.iter().rev().flatten().map(|m| m.id).collect();
        assert_eq!(paged, all, "pages must join up in display order");

        // From a message to the newest, inclusive; the newest win past the limit.
        let m = db.message(&all[20]).unwrap().unwrap();
        let from: Vec<_> = db.messages_from(a, (m.sent_at_ms, m.id), 100).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(from, all[20..]);
        let capped: Vec<_> = db.messages_from(a, (m.sent_at_ms, m.id), 2).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(capped, all[23..]);

        assert_eq!(db.first_incoming(a).unwrap().unwrap().id, all[1], "message 0 is ours");
        assert!(db.first_incoming(contact(&db, 3)).unwrap().is_none());
    }

    #[test]
    fn pages_are_index_range_scans() {
        // The point of paging (P11-a): no full scan and no sort of the history.
        let s = store();
        let db = s.db();
        for (scope, bound) in [
            ("contact_id = 1 AND group_ref IS NULL", ""),
            ("contact_id = 1 AND group_ref IS NULL", "AND (sent_at_ms, id) < (5, x'00')"),
            ("group_ref = 1", "AND (sent_at_ms, id) >= (5, x'00')"),
        ] {
            let sql = format!(
                "EXPLAIN QUERY PLAN SELECT {MESSAGE_COLS} FROM messages WHERE {scope} {bound} ORDER BY sent_at_ms DESC, id DESC LIMIT 10"
            );
            let mut stmt = db.conn.prepare(&sql).unwrap();
            let plan: Vec<String> = stmt.query_map([], |r| r.get(3)).unwrap().map(Result::unwrap).collect();
            let plan = plan.join(" | ");
            assert!(plan.contains("USING INDEX messages_by_"), "{plan}");
            assert!(!plan.contains("TEMP B-TREE"), "{plan}");
        }
    }

    #[test]
    fn failed_messages_requeue_and_deletes_take_their_traces() {
        let s = store();
        let db = s.db();
        let a = contact(&db, 1);
        let b = contact(&db, 2);
        // Ours and failed: back to Queued once; nothing else moves.
        db.insert_message(&msg(1, a, true, 100)).unwrap();
        assert!(!db.requeue_failed(&[1; 16]).unwrap(), "queued, not failed");
        db.advance_status(&[1; 16], a, DeliveryStatus::Failed).unwrap();
        assert!(db.requeue_failed(&[1; 16]).unwrap());
        assert_eq!(db.message(&[1; 16]).unwrap().unwrap().status, DeliveryStatus::Queued);
        db.insert_message(&msg(2, a, false, 200)).unwrap();
        db.conn.execute("UPDATE messages SET status = ?2 WHERE id = ?1", params![[2u8; 16], DeliveryStatus::Failed.code()]).unwrap();
        assert!(!db.requeue_failed(&[2; 16]).unwrap(), "incoming is never requeued");

        // One message: its unsent envelope, owed receipt and media go too.
        db.push_outbox(a, Some(&[1; 16]), b"env", 10).unwrap();
        db.push_outbox(a, None, b"intro", 10).unwrap();
        db.add_pending_receipt(a, &[2; 16], ReceiptKind::Read).unwrap();
        db.insert_media(&[1; 16], TransferState::Done).unwrap();
        assert!(db.delete_message(&[1; 16]).unwrap());
        assert!(!db.delete_message(&[1; 16]).unwrap(), "already gone");
        assert!(db.media(&[1; 16]).unwrap().is_none());
        assert_eq!(db.outbox_len().unwrap(), 1, "the intro, which carries no message, stays");

        // A whole chat: only that contact's 1:1 messages.
        db.insert_message(&msg(3, a, true, 300)).unwrap();
        db.insert_message(&msg(4, b, true, 300)).unwrap();
        assert_eq!(db.delete_conversation(a).unwrap(), 2);
        let receipts: i64 = db.conn.query_row("SELECT count(*) FROM pending_receipts", [], |r| r.get(0)).unwrap();
        assert_eq!(receipts, 0);
        assert!(db.messages(a).unwrap().is_empty());
        assert_eq!(db.messages(b).unwrap().len(), 1);
        assert!(db.contact(a).unwrap().is_some(), "the contact stays");
    }

    #[test]
    fn held_entries_do_not_block_the_queue() {
        let s = store();
        let db = s.db();
        let a = contact(&db, 1);
        let a1 = db.push_outbox(a, Some(&[1; 16]), b"a1", 10).unwrap();
        let a2 = db.push_outbox(a, Some(&[2; 16]), b"a2", 10).unwrap();
        db.outbox_hold(a1, 900).unwrap();
        let heads: Vec<_> = db.outbox_heads().unwrap().into_iter().map(|r| (r.seq, r.held)).collect();
        assert_eq!(heads, [(a2, false), (a1, true)]);
        assert_eq!(db.outbox_entry(a1).unwrap().unwrap().attempts, 1);
    }

    #[test]
    fn node_kinds_availability_and_uptime() {
        let s = store();
        let db = s.db();
        let n = db.add_node_with("/ip4/1.2.3.4/tcp/1/p2p/x", NodeKind::Contact, 2, 1).unwrap();
        // Pairing the same address later upgrades it; a later unknown availability keeps the known one.
        assert_eq!(db.add_node_with("/ip4/1.2.3.4/tcp/1/p2p/x", NodeKind::Paired, 1, 2).unwrap(), n);
        assert_eq!(db.add_node_with("/ip4/1.2.3.4/tcp/1/p2p/x", NodeKind::Contact, 0, 3).unwrap(), n);
        let row = db.nodes().unwrap().remove(0);
        assert_eq!((row.kind, row.availability), (NodeKind::Paired, 1));
        assert!(row.always_on());
        assert!((row.uptime() - 0.5).abs() < 1e-9);
        db.record_node_result(n, true, 50).unwrap();
        db.record_node_result(n, false, 60).unwrap();
        db.record_node_result(n, true, 70).unwrap();
        let row = db.nodes().unwrap().remove(0);
        assert_eq!((row.ok_count, row.fail_count, row.last_ok), (2, 1, 70));
        for _ in 0..70 {
            db.record_node_result(n, false, 80).unwrap();
        }
        let row = db.nodes().unwrap().remove(0);
        assert!(row.ok_count + row.fail_count <= 64, "counts decay");
        let own = db.upsert_own_node("/ip4/192.168.1.5/tcp/4001/p2p/me", &[], 5).unwrap();
        let onion = "/onion3/x:4001/p2p/me".to_string();
        let moved = db.upsert_own_node("/ip4/192.168.1.9/tcp/4001/p2p/me", std::slice::from_ref(&onion), 6);
        assert_eq!(moved.unwrap(), own, "moved, same row");
        let (own_row, others): (Vec<_>, Vec<_>) = db.nodes().unwrap().into_iter().partition(|r| r.id == own);
        assert!(others.iter().all(|r| r.more_addrs.is_empty()), "each node has its own");
        let own_row = own_row.into_iter().next().unwrap();
        assert_eq!(own_row.addrs(), [own_row.addr.clone(), onion]);
        assert_eq!((own_row.kind, own_row.availability, own_row.addr.as_str()), (NodeKind::Own, 2, "/ip4/192.168.1.9/tcp/4001/p2p/me"));
        assert!(!own_row.always_on());
        db.upsert_own_node("/ip4/192.168.1.9/tcp/4001/p2p/me", &[], 7).unwrap();
        assert!(db.nodes().unwrap().iter().all(|r| r.more_addrs.is_empty()), "the onion address is gone again");
        let plain = db.add_node("/dns4/server", 1).unwrap();
        let plain = db.nodes().unwrap().into_iter().find(|r| r.id == plain).unwrap();
        assert!(plain.always_on(), "hand-added nodes are taken for servers");
    }

    /// docs/TOR_PLAN.md T6: a contact's helper keeps every address, and
    /// moves without losing our account and inboxes on it.
    #[test]
    fn a_contacts_node_moves() {
        let s = store();
        let db = s.db();
        let onion = "/onion3/x:4001/p2p/n".to_string();
        let n = db.add_node_with("/ip4/192.0.2.1/tcp/1/p2p/n", NodeKind::Contact, 2, 1).unwrap();
        let from = contact(&db, 1);
        db.set_node_from(n, from).unwrap();
        db.ensure_mailbox_account(n, &[6; 32], 1).unwrap();
        db.add_inbox(&[5; 32], n, 1).unwrap();
        assert!(db.move_node(n, "/ip4/192.0.2.9/tcp/1/p2p/n", std::slice::from_ref(&onion)).unwrap());
        let addrs = vec!["/ip4/192.0.2.9/tcp/1/p2p/n".to_string(), onion];
        assert_eq!(db.nodes().unwrap()[0].addrs(), addrs);
        assert_eq!(db.mailbox_accounts().unwrap()[0].addrs, addrs);
        assert_eq!(db.account_for_inbox(&[5; 32]).unwrap(), Some((addrs.clone(), [6; 32])));
        assert_eq!(db.node_from(n).unwrap(), Some(from));

        // Not onto another node's address.
        db.add_node("/dns4/server/tcp/1/p2p/s", 2).unwrap();
        assert!(!db.move_node(n, "/dns4/server/tcp/1/p2p/s", &[]).unwrap());
        assert_eq!(db.nodes().unwrap()[0].addrs(), addrs);

        // Gone with the node: the next one may get its id.
        db.remove_node(n).unwrap();
        assert_eq!(db.setting(&format!("{NODE_MORE_ADDRS}{n}")).unwrap(), None);
        assert_eq!(db.node_from(n).unwrap(), None);
    }

    #[test]
    fn contacts_come_in_order_of_their_last_message() {
        let s = store();
        let db = s.db();
        let (a, b) = (contact(&db, 1), contact(&db, 2));
        assert_eq!(db.contacts_by_last_message().unwrap(), [a, b]);
        db.set_contact_state(a, ContactState::Blocked).unwrap();
        assert_eq!(db.contacts_by_last_message().unwrap(), [b], "only those we accepted");
    }

    /// A contact who just connected gets what waits for them now.
    #[test]
    fn a_contacts_queue_is_due_at_once() {
        let s = store();
        let db = s.db();
        let (a, b) = (contact(&db, 1), contact(&db, 2));
        let a1 = db.push_outbox(a, None, b"a1", 10).unwrap();
        let b1 = db.push_outbox(b, None, b"b1", 10).unwrap();
        db.outbox_retry_later(a1, 500, "offline").unwrap();
        db.outbox_retry_later(b1, 500, "offline").unwrap();
        assert_eq!(db.contacts_waiting().unwrap(), [a, b]);
        db.retry_contact_now(a, 20).unwrap();
        assert_eq!(db.outbox_entry(a1).unwrap().unwrap().next_attempt_ms, 20);
        assert_eq!(db.outbox_entry(b1).unwrap().unwrap().next_attempt_ms, 500);
    }

    #[test]
    fn outbox_heads_are_fifo_per_contact() {
        let s = store();
        let db = s.db();
        let a = contact(&db, 1);
        let b = contact(&db, 2);
        let a1 = db.push_outbox(a, Some(&[1; 16]), b"a1", 10).unwrap();
        let a2 = db.push_outbox(a, Some(&[2; 16]), b"a2", 10).unwrap();
        let b1 = db.push_outbox(b, None, b"b1", 5).unwrap();
        let heads: Vec<_> = db.outbox_heads().unwrap().into_iter().map(|r| r.seq).collect();
        assert_eq!(heads, [b1, a1]); // by due time

        db.outbox_retry_later(a1, 500, "offline").unwrap();
        let e = db.outbox_entry(a1).unwrap().unwrap();
        assert_eq!((e.attempts, e.next_attempt_ms, e.last_error.as_deref()), (1, 500, Some("offline")));
        // Still a1 at the head of a's queue: a2 can't overtake it.
        assert!(db.outbox_heads().unwrap().iter().all(|r| r.seq != a2));
        assert_eq!(db.outbox_retry_all_now(20).unwrap(), 1);
        assert_eq!(db.outbox_entry(a1).unwrap().unwrap().next_attempt_ms, 20);

        // Held, it is no longer in the way; encrypted again, it comes first.
        db.outbox_hold(a1, 600).unwrap();
        assert!(db.outbox_heads().unwrap().iter().any(|r| r.seq == a2));
        assert!(db.outbox_reseal(a1, b"a1 again").unwrap());
        assert!(db.outbox_heads().unwrap().iter().all(|r| r.seq != a2));
        assert_eq!(db.outbox_entry(a1).unwrap().unwrap().envelope, b"a1 again");

        assert!(db.outbox_remove(a1).unwrap());
        assert!(!db.outbox_remove(a1).unwrap());
        assert_eq!(db.outbox_heads().unwrap().iter().find(|r| r.contact_id == a).unwrap().seq, a2);
        assert_eq!(db.outbox_remove_message(a, &[2; 16]).unwrap(), 1);
        assert_eq!(db.outbox_len().unwrap(), 1);
        assert_eq!(db.outbox_clear_contact(b).unwrap(), 1);
        assert_eq!(db.outbox_len().unwrap(), 0);
        assert!(db.outbox_entry(b1).unwrap().is_none());
    }

    /// §5.5.7: what we pass on doesn't wait behind what is ours, nor the other
    /// way round, and the entry somebody has a copy of waits apart.
    #[test]
    fn entries_for_other_members_queue_apart() {
        let s = store();
        let db = s.db();
        let g = db
            .insert_group(&NewGroup {
                group_id: [1; 16],
                name: "g".into(),
                epoch: 0,
                state_hash: [0; 32],
                state: GroupState::Joined,
                invited_by: None,
                created_at: 1,
            })
            .unwrap();
        let (a, b, c) = (contact(&db, 1), contact(&db, 2), contact(&db, 3));
        let heads = || db.outbox_heads().unwrap().into_iter().map(|r| r.seq).collect::<Vec<_>>();

        // Ours for b; two that a gave us for b, one of c's.
        let first = db.push_passed_on(a, b, g, 3, b"a1", 10).unwrap();
        let second = db.push_passed_on(a, b, g, 3, b"a2", 10).unwrap();
        let other = db.push_passed_on(c, b, g, 3, b"c1", 10).unwrap();
        let own = db.push_outbox_to(b, Some(g), Some(&[1; 16]), b"own", 20).unwrap();
        assert_eq!(heads(), [own, first, other], "ours first, although it is newer");
        assert_eq!(db.passed_on_bytes(a).unwrap(), (2 * 514, 3 * 514));
        assert!(db.outbox_remove(first).unwrap());
        assert_eq!(heads(), [own, second, other]);

        // We can't get through to b: c gets copies, behind our own for c.
        let line = |passed_from| GroupLine { member: b, group: g, passed_from };
        assert!(db.outbox_group_waiting().unwrap().is_empty());
        db.set_missed(b, true).unwrap();
        assert!(db.missed(b).unwrap() && !db.missed(c).unwrap());
        let waiting = db.outbox_group_waiting().unwrap();
        assert_eq!(waiting, [(second, line(Some(a)), false), (other, line(Some(c)), false), (own, line(None), false)]);
        let ours = db.push_outbox(c, None, b"card", 30).unwrap();
        let row = db.outbox_entry(own).unwrap().unwrap();
        let copy = db.push_copy(c, &row, b"copy", 30).unwrap();
        let next = db.push_outbox_to(b, Some(g), Some(&[2; 16]), b"next", 30).unwrap();
        let copied = |seq| db.outbox_entry(seq).unwrap().unwrap().copied;
        assert!(copied(own) && !db.outbox_entry(own).unwrap().unwrap().held, "in no mailbox");
        assert!([own, next, ours].iter().all(|seq| heads().contains(seq)), "the original holds up nothing");
        assert!(!heads().contains(&copy));
        assert!(db.outbox_remove(ours).unwrap());
        assert!(heads().contains(&copy));
        let entry = db.outbox_entry(copy).unwrap().unwrap();
        assert_eq!((entry.contact_id, entry.recipient(), entry.copy_of, entry.created_ms), (c, b, Some(own), 20));
        let further = db.push_copy(c, &db.outbox_entry(second).unwrap().unwrap(), b"wrapped", 30).unwrap();
        assert_eq!((db.outbox_copies_waiting(c, None).unwrap(), db.outbox_copies_waiting(c, Some(a)).unwrap()), (1, 1));
        assert_eq!(db.passed_on_bytes(a).unwrap().0, 514, "a copy doesn't count again");

        // Nor do we to c: back in line, and c's own stay.
        assert!(db.outbox_copies_stuck().unwrap().is_empty());
        db.set_missed(c, true).unwrap();
        let stuck = db.outbox_copies_stuck().unwrap();
        assert!(stuck.len() == 2 && stuck.contains(&(c, line(None))) && stuck.contains(&(c, line(Some(a)))));
        db.outbox_take_back(c, &line(None)).unwrap();
        assert!(db.outbox_entry(copy).unwrap().is_none() && db.outbox_entry(further).unwrap().is_some());
        assert!(!copied(own));
        assert!(!heads().contains(&next));
        db.outbox_drop_forwards(c, Some(g)).unwrap();
        assert!(db.outbox_entry(further).unwrap().is_none() && !copied(second));

        // A copy that got lost: somebody gets another one, but not at once.
        let copy = db.push_copy(c, &row, b"copy", 30).unwrap();
        assert_eq!(db.outbox_ask_again(1000).unwrap(), 0, "c still has to take it");
        db.outbox_remove(copy).unwrap();
        db.outbox_copy_lost(own, 1000).unwrap();
        assert_eq!((db.outbox_ask_again(999).unwrap(), db.outbox_ask_again(1000).unwrap()), (0, 1));
        // One that c took: we still try the original. Who is sure to get
        // through may have one too, and keeps it although we miss them.
        let copy = db.push_copy(c, &row, b"copy", 30).unwrap();
        assert!(db.outbox_has_copy(own).unwrap());
        db.outbox_remove(copy).unwrap();
        db.outbox_copy_taken(own, false).unwrap();
        assert!(heads().contains(&own) && db.outbox_group_waiting().unwrap().contains(&(own, line(None), true)));
        let copy = db.push_copy(c, &row, b"copy", 30).unwrap();
        assert!(db.missed(c).unwrap() && db.outbox_copies_stuck().unwrap().is_empty());
        db.outbox_take_back(c, &line(None)).unwrap();
        assert!(db.outbox_entry(copy).unwrap().is_some());
        db.outbox_drop_forwards(c, None).unwrap();
        assert!(db.outbox_entry(copy).unwrap().is_none() && copied(own), "somebody still has one");
        let copy = db.push_copy(c, &row, b"copy", 30).unwrap();
        db.outbox_remove(copy).unwrap();
        db.outbox_copy_taken(own, true).unwrap();
        assert_eq!(db.outbox_ask_again(u64::from(u32::MAX)).unwrap(), 0);
        assert!(heads().contains(&own) && !db.outbox_group_waiting().unwrap().iter().any(|(seq, ..)| *seq == own));

        // Somebody connected to us, or we are on another network.
        db.retry_contact_now(b, 40).unwrap();
        assert!(!db.missed(b).unwrap() && db.contacts_waiting().unwrap().contains(&c));
        db.outbox_retry_all_now(40).unwrap();
        assert!(!db.missed(c).unwrap());

        // b's receipt ends every way to them.
        db.push_copy(c, &row, b"copy", 30).unwrap();
        assert_eq!(db.outbox_remove_message(b, &[1; 16]).unwrap(), 2);
        // Removing b from the group leaves what others gave us for them.
        db.outbox_clear_group_member(g, b).unwrap();
        assert_eq!(db.outbox_len().unwrap(), 2);
        // We block b: nothing of ours gets there, not through c either.
        let last = db.push_outbox_to(b, Some(g), None, b"last", 50).unwrap();
        db.push_copy(c, &db.outbox_entry(last).unwrap().unwrap(), b"copy", 50).unwrap();
        db.outbox_clear_contact(b).unwrap();
        assert_eq!(db.outbox_len().unwrap(), 0);
    }

    #[test]
    fn one_card_waits_per_contact() {
        let s = store();
        let db = s.db();
        let a = contact(&db, 1);
        let b = contact(&db, 2);
        assert!(!db.card_changed(a).unwrap(), "none waits yet");
        let first = db.push_card(a, b"card", 10).unwrap();
        db.push_outbox(a, Some(&[1; 16]), b"text", 10).unwrap();
        let other = db.push_card(b, b"card", 10).unwrap();
        let outdated = |seq| db.outbox_entry(seq).unwrap().unwrap().outdated;
        assert!(!outdated(first));
        for _ in 0..3 {
            assert!(db.card_changed(a).unwrap());
        }
        assert!(outdated(first) && !outdated(other));
        assert_eq!(db.outbox_len().unwrap(), 3, "nothing was added or dropped");

        // At their mailbox, it no longer waits: the new one goes there too.
        db.outbox_hold(first, 20).unwrap();
        assert!(!outdated(first));
        assert!(!db.card_changed(a).unwrap());
        let second = db.push_card(a, b"card 2", 20).unwrap();
        assert!(db.outbox_entry(first).unwrap().is_some(), "the text may need it");
        db.outbox_hold(second, 30).unwrap();
        let third = db.push_card(a, b"card 3", 30).unwrap();
        assert!(db.outbox_entry(first).unwrap().is_some());
        assert!(db.outbox_entry(second).unwrap().is_none(), "the third says it all");
        assert!(db.outbox_entry(third).unwrap().is_some() && db.outbox_entry(other).unwrap().is_some());
        assert_eq!(db.outbox_len().unwrap(), 4);
    }

    #[test]
    fn pending_receipts_batch_and_drain() {
        let s = store();
        let db = s.db();
        let a = contact(&db, 1);
        for i in 0..5u8 {
            db.add_pending_receipt(a, &[i; 16], ReceiptKind::Delivered).unwrap();
        }
        db.add_pending_receipt(a, &[0; 16], ReceiptKind::Delivered).unwrap(); // idempotent
        db.add_pending_receipt(a, &[9; 16], ReceiptKind::Read).unwrap();
        assert_eq!(
            db.pending_receipt_groups().unwrap(),
            vec![(a, ReceiptKind::Delivered), (a, ReceiptKind::Read)]
        );
        assert_eq!(db.take_pending_receipts(a, ReceiptKind::Delivered, 3).unwrap().len(), 3);
        assert_eq!(db.take_pending_receipts(a, ReceiptKind::Delivered, 3).unwrap().len(), 2);
        assert!(db.take_pending_receipts(a, ReceiptKind::Delivered, 3).unwrap().is_empty());
        assert_eq!(db.take_pending_receipts(a, ReceiptKind::Read, 3).unwrap(), vec![[9; 16]]);
        db.add_pending_receipt(a, &[8; 16], ReceiptKind::Read).unwrap();
        db.add_pending_receipt(a, &[8; 16], ReceiptKind::Delivered).unwrap();
        assert_eq!(db.drop_pending_receipts(ReceiptKind::Read).unwrap(), 1);
        assert_eq!(db.pending_receipt_groups().unwrap(), vec![(a, ReceiptKind::Delivered)]);
        assert_eq!(db.take_pending_receipts(a, ReceiptKind::Delivered, 3).unwrap(), vec![[8; 16]]);
        assert!(db.pending_receipt_groups().unwrap().is_empty());
    }

    #[test]
    fn seen_envelopes_and_pruning() {
        let s = store();
        let db = s.db();
        assert!(db.mark_seen(&[1; 32], 10).unwrap());
        assert!(!db.mark_seen(&[1; 32], 20).unwrap());
        assert!(db.is_seen(&[1; 32]).unwrap());
        assert!(!db.is_seen(&[2; 32]).unwrap());
        db.mark_seen(&[2; 32], 30).unwrap();
        assert_eq!(db.prune_seen(25).unwrap(), 1);
        assert!(!db.is_seen(&[1; 32]).unwrap());
    }

    #[test]
    fn chunk_state_supports_resume() {
        let mut s = store();
        let a = contact(&s.db(), 1);
        s.db().insert_message(&msg(1, a, false, 1)).unwrap();
        let ids = [[0xA0; 32], [0xA1; 32], [0xA2; 32]];
        s.write(|db| db.put_chunk_ids(&[1; 16], &ids)).unwrap();
        assert_eq!(s.db().missing_chunks(&[1; 16]).unwrap().len(), 3);
        assert!(s.db().store_chunk(&[1; 16], 1, b"ct1").unwrap());
        assert!(!s.db().store_chunk(&[1; 16], 7, b"nope").unwrap());
        assert_eq!(s.db().missing_chunks(&[1; 16]).unwrap(), vec![(0, ids[0]), (2, ids[2])]);
        assert_eq!(s.db().chunk_data(&ids[1]).unwrap().as_deref(), Some(&b"ct1"[..]));
        assert!(s.db().chunk_data(&ids[0]).unwrap().is_none());
        // Deleting the message drops its chunks.
        s.db().conn.execute("DELETE FROM messages", []).unwrap();
        assert!(s.db().missing_chunks(&[1; 16]).unwrap().is_empty());
    }

    #[test]
    fn media_transfer_state_and_upload_resume() {
        let mut s = store();
        let a = contact(&s.db(), 1);
        s.db().insert_message(&msg(1, a, true, 1)).unwrap();
        s.db().insert_message(&msg(2, a, false, 2)).unwrap();
        let out = [1u8; 16];
        let chunks = vec![([0xB0; 32], b"c0".to_vec()), ([0xB1; 32], b"c1".to_vec())];
        s.write(|db| {
            db.put_chunks(&out, &chunks)?;
            db.insert_media(&out, TransferState::Done)?;
            db.insert_media(&[2; 16], TransferState::Idle)
        })
        .unwrap();
        let db = s.db();
        assert_eq!(db.chunk_progress(&out).unwrap(), ChunkProgress { total: 2, have: 2, uploaded: 0 });
        assert_eq!(db.chunk_at(&out, 1).unwrap().as_deref(), Some(&b"c1"[..]));
        assert_eq!(db.chunk_at(&out, 5).unwrap(), None);
        assert!(db.media_due(0).unwrap().is_empty(), "nothing pending yet");
        assert_eq!(db.media_next_due().unwrap(), None);

        db.set_upload(&out, TransferState::Pending).unwrap();
        db.mark_uploaded(&out, 0).unwrap();
        assert_eq!(db.chunks_to_upload(&out).unwrap(), vec![(1, [0xB1; 32])]);
        assert_eq!(db.chunk_progress(&out).unwrap().uploaded, 1);
        let due = db.media_due(0).unwrap();
        assert_eq!(due.len(), 1);
        assert!(due[0].outgoing && due[0].upload == TransferState::Pending && due[0].contact_id == Some(a));

        // Backoff: not due until next_attempt_ms; progress resets attempts.
        db.media_retry_later(&out, false, 500, "offline").unwrap();
        db.media_retry_later(&out, false, 500, "offline").unwrap();
        assert!(db.media_due(499).unwrap().is_empty());
        assert_eq!(db.media_next_due().unwrap(), Some(500));
        let m = db.media(&out).unwrap().unwrap();
        assert_eq!((m.attempts, m.last_error.as_deref()), (2, Some("offline")));
        db.media_retry_later(&out, true, 500, "slow").unwrap();
        assert_eq!(db.media(&out).unwrap().unwrap().attempts, 0);
        assert_eq!(db.media_retry_all_now().unwrap(), 1);
        assert_eq!(db.media_due(0).unwrap().len(), 1);

        db.set_download(&[2; 16], TransferState::Pending).unwrap();
        assert_eq!(db.media_due(0).unwrap().len(), 2);
        db.set_upload(&out, TransferState::Done).unwrap();
        db.set_download(&[2; 16], TransferState::Done).unwrap();
        assert!(db.media_due(u64::MAX >> 1).unwrap().is_empty());
        assert!(db.media(&[9; 16]).unwrap().is_none());
    }

    #[test]
    fn account_for_inbox_finds_the_mok() {
        let s = store();
        let db = s.db();
        let n = db.add_node("/dns4/n/p2p/x", 1).unwrap();
        db.add_inbox(&[5; 32], n, 1).unwrap();
        assert_eq!(db.account_for_inbox(&[5; 32]).unwrap(), None, "no account yet");
        db.ensure_mailbox_account(n, &[6; 32], 1).unwrap();
        assert_eq!(db.account_for_inbox(&[5; 32]).unwrap(), Some((vec!["/dns4/n/p2p/x".into()], [6; 32])));
        assert_eq!(db.account_for_inbox(&[7; 32]).unwrap(), None);
    }

    #[test]
    fn nodes_and_inboxes() {
        let s = store();
        let db = s.db();
        let n = db.add_node("/dns4/node1/udp/4001/quic-v1", 1).unwrap();
        assert_eq!(db.add_node("/dns4/node1/udp/4001/quic-v1", 2).unwrap(), n);
        db.set_node_enabled(n, false).unwrap();
        assert!(!db.nodes().unwrap()[0].enabled);
        let c = contact(&db, 1);
        db.add_inbox(&[5; 32], n, 3).unwrap();
        assert!(db.bind_inbox(&[5; 32], c).unwrap());
        assert!(!db.bind_inbox(&[5; 32], c).unwrap(), "already bound");
        assert_eq!(db.inboxes().unwrap(), vec![([5; 32], n, Some(c))]);
        db.remove_node(n).unwrap();
        assert!(db.nodes().unwrap().is_empty());
        assert!(db.inboxes().unwrap().is_empty(), "inboxes go with their node");
    }

    #[test]
    fn drafts_and_mutes_are_kept_by_chat() {
        let s = store();
        let db = s.db();
        assert!(db.drafts().unwrap().is_empty());
        db.set_draft(7, Some("half a thou")).unwrap();
        db.set_draft(7, Some("half a thought")).unwrap();
        // A group with the same number is another chat.
        db.set_draft(-7, Some("to all")).unwrap();
        let mut drafts = db.drafts().unwrap();
        drafts.sort();
        assert_eq!(drafts, [(-7, "to all".to_owned()), (7, "half a thought".to_owned())]);
        db.delete_conversation(7).unwrap();
        assert_eq!(db.drafts().unwrap(), [(-7, "to all".to_owned())]);
        db.set_draft(-7, Some("")).unwrap();
        assert!(db.drafts().unwrap().is_empty());

        db.set_contact_muted(3, true).unwrap();
        db.set_contact_muted(4, true).unwrap();
        db.set_contact_muted(3, false).unwrap();
        assert_eq!(db.muted_contacts().unwrap(), [4]);
    }

    #[test]
    fn settings_set_replace_and_clear() {
        let s = store();
        let db = s.db();
        assert_eq!(db.setting("push").unwrap(), None);
        db.set_setting("push", Some("https://a")).unwrap();
        db.set_setting("push", Some("https://b")).unwrap();
        assert_eq!(db.setting("push").unwrap().as_deref(), Some("https://b"));
        db.set_setting("push", None).unwrap();
        assert_eq!(db.setting("push").unwrap(), None);
    }

    #[test]
    fn mailbox_accounts_and_inbox_sync() {
        let s = store();
        let db = s.db();
        let n = db.add_node("/dns4/node1/udp/4001/quic-v1/p2p/x", 1).unwrap();
        let off = db.add_node("/dns4/node2", 1).unwrap();
        db.ensure_mailbox_account(n, &[9; 32], 1).unwrap();
        db.ensure_mailbox_account(n, &[8; 32], 2).unwrap(); // keeps the first MOK
        db.ensure_mailbox_account(off, &[7; 32], 2).unwrap();
        db.set_node_enabled(off, false).unwrap();
        let accts = db.mailbox_accounts().unwrap();
        assert_eq!(accts.len(), 1, "disabled nodes are skipped");
        assert_eq!((accts[0].mok_secret, accts[0].registered), ([9; 32], false));
        db.set_mailbox_registered(n, true).unwrap();
        assert!(db.mailbox_accounts().unwrap()[0].registered);
        assert!(!db.mailbox_accounts().unwrap()[0].push);
        db.set_mailbox_push(n, true).unwrap();
        assert!(db.mailbox_accounts().unwrap()[0].push);
        db.reregister_all().unwrap();
        let a = &db.mailbox_accounts().unwrap()[0];
        assert_eq!((a.registered, a.push), (false, true), "push state is kept until the node answers");

        let c = contact(&db, 1);
        db.add_inbox(&[1; 32], n, 1).unwrap();
        db.add_inbox(&[2; 32], n, 2).unwrap();
        db.bind_inbox(&[2; 32], c).unwrap();
        assert_eq!(db.inboxes_in_state(n, InboxSync::CreatePending).unwrap(), vec![[1; 32], [2; 32]]);
        db.set_inbox_sync(&[1; 32], InboxSync::Created).unwrap();
        db.set_inbox_sync(&[2; 32], InboxSync::Created).unwrap();
        assert!(db.inboxes_in_state(n, InboxSync::CreatePending).unwrap().is_empty());

        assert_eq!(db.retire_contact_inboxes(c).unwrap(), 1);
        assert_eq!(db.inboxes_in_state(n, InboxSync::DeletePending).unwrap(), vec![[2; 32]]);
        db.remove_inbox(&[2; 32]).unwrap();
        assert_eq!(db.inboxes().unwrap().len(), 1);
        assert_eq!(InboxSync::from_code(9), None);
        for st in [InboxSync::CreatePending, InboxSync::Created, InboxSync::DeletePending] {
            assert_eq!(InboxSync::from_code(st.code()), Some(st));
        }
    }
}
