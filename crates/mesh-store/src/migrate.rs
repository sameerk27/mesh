//! Hand-rolled migrations on `PRAGMA user_version` (BUILD_PLAN.md P2).
//!
//! Each entry in [`MIGRATIONS`] moves the schema from version `i` to `i + 1`
//! and runs in its own transaction together with the version bump, so a crash
//! leaves the database at a whole version. Entries are only ever appended.

use rusqlite::Connection;

use crate::{Result, StoreError};

/// Schema steps; `MIGRATIONS[i]` upgrades version `i` to `i + 1`.
pub(crate) const MIGRATIONS: &[&str] = &[
    // v1: initial schema.
    r#"
    -- The local user. Exactly one row once an identity exists.
    CREATE TABLE identity (
        id              INTEGER PRIMARY KEY CHECK (id = 1),
        ik_secret       BLOB    NOT NULL,          -- Ed25519 seed, 32 bytes
        dk_secret       BLOB    NOT NULL,          -- Ed25519 seed, 32 bytes
        olm_account     TEXT    NOT NULL,          -- vodozemac pickle, encrypted with pickle_key
        fallback_key    BLOB    NOT NULL,          -- current fallback key public half
        pickle_key      BLOB    NOT NULL,          -- 32 bytes
        locator_secret  BLOB    NOT NULL,          -- LS, 32 bytes (§6.3)
        display_name    TEXT    NOT NULL,
        created_at      INTEGER NOT NULL           -- unix seconds
    );

    -- People we can talk to. state: 0 = contact request (§4.2), 1 = accepted, 2 = blocked.
    CREATE TABLE contacts (
        id              INTEGER PRIMARY KEY,
        identity_key    BLOB    NOT NULL UNIQUE,
        display_name    TEXT    NOT NULL,
        card            BLOB    NOT NULL,          -- SignedContactCard
        card_issued_at  INTEGER NOT NULL,
        state           INTEGER NOT NULL,
        verified        INTEGER NOT NULL DEFAULT 0,
        added_at        INTEGER NOT NULL
    );

    -- Olm sessions; a contact can briefly have several (both sides started one).
    CREATE TABLE sessions (
        session_id      TEXT    PRIMARY KEY,
        contact_id      INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        pickle          TEXT    NOT NULL,
        last_used_ms    INTEGER NOT NULL
    );
    CREATE INDEX sessions_by_contact ON sessions(contact_id, last_used_ms DESC);

    -- Conversation history. kind: 1 = text, 2 = media. status: see DeliveryStatus.
    CREATE TABLE messages (
        id              BLOB    PRIMARY KEY,       -- Payload.message_id, 16 bytes
        contact_id      INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        outgoing        INTEGER NOT NULL,
        kind            INTEGER NOT NULL,
        body            BLOB    NOT NULL,          -- UTF-8 text or serialized MediaManifest
        reply_to        BLOB,
        sent_at_ms      INTEGER NOT NULL,
        received_at_ms  INTEGER,
        status          INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE INDEX messages_by_conversation ON messages(contact_id, sent_at_ms, id);

    -- Sealed envelopes waiting for a transport ACK (§6.4). FIFO per contact by seq.
    -- message_id is NULL for control payloads such as receipts.
    CREATE TABLE outbox (
        seq             INTEGER PRIMARY KEY AUTOINCREMENT,
        contact_id      INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        message_id      BLOB,
        envelope        BLOB    NOT NULL,
        attempts        INTEGER NOT NULL DEFAULT 0,
        next_attempt_ms INTEGER NOT NULL,
        created_ms      INTEGER NOT NULL,
        last_error      TEXT
    );
    CREATE INDEX outbox_by_contact ON outbox(contact_id, seq);
    CREATE INDEX outbox_by_message ON outbox(message_id);

    -- Receipts owed to a contact, batched into one Receipt payload. kind: 1 delivered, 2 read.
    CREATE TABLE pending_receipts (
        contact_id      INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        message_id      BLOB    NOT NULL,
        kind            INTEGER NOT NULL,
        PRIMARY KEY (contact_id, kind, message_id)
    ) WITHOUT ROWID;

    -- BLAKE3 of every envelope already processed, so a retransmission whose
    -- ratchet key is spent is recognised as a duplicate, not an error.
    CREATE TABLE seen_envelopes (
        hash            BLOB    PRIMARY KEY,
        seen_ms         INTEGER NOT NULL
    ) WITHOUT ROWID;

    -- Media chunk state for resume (§8.3); data is still encrypted with file_key.
    CREATE TABLE chunks (
        message_id      BLOB    NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
        idx             INTEGER NOT NULL,
        chunk_id        BLOB    NOT NULL,
        data            BLOB,                      -- NULL until we have it
        PRIMARY KEY (message_id, idx)
    ) WITHOUT ROWID;
    CREATE INDEX chunks_by_id ON chunks(chunk_id);

    -- Community nodes the user relies on (§7.1).
    CREATE TABLE nodes (
        id              INTEGER PRIMARY KEY,
        addr            TEXT    NOT NULL UNIQUE,   -- multiaddr
        enabled         INTEGER NOT NULL DEFAULT 1,
        added_at        INTEGER NOT NULL
    );

    -- Our inbox IDs (§7.2): one per card handed out, later bound to a contact.
    CREATE TABLE inboxes (
        inbox_id        BLOB    PRIMARY KEY,
        node_id         INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
        contact_id      INTEGER REFERENCES contacts(id) ON DELETE SET NULL,
        created_at      INTEGER NOT NULL
    ) WITHOUT ROWID;
    "#,
    // v2: mailbox accounts and inbox sync state (P3, §7.2–7.3).
    r#"
    -- Our account on each mailbox node: the MOK, unique per node.
    CREATE TABLE mailbox_accounts (
        node_id         INTEGER PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
        mok_secret      BLOB    NOT NULL,          -- Ed25519 seed, 32 bytes
        registered      INTEGER NOT NULL DEFAULT 0,
        created_at      INTEGER NOT NULL
    );

    -- Whether the node knows about an inbox: 0 = create pending, 1 = created,
    -- 2 = delete pending (the contact was blocked, §7.2).
    ALTER TABLE inboxes ADD COLUMN sync_state INTEGER NOT NULL DEFAULT 0;
    "#,
    // v3: media transfer state (P5, §8.3).
    r#"
    -- One row per media message. download (incoming): see TransferState;
    -- upload (outgoing): copying chunks to the recipient's mailbox chunk store,
    -- needed when the manifest did not go over a direct connection.
    CREATE TABLE media (
        message_id      BLOB    PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
        download        INTEGER NOT NULL DEFAULT 0,
        upload          INTEGER NOT NULL DEFAULT 0,
        attempts        INTEGER NOT NULL DEFAULT 0,
        next_attempt_ms INTEGER NOT NULL DEFAULT 0,
        last_error      TEXT
    ) WITHOUT ROWID;

    -- Outgoing chunks already in the recipient's mailbox chunk store (resume).
    ALTER TABLE chunks ADD COLUMN uploaded INTEGER NOT NULL DEFAULT 0;
    "#,
    // v4: wake-up (P6, §7.5).
    r#"
    -- Small client settings, e.g. the UnifiedPush endpoint given to mailboxes.
    CREATE TABLE settings (
        key             TEXT    PRIMARY KEY,
        value           TEXT    NOT NULL
    ) WITHOUT ROWID;

    -- Whether the node said it will push our endpoint on deposits.
    ALTER TABLE mailbox_accounts ADD COLUMN push INTEGER NOT NULL DEFAULT 0;
    "#,
    // v5: phone nodes (P8, §7.6).
    r#"
    -- Where a node came from (NodeKind), its MailboxRef.availability, and how
    -- often a mailbox sync reached it: the uptime we rank mailboxes by.
    ALTER TABLE nodes ADD COLUMN kind INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE nodes ADD COLUMN availability INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE nodes ADD COLUMN ok_count INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE nodes ADD COLUMN fail_count INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE nodes ADD COLUMN last_ok INTEGER NOT NULL DEFAULT 0;

    -- §7.6.6: only an intermittent mailbox took this envelope, so keep
    -- trying the contact directly. Held entries don't block the queue.
    ALTER TABLE outbox ADD COLUMN held INTEGER NOT NULL DEFAULT 0;
    "#,
    // v6: group chats (P9, §5.5.9). Rebuilds `messages` so `contact_id` may
    // be NULL (our own group messages and system lines), which SQLite can't
    // change in place. Runs with foreign keys off, so dropping the old table
    // doesn't cascade into `chunks` and `media`.
    r#"
    -- mesh:foreign_keys_off

    -- One row per group we were invited to or are in. state: GroupState.
    CREATE TABLE groups (
        id              INTEGER PRIMARY KEY,
        group_id        BLOB    NOT NULL UNIQUE,   -- 16 bytes
        name            TEXT    NOT NULL,
        epoch           INTEGER NOT NULL,
        state_hash      BLOB    NOT NULL,
        state           INTEGER NOT NULL,
        invited_by      INTEGER REFERENCES contacts(id) ON DELETE SET NULL,
        muted           INTEGER NOT NULL DEFAULT 0,
        out_of_sync     INTEGER NOT NULL DEFAULT 0,
        created_at      INTEGER NOT NULL
    );

    -- Current roster. contact_id: the contact or group-peer row (NULL for us).
    CREATE TABLE group_members (
        group_ref       INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
        identity_key    BLOB    NOT NULL,
        contact_id      INTEGER REFERENCES contacts(id) ON DELETE SET NULL,
        role            INTEGER NOT NULL,          -- GroupRole wire value
        card            BLOB    NOT NULL,          -- SignedGroupCard
        joined_epoch    INTEGER NOT NULL,
        PRIMARY KEY (group_ref, identity_key)
    ) WITHOUT ROWID;
    CREATE INDEX group_members_by_ik ON group_members(identity_key);

    -- Recent states (GroupSnapshot), for fork rollback and GroupSync.
    CREATE TABLE group_states (
        group_ref       INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
        epoch           INTEGER NOT NULL,
        state_hash      BLOB    NOT NULL,
        snapshot        BLOB    NOT NULL,
        PRIMARY KEY (group_ref, epoch)
    ) WITHOUT ROWID;

    -- Recent commits: applied, or waiting for a gap to fill.
    CREATE TABLE group_commits (
        group_ref       INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
        commit_hash     BLOB    NOT NULL,
        epoch           INTEGER NOT NULL,
        body            BLOB    NOT NULL,          -- GroupCommit
        applied         INTEGER NOT NULL DEFAULT 0,
        received_ms     INTEGER NOT NULL,
        PRIMARY KEY (group_ref, commit_hash)
    ) WITHOUT ROWID;
    CREATE INDEX group_commits_by_epoch ON group_commits(group_ref, epoch);

    -- Our sending Megolm session per group (§5.5.5).
    CREATE TABLE megolm_outbound (
        group_ref       INTEGER PRIMARY KEY REFERENCES groups(id) ON DELETE CASCADE,
        session_id      TEXT    NOT NULL,
        pickle          TEXT    NOT NULL,
        created_ms      INTEGER NOT NULL,
        sent_count      INTEGER NOT NULL DEFAULT 0,
        rotate          INTEGER NOT NULL DEFAULT 0
    );

    -- The key each member was first given for each of our sessions.
    CREATE TABLE megolm_shares (
        group_ref       INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
        session_id      TEXT    NOT NULL,
        identity_key    BLOB    NOT NULL,
        session_key     BLOB    NOT NULL,
        PRIMARY KEY (group_ref, session_id, identity_key)
    ) WITHOUT ROWID;

    -- Other members' sessions.
    CREATE TABLE megolm_inbound (
        group_ref       INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
        sender_ik       BLOB    NOT NULL,
        session_id      TEXT    NOT NULL,
        pickle          TEXT    NOT NULL,
        received_ms     INTEGER NOT NULL,
        retired_ms      INTEGER,
        PRIMARY KEY (group_ref, sender_ik, session_id)
    ) WITHOUT ROWID;

    -- Group messages waiting for their key.
    CREATE TABLE group_pending (
        hash            BLOB    PRIMARY KEY,
        group_ref       INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
        sender_ik       BLOB    NOT NULL,
        session_id      TEXT    NOT NULL,
        ciphertext      BLOB    NOT NULL,
        received_ms     INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE INDEX group_pending_by_session ON group_pending(group_ref, sender_ik, session_id);

    CREATE TABLE messages_v6 (
        id              BLOB    PRIMARY KEY,
        contact_id      INTEGER REFERENCES contacts(id) ON DELETE CASCADE,
        outgoing        INTEGER NOT NULL,
        kind            INTEGER NOT NULL,
        body            BLOB    NOT NULL,
        reply_to        BLOB,
        sent_at_ms      INTEGER NOT NULL,
        received_at_ms  INTEGER,
        status          INTEGER NOT NULL,
        group_ref       INTEGER REFERENCES groups(id) ON DELETE CASCADE
    ) WITHOUT ROWID;
    INSERT INTO messages_v6 (id, contact_id, outgoing, kind, body, reply_to, sent_at_ms, received_at_ms, status)
        SELECT id, contact_id, outgoing, kind, body, reply_to, sent_at_ms, received_at_ms, status FROM messages;
    DROP TABLE messages;
    ALTER TABLE messages_v6 RENAME TO messages;
    CREATE INDEX messages_by_conversation ON messages(contact_id, sent_at_ms, id);
    CREATE INDEX messages_by_group ON messages(group_ref, sent_at_ms, id);

    -- Per-member status of our group messages; the message shows the lowest.
    CREATE TABLE group_status (
        message_id      BLOB    NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
        contact_id      INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        status          INTEGER NOT NULL,
        PRIMARY KEY (message_id, contact_id)
    ) WITHOUT ROWID;

    -- Our group inboxes, and which group an outbox entry is for (its route).
    ALTER TABLE inboxes ADD COLUMN group_ref INTEGER REFERENCES groups(id) ON DELETE SET NULL;
    ALTER TABLE outbox ADD COLUMN group_ref INTEGER REFERENCES groups(id) ON DELETE CASCADE;
    "#,
    // v7: sessions restored from a backup are rolled back to when the backup
    // was made. Their sending chain may already have been used by the old
    // phone, so they may decrypt late messages but never encrypt again.
    r#"
    ALTER TABLE sessions ADD COLUMN receive_only INTEGER NOT NULL DEFAULT 0;
    "#,
    // v8: what we hold for a roster or a contact we don't have yet (§5.5.2)
    // survives the app being killed. Envelopes are still sealed; payloads
    // came over Olm, whose ratchet has already moved past them.
    r#"
    CREATE TABLE held_envelopes (
        hash            BLOB    PRIMARY KEY,
        sender          BLOB    NOT NULL,          -- claimed sender IK, for the per-sender cap
        since_ms        INTEGER NOT NULL,
        envelope        BLOB    NOT NULL
    ) WITHOUT ROWID;
    CREATE INDEX held_envelopes_by_sender ON held_envelopes(sender, since_ms);
    CREATE INDEX held_envelopes_by_age ON held_envelopes(since_ms);
    CREATE TABLE held_payloads (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        contact_id      INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        since_ms        INTEGER NOT NULL,
        payload         BLOB    NOT NULL           -- serialized Payload
    );
    CREATE INDEX held_payloads_by_contact ON held_payloads(contact_id, since_ms);
    "#,
    // v9: Megolm message indexes already opened, per inbound session
    // (§5.5.5). A set, not a high-water mark: fan-out delivers out of order.
    r#"
    CREATE TABLE megolm_seen (
        group_ref       INTEGER NOT NULL,
        sender_ik       BLOB    NOT NULL,
        session_id      TEXT    NOT NULL,
        message_index   INTEGER NOT NULL,
        PRIMARY KEY (group_ref, sender_ik, session_id, message_index),
        FOREIGN KEY (group_ref, sender_ik, session_id)
            REFERENCES megolm_inbound(group_ref, sender_ik, session_id) ON DELETE CASCADE
    ) WITHOUT ROWID;
    "#,
    // v10: what changes about a message after it was sent (§5.6), and photos.
    r#"
    ALTER TABLE messages ADD COLUMN edited_at_ms INTEGER;
    ALTER TABLE messages ADD COLUMN expires_at_ms INTEGER;
    CREATE INDEX messages_by_expiry ON messages(expires_at_ms) WHERE expires_at_ms IS NOT NULL;
    -- Search goes through every chat, newest first.
    CREATE INDEX messages_by_time ON messages(sent_at_ms);

    CREATE TABLE reactions (
        message_id      BLOB    NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
        contact_id      INTEGER NOT NULL,          -- 0 = us
        emoji           TEXT    NOT NULL,          -- '' = taken back
        at_ms           INTEGER NOT NULL,          -- by the clock of who reacted
        PRIMARY KEY (message_id, contact_id)
    ) WITHOUT ROWID;

    -- Changes that overtook the message they are about.
    CREATE TABLE held_changes (
        message_id      BLOB    NOT NULL,
        contact_id      INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        kind            INTEGER NOT NULL,          -- field number in Payload
        group_ref       INTEGER REFERENCES groups(id) ON DELETE CASCADE,
        sent_at_ms      INTEGER NOT NULL,
        since_ms        INTEGER NOT NULL,
        payload         BLOB    NOT NULL,          -- serialized Payload
        PRIMARY KEY (message_id, contact_id, kind)
    ) WITHOUT ROWID;
    CREATE INDEX held_changes_by_contact ON held_changes(contact_id, since_ms);

    CREATE TABLE photos (
        contact_id      INTEGER PRIMARY KEY,       -- 0 = us
        image           BLOB    NOT NULL
    );
    "#,
    // v11: which outbox entries are our card, so that only one waits per
    // contact. 0 = none, 1 = our card, 2 = our card, but it changed since.
    r#"
    ALTER TABLE outbox ADD COLUMN card INTEGER NOT NULL DEFAULT 0;
    "#,
    // v12: group members pass envelopes on for each other (§5.5.7).
    r#"
    -- Set on a copy that contact_id passes on: the member it is for.
    ALTER TABLE outbox ADD COLUMN member INTEGER REFERENCES contacts(id) ON DELETE CASCADE;
    -- Set when we pass this on: who gave it to us.
    ALTER TABLE outbox ADD COLUMN passed_from INTEGER REFERENCES contacts(id) ON DELETE CASCADE;
    -- Set on a copy: the seq of its original, the entry for the member. That
    -- one has held = 2 while the copy waits, 3 once somebody has taken it.
    ALTER TABLE outbox ADD COLUMN copy_of INTEGER;
    -- When we pass this on: how many others may still do so after us.
    ALTER TABLE outbox ADD COLUMN hops INTEGER NOT NULL DEFAULT 0;
    -- 1 when somebody took a copy who may not get through to the member.
    ALTER TABLE outbox ADD COLUMN unsure INTEGER NOT NULL DEFAULT 0;
    CREATE INDEX outbox_lines ON outbox(contact_id, held, member, passed_from, group_ref, unsure);
    CREATE INDEX outbox_copies ON outbox(copy_of) WHERE copy_of IS NOT NULL;
    -- 1 when their phone couldn't be reached the last few times.
    ALTER TABLE contacts ADD COLUMN missed INTEGER NOT NULL DEFAULT 0;

    -- Who added each member. Stays when they leave: whoever they were added
    -- by still reaches them with the news.
    CREATE TABLE group_adders (
        group_ref       INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
        identity_key    BLOB    NOT NULL,
        added_by        BLOB    NOT NULL,
        PRIMARY KEY (group_ref, identity_key)
    ) WITHOUT ROWID;
    "#,
    // v13: a contact request through Tor (§6.7).
    r#"
    -- The invite passes in codes we gave out, by their hash.
    CREATE TABLE invite_passes (
        id              BLOB    PRIMARY KEY,
        ends_ms         INTEGER NOT NULL,
        used_by         BLOB                       -- hash of the envelope that came with it
    );

    -- The pass from a contact's code, until we hear from them. state: 1 = our
    -- request is on its way, 2 = it was delivered, 3 = the pass was refused.
    CREATE TABLE invites (
        contact_id      INTEGER PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        pass            BLOB    NOT NULL,
        ends_ms         INTEGER NOT NULL,
        state           INTEGER NOT NULL,
        request         INTEGER REFERENCES outbox(seq) ON DELETE SET NULL
    );
    "#,
    // v14: who has us (§6.7).
    r#"
    -- Whether their card came to us on a session of ours: then they have us
    -- as a contact, or asked to. 0 also for the contacts from before v14.
    ALTER TABLE contacts ADD COLUMN has_us INTEGER NOT NULL DEFAULT 0;
    UPDATE contacts SET has_us = 1 WHERE state = 0;
    "#,
    // v15: whom a group message means with "@" (§5.5.13).
    r#"
    -- Serialized Mentions; empty if nobody.
    ALTER TABLE messages ADD COLUMN mentions BLOB NOT NULL DEFAULT x'';
    -- Whether to say so when a message means us, though the group is muted.
    ALTER TABLE groups ADD COLUMN tell_mentions INTEGER NOT NULL DEFAULT 0;
    "#,
    // v16: what we call a contact (§9).
    r#"
    -- Our own name for them; NULL for the one in their card. Never sent.
    ALTER TABLE contacts ADD COLUMN nickname TEXT;
    "#,
];

/// A step containing this marker runs with foreign keys off (SQLite's
/// table-rebuild procedure) and must pass `foreign_key_check` to commit.
const FOREIGN_KEYS_OFF: &str = "-- mesh:foreign_keys_off";

/// The schema version this build writes.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

pub(crate) fn user_version(conn: &Connection) -> Result<u32> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

/// Bring the schema up to [`SCHEMA_VERSION`], applying `steps`.
pub(crate) fn migrate(conn: &mut Connection, steps: &[&str]) -> Result<()> {
    let current = user_version(conn)?;
    if current as usize > steps.len() {
        return Err(StoreError::TooNew { found: current, supported: steps.len() as u32 });
    }
    for (i, sql) in steps.iter().enumerate().skip(current as usize) {
        let fk_off = sql.contains(FOREIGN_KEYS_OFF);
        if fk_off {
            // Only takes effect outside a transaction.
            conn.execute_batch("PRAGMA foreign_keys = OFF")?;
        }
        let result = (|| {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            if fk_off {
                let broken: i64 = tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
                if broken > 0 {
                    return Err(StoreError::Corrupt("foreign key check failed after migration"));
                }
            }
            tx.pragma_update(None, "user_version", (i + 1) as u32)?;
            tx.commit()?;
            Ok(())
        })();
        if fk_off {
            conn.execute_batch("PRAGMA foreign_keys = ON")?;
        }
        result?;
    }
    Ok(())
}
