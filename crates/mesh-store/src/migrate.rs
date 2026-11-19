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
];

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
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as u32)?;
        tx.commit()?;
    }
    Ok(())
}
