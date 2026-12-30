//! Invite passes (PROTOCOL.md §6.7): those in the codes we gave out, and
//! what became of the one in a contact's code.

use rusqlite::{OptionalExtension, params};

use crate::db::Db;
use crate::types::*;
use crate::{Result, StoreError};

impl Db<'_> {
    // ───────────── ours ─────────────

    /// Keep a pass we give out, by the hash `id`, until `ends_ms`. Those that
    /// are over go, and the oldest once there are more than `keep`.
    pub fn add_invite_pass(&self, id: &[u8; 32], ends_ms: u64, keep: usize, now_ms: u64) -> Result<()> {
        self.conn.execute("INSERT INTO invite_passes (id, ends_ms) VALUES (?1, ?2)", params![id, ends_ms])?;
        self.conn.execute(
            "DELETE FROM invite_passes WHERE ends_ms <= ?1 OR rowid NOT IN
                 (SELECT rowid FROM invite_passes ORDER BY ends_ms DESC, rowid DESC LIMIT ?2)",
            params![now_ms, keep as i64],
        )?;
        Ok(())
    }

    /// A pass of ours that isn't over.
    pub fn invite_pass(&self, id: &[u8; 32], now_ms: u64) -> Result<Option<InvitePass>> {
        Ok(self
            .conn
            .query_row("SELECT used_by FROM invite_passes WHERE id = ?1 AND ends_ms > ?2", params![id, now_ms], |r| {
                Ok(InvitePass { used_by: r.get(0)? })
            })
            .optional()?)
    }

    /// `letter`, the hash of an envelope, came with this pass.
    pub fn use_invite_pass(&self, id: &[u8; 32], letter: &[u8; 32]) -> Result<()> {
        self.conn.execute("UPDATE invite_passes SET used_by = ?2 WHERE id = ?1", params![id, letter])?;
        Ok(())
    }

    /// Nothing more comes in with this pass.
    pub fn end_invite_pass(&self, id: &[u8; 32]) -> Result<()> {
        self.conn.execute("DELETE FROM invite_passes WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The codes we gave out no longer lead to us.
    pub fn end_invite_passes(&self) -> Result<()> {
        self.conn.execute("DELETE FROM invite_passes", [])?;
        Ok(())
    }

    // ───────────── a contact's ─────────────

    /// We added `contact` by a code with this pass, which is over at `ends_ms`.
    pub fn set_invite(&self, contact: ContactId, pass: &[u8; 16], ends_ms: u64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO invites (contact_id, pass, ends_ms, state) VALUES (?1, ?2, ?3, ?4)",
            params![contact, pass, ends_ms, InviteState::OnItsWay.code()],
        )?;
        Ok(())
    }

    pub fn invite(&self, contact: ContactId) -> Result<Option<InviteRow>> {
        let row = self
            .conn
            .query_row("SELECT pass, ends_ms, state, request FROM invites WHERE contact_id = ?1", [contact], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)?, r.get(3)?))
            })
            .optional()?;
        let Some((pass, ends_ms, state, request)) = row else { return Ok(None) };
        let state = InviteState::from_code(state).ok_or(StoreError::Corrupt("invite state"))?;
        Ok(Some(InviteRow { pass, ends_ms, state, request }))
    }

    /// The entry `seq` of the outbox is our request to `contact`, unless
    /// another one is already, or we have no pass for one. It opens a
    /// session, so nothing of that is queued before it.
    pub fn set_invite_request(&self, contact: ContactId, seq: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE invites SET request = ?2 WHERE contact_id = ?1 AND state = ?3 AND request IS NULL",
            params![contact, seq, InviteState::OnItsWay.code()],
        )?;
        Ok(())
    }

    pub fn set_invite_state(&self, contact: ContactId, state: InviteState) -> Result<()> {
        self.conn.execute("UPDATE invites SET state = ?2 WHERE contact_id = ?1", params![contact, state.code()])?;
        Ok(())
    }

    /// There is nothing more to do or say about the pass from `contact`.
    /// Returns whether there was.
    pub fn forget_invite(&self, contact: ContactId) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM invites WHERE contact_id = ?1", [contact])? > 0)
    }

    /// We heard from `contact` that they have us, so their pass has done what
    /// it was for. Returns whether that is new.
    pub fn they_have_us(&self, contact: ContactId) -> Result<bool> {
        let waited = self.forget_invite(contact)?;
        Ok(self.set_has_us(contact, true)? || waited)
    }

    /// Returns whether that changed anything.
    pub fn set_has_us(&self, contact: ContactId, has_us: bool) -> Result<bool> {
        let n = self.conn.execute("UPDATE contacts SET has_us = ?2 WHERE id = ?1 AND has_us != ?2", params![contact, has_us])?;
        Ok(n > 0)
    }

    /// Whether we have a pass from `contact`, but no request that goes with it.
    pub fn owes_request(&self, contact: ContactId) -> Result<bool> {
        Ok(self.invite(contact)?.is_some_and(|i| i.state == InviteState::OnItsWay && i.request.is_none()))
    }

    /// The passes that ended before our request arrived count as refused.
    /// Returns whose they were.
    pub fn expire_invites(&self, now_ms: u64) -> Result<Vec<ContactId>> {
        let mut stmt = self
            .conn
            .prepare_cached("UPDATE invites SET state = ?1 WHERE state = ?2 AND ends_ms <= ?3 RETURNING contact_id")?;
        let rows = stmt.query_map(
            params![InviteState::Refused.code(), InviteState::OnItsWay.code(), now_ms],
            |r| r.get(0),
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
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
            state: ContactState::Accepted,
            added_at: 2,
        })
        .unwrap()
    }

    #[test]
    fn our_passes_end() {
        let s = Store::open_in_memory(&[7; 32]).unwrap();
        let db = s.db();
        db.add_invite_pass(&[1; 32], 1000, 3, 0).unwrap();
        assert_eq!(db.invite_pass(&[1; 32], 999).unwrap(), Some(InvitePass { used_by: None }));
        assert_eq!(db.invite_pass(&[1; 32], 1000).unwrap(), None, "over");
        assert_eq!(db.invite_pass(&[2; 32], 0).unwrap(), None, "not ours");
        db.use_invite_pass(&[1; 32], &[9; 32]).unwrap();
        assert_eq!(db.invite_pass(&[1; 32], 0).unwrap(), Some(InvitePass { used_by: Some([9; 32]) }));

        // The newest are kept.
        for i in 2..=5 {
            db.add_invite_pass(&[i; 32], 2000, 3, 0).unwrap();
        }
        let known = |i| db.invite_pass(&[i; 32], 0).unwrap().is_some();
        assert_eq!([1, 2, 3, 4, 5].map(known), [false, false, true, true, true]);
        db.add_invite_pass(&[6; 32], 9000, 3, 2000).unwrap();
        assert_eq!([3, 4, 5, 6].map(known), [false, false, false, true], "those that are over go");
        db.add_invite_pass(&[7; 32], 9000, 3, 2000).unwrap();
        db.end_invite_pass(&[7; 32]).unwrap();
        assert_eq!([6, 7].map(known), [true, false]);
        db.end_invite_passes().unwrap();
        assert!(!known(6));
    }

    /// While our request may use the pass, it goes before what is queued for
    /// that contact already. Then the usual order counts.
    #[test]
    fn a_request_goes_first() {
        let s = Store::open_in_memory(&[7; 32]).unwrap();
        let db = s.db();
        let (alice, bob) = (contact(&db, 1), contact(&db, 2));
        let heads = || {
            let mut seqs: Vec<i64> = db.outbox_heads().unwrap().iter().map(|h| h.seq).collect();
            seqs.sort_unstable();
            seqs
        };
        let old = db.push_outbox(alice, None, b"old", 0).unwrap();
        let bobs = db.push_outbox(bob, None, b"bob", 0).unwrap();
        db.set_invite(alice, &[3; 16], 1000).unwrap();
        assert_eq!(heads(), [old, bobs], "no request yet");
        let request = db.push_card(alice, b"card", 0).unwrap();
        db.set_invite_request(alice, request).unwrap();
        let later = db.push_card(alice, b"another card", 0).unwrap();
        db.set_invite_request(alice, later).unwrap();
        let invite = InviteRow { pass: [3; 16], ends_ms: 1000, state: InviteState::OnItsWay, request: Some(request) };
        assert_eq!(db.invite(alice).unwrap(), Some(invite.clone()));
        assert_eq!(heads(), [bobs, request]);

        // A mailbox that may be offline has it: it is tried on, next to the rest.
        db.outbox_hold(request, 5).unwrap();
        assert_eq!(heads(), [old, bobs, request]);
        db.outbox_hold(later, 5).unwrap();
        db.push_card(alice, b"a third card", 0).unwrap();
        let waits = |seq| db.outbox_entry(seq).unwrap().is_some();
        assert_eq!([request, later].map(waits), [true, false], "a newer card replaces others, not the request");

        assert_eq!(db.expire_invites(999).unwrap(), []);
        assert_eq!(db.expire_invites(1000).unwrap(), [alice]);
        assert_eq!(db.expire_invites(1000).unwrap(), []);
        assert_eq!(db.invite(alice).unwrap().unwrap().state, InviteState::Refused);
        let shown = |id| db.contact(id).unwrap().unwrap().invite;
        assert_eq!([alice, bob].map(shown), [Some(InviteState::Refused), None]);

        // An entry that is gone is no request, and holds nothing up.
        db.set_invite(alice, &[3; 16], 1000).unwrap();
        db.set_invite_request(alice, request).unwrap();
        db.outbox_remove(request).unwrap();
        assert_eq!(db.invite(alice).unwrap(), Some(InviteRow { request: None, ..invite }));
        assert_eq!(heads(), [old, bobs]);

        assert!(db.forget_invite(alice).unwrap() && !db.forget_invite(alice).unwrap());
        db.set_invite(alice, &[3; 16], 1000).unwrap();
        db.remove_contact(alice).unwrap();
        assert_eq!(db.invite(alice).unwrap(), None);
    }

    #[test]
    fn whoever_has_us_needs_no_request() {
        let s = Store::open_in_memory(&[7; 32]).unwrap();
        let db = s.db();
        let (alice, bob) = (contact(&db, 1), contact(&db, 2));
        let has_us = |id| db.contact(id).unwrap().unwrap().has_us;
        assert_eq!([alice, bob].map(has_us), [false, false]);
        assert!(!db.owes_request(alice).unwrap(), "no pass");
        db.set_invite(alice, &[3; 16], 1000).unwrap();
        assert!(db.owes_request(alice).unwrap());
        let request = db.push_card(alice, b"card", 0).unwrap();
        db.set_invite_request(alice, request).unwrap();
        assert!(!db.owes_request(alice).unwrap(), "it is in the queue");
        db.set_invite(alice, &[4; 16], 1000).unwrap();
        db.set_invite_state(alice, InviteState::Refused).unwrap();
        assert!(!db.owes_request(alice).unwrap(), "the pass is no good");

        assert!(db.they_have_us(alice).unwrap());
        assert_eq!((has_us(alice), has_us(bob), db.invite(alice).unwrap()), (true, false, None));
        assert!(!db.they_have_us(alice).unwrap(), "nothing new");
        db.set_invite(alice, &[4; 16], 1000).unwrap();
        assert!(db.they_have_us(alice).unwrap(), "we no longer wait");
        // Somebody we remove who is in a group with us keeps their row.
        assert!(db.set_has_us(alice, false).unwrap() && !db.set_has_us(alice, false).unwrap());
        assert!(!has_us(alice));
    }
}
