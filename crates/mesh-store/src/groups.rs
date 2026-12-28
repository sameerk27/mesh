//! Group tables (PROTOCOL.md §5.5.9). The store only persists; every rule
//! about who may change what lives in mesh-core.

use rusqlite::{OptionalExtension, Row, params};

use crate::db::Db;
use crate::types::*;
use crate::{Result, StoreError};

const GROUP_COLS: &str = "id, group_id, name, epoch, state_hash, state, invited_by, muted, out_of_sync, created_at";

fn group_row(r: &Row<'_>) -> rusqlite::Result<(GroupRow, i64)> {
    Ok((
        GroupRow {
            id: r.get(0)?,
            group_id: r.get(1)?,
            name: r.get(2)?,
            epoch: r.get(3)?,
            state_hash: r.get(4)?,
            state: GroupState::Invited, // fixed up by `finish_group`
            invited_by: r.get(6)?,
            muted: r.get(7)?,
            out_of_sync: r.get(8)?,
            created_at: r.get(9)?,
        },
        r.get(5)?,
    ))
}

fn finish_group((mut g, state): (GroupRow, i64)) -> Result<GroupRow> {
    g.state = GroupState::from_code(state).ok_or(StoreError::Corrupt("group state"))?;
    Ok(g)
}

fn member_row(r: &Row<'_>) -> rusqlite::Result<GroupMemberRow> {
    Ok(GroupMemberRow {
        identity_key: r.get(0)?,
        contact_id: r.get(1)?,
        role: r.get(2)?,
        card: r.get(3)?,
        joined_epoch: r.get(4)?,
    })
}

impl Db<'_> {
    // ───────────── groups ─────────────

    pub fn insert_group(&self, g: &NewGroup) -> Result<GroupRef> {
        self.conn.execute(
            "INSERT INTO groups (group_id, name, epoch, state_hash, state, invited_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![g.group_id, g.name, g.epoch, g.state_hash, g.state.code(), g.invited_by, g.created_at],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn group(&self, id: GroupRef) -> Result<Option<GroupRow>> {
        self.conn
            .query_row(&format!("SELECT {GROUP_COLS} FROM groups WHERE id = ?1"), [id], group_row)
            .optional()?
            .map(finish_group)
            .transpose()
    }

    pub fn group_by_id(&self, group_id: &GroupId) -> Result<Option<GroupRow>> {
        self.conn
            .query_row(&format!("SELECT {GROUP_COLS} FROM groups WHERE group_id = ?1"), [group_id], group_row)
            .optional()?
            .map(finish_group)
            .transpose()
    }

    pub fn groups(&self) -> Result<Vec<GroupRow>> {
        let mut stmt = self.conn.prepare(&format!("SELECT {GROUP_COLS} FROM groups ORDER BY id"))?;
        let rows = stmt.query_map([], group_row)?;
        rows.map(|r| finish_group(r?)).collect()
    }

    /// Move the group to a new current state.
    pub fn set_group_head(&self, id: GroupRef, epoch: u64, state_hash: &[u8; 32], name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE groups SET epoch = ?2, state_hash = ?3, name = ?4 WHERE id = ?1",
            params![id, epoch, state_hash, name],
        )?;
        Ok(())
    }

    /// Someone invited us (again): they get our answer.
    pub fn set_group_invited_by(&self, id: GroupRef, contact: ContactId) -> Result<()> {
        self.conn.execute("UPDATE groups SET invited_by = ?2 WHERE id = ?1", params![id, contact])?;
        Ok(())
    }

    pub fn set_group_state(&self, id: GroupRef, state: GroupState) -> Result<()> {
        self.conn.execute("UPDATE groups SET state = ?2 WHERE id = ?1", params![id, state.code()])?;
        Ok(())
    }

    pub fn set_group_muted(&self, id: GroupRef, muted: bool) -> Result<()> {
        self.conn.execute("UPDATE groups SET muted = ?2 WHERE id = ?1", params![id, muted])?;
        Ok(())
    }

    pub fn set_group_out_of_sync(&self, id: GroupRef, out_of_sync: bool) -> Result<()> {
        self.conn.execute("UPDATE groups SET out_of_sync = ?2 WHERE id = ?1", params![id, out_of_sync])?;
        Ok(())
    }

    /// Forget a group entirely (a declined invite): roster, sessions, messages.
    pub fn delete_group(&self, id: GroupRef) -> Result<()> {
        self.forget_chat(-id)?; // the number may be used again
        self.conn.execute("DELETE FROM groups WHERE id = ?1", [id])?;
        Ok(())
    }

    // ───────────── roster ─────────────

    /// Replace the roster with `members`.
    pub fn set_group_members(&self, group: GroupRef, members: &[GroupMemberRow]) -> Result<()> {
        self.conn.execute("DELETE FROM group_members WHERE group_ref = ?1", [group])?;
        let mut stmt = self.conn.prepare(
            "INSERT INTO group_members (group_ref, identity_key, contact_id, role, card, joined_epoch)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for m in members {
            stmt.execute(params![group, m.identity_key, m.contact_id, m.role, m.card, m.joined_epoch])?;
        }
        Ok(())
    }

    /// The roster, ordered by identity key.
    pub fn group_members(&self, group: GroupRef) -> Result<Vec<GroupMemberRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT identity_key, contact_id, role, card, joined_epoch FROM group_members
             WHERE group_ref = ?1 ORDER BY identity_key",
        )?;
        let rows = stmt.query_map([group], member_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn group_member(&self, group: GroupRef, identity_key: &[u8; 32]) -> Result<Option<GroupMemberRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT identity_key, contact_id, role, card, joined_epoch FROM group_members
                 WHERE group_ref = ?1 AND identity_key = ?2",
                params![group, identity_key],
                member_row,
            )
            .optional()?)
    }

    /// Groups (joined or not) whose roster lists `identity_key`.
    pub fn groups_with_member(&self, identity_key: &[u8; 32]) -> Result<Vec<GroupRef>> {
        let mut stmt = self.conn.prepare("SELECT group_ref FROM group_members WHERE identity_key = ?1")?;
        let rows = stmt.query_map([identity_key], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ───────────── states and commits ─────────────

    pub fn put_group_state(&self, group: GroupRef, epoch: u64, state_hash: &[u8; 32], snapshot: &[u8]) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO group_states (group_ref, epoch, state_hash, snapshot) VALUES (?1, ?2, ?3, ?4)",
            params![group, epoch, state_hash, snapshot],
        )?;
        Ok(())
    }

    /// `(state_hash, snapshot)` at `epoch`, if still kept.
    pub fn group_state_at(&self, group: GroupRef, epoch: u64) -> Result<Option<([u8; 32], Vec<u8>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT state_hash, snapshot FROM group_states WHERE group_ref = ?1 AND epoch = ?2",
                params![group, epoch],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Drop states older than `keep_from`, and any above `max` (after a rollback).
    pub fn trim_group_states(&self, group: GroupRef, keep_from: u64, max: u64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM group_states WHERE group_ref = ?1 AND (epoch < ?2 OR epoch > ?3)",
            params![group, keep_from, max],
        )?;
        Ok(())
    }

    /// Remember a commit. Returns `false` if we have it already.
    pub fn put_group_commit(&self, group: GroupRef, hash: &[u8; 32], epoch: u64, body: &[u8], now_ms: u64) -> Result<bool> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO group_commits (group_ref, commit_hash, epoch, body, received_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![group, hash, epoch, body, now_ms],
        )? == 1)
    }

    pub fn set_group_commit_applied(&self, group: GroupRef, hash: &[u8; 32], applied: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE group_commits SET applied = ?3 WHERE group_ref = ?1 AND commit_hash = ?2",
            params![group, hash, applied],
        )?;
        Ok(())
    }

    /// `(hash, body)` of the commit applied at `epoch`.
    pub fn applied_commit_at(&self, group: GroupRef, epoch: u64) -> Result<Option<([u8; 32], Vec<u8>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT commit_hash, body FROM group_commits WHERE group_ref = ?1 AND epoch = ?2 AND applied = 1",
                params![group, epoch],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Bodies of unapplied commits for `epoch`, smallest hash first.
    pub fn waiting_commits_at(&self, group: GroupRef, epoch: u64) -> Result<Vec<([u8; 32], Vec<u8>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT commit_hash, body FROM group_commits WHERE group_ref = ?1 AND epoch = ?2 AND applied = 0
             ORDER BY commit_hash",
        )?;
        let rows = stmt.query_map(params![group, epoch], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Applied commits after `epoch`, in order (answers a `GroupSync`).
    pub fn applied_commits_after(&self, group: GroupRef, epoch: u64) -> Result<Vec<Vec<u8>>> {
        let mut stmt = self.conn.prepare(
            "SELECT body FROM group_commits WHERE group_ref = ?1 AND epoch > ?2 AND applied = 1 ORDER BY epoch",
        )?;
        let rows = stmt.query_map(params![group, epoch], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Count of commits kept that wait for an earlier one.
    pub fn waiting_commit_count(&self, group: GroupRef) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM group_commits WHERE group_ref = ?1 AND applied = 0",
            [group],
            |r| r.get(0),
        )?)
    }

    /// Mark commits above `epoch` unapplied (rollback after a lost fork).
    pub fn unapply_commits_above(&self, group: GroupRef, epoch: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE group_commits SET applied = 0 WHERE group_ref = ?1 AND epoch > ?2",
            params![group, epoch],
        )?;
        Ok(())
    }

    /// Drop commits older than `keep_from`, and stale unapplied ones at or
    /// below the current epoch.
    pub fn trim_group_commits(&self, group: GroupRef, keep_from: u64, current: u64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM group_commits WHERE group_ref = ?1 AND (epoch < ?2 OR (applied = 0 AND epoch <= ?3))",
            params![group, keep_from, current],
        )?;
        Ok(())
    }

    // ───────────── Megolm sessions ─────────────

    pub fn megolm_outbound(&self, group: GroupRef) -> Result<Option<MegolmOutboundRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT session_id, pickle, created_ms, sent_count, rotate FROM megolm_outbound WHERE group_ref = ?1",
                [group],
                |r| {
                    Ok(MegolmOutboundRow {
                        session_id: r.get(0)?,
                        pickle: r.get(1)?,
                        created_ms: r.get(2)?,
                        sent_count: r.get(3)?,
                        rotate: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn put_megolm_outbound(&self, group: GroupRef, s: &MegolmOutboundRow) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO megolm_outbound (group_ref, session_id, pickle, created_ms, sent_count, rotate)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![group, s.session_id, s.pickle, s.created_ms, s.sent_count, s.rotate],
        )?;
        Ok(())
    }

    /// Rotate our session before the next send (§5.5.5).
    pub fn mark_megolm_rotate(&self, group: GroupRef) -> Result<()> {
        self.conn.execute("UPDATE megolm_outbound SET rotate = 1 WHERE group_ref = ?1", [group])?;
        Ok(())
    }

    pub fn delete_megolm_outbound(&self, group: GroupRef) -> Result<()> {
        self.conn.execute("DELETE FROM megolm_outbound WHERE group_ref = ?1", [group])?;
        Ok(())
    }

    /// Record the key a member was given. Keeps the first one.
    pub fn put_megolm_share(&self, group: GroupRef, session_id: &str, identity_key: &[u8; 32], session_key: &[u8]) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO megolm_shares (group_ref, session_id, identity_key, session_key) VALUES (?1, ?2, ?3, ?4)",
            params![group, session_id, identity_key, session_key],
        )?;
        Ok(())
    }

    pub fn megolm_share(&self, group: GroupRef, session_id: &str, identity_key: &[u8; 32]) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT session_key FROM megolm_shares WHERE group_ref = ?1 AND session_id = ?2 AND identity_key = ?3",
                params![group, session_id, identity_key],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Members already given our session `session_id`.
    pub fn megolm_shared_with(&self, group: GroupRef, session_id: &str) -> Result<Vec<[u8; 32]>> {
        let mut stmt =
            self.conn.prepare("SELECT identity_key FROM megolm_shares WHERE group_ref = ?1 AND session_id = ?2")?;
        let rows = stmt.query_map(params![group, session_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Store another member's session unless we have it already.
    pub fn put_megolm_inbound(&self, group: GroupRef, sender: &[u8; 32], session_id: &str, pickle: &str, now_ms: u64) -> Result<bool> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO megolm_inbound (group_ref, sender_ik, session_id, pickle, received_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![group, sender, session_id, pickle, now_ms],
        )? == 1)
    }

    pub fn megolm_inbound(&self, group: GroupRef, sender: &[u8; 32], session_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT pickle FROM megolm_inbound WHERE group_ref = ?1 AND sender_ik = ?2 AND session_id = ?3",
                params![group, sender, session_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn update_megolm_inbound(&self, group: GroupRef, sender: &[u8; 32], session_id: &str, pickle: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE megolm_inbound SET pickle = ?4 WHERE group_ref = ?1 AND sender_ik = ?2 AND session_id = ?3",
            params![group, sender, session_id, pickle],
        )?;
        Ok(())
    }

    /// Record that `index` of an inbound Megolm session was opened. Returns
    /// `false` if it already was: a replay (§5.5.5). The set goes with its
    /// session when that is pruned.
    pub fn mark_megolm_index(&self, group: GroupRef, sender: &[u8; 32], session_id: &str, index: u32) -> Result<bool> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO megolm_seen (group_ref, sender_ik, session_id, message_index) VALUES (?1, ?2, ?3, ?4)",
            params![group, sender, session_id, index],
        )? == 1)
    }

    /// A sender rotated, or left: their older sessions start their 30 days.
    pub fn retire_megolm_inbound(&self, group: GroupRef, sender: &[u8; 32], keep: Option<&str>, now_ms: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE megolm_inbound SET retired_ms = ?4
             WHERE group_ref = ?1 AND sender_ik = ?2 AND retired_ms IS NULL AND session_id IS NOT ?3",
            params![group, sender, keep, now_ms],
        )?;
        Ok(())
    }

    /// Delete a sender's sessions now (they were removed, §5.5.4 step 7).
    pub fn delete_megolm_inbound_from(&self, group: GroupRef, sender: &[u8; 32]) -> Result<()> {
        self.conn
            .execute("DELETE FROM megolm_inbound WHERE group_ref = ?1 AND sender_ik = ?2", params![group, sender])?;
        Ok(())
    }

    /// Delete sessions retired before `before_ms`.
    pub fn prune_megolm_inbound(&self, before_ms: u64) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM megolm_inbound WHERE retired_ms IS NOT NULL AND retired_ms < ?1", [before_ms])?)
    }

    // ───────────── waiting for keys ─────────────

    pub fn put_group_pending(&self, group: GroupRef, p: &PendingGroupMessage) -> Result<bool> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO group_pending (hash, group_ref, sender_ik, session_id, ciphertext, received_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![p.hash, group, p.sender_ik, p.session_id, p.ciphertext, p.received_ms],
        )? == 1)
    }

    pub fn group_pending_count(&self, group: GroupRef) -> Result<u32> {
        Ok(self.conn.query_row("SELECT count(*) FROM group_pending WHERE group_ref = ?1", [group], |r| r.get(0))?)
    }

    /// Remove and return the messages waiting for one session.
    pub fn take_group_pending(&self, group: GroupRef, sender: &[u8; 32], session_id: &str) -> Result<Vec<PendingGroupMessage>> {
        let out: Vec<PendingGroupMessage> = {
            let mut stmt = self.conn.prepare(
                "SELECT hash, sender_ik, session_id, ciphertext, received_ms FROM group_pending
                 WHERE group_ref = ?1 AND sender_ik = ?2 AND session_id = ?3 ORDER BY received_ms",
            )?;
            let rows = stmt.query_map(params![group, sender, session_id], |r| {
                Ok(PendingGroupMessage {
                    hash: r.get(0)?,
                    sender_ik: r.get(1)?,
                    session_id: r.get(2)?,
                    ciphertext: r.get(3)?,
                    received_ms: r.get(4)?,
                })
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        self.conn.execute(
            "DELETE FROM group_pending WHERE group_ref = ?1 AND sender_ik = ?2 AND session_id = ?3",
            params![group, sender, session_id],
        )?;
        Ok(out)
    }

    pub fn prune_group_pending(&self, before_ms: u64) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM group_pending WHERE received_ms < ?1", [before_ms])?)
    }

    // ───────────── per-member status ─────────────

    /// Start tracking a group message we sent to `members`.
    pub fn init_group_status(&self, message_id: &MessageId, members: &[ContactId]) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("INSERT OR IGNORE INTO group_status (message_id, contact_id, status) VALUES (?1, ?2, ?3)")?;
        for c in members {
            stmt.execute(params![message_id, c, DeliveryStatus::Queued.code()])?;
        }
        Ok(())
    }

    /// `(contact, status)` of every member a group message went to.
    pub fn group_status(&self, message_id: &MessageId) -> Result<Vec<(ContactId, DeliveryStatus)>> {
        let mut stmt =
            self.conn.prepare("SELECT contact_id, status FROM group_status WHERE message_id = ?1 ORDER BY contact_id")?;
        let rows = stmt.query_map([message_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        rows.map(|r| {
            let (c, s) = r?;
            Ok((c, DeliveryStatus::from_code(s).ok_or(StoreError::Corrupt("group status"))?))
        })
        .collect()
    }

    /// Members whose copy of our group message failed (P11-d retry).
    pub fn group_failed_members(&self, message_id: &MessageId) -> Result<Vec<ContactId>> {
        let mut stmt = self
            .conn
            .prepare("SELECT contact_id FROM group_status WHERE message_id = ?1 AND status = ?2 ORDER BY contact_id")?;
        let rows = stmt.query_map(params![message_id, DeliveryStatus::Failed.code()], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Those members' failed copies are queued again (the user retried; a
    /// receipt could never move a status back). The message shows the
    /// lowest status across members again.
    pub fn requeue_group_members(&self, message_id: &MessageId, members: &[ContactId]) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "UPDATE group_status SET status = ?3 WHERE message_id = ?1 AND contact_id = ?2 AND status = ?4",
        )?;
        for c in members {
            stmt.execute(params![message_id, c, DeliveryStatus::Queued.code(), DeliveryStatus::Failed.code()])?;
        }
        let lowest = aggregate(self.group_status(message_id)?.into_iter().map(|(_, s)| s));
        self.conn.execute("UPDATE messages SET status = ?2 WHERE id = ?1", params![message_id, lowest.code()])?;
        Ok(())
    }

    /// One member's status moved; the message shows the lowest across members.
    pub(crate) fn advance_group_status(
        &self,
        id: &MessageId,
        contact: ContactId,
        to: DeliveryStatus,
    ) -> Result<Option<DeliveryStatus>> {
        let current: Option<i64> = self
            .conn
            .query_row(
                "SELECT status FROM group_status WHERE message_id = ?1 AND contact_id = ?2",
                params![id, contact],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else { return Ok(None) };
        let current = DeliveryStatus::from_code(current).ok_or(StoreError::Corrupt("group status"))?;
        if !current.can_advance_to(to) {
            return Ok(None);
        }
        self.conn.execute(
            "UPDATE group_status SET status = ?3 WHERE message_id = ?1 AND contact_id = ?2",
            params![id, contact, to.code()],
        )?;
        let all = self.group_status(id)?;
        let lowest = aggregate(all.iter().map(|(_, s)| *s));
        let shown: i64 = self.conn.query_row("SELECT status FROM messages WHERE id = ?1", [id], |r| r.get(0))?;
        let shown = DeliveryStatus::from_code(shown).ok_or(StoreError::Corrupt("message status"))?;
        if shown == lowest || !shown.can_advance_to(lowest) {
            return Ok(None);
        }
        self.conn.execute("UPDATE messages SET status = ?2 WHERE id = ?1", params![id, lowest.code()])?;
        Ok(Some(lowest))
    }

    // ───────────── group inboxes ─────────────

    /// One of our inboxes for a group (§5.5.2), created on the node at the next sync.
    pub fn add_group_inbox(&self, inbox_id: &[u8; 32], node_id: i64, group: GroupRef, now: u64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO inboxes (inbox_id, node_id, created_at, group_ref) VALUES (?1, ?2, ?3, ?4)",
            params![inbox_id, node_id, now, group],
        )?;
        Ok(())
    }

    /// `(inbox_id, node_id)` of our live inboxes for a group.
    pub fn group_inboxes(&self, group: GroupRef) -> Result<Vec<([u8; 32], i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT inbox_id, node_id FROM inboxes WHERE group_ref = ?1 AND sync_state != ?2 ORDER BY created_at",
        )?;
        let rows = stmt.query_map(params![group, InboxSync::DeletePending.code()], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// `(inbox_id, node_id)` of the live inboxes bound to a contact (§7.2),
    /// oldest first: the ones in the card they hold.
    pub fn contact_inboxes(&self, contact: ContactId) -> Result<Vec<([u8; 32], i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT inbox_id, node_id FROM inboxes WHERE contact_id = ?1 AND group_ref IS NULL AND sync_state != ?2
             ORDER BY created_at",
        )?;
        let rows = stmt.query_map(params![contact, InboxSync::DeletePending.code()], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// We left: delete the group's inboxes on their nodes.
    pub fn retire_group_inboxes(&self, group: GroupRef) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE inboxes SET sync_state = ?2 WHERE group_ref = ?1",
            params![group, InboxSync::DeletePending.code()],
        )?)
    }

    /// Drop our queued envelopes of one group to one member (they left or were
    /// removed). What we pass on for others stays: it may be how the member
    /// learns that they were removed.
    pub fn outbox_clear_group_member(&self, group: GroupRef, contact: ContactId) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM outbox WHERE group_ref = ?1 AND ?2 IN (contact_id, member) AND passed_from IS NULL",
            params![group, contact],
        )?)
    }

    // ───────────── who added whom ─────────────

    /// Note that `added_by` added `member` to the group (§5.5.7).
    pub fn set_group_adder(&self, group: GroupRef, member: &[u8; 32], added_by: &[u8; 32]) -> Result<()> {
        self.conn.execute(
            "INSERT INTO group_adders (group_ref, identity_key, added_by) VALUES (?1, ?2, ?3)
             ON CONFLICT (group_ref, identity_key) DO UPDATE SET added_by = excluded.added_by",
            params![group, member, added_by],
        )?;
        Ok(())
    }

    /// Who added this member, if we know. Also for those who have left.
    pub fn group_adder(&self, group: GroupRef, member: &[u8; 32]) -> Result<Option<[u8; 32]>> {
        Ok(self
            .conn
            .query_row(
                "SELECT added_by FROM group_adders WHERE group_ref = ?1 AND identity_key = ?2",
                params![group, member],
                |r| r.get(0),
            )
            .optional()?)
    }
}

/// The status a group message shows: the lowest across members, where a
/// failed member counts below everything but doesn't hide the others.
pub fn aggregate(statuses: impl Iterator<Item = DeliveryStatus>) -> DeliveryStatus {
    let mut lowest: Option<DeliveryStatus> = None;
    let mut any_failed = false;
    for s in statuses {
        if s == DeliveryStatus::Failed {
            any_failed = true;
            continue;
        }
        lowest = Some(match lowest {
            None => s,
            Some(l) if s.can_advance_to(l) => s,
            Some(l) => l,
        });
    }
    match lowest {
        Some(s) => s,
        None if any_failed => DeliveryStatus::Failed,
        None => DeliveryStatus::Queued,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn contact(db: &Db<'_>, ik: u8) -> ContactId {
        db.insert_contact(&NewContact {
            identity_key: [ik; 32],
            display_name: format!("c{ik}"),
            card: vec![ik; 10],
            card_issued_at: 1,
            state: ContactState::GroupPeer,
            added_at: 2,
        })
        .unwrap()
    }

    fn group(db: &Db<'_>) -> GroupRef {
        db.insert_group(&NewGroup {
            group_id: [1; 16],
            name: "g".into(),
            epoch: 0,
            state_hash: [0; 32],
            state: GroupState::Joined,
            invited_by: None,
            created_at: 1,
        })
        .unwrap()
    }

    #[test]
    fn remembers_who_added_whom() {
        let s = Store::open_in_memory(&[7; 32]).unwrap();
        let db = s.db();
        let g = group(&db);
        assert_eq!(db.group_adder(g, &[1; 32]).unwrap(), None);
        db.set_group_adder(g, &[1; 32], &[2; 32]).unwrap();
        db.set_group_adder(g, &[1; 32], &[3; 32]).unwrap();
        assert_eq!(db.group_adder(g, &[1; 32]).unwrap(), Some([3; 32]), "added again");
    }

    /// Nobody passes on a message for a contact we blocked.
    #[test]
    fn dropped_forwards_count_as_failed() {
        let s = Store::open_in_memory(&[7; 32]).unwrap();
        let db = s.db();
        let g = group(&db);
        let (hop, member) = (contact(&db, 1), contact(&db, 2));
        db.insert_message(&msg(5, None, Some(g), true)).unwrap();
        db.init_group_status(&[5; 16], &[hop, member]).unwrap();
        db.push_forward(hop, member, g, Some(&[5; 16]), b"for member", 10).unwrap();
        let own = db.push_outbox_to(hop, Some(g), Some(&[5; 16]), b"for hop", 10).unwrap();
        db.outbox_drop_forwards(hop, None).unwrap();
        assert!(db.outbox_entry(own).unwrap().is_some(), "what is for them stays");
        let status = db.group_status(&[5; 16]).unwrap();
        assert!(status.contains(&(member, DeliveryStatus::Failed)) && status.contains(&(hop, DeliveryStatus::Queued)));
    }

    fn msg(id: u8, contact: Option<ContactId>, group: Option<GroupRef>, outgoing: bool) -> MessageRow {
        MessageRow {
            id: [id; 16],
            contact_id: contact,
            outgoing,
            kind: MessageKind::Text,
            body: b"x".to_vec(),
            reply_to: None,
            sent_at_ms: u64::from(id),
            received_at_ms: None,
            status: if outgoing { DeliveryStatus::Queued } else { DeliveryStatus::Delivered },
            group,
            edited_at_ms: None,
            expires_at_ms: None,
        }
    }

    #[test]
    fn megolm_indexes_are_seen_once_and_go_with_their_session() {
        let s = Store::open_in_memory(&[7; 32]).unwrap();
        let db = s.db();
        let g = group(&db);
        let sender = [9; 32];
        assert!(db.put_megolm_inbound(g, &sender, "s1", "pickle", 1).unwrap());
        assert!(db.mark_megolm_index(g, &sender, "s1", 5).unwrap());
        // Out of order is fine; the same index twice is a replay.
        assert!(db.mark_megolm_index(g, &sender, "s1", 3).unwrap());
        assert!(!db.mark_megolm_index(g, &sender, "s1", 5).unwrap());
        // Pruning a retired session drops its set.
        db.retire_megolm_inbound(g, &sender, None, 10).unwrap();
        assert_eq!(db.prune_megolm_inbound(11).unwrap(), 1);
        let left: i64 = db.conn.query_row("SELECT count(*) FROM megolm_seen", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn group_messages_stay_out_of_1to1_chats() {
        let s = Store::open_in_memory(&[7; 32]).unwrap();
        let db = s.db();
        let a = contact(&db, 1);
        let g = group(&db);
        db.insert_message(&msg(1, Some(a), None, false)).unwrap();
        db.insert_message(&msg(2, Some(a), Some(g), false)).unwrap();
        db.insert_message(&msg(3, None, Some(g), true)).unwrap();
        assert_eq!(db.messages(a).unwrap().iter().map(|m| m.id[0]).collect::<Vec<_>>(), [1]);
        assert_eq!(db.group_messages(g).unwrap().iter().map(|m| m.id[0]).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(db.incoming_ids(a).unwrap(), vec![[1; 16]]);
        assert_eq!(db.group_unread_count(g).unwrap(), 1);
        assert_eq!(db.unread_group_incoming_up_to(g, &[3; 16]).unwrap(), vec![([2; 16], a)]);
        assert_eq!(db.last_group_message(g).unwrap().unwrap().id, [3; 16]);
        let page: Vec<_> = db.group_messages_before(g, None, 10).unwrap().iter().map(|m| m.id[0]).collect();
        assert_eq!(page, [2, 3]);
        assert_eq!(db.group_messages_from(g, (3, [3; 16]), 10).unwrap().iter().map(|m| m.id[0]).collect::<Vec<_>>(), [3]);
        assert_eq!(db.messages_before(a, None, 10).unwrap().iter().map(|m| m.id[0]).collect::<Vec<_>>(), [1]);
        // Deleting the group's chat leaves the 1:1 one and the group.
        assert_eq!(db.delete_group_conversation(g).unwrap(), 2);
        assert!(db.group_messages(g).unwrap().is_empty());
        assert_eq!(db.messages(a).unwrap().len(), 1);
        assert!(db.group(g).unwrap().is_some());
    }

    #[test]
    fn group_status_shows_the_lowest_member() {
        let s = Store::open_in_memory(&[7; 32]).unwrap();
        let db = s.db();
        let (a, b) = (contact(&db, 1), contact(&db, 2));
        let g = group(&db);
        db.insert_message(&msg(9, None, Some(g), true)).unwrap();
        db.init_group_status(&[9; 16], &[a, b]).unwrap();
        assert_eq!(db.advance_status(&[9; 16], a, DeliveryStatus::Sent).unwrap(), None);
        assert_eq!(db.advance_status(&[9; 16], b, DeliveryStatus::Mailbox).unwrap(), Some(DeliveryStatus::Mailbox));
        assert_eq!(db.advance_status(&[9; 16], b, DeliveryStatus::Delivered).unwrap(), Some(DeliveryStatus::Sent));
        assert_eq!(db.advance_status(&[9; 16], a, DeliveryStatus::Read).unwrap(), Some(DeliveryStatus::Delivered));
        // Someone outside the message changes nothing.
        let c = contact(&db, 3);
        assert_eq!(db.advance_status(&[9; 16], c, DeliveryStatus::Read).unwrap(), None);
        assert_eq!(db.message(&[9; 16]).unwrap().unwrap().status, DeliveryStatus::Delivered);
        assert_eq!(db.group_status(&[9; 16]).unwrap(), vec![(a, DeliveryStatus::Read), (b, DeliveryStatus::Delivered)]);
    }

    #[test]
    fn aggregate_rules() {
        use DeliveryStatus::*;
        assert_eq!(aggregate([Read, Mailbox, Sent].into_iter()), Mailbox);
        assert_eq!(aggregate([Failed, Read].into_iter()), Read);
        assert_eq!(aggregate([Failed].into_iter()), Failed);
        assert_eq!(aggregate(std::iter::empty()), Queued);
    }

    #[test]
    fn commits_states_sessions_and_pending() {
        let s = Store::open_in_memory(&[7; 32]).unwrap();
        let db = s.db();
        let g = group(&db);
        assert!(db.put_group_commit(g, &[1; 32], 1, b"c1", 5).unwrap());
        assert!(!db.put_group_commit(g, &[1; 32], 1, b"c1", 6).unwrap());
        db.put_group_commit(g, &[2; 32], 1, b"c1b", 5).unwrap();
        assert_eq!(db.waiting_commits_at(g, 1).unwrap().len(), 2);
        db.set_group_commit_applied(g, &[2; 32], true).unwrap();
        assert_eq!(db.applied_commit_at(g, 1).unwrap().unwrap().0, [2; 32]);
        assert_eq!(db.applied_commits_after(g, 0).unwrap(), vec![b"c1b".to_vec()]);
        db.unapply_commits_above(g, 0).unwrap();
        assert!(db.applied_commit_at(g, 1).unwrap().is_none());
        db.trim_group_commits(g, 0, 1).unwrap();
        assert_eq!(db.waiting_commit_count(g).unwrap(), 0);

        db.put_group_state(g, 0, &[0; 32], b"s0").unwrap();
        db.put_group_state(g, 1, &[1; 32], b"s1").unwrap();
        db.trim_group_states(g, 0, 0).unwrap();
        assert!(db.group_state_at(g, 1).unwrap().is_none());
        assert_eq!(db.group_state_at(g, 0).unwrap().unwrap().1, b"s0");

        let row = MegolmOutboundRow { session_id: "s".into(), pickle: "p".into(), created_ms: 1, sent_count: 0, rotate: false };
        db.put_megolm_outbound(g, &row).unwrap();
        db.mark_megolm_rotate(g).unwrap();
        assert!(db.megolm_outbound(g).unwrap().unwrap().rotate);
        db.put_megolm_share(g, "s", &[4; 32], b"k1").unwrap();
        db.put_megolm_share(g, "s", &[4; 32], b"k2").unwrap();
        assert_eq!(db.megolm_share(g, "s", &[4; 32]).unwrap().unwrap(), b"k1");
        assert_eq!(db.megolm_shared_with(g, "s").unwrap(), vec![[4; 32]]);

        assert!(db.put_megolm_inbound(g, &[4; 32], "s1", "p1", 1).unwrap());
        assert!(!db.put_megolm_inbound(g, &[4; 32], "s1", "p1", 1).unwrap());
        db.put_megolm_inbound(g, &[4; 32], "s2", "p2", 2).unwrap();
        db.retire_megolm_inbound(g, &[4; 32], Some("s2"), 10).unwrap();
        assert_eq!(db.prune_megolm_inbound(11).unwrap(), 1);
        assert_eq!(db.megolm_inbound(g, &[4; 32], "s2").unwrap().unwrap(), "p2");

        let p = PendingGroupMessage { hash: [8; 32], sender_ik: [4; 32], session_id: "s3".into(), ciphertext: vec![1], received_ms: 3 };
        assert!(db.put_group_pending(g, &p).unwrap());
        assert!(!db.put_group_pending(g, &p).unwrap());
        assert_eq!(db.take_group_pending(g, &[4; 32], "s3").unwrap(), vec![p]);
        assert_eq!(db.group_pending_count(g).unwrap(), 0);

        // Deleting the group takes everything with it.
        db.delete_group(g).unwrap();
        assert!(db.megolm_outbound(g).unwrap().is_none());
    }
}
