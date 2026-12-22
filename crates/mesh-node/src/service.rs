//! The mailbox and key-bundle service (§7.2–7.4): pure request → response
//! logic over a SQLite file, independent of the network so it can be tested
//! directly. The node only ever stores ciphertext.
//!
//! Phone nodes (§7.6) add a scope: in `friends` scope only allowlisted IKs
//! may register (with a `FriendProof`), and [`admin`] handles `/mesh/admin`.

mod admin;

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use libp2p::PeerId;
use mesh_crypto::{verify_chunk_read_token, verify_friend_proof};
use mesh_net::Caller;
use mesh_net::mailbox::{verify_keys, verify_mailbox};
use mesh_proto::{
    Envelope, KeyUpdate, KeysRequest, KeysResponse, MailboxItem, MailboxRequest, MailboxResponse, MbxGetChunk, MbxPutChunk,
    MbxStatus, Message, NodeScope, PROTOCOL_VERSION, SignedOneTimeKey, keys_request, mailbox_request, node_features,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::push::{PushPolicy, Wake, check_endpoint};

/// Operator-tunable limits; defaults are §7.3's. Tor hides its callers, so
/// everyone coming through our onion service counts as one source IP.
#[derive(Debug, Clone)]
pub struct Quotas {
    pub max_inboxes: u64,
    pub max_account_bytes: u64,
    pub envelope_ttl: Duration,
    pub max_envelope: usize,
    pub max_one_time_keys: u64,
    pub list_limit: u32,
    /// Fetch responses stay under this many envelope bytes (frame limit is 1 MiB).
    pub max_fetch_bytes: usize,
    /// Deposits per inbox per minute.
    pub deposits_per_inbox_per_min: u32,
    /// Deposits per source IP per minute.
    pub deposits_per_ip_per_min: u32,
    /// Key claims per inbox per hour (stops one contact draining the bundle).
    pub claims_per_inbox_per_hour: u32,
    /// Media chunk storage per account (§7.3: 512 MiB).
    pub max_chunk_bytes: u64,
    /// How long uploaded chunks are kept (§7.3: 7 days).
    pub chunk_ttl: Duration,
    /// Chunk uploads per source IP per minute (a 25 MB video is ~400 chunks).
    pub chunk_puts_per_ip_per_min: u32,
    /// New accounts per source IP per hour. Each account gets the full
    /// storage quota, so minting them freely would get around it.
    pub registrations_per_ip_per_hour: u32,
    /// Signed requests (list, fetch, get chunk, ...) per account per minute;
    /// a 25 MB download through the mailbox is ~400 chunk requests.
    pub requests_per_account_per_min: u32,
    /// Key claims per source IP per hour (claims need no signature).
    pub claims_per_ip_per_hour: u32,
    /// Envelopes and chunks of all accounts together: the node's disk budget.
    pub max_total_bytes: u64,
    /// Most keys any one rate-limit table tracks between sweeps; past it,
    /// new keys are refused. Bounds memory under a flood of random IDs.
    pub max_tracked: usize,
    /// Accounts on this node (§7.6.2: 50 on a helper phone).
    pub max_accounts: u64,
    /// Token chunk reads (§5.5.8) per inbox per minute (§11.1: 600).
    pub token_reads_per_inbox_per_min: u32,
    /// Token chunk reads per source IP per minute (§11.1: 1,200).
    pub token_reads_per_ip_per_min: u32,
}

impl Default for Quotas {
    fn default() -> Self {
        Self {
            max_inboxes: 1000,
            max_account_bytes: 64 * 1024 * 1024,
            envelope_ttl: Duration::from_secs(30 * 86_400),
            max_envelope: mesh_proto::MAX_ENVELOPE,
            max_one_time_keys: 50,
            list_limit: 500,
            max_fetch_bytes: 900 * 1024,
            deposits_per_inbox_per_min: 120,
            deposits_per_ip_per_min: 600,
            claims_per_inbox_per_hour: 10,
            max_chunk_bytes: 512 * 1024 * 1024,
            chunk_ttl: Duration::from_secs(7 * 86_400),
            chunk_puts_per_ip_per_min: 3000,
            registrations_per_ip_per_hour: 20,
            requests_per_account_per_min: 1200,
            claims_per_ip_per_hour: 120,
            max_total_bytes: 16 * 1024 * 1024 * 1024,
            max_tracked: 100_000,
            max_accounts: u64::MAX,
            token_reads_per_inbox_per_min: 600,
            token_reads_per_ip_per_min: 1200,
        }
    }
}

impl Quotas {
    /// A helper phone (§7.6.2): 512 MiB in all, 32 MiB per account, 14 days,
    /// at most 50 accounts.
    pub fn helper() -> Self {
        Self {
            max_account_bytes: 32 * 1024 * 1024,
            max_chunk_bytes: 32 * 1024 * 1024,
            envelope_ttl: Duration::from_secs(14 * 86_400),
            max_total_bytes: 512 * 1024 * 1024,
            max_accounts: 50,
            ..Self::default()
        }
    }

    /// A dedicated phone (§7.6.2): the server limits with a disk budget
    /// chosen at setup (default 4 GiB).
    pub fn dedicated(total_bytes: u64) -> Self {
        Self { max_total_bytes: total_bytes, ..Self::default() }
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS accounts (
    mok             BLOB    PRIMARY KEY,
    push_endpoint   TEXT    NOT NULL DEFAULT '',
    created_at      INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS inboxes (
    inbox_id        BLOB    PRIMARY KEY,
    mok             BLOB    NOT NULL REFERENCES accounts(mok) ON DELETE CASCADE,
    created_at      INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS inboxes_by_mok ON inboxes(mok);
CREATE TABLE IF NOT EXISTS envelopes (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    mok             BLOB    NOT NULL REFERENCES accounts(mok) ON DELETE CASCADE,
    inbox_id        BLOB    NOT NULL REFERENCES inboxes(inbox_id) ON DELETE CASCADE,
    data            BLOB    NOT NULL,
    size            INTEGER NOT NULL,
    deposited_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS envelopes_by_mok ON envelopes(mok, id);
CREATE INDEX IF NOT EXISTS envelopes_by_age ON envelopes(deposited_at);
-- Covers the per-account quota sum, so a deposit never reads envelope blobs.
CREATE INDEX IF NOT EXISTS envelopes_size_by_mok ON envelopes(mok, size);
CREATE TABLE IF NOT EXISTS one_time_keys (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    mok             BLOB    NOT NULL REFERENCES accounts(mok) ON DELETE CASCADE,
    key             BLOB    NOT NULL,
    signature       BLOB    NOT NULL,
    UNIQUE (mok, key)
);
-- §8.3 chunk store: ciphertext chunks uploaded into one of an account's inboxes.
CREATE TABLE IF NOT EXISTS chunks (
    chunk_id        BLOB    PRIMARY KEY,       -- BLAKE3(data)
    mok             BLOB    NOT NULL REFERENCES accounts(mok) ON DELETE CASCADE,
    inbox_id        BLOB    NOT NULL REFERENCES inboxes(inbox_id) ON DELETE CASCADE,
    data            BLOB    NOT NULL,
    size            INTEGER NOT NULL,
    stored_at       INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS chunks_by_mok ON chunks(mok);
CREATE INDEX IF NOT EXISTS chunks_by_age ON chunks(stored_at);
CREATE INDEX IF NOT EXISTS chunks_size_by_mok ON chunks(mok, size);
CREATE TABLE IF NOT EXISTS fallback_keys (
    mok             BLOB    PRIMARY KEY REFERENCES accounts(mok) ON DELETE CASCADE,
    key_update      BLOB    NOT NULL
) WITHOUT ROWID;
-- §7.6: scope and the single-use pair secret.
CREATE TABLE IF NOT EXISTS node_settings (
    key             TEXT    PRIMARY KEY,
    value           BLOB    NOT NULL
) WITHOUT ROWID;
-- §7.6.5: IKs that administer this node; requests carry strictly increasing timestamps.
CREATE TABLE IF NOT EXISTS admins (
    ik              BLOB    PRIMARY KEY,
    last_ts_ms      INTEGER NOT NULL,
    added_at        INTEGER NOT NULL
) WITHOUT ROWID;
-- §7.6.4: who may register (IK) and reserve a relay slot (DK). `source` is the
-- admin IK that pushed the entry, or 'local' for a helper phone's own contacts.
CREATE TABLE IF NOT EXISTS allowlist (
    source          BLOB    NOT NULL,
    ik              BLOB    NOT NULL,
    dk              BLOB    NOT NULL,
    PRIMARY KEY (source, ik)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS allowlist_by_ik ON allowlist(ik);
"#;

/// `allowlist.source` of entries a helper phone sets from its own contacts.
pub const LOCAL_SOURCE: &[u8] = b"local";

/// Fixed-window counters keyed by anything hashable.
struct Windows<K> {
    map: HashMap<K, (u64, u32)>,
}

// Not derived: the derive would demand `K: Default`, which `Caller` isn't.
impl<K> Default for Windows<K> {
    fn default() -> Self {
        Self { map: HashMap::new() }
    }
}

impl<K: std::hash::Hash + Eq> Windows<K> {
    /// Count one event at `now`; false if `limit` per `window` secs is
    /// exceeded, or if `key` is new and the table already holds `cap` keys.
    fn hit(&mut self, key: K, now: u64, window: u64, limit: u32, cap: usize) -> bool {
        let start = now - now % window.max(1);
        if self.map.len() >= cap && !self.map.contains_key(&key) {
            self.prune(now, window);
            if self.map.len() >= cap {
                return false;
            }
        }
        let e = self.map.entry(key).or_insert((start, 0));
        if e.0 != start {
            *e = (start, 0);
        }
        e.1 += 1;
        e.1 <= limit
    }

    fn prune(&mut self, now: u64, window: u64) {
        let start = now - now % window.max(1);
        self.map.retain(|_, (s, _)| *s == start);
    }
}

pub struct Service {
    conn: Connection,
    node: PeerId,
    quotas: Quotas,
    mailbox_enabled: bool,
    per_inbox: Windows<Vec<u8>>,
    per_ip: Windows<Caller>,
    claims: Windows<Vec<u8>>,
    chunk_puts: Windows<Caller>,
    registrations: Windows<Caller>,
    per_account: Windows<[u8; 32]>,
    claims_per_ip: Windows<Caller>,
    token_reads: Windows<Vec<u8>>,
    token_reads_per_ip: Windows<Caller>,
    /// Bytes of envelopes and chunks stored, all accounts. Exact after
    /// [`Service::expire`]; between sweeps it may run high, never low.
    stored: u64,
    push: PushPolicy,
    /// Wake-ups owed since the last [`Service::take_wakes`] (§7.5).
    wakes: Vec<Wake>,
    /// `open` (servers) or `friends` (phone nodes by default), §7.6.4.
    scope: NodeScope,
}

fn resp(status: MbxStatus, error: &str) -> MailboxResponse {
    MailboxResponse { status: status as i32, error: error.to_owned(), ..Default::default() }
}

fn ok() -> MailboxResponse {
    resp(MbxStatus::MbxOk, "")
}

fn stored_bytes(conn: &Connection) -> rusqlite::Result<u64> {
    conn.query_row(
        "SELECT (SELECT coalesce(sum(size), 0) FROM envelopes) + (SELECT coalesce(sum(size), 0) FROM chunks)",
        [],
        |r| r.get(0),
    )
}

fn keys_resp(status: MbxStatus, error: &str) -> KeysResponse {
    KeysResponse { status: status as i32, error: error.to_owned(), ..Default::default() }
}

impl Service {
    /// Open (or create) the mailbox database at `path`.
    pub fn open(path: &Path, node: PeerId, quotas: Quotas, mailbox_enabled: bool) -> rusqlite::Result<Self> {
        Self::init(Connection::open(path)?, node, quotas, mailbox_enabled)
    }

    pub fn open_in_memory(node: PeerId, quotas: Quotas) -> rusqlite::Result<Self> {
        Self::init(Connection::open_in_memory()?, node, quotas, true)
    }

    fn init(conn: Connection, node: PeerId, quotas: Quotas, mailbox_enabled: bool) -> rusqlite::Result<Self> {
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        conn.execute_batch(SCHEMA)?;
        // P8: the IK behind each account, from its FriendProof.
        let has_ik: bool = conn.query_row(
            "SELECT count(*) FROM pragma_table_info('accounts') WHERE name = 'ik'",
            [],
            |r| r.get::<_, i64>(0).map(|n| n > 0),
        )?;
        if !has_ik {
            conn.execute_batch("ALTER TABLE accounts ADD COLUMN ik BLOB")?;
        }
        let stored = stored_bytes(&conn)?;
        let scope = conn
            .query_row("SELECT value FROM node_settings WHERE key = 'scope'", [], |r| r.get::<_, i64>(0))
            .optional()?
            .and_then(|v| NodeScope::try_from(v as i32).ok())
            .unwrap_or(NodeScope::Open);
        Ok(Self {
            conn,
            node,
            quotas,
            mailbox_enabled,
            per_inbox: Windows::default(),
            per_ip: Windows::default(),
            claims: Windows::default(),
            chunk_puts: Windows::default(),
            registrations: Windows::default(),
            per_account: Windows::default(),
            claims_per_ip: Windows::default(),
            token_reads: Windows::default(),
            token_reads_per_ip: Windows::default(),
            stored,
            push: PushPolicy::default(),
            wakes: Vec::new(),
            scope,
        })
    }

    /// The scope to use when none was ever set on this node (§7.6.4): phone
    /// nodes start in `friends`, servers in `open`.
    pub fn with_default_scope(mut self, scope: NodeScope) -> rusqlite::Result<Self> {
        let stored: Option<i64> =
            self.conn.query_row("SELECT value FROM node_settings WHERE key = 'scope'", [], |r| r.get(0)).optional()?;
        if stored.is_none() {
            self.set_scope(scope)?;
        }
        Ok(self)
    }

    pub fn scope(&self) -> NodeScope {
        self.scope
    }

    pub fn set_scope(&mut self, scope: NodeScope) -> rusqlite::Result<()> {
        let scope = if scope == NodeScope::Unspecified { NodeScope::Friends } else { scope };
        self.conn.execute(
            "INSERT INTO node_settings (key, value) VALUES ('scope', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [scope as i64],
        )?;
        self.scope = scope;
        Ok(())
    }

    fn friends_only(&self) -> bool {
        self.scope != NodeScope::Open
    }

    /// Whether `ik` is on the allowlist (any source) or administers the node.
    pub fn is_allowlisted(&self, ik: &[u8]) -> rusqlite::Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM allowlist WHERE ik = ?1 UNION ALL SELECT 1 FROM admins WHERE ik = ?1 LIMIT 1",
                [ik],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// In `friends` scope, an account may only be used while the IK it
    /// registered with stays allowlisted. Its mail stays until it expires.
    fn account_allowed(&self, mok: &[u8; 32]) -> rusqlite::Result<bool> {
        if !self.friends_only() {
            return Ok(true);
        }
        let ik: Option<Vec<u8>> =
            self.conn.query_row("SELECT ik FROM accounts WHERE mok = ?1", [mok], |r| r.get(0)).optional()?.flatten();
        match ik {
            Some(ik) => self.is_allowlisted(&ik),
            None => Ok(false),
        }
    }

    /// Replace the allowlist entries from `source` with `(IK, DK)` pairs.
    pub fn set_allowlist(&mut self, source: &[u8], entries: &[([u8; 32], Option<[u8; 32]>)]) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM allowlist WHERE source = ?1", [source])?;
        for (ik, dk) in entries {
            tx.execute(
                "INSERT OR REPLACE INTO allowlist (source, ik, dk) VALUES (?1, ?2, ?3)",
                params![source, ik, dk.map(|d| d.to_vec()).unwrap_or_default()],
            )?;
        }
        tx.commit()
    }

    /// Device keys that may reserve a relay slot: `None` in `open` scope.
    pub fn relay_allowlist(&self) -> rusqlite::Result<Option<Vec<[u8; 32]>>> {
        if !self.friends_only() {
            return Ok(None);
        }
        let mut stmt = self.conn.prepare("SELECT DISTINCT dk FROM allowlist WHERE length(dk) = 32")?;
        let rows = stmt.query_map([], |r| r.get::<_, [u8; 32]>(0))?;
        Ok(Some(rows.collect::<rusqlite::Result<_>>()?))
    }

    /// Accounts registered on this node.
    pub fn account_count(&self) -> rusqlite::Result<u64> {
        self.conn.query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))
    }

    /// Bytes of envelopes and chunks stored, and the node's budget.
    pub fn storage(&self) -> (u64, u64) {
        (self.stored, self.quotas.max_total_bytes)
    }

    /// Turn the UnifiedPush wake sender on or off (§7.1, §7.5).
    #[must_use]
    pub fn with_push(mut self, push: PushPolicy) -> Self {
        self.push = push;
        self
    }

    /// Push endpoints to wake for deposits since the last call.
    pub fn take_wakes(&mut self) -> Vec<Wake> {
        std::mem::take(&mut self.wakes)
    }

    fn registered(&self, mok: &[u8; 32]) -> rusqlite::Result<bool> {
        Ok(self.conn.query_row("SELECT 1 FROM accounts WHERE mok = ?1", [mok], |_| Ok(())).optional()?.is_some())
    }

    fn inbox_owner(&self, inbox_id: &[u8]) -> rusqlite::Result<Option<Vec<u8>>> {
        self.conn.query_row("SELECT mok FROM inboxes WHERE inbox_id = ?1", [inbox_id], |r| r.get(0)).optional()
    }

    /// Answer one `/mesh/mailbox` request.
    pub fn mailbox(&mut self, req: MailboxRequest, caller: Option<Caller>, now: u64) -> MailboxResponse {
        if !self.mailbox_enabled {
            return resp(MbxStatus::MbxDisabled, "mailbox role is off on this node");
        }
        match self.mailbox_inner(req, caller, now) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "mailbox request failed");
                resp(MbxStatus::MbxInternal, "internal error")
            }
        }
    }

    fn mailbox_inner(&mut self, req: MailboxRequest, caller: Option<Caller>, now: u64) -> rusqlite::Result<MailboxResponse> {
        use mailbox_request::Op;
        let Some(op) = req.op.as_ref() else { return Ok(resp(MbxStatus::MbxBadRequest, "no op")) };
        if let Op::Deposit(d) = op {
            return self.deposit(&d.inbox_id, &d.envelope, caller, now);
        }
        if let Op::PutChunk(c) = op {
            return self.put_chunk(c, caller, now);
        }
        if let Op::GetChunk(g) = op
            && req.auth.is_none()
            && !g.inbox_id.is_empty()
        {
            return self.get_chunk_by_token(g, caller, now);
        }
        let Some(mok) = verify_mailbox(&req, &self.node, now) else {
            return Ok(resp(MbxStatus::MbxUnauthorized, "bad signature or clock"));
        };
        if let Op::Register(r) = op {
            let ik = if self.friends_only() {
                let Some(proof) = &r.friend else {
                    return Ok(resp(MbxStatus::MbxFriendsOnly, "this node is for the owner's contacts"));
                };
                let Ok(ik) = verify_friend_proof(proof, &self.node.to_bytes(), &mok, now) else {
                    return Ok(resp(MbxStatus::MbxUnauthorized, "bad friend proof"));
                };
                if !self.is_allowlisted(&ik)? {
                    return Ok(resp(MbxStatus::MbxFriendsOnly, "not on this node's allowlist"));
                }
                Some(ik)
            } else {
                None
            };
            let is_new = !self.registered(&mok)?;
            if is_new && self.account_count()? >= self.quotas.max_accounts {
                return Ok(resp(MbxStatus::MbxQuota, "this node is full"));
            }
            if let Some(caller) = caller
                && is_new
                && !self.registrations.hit(caller, now, 3600, self.quotas.registrations_per_ip_per_hour, self.quotas.max_tracked)
            {
                return Ok(resp(MbxStatus::MbxRateLimited, "too many new accounts from this address"));
            }
            if r.push_endpoint.len() > 2048 {
                return Ok(resp(MbxStatus::MbxBadRequest, "push endpoint too long"));
            }
            if !r.push_endpoint.is_empty()
                && let Err(why) = check_endpoint(&r.push_endpoint, self.push.allow_local)
            {
                return Ok(resp(MbxStatus::MbxBadRequest, why));
            }
            self.conn.execute(
                "INSERT INTO accounts (mok, push_endpoint, created_at, ik) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(mok) DO UPDATE SET push_endpoint = excluded.push_endpoint,
                     ik = coalesce(excluded.ik, accounts.ik)",
                params![mok, r.push_endpoint, now, ik],
            )?;
            // Tell the client whether it can rely on push from this node, and
            // that it serves token chunk reads (§5.5.8).
            let push = self.push.enabled && !r.push_endpoint.is_empty();
            return Ok(MailboxResponse { push, features: node_features::TOKEN_CHUNK_READ, ..ok() });
        }
        if !self.registered(&mok)? {
            return Ok(resp(MbxStatus::MbxNotRegistered, "register first"));
        }
        if !self.account_allowed(&mok)? {
            return Ok(resp(MbxStatus::MbxFriendsOnly, "not on this node's allowlist"));
        }
        if !self.per_account.hit(mok, now, 60, self.quotas.requests_per_account_per_min, self.quotas.max_tracked) {
            return Ok(resp(MbxStatus::MbxRateLimited, "too many requests"));
        }
        Ok(match req.op.expect("checked above") {
            Op::CreateInbox(c) => {
                if c.inbox_id.len() != 32 {
                    return Ok(resp(MbxStatus::MbxBadRequest, "inbox id must be 32 bytes"));
                }
                match self.inbox_owner(&c.inbox_id)? {
                    Some(owner) if owner == mok => return Ok(ok()),
                    Some(_) => return Ok(resp(MbxStatus::MbxBadRequest, "inbox id taken")),
                    None => {}
                }
                let n: u64 = self.conn.query_row("SELECT count(*) FROM inboxes WHERE mok = ?1", [mok], |r| r.get(0))?;
                if n >= self.quotas.max_inboxes {
                    return Ok(resp(MbxStatus::MbxQuota, "too many inboxes"));
                }
                self.conn.execute(
                    "INSERT INTO inboxes (inbox_id, mok, created_at) VALUES (?1, ?2, ?3)",
                    params![c.inbox_id, mok, now],
                )?;
                ok()
            }
            Op::DeleteInbox(d) => {
                let n = self.conn.execute("DELETE FROM inboxes WHERE inbox_id = ?1 AND mok = ?2", params![d.inbox_id, mok])?;
                if n > 0 {
                    // The cascade freed an unknown amount: recount.
                    self.stored = stored_bytes(&self.conn)?;
                }
                ok()
            }
            Op::List(l) => {
                let limit = if l.limit == 0 { self.quotas.list_limit } else { l.limit.min(self.quotas.list_limit) };
                let mut stmt = self.conn.prepare(
                    "SELECT id, inbox_id, size, deposited_at FROM envelopes WHERE mok = ?1 AND id > ?2
                     ORDER BY id LIMIT ?3",
                )?;
                let mut items: Vec<MailboxItem> = stmt
                    .query_map(params![mok, l.since as i64, i64::from(limit) + 1], |r| {
                        Ok(MailboxItem {
                            id: r.get::<_, i64>(0)? as u64,
                            inbox_id: r.get(1)?,
                            size: r.get(2)?,
                            deposited_at: r.get(3)?,
                            envelope: Vec::new(),
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let more = items.len() > limit as usize;
                items.truncate(limit as usize);
                MailboxResponse { status: MbxStatus::MbxOk as i32, items, more, ..Default::default() }
            }
            Op::Fetch(f) => {
                let mut items = Vec::new();
                let mut bytes = 0usize;
                let mut more = false;
                for id in f.ids.iter().take(self.quotas.list_limit as usize) {
                    let row = self
                        .conn
                        .query_row(
                            "SELECT inbox_id, size, deposited_at, data FROM envelopes WHERE id = ?1 AND mok = ?2",
                            params![*id as i64, mok],
                            |r| {
                                Ok(MailboxItem {
                                    id: *id,
                                    inbox_id: r.get(0)?,
                                    size: r.get(1)?,
                                    deposited_at: r.get(2)?,
                                    envelope: r.get(3)?,
                                })
                            },
                        )
                        .optional()?;
                    let Some(item) = row else { continue };
                    if bytes + item.envelope.len() > self.quotas.max_fetch_bytes && !items.is_empty() {
                        more = true;
                        break;
                    }
                    bytes += item.envelope.len();
                    items.push(item);
                }
                MailboxResponse { status: MbxStatus::MbxOk as i32, items, more, ..Default::default() }
            }
            Op::Delete(d) => {
                let tx = self.conn.transaction()?;
                let mut freed = 0u64;
                for id in d.ids.iter().take(self.quotas.list_limit as usize) {
                    freed += tx
                        .query_row(
                            "DELETE FROM envelopes WHERE id = ?1 AND mok = ?2 RETURNING size",
                            params![*id as i64, mok],
                            |r| r.get::<_, u64>(0),
                        )
                        .optional()?
                        .unwrap_or(0);
                }
                tx.commit()?;
                self.stored = self.stored.saturating_sub(freed);
                ok()
            }
            Op::GetChunk(g) => {
                let chunk: Option<Vec<u8>> = self
                    .conn
                    .query_row("SELECT data FROM chunks WHERE chunk_id = ?1 AND mok = ?2", params![g.chunk_id, mok], |r| {
                        r.get(0)
                    })
                    .optional()?;
                // Not stored (yet): OK with no bytes, so the client retries later.
                MailboxResponse { status: MbxStatus::MbxOk as i32, chunk: chunk.unwrap_or_default(), ..Default::default() }
            }
            Op::DeleteChunks(d) => {
                let tx = self.conn.transaction()?;
                let mut freed = 0u64;
                for id in d.chunk_ids.iter().take(self.quotas.list_limit as usize) {
                    freed += tx
                        .query_row(
                            "DELETE FROM chunks WHERE chunk_id = ?1 AND mok = ?2 RETURNING size",
                            params![id, mok],
                            |r| r.get::<_, u64>(0),
                        )
                        .optional()?
                        .unwrap_or(0);
                }
                tx.commit()?;
                self.stored = self.stored.saturating_sub(freed);
                ok()
            }
            Op::Register(_) | Op::Deposit(_) | Op::PutChunk(_) => unreachable!("handled above"),
        })
    }

    fn deposit(&mut self, inbox_id: &[u8], envelope: &[u8], caller: Option<Caller>, now: u64) -> rusqlite::Result<MailboxResponse> {
        if envelope.len() > self.quotas.max_envelope {
            return Ok(resp(MbxStatus::MbxQuota, "envelope too large"));
        }
        // Checked before any rate-limit table sees it, so keys stay 32 bytes.
        if inbox_id.len() != 32 {
            return Ok(resp(MbxStatus::MbxBadRequest, "inbox id must be 32 bytes"));
        }
        match Envelope::decode(envelope) {
            Ok(e) if e.version == PROTOCOL_VERSION && !e.sealed.is_empty() => {}
            Ok(_) => return Ok(resp(MbxStatus::MbxBadRequest, "unsupported envelope version")),
            Err(_) => return Ok(resp(MbxStatus::MbxBadRequest, "not an envelope")),
        }
        if let Some(caller) = caller
            && !self.per_ip.hit(caller, now, 60, self.quotas.deposits_per_ip_per_min, self.quotas.max_tracked) {
                return Ok(resp(MbxStatus::MbxRateLimited, "too many deposits from this address"));
            }
        // Rate-limit unknown IDs too, so probing for inboxes is slow.
        if !self.per_inbox.hit(inbox_id.to_vec(), now, 60, self.quotas.deposits_per_inbox_per_min, self.quotas.max_tracked) {
            return Ok(resp(MbxStatus::MbxRateLimited, "too many deposits to this inbox"));
        }
        let Some(mok) = self.inbox_owner(inbox_id)? else {
            return Ok(resp(MbxStatus::MbxNoSuchInbox, "no such inbox"));
        };
        let used: u64 =
            self.conn.query_row("SELECT coalesce(sum(size), 0) FROM envelopes WHERE mok = ?1", [&mok], |r| r.get(0))?;
        if used + envelope.len() as u64 > self.quotas.max_account_bytes {
            return Ok(resp(MbxStatus::MbxQuota, "mailbox full"));
        }
        if self.stored + envelope.len() as u64 > self.quotas.max_total_bytes {
            return Ok(resp(MbxStatus::MbxQuota, "node storage full"));
        }
        self.conn.execute(
            "INSERT INTO envelopes (mok, inbox_id, data, size, deposited_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![mok, inbox_id, envelope, envelope.len() as i64, now],
        )?;
        self.stored += envelope.len() as u64;
        if self.push.enabled {
            let endpoint: String =
                self.conn.query_row("SELECT push_endpoint FROM accounts WHERE mok = ?1", [&mok], |r| r.get(0))?;
            if !endpoint.is_empty() {
                self.wakes.push(Wake { account: mok, endpoint });
            }
        }
        Ok(ok())
    }

    /// §8.3: store one ciphertext chunk for an inbox, authorised by its deposit token.
    fn put_chunk(&mut self, c: &MbxPutChunk, caller: Option<Caller>, now: u64) -> rusqlite::Result<MailboxResponse> {
        if c.data.len() > mesh_crypto::CHUNK_SIZE + 16 {
            return Ok(resp(MbxStatus::MbxQuota, "chunk too large"));
        }
        if c.inbox_id.len() != 32 {
            return Ok(resp(MbxStatus::MbxBadRequest, "inbox id must be 32 bytes"));
        }
        if c.chunk_id.len() != 32 || mesh_crypto::chunk_id(&c.data).as_slice() != c.chunk_id.as_slice() {
            return Ok(resp(MbxStatus::MbxBadRequest, "chunk id is not BLAKE3(data)"));
        }
        if !mesh_crypto::verify_chunk_deposit_token(&c.inbox_id, &c.chunk_id, &c.token) {
            return Ok(resp(MbxStatus::MbxUnauthorized, "bad deposit token"));
        }
        if let Some(caller) = caller
            && !self.chunk_puts.hit(caller, now, 60, self.quotas.chunk_puts_per_ip_per_min, self.quotas.max_tracked) {
                return Ok(resp(MbxStatus::MbxRateLimited, "too many chunk uploads from this address"));
            }
        let Some(mok) = self.inbox_owner(&c.inbox_id)? else {
            return Ok(resp(MbxStatus::MbxNoSuchInbox, "no such inbox"));
        };
        let owner: Option<Vec<u8>> =
            self.conn.query_row("SELECT mok FROM chunks WHERE chunk_id = ?1", [&c.chunk_id], |r| r.get(0)).optional()?;
        match owner {
            // A resumed upload may send a chunk twice.
            Some(o) if o == mok => return Ok(ok()),
            Some(_) => return Ok(resp(MbxStatus::MbxBadRequest, "chunk id taken")),
            None => {}
        }
        let used: u64 =
            self.conn.query_row("SELECT coalesce(sum(size), 0) FROM chunks WHERE mok = ?1", [&mok], |r| r.get(0))?;
        if used + c.data.len() as u64 > self.quotas.max_chunk_bytes {
            return Ok(resp(MbxStatus::MbxQuota, "chunk store full"));
        }
        if self.stored + c.data.len() as u64 > self.quotas.max_total_bytes {
            return Ok(resp(MbxStatus::MbxQuota, "node storage full"));
        }
        self.conn.execute(
            "INSERT INTO chunks (chunk_id, mok, inbox_id, data, size, stored_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![c.chunk_id, mok, c.inbox_id, c.data, c.data.len() as i64, now],
        )?;
        self.stored += c.data.len() as u64;
        Ok(ok())
    }

    /// §5.5.8: serve a chunk without MOK auth to whoever holds the inbox ID it
    /// was put under (the uploader's group members), proven by its read token.
    /// Every refusal is the same answer, so it never tells whether the inbox
    /// or the chunk exists.
    fn get_chunk_by_token(&mut self, g: &MbxGetChunk, caller: Option<Caller>, now: u64) -> rusqlite::Result<MailboxResponse> {
        // Checked before any rate-limit table sees it, so keys stay 32 bytes.
        if g.inbox_id.len() != 32 || g.chunk_id.len() != 32 {
            return Ok(resp(MbxStatus::MbxBadRequest, "inbox and chunk ids must be 32 bytes"));
        }
        let max = self.quotas.max_tracked;
        if let Some(caller) = caller
            && !self.token_reads_per_ip.hit(caller, now, 60, self.quotas.token_reads_per_ip_per_min, max)
        {
            return Ok(resp(MbxStatus::MbxRateLimited, "too many chunk reads from this address"));
        }
        // Wrong tokens and unknown IDs count too, so the node is no free file host.
        if !self.token_reads.hit(g.inbox_id.clone(), now, 60, self.quotas.token_reads_per_inbox_per_min, max) {
            return Ok(resp(MbxStatus::MbxRateLimited, "too many chunk reads for this inbox"));
        }
        let refused = || resp(MbxStatus::MbxUnauthorized, "no such chunk for this token");
        if !verify_chunk_read_token(&g.inbox_id, &g.chunk_id, &g.token) {
            return Ok(refused());
        }
        let row: Option<(Vec<u8>, [u8; 32])> = self
            .conn
            .query_row(
                "SELECT data, mok FROM chunks WHERE chunk_id = ?1 AND inbox_id = ?2",
                params![g.chunk_id, g.inbox_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((chunk, owner)) = row else { return Ok(refused()) };
        // In `friends` scope the uploader must still be allowed to use the node.
        if !self.account_allowed(&owner)? {
            return Ok(refused());
        }
        Ok(MailboxResponse { status: MbxStatus::MbxOk as i32, chunk, ..Default::default() })
    }

    /// Answer one `/mesh/keys` request.
    pub fn keys(&mut self, req: KeysRequest, caller: Option<Caller>, now: u64) -> KeysResponse {
        if !self.mailbox_enabled {
            return keys_resp(MbxStatus::MbxDisabled, "mailbox role is off on this node");
        }
        match self.keys_inner(req, caller, now) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "keys request failed");
                keys_resp(MbxStatus::MbxInternal, "internal error")
            }
        }
    }

    fn keys_inner(&mut self, req: KeysRequest, caller: Option<Caller>, now: u64) -> rusqlite::Result<KeysResponse> {
        match &req.op {
            None => Ok(keys_resp(MbxStatus::MbxBadRequest, "no op")),
            Some(keys_request::Op::Claim(c)) => {
                if c.inbox_id.len() != 32 {
                    return Ok(keys_resp(MbxStatus::MbxBadRequest, "inbox id must be 32 bytes"));
                }
                let max = self.quotas.max_tracked;
                if let Some(caller) = caller
                    && !self.claims_per_ip.hit(caller, now, 3600, self.quotas.claims_per_ip_per_hour, max)
                {
                    return Ok(keys_resp(MbxStatus::MbxRateLimited, "too many claims from this address"));
                }
                if !self.claims.hit(c.inbox_id.clone(), now, 3600, self.quotas.claims_per_inbox_per_hour, max) {
                    return Ok(keys_resp(MbxStatus::MbxRateLimited, "too many claims"));
                }
                let Some(mok) = self.inbox_owner(&c.inbox_id)? else {
                    return Ok(keys_resp(MbxStatus::MbxNoSuchInbox, "no such inbox"));
                };
                let tx = self.conn.transaction()?;
                let otk = tx
                    .query_row(
                        "SELECT id, key, signature FROM one_time_keys WHERE mok = ?1 ORDER BY id LIMIT 1",
                        [&mok],
                        |r| Ok((r.get::<_, i64>(0)?, SignedOneTimeKey { key: r.get(1)?, signature: r.get(2)? })),
                    )
                    .optional()?;
                if let Some((id, _)) = &otk {
                    tx.execute("DELETE FROM one_time_keys WHERE id = ?1", [id])?;
                }
                let fallback: Option<Vec<u8>> = tx
                    .query_row("SELECT key_update FROM fallback_keys WHERE mok = ?1", [&mok], |r| r.get(0))
                    .optional()?;
                tx.commit()?;
                Ok(KeysResponse {
                    status: MbxStatus::MbxOk as i32,
                    one_time_key: otk.map(|(_, k)| k),
                    fallback: fallback.and_then(|b| KeyUpdate::decode(b.as_slice()).ok()),
                    ..Default::default()
                })
            }
            Some(keys_request::Op::Upload(_)) => {
                let Some(mok) = verify_keys(&req, &self.node, now) else {
                    return Ok(keys_resp(MbxStatus::MbxUnauthorized, "bad signature or clock"));
                };
                if !self.registered(&mok)? {
                    return Ok(keys_resp(MbxStatus::MbxNotRegistered, "register first"));
                }
                if !self.account_allowed(&mok)? {
                    return Ok(keys_resp(MbxStatus::MbxFriendsOnly, "not on this node's allowlist"));
                }
                if !self.per_account.hit(mok, now, 60, self.quotas.requests_per_account_per_min, self.quotas.max_tracked) {
                    return Ok(keys_resp(MbxStatus::MbxRateLimited, "too many requests"));
                }
                let Some(keys_request::Op::Upload(u)) = req.op else { unreachable!("matched above") };
                let tx = self.conn.transaction()?;
                let mut held: u64 = tx.query_row("SELECT count(*) FROM one_time_keys WHERE mok = ?1", [mok], |r| r.get(0))?;
                for k in u.one_time_keys {
                    if held >= self.quotas.max_one_time_keys {
                        break;
                    }
                    if k.key.len() != 32 || k.signature.len() != 64 {
                        continue;
                    }
                    held += tx.execute(
                        "INSERT OR IGNORE INTO one_time_keys (mok, key, signature) VALUES (?1, ?2, ?3)",
                        params![mok, k.key, k.signature],
                    )? as u64;
                }
                if let Some(f) = u.fallback {
                    tx.execute(
                        "INSERT INTO fallback_keys (mok, key_update) VALUES (?1, ?2)
                         ON CONFLICT(mok) DO UPDATE SET key_update = excluded.key_update",
                        params![mok, f.encode_to_vec()],
                    )?;
                }
                tx.commit()?;
                Ok(KeysResponse { status: MbxStatus::MbxOk as i32, remaining: held as u32, ..Default::default() })
            }
        }
    }

    /// Drop envelopes and chunks past their TTL, and stale rate-limit windows.
    pub fn expire(&mut self, now: u64) -> rusqlite::Result<usize> {
        let cutoff = now.saturating_sub(self.quotas.envelope_ttl.as_secs());
        let chunk_cutoff = now.saturating_sub(self.quotas.chunk_ttl.as_secs());
        self.per_inbox.prune(now, 60);
        self.per_ip.prune(now, 60);
        self.claims.prune(now, 3600);
        self.chunk_puts.prune(now, 60);
        self.registrations.prune(now, 3600);
        self.per_account.prune(now, 60);
        self.claims_per_ip.prune(now, 3600);
        self.token_reads.prune(now, 60);
        self.token_reads_per_ip.prune(now, 60);
        let n = self.conn.execute("DELETE FROM envelopes WHERE deposited_at < ?1", [cutoff as i64])?;
        let n = n + self.conn.execute("DELETE FROM chunks WHERE stored_at < ?1", [chunk_cutoff as i64])?;
        self.stored = stored_bytes(&self.conn)?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::identity::Keypair;
    use mesh_crypto::{IdentityKey, MailboxKey, sign_key_update, sign_one_time_key, verify_one_time_key};
    use mesh_net::mailbox::{signed_keys_request, signed_mailbox_request};
    use mesh_proto::{
        KeysClaim, KeysUpload, MbxCreateInbox, MbxDelete, MbxDeleteChunks, MbxDeleteInbox, MbxDeposit, MbxFetch,
        MbxGetChunk, MbxList, MbxPutChunk, MbxRegister,
    };
    use mailbox_request::Op;

    const NOW: u64 = 1_800_000_000;

    fn setup() -> (Service, PeerId, MailboxKey) {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        (Service::open_in_memory(node, Quotas::default()).unwrap(), node, MailboxKey::generate())
    }

    fn call(s: &mut Service, node: &PeerId, mok: &MailboxKey, op: Op) -> MailboxResponse {
        s.mailbox(signed_mailbox_request(mok, node, op, NOW), None, NOW)
    }

    fn env(n: u8, len: usize) -> Vec<u8> {
        Envelope { version: PROTOCOL_VERSION, sealed: vec![n; len] }.encode_to_vec()
    }

    fn deposit(s: &mut Service, inbox: &[u8], e: Vec<u8>) -> MbxStatus {
        let req = MailboxRequest { auth: None, op: Some(Op::Deposit(MbxDeposit { inbox_id: inbox.to_vec(), envelope: e })) };
        s.mailbox(req, Some(Caller::Ip("10.0.0.1".parse().unwrap())), NOW).status()
    }

    fn register_with_inbox(s: &mut Service, node: &PeerId, mok: &MailboxKey, inbox: [u8; 32]) {
        assert_eq!(call(s, node, mok, Op::Register(MbxRegister::default())).status(), MbxStatus::MbxOk);
        let r = call(s, node, mok, Op::CreateInbox(MbxCreateInbox { inbox_id: inbox.to_vec() }));
        assert_eq!(r.status(), MbxStatus::MbxOk);
    }

    #[test]
    fn deposit_list_fetch_delete() {
        let (mut s, node, mok) = setup();
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 10)), MbxStatus::MbxNoSuchInbox);
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 10)), MbxStatus::MbxOk);
        assert_eq!(deposit(&mut s, &[1; 32], env(2, 20)), MbxStatus::MbxOk);

        let list = call(&mut s, &node, &mok, Op::List(MbxList { since: 0, limit: 1 }));
        assert_eq!((list.items.len(), list.more), (1, true));
        assert!(list.items[0].envelope.is_empty(), "list carries no bodies");
        let all = call(&mut s, &node, &mok, Op::List(MbxList::default()));
        let ids: Vec<u64> = all.items.iter().map(|i| i.id).collect();
        assert_eq!((ids.len(), all.more), (2, false));
        let after = call(&mut s, &node, &mok, Op::List(MbxList { since: ids[0], limit: 0 }));
        assert_eq!(after.items.len(), 1);

        let got = call(&mut s, &node, &mok, Op::Fetch(MbxFetch { ids: ids.clone() }));
        assert_eq!(got.items[1].envelope, env(2, 20));
        assert_eq!(got.items[0].inbox_id, vec![1; 32]);

        // Another account can't see or delete them.
        let eve = MailboxKey::generate();
        assert_eq!(call(&mut s, &node, &eve, Op::List(MbxList::default())).status(), MbxStatus::MbxNotRegistered);
        call(&mut s, &node, &eve, Op::Register(MbxRegister::default()));
        assert!(call(&mut s, &node, &eve, Op::Fetch(MbxFetch { ids: ids.clone() })).items.is_empty());
        call(&mut s, &node, &eve, Op::Delete(MbxDelete { ids: ids.clone() }));
        assert_eq!(call(&mut s, &node, &mok, Op::List(MbxList::default())).items.len(), 2);
        let taken = call(&mut s, &node, &eve, Op::CreateInbox(MbxCreateInbox { inbox_id: vec![1; 32] }));
        assert_eq!(taken.status(), MbxStatus::MbxBadRequest);

        call(&mut s, &node, &mok, Op::Delete(MbxDelete { ids }));
        assert!(call(&mut s, &node, &mok, Op::List(MbxList::default())).items.is_empty());
    }

    #[test]
    fn auth_is_required_and_bound_to_this_node() {
        let (mut s, node, mok) = setup();
        let other = Keypair::generate_ed25519().public().to_peer_id();
        let req = signed_mailbox_request(&mok, &other, Op::Register(MbxRegister::default()), NOW);
        assert_eq!(s.mailbox(req, None, NOW).status(), MbxStatus::MbxUnauthorized);
        let req = signed_mailbox_request(&mok, &node, Op::Register(MbxRegister::default()), NOW - 3600);
        assert_eq!(s.mailbox(req, None, NOW).status(), MbxStatus::MbxUnauthorized);
        let unsigned = MailboxRequest { auth: None, op: Some(Op::List(MbxList::default())) };
        assert_eq!(s.mailbox(unsigned, None, NOW).status(), MbxStatus::MbxUnauthorized);
        assert_eq!(s.mailbox(MailboxRequest::default(), None, NOW).status(), MbxStatus::MbxBadRequest);
        let long = MbxRegister { push_endpoint: "x".repeat(4096), ..Default::default() };
        assert_eq!(call(&mut s, &node, &mok, Op::Register(long)).status(), MbxStatus::MbxBadRequest);
        let bad = call(&mut s, &node, &mok, Op::CreateInbox(MbxCreateInbox { inbox_id: vec![1; 3] }));
        assert_eq!(bad.status(), MbxStatus::MbxNotRegistered);
        call(&mut s, &node, &mok, Op::Register(MbxRegister::default()));
        let bad = call(&mut s, &node, &mok, Op::CreateInbox(MbxCreateInbox { inbox_id: vec![1; 3] }));
        assert_eq!(bad.status(), MbxStatus::MbxBadRequest);
    }

    #[test]
    fn blocking_deletes_the_inbox_and_its_mail() {
        let (mut s, node, mok) = setup();
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 10)), MbxStatus::MbxOk);
        // Creating it again is idempotent.
        let again = call(&mut s, &node, &mok, Op::CreateInbox(MbxCreateInbox { inbox_id: vec![1; 32] }));
        assert_eq!(again.status(), MbxStatus::MbxOk);
        call(&mut s, &node, &mok, Op::DeleteInbox(MbxDeleteInbox { inbox_id: vec![1; 32] }));
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 10)), MbxStatus::MbxNoSuchInbox);
        assert!(call(&mut s, &node, &mok, Op::List(MbxList::default())).items.is_empty());
    }

    #[test]
    fn quotas_and_rate_limits() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let q = Quotas {
            max_inboxes: 1,
            max_account_bytes: 100,
            max_envelope: 80,
            deposits_per_inbox_per_min: 3,
            max_fetch_bytes: 60,
            ..Quotas::default()
        };
        let mut s = Service::open_in_memory(node, q).unwrap();
        let mok = MailboxKey::generate();
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        let second = call(&mut s, &node, &mok, Op::CreateInbox(MbxCreateInbox { inbox_id: vec![2; 32] }));
        assert_eq!(second.status(), MbxStatus::MbxQuota);
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 100)), MbxStatus::MbxQuota, "too big");
        assert_eq!(deposit(&mut s, &[1; 32], b"junk".to_vec()), MbxStatus::MbxBadRequest);
        let v2 = Envelope { version: 2, sealed: vec![1] }.encode_to_vec();
        assert_eq!(deposit(&mut s, &[1; 32], v2), MbxStatus::MbxBadRequest);
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 40)), MbxStatus::MbxOk);
        assert_eq!(deposit(&mut s, &[1; 32], env(2, 40)), MbxStatus::MbxOk);
        assert_eq!(deposit(&mut s, &[1; 32], env(3, 40)), MbxStatus::MbxQuota, "account full");
        assert_eq!(deposit(&mut s, &[1; 32], env(4, 1)), MbxStatus::MbxRateLimited);

        // Fetch splits by size; the client asks again for the rest.
        let ids: Vec<u64> = call(&mut s, &node, &mok, Op::List(MbxList::default())).items.iter().map(|i| i.id).collect();
        let f = call(&mut s, &node, &mok, Op::Fetch(MbxFetch { ids }));
        assert_eq!((f.items.len(), f.more), (1, true));
    }

    fn put(s: &mut Service, inbox: &[u8], data: &[u8], ip: &str) -> MbxStatus {
        let id = mesh_crypto::chunk_id(data);
        let op = MbxPutChunk {
            inbox_id: inbox.to_vec(),
            chunk_id: id.to_vec(),
            data: data.to_vec(),
            token: mesh_crypto::chunk_deposit_token(inbox, &id).to_vec(),
        };
        s.mailbox(MailboxRequest { auth: None, op: Some(Op::PutChunk(op)) }, Some(Caller::Ip(ip.parse().unwrap())), NOW).status()
    }

    fn get(s: &mut Service, node: &PeerId, mok: &MailboxKey, data: &[u8]) -> MailboxResponse {
        let id = mesh_crypto::chunk_id(data).to_vec();
        call(s, node, mok, Op::GetChunk(MbxGetChunk { chunk_id: id, ..Default::default() }))
    }

    #[test]
    fn chunk_store_put_get_delete() {
        let (mut s, node, mok) = setup();
        let data = vec![7u8; 1000];
        assert_eq!(put(&mut s, &[1; 32], &data, "10.0.0.1"), MbxStatus::MbxNoSuchInbox);
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        assert_eq!(put(&mut s, &[1; 32], &data, "10.0.0.1"), MbxStatus::MbxOk);
        // Idempotent: a resumed upload may send a chunk twice.
        assert_eq!(put(&mut s, &[1; 32], &data, "10.0.0.1"), MbxStatus::MbxOk);
        let r = get(&mut s, &node, &mok, &data);
        assert_eq!((r.status(), r.chunk.clone()), (MbxStatus::MbxOk, data.clone()));
        // Missing chunk: OK with no bytes.
        let r = get(&mut s, &node, &mok, b"other");
        assert_eq!((r.status(), r.chunk.is_empty()), (MbxStatus::MbxOk, true));
        // Another account can't read or delete it.
        let eve = MailboxKey::generate();
        call(&mut s, &node, &eve, Op::Register(MbxRegister::default()));
        assert!(get(&mut s, &node, &eve, &data).chunk.is_empty());
        let ids = vec![mesh_crypto::chunk_id(&data).to_vec()];
        call(&mut s, &node, &eve, Op::DeleteChunks(MbxDeleteChunks { chunk_ids: ids.clone() }));
        assert_eq!(get(&mut s, &node, &mok, &data).chunk, data);
        // Unsigned reads are refused.
        let unsigned = MailboxRequest { auth: None, op: Some(Op::GetChunk(MbxGetChunk { chunk_id: ids[0].clone(), ..Default::default() })) };
        assert_eq!(s.mailbox(unsigned, None, NOW).status(), MbxStatus::MbxUnauthorized);
        call(&mut s, &node, &mok, Op::DeleteChunks(MbxDeleteChunks { chunk_ids: ids }));
        assert!(get(&mut s, &node, &mok, &data).chunk.is_empty());
        // Deleting the inbox (blocking) drops its chunks too.
        assert_eq!(put(&mut s, &[1; 32], &data, "10.0.0.1"), MbxStatus::MbxOk);
        call(&mut s, &node, &mok, Op::DeleteInbox(MbxDeleteInbox { inbox_id: vec![1; 32] }));
        assert!(get(&mut s, &node, &mok, &data).chunk.is_empty());
    }

    #[test]
    fn chunk_put_checks_token_hash_size_and_quota() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let q = Quotas { max_chunk_bytes: 2500, chunk_puts_per_ip_per_min: 6, ..Quotas::default() };
        let mut s = Service::open_in_memory(node, q).unwrap();
        let mok = MailboxKey::generate();
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        let data = vec![3u8; 1000];
        let id = mesh_crypto::chunk_id(&data).to_vec();
        let req = |op: MbxPutChunk| MailboxRequest { auth: None, op: Some(Op::PutChunk(op)) };
        let good = MbxPutChunk {
            inbox_id: vec![1; 32],
            chunk_id: id.clone(),
            data: data.clone(),
            token: mesh_crypto::chunk_deposit_token(&[1; 32], &id).to_vec(),
        };
        // A token for another chunk is refused.
        let mut bad = good.clone();
        bad.token = mesh_crypto::chunk_deposit_token(&[1; 32], &[0; 32]).to_vec();
        assert_eq!(s.mailbox(req(bad), None, NOW).status(), MbxStatus::MbxUnauthorized);
        // Data that doesn't hash to the id is refused.
        let mut bad = good.clone();
        bad.data[0] ^= 1;
        assert_eq!(s.mailbox(req(bad), None, NOW).status(), MbxStatus::MbxBadRequest);
        // Too large for one chunk.
        let big = vec![0u8; mesh_crypto::CHUNK_SIZE + 17];
        assert_eq!(put(&mut s, &[1; 32], &big, "10.0.0.2"), MbxStatus::MbxQuota);
        // Quota: two of 1000 bytes fit, a third doesn't.
        assert_eq!(s.mailbox(req(good), None, NOW).status(), MbxStatus::MbxOk);
        assert_eq!(put(&mut s, &[1; 32], &[4u8; 1000], "10.0.0.3"), MbxStatus::MbxOk);
        assert_eq!(put(&mut s, &[1; 32], &[5u8; 1000], "10.0.0.3"), MbxStatus::MbxQuota);
        // Per-IP rate limit: 6 per minute.
        for i in 0..6u8 {
            put(&mut s, &[1; 32], &[i; 10], "10.0.0.9");
        }
        assert_eq!(put(&mut s, &[1; 32], &[42u8; 10], "10.0.0.9"), MbxStatus::MbxRateLimited);
    }

    #[test]
    fn chunks_expire_after_their_ttl() {
        let (mut s, node, mok) = setup();
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        assert_eq!(put(&mut s, &[1; 32], b"chunk", "10.0.0.1"), MbxStatus::MbxOk);
        assert_eq!(s.expire(NOW + 6 * 86_400).unwrap(), 0);
        assert_eq!(s.expire(NOW + 8 * 86_400).unwrap(), 1);
        assert!(get(&mut s, &node, &mok, b"chunk").chunk.is_empty());
    }

    #[test]
    fn ttl_expiry() {
        let (mut s, node, mok) = setup();
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        deposit(&mut s, &[1; 32], env(1, 10));
        assert_eq!(s.expire(NOW + 86_400).unwrap(), 0);
        assert_eq!(s.expire(NOW + 31 * 86_400).unwrap(), 1);
    }

    #[test]
    fn deposits_wake_registered_push_endpoints() {
        let (s, node, mok) = setup();
        let mut s = s.with_push(PushPolicy { enabled: true, ..PushPolicy::default() });
        let reg = |ep: &str| Op::Register(MbxRegister { push_endpoint: ep.into(), ..Default::default() });
        // Private or plain-HTTP endpoints are refused at Register (SSRF).
        for bad in ["http://ntfy.sh/up1", "https://10.0.0.5/up", "https://localhost/up"] {
            assert_eq!(call(&mut s, &node, &mok, reg(bad)).status(), MbxStatus::MbxBadRequest, "{bad}");
        }
        // No endpoint: the account works, but nothing is pushed.
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 10)), MbxStatus::MbxOk);
        assert!(s.take_wakes().is_empty());

        let r = call(&mut s, &node, &mok, reg("https://ntfy.example.org/upXYZ?up=1"));
        assert_eq!((r.status(), r.push), (MbxStatus::MbxOk, true));
        assert_eq!(deposit(&mut s, &[1; 32], env(2, 10)), MbxStatus::MbxOk);
        assert_eq!(deposit(&mut s, &[1; 32], env(3, 10)), MbxStatus::MbxOk);
        let wakes = s.take_wakes();
        assert_eq!(wakes.len(), 2, "rate limiting is the pusher's job");
        assert_eq!(wakes[0].endpoint, "https://ntfy.example.org/upXYZ?up=1");
        assert_eq!(wakes[0].account, mok.public().to_vec());
        assert!(s.take_wakes().is_empty());

        // A refused deposit wakes no one.
        assert_eq!(deposit(&mut s, &[9; 32], env(4, 10)), MbxStatus::MbxNoSuchInbox);
        assert!(s.take_wakes().is_empty());

        // Clearing the endpoint stops the pushes.
        let r = call(&mut s, &node, &mok, reg(""));
        assert_eq!((r.status(), r.push), (MbxStatus::MbxOk, false));
        deposit(&mut s, &[1; 32], env(5, 10));
        assert!(s.take_wakes().is_empty());
    }

    #[test]
    fn push_role_off_stores_the_endpoint_but_never_pushes() {
        let (mut s, node, mok) = setup();
        let r = call(&mut s, &node, &mok, Op::Register(MbxRegister { push_endpoint: "https://ntfy.sh/up1".into(), ..Default::default() }));
        assert_eq!((r.status(), r.push), (MbxStatus::MbxOk, false));
        call(&mut s, &node, &mok, Op::CreateInbox(MbxCreateInbox { inbox_id: vec![1; 32] }));
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 10)), MbxStatus::MbxOk);
        assert!(s.take_wakes().is_empty());
    }

    #[test]
    fn disabled_mailbox_refuses_everything() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let mut s = Service::init(Connection::open_in_memory().unwrap(), node, Quotas::default(), false).unwrap();
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 1)), MbxStatus::MbxDisabled);
        assert_eq!(s.keys(KeysRequest::default(), None, NOW).status(), MbxStatus::MbxDisabled);
    }

    #[test]
    fn key_bundle_upload_and_claim_once_each() {
        let (mut s, node, mok) = setup();
        let ik = IdentityKey::generate();
        let upload = |keys: Vec<[u8; 32]>| {
            keys_request::Op::Upload(KeysUpload {
                one_time_keys: keys.iter().map(|k| sign_one_time_key(&ik, k)).collect(),
                fallback: Some(sign_key_update(&ik, &[9; 32], 1)),
            })
        };
        let r = s.keys(signed_keys_request(&mok, &node, upload(vec![[1; 32]]), NOW), None, NOW);
        assert_eq!(r.status(), MbxStatus::MbxNotRegistered);
        register_with_inbox(&mut s, &node, &mok, [7; 32]);
        let keys: Vec<[u8; 32]> = (1..=60u8).map(|i| [i; 32]).collect();
        let r = s.keys(signed_keys_request(&mok, &node, upload(keys), NOW), None, NOW);
        assert_eq!((r.status(), r.remaining), (MbxStatus::MbxOk, 50), "capped at 50");
        // Someone else's (validly signed) MOK has no account here.
        let stranger = signed_keys_request(&MailboxKey::generate(), &node, upload(vec![]), NOW);
        assert_eq!(s.keys(stranger, None, NOW).status(), MbxStatus::MbxNotRegistered);
        // A tampered signature is refused outright.
        let mut tampered = signed_keys_request(&mok, &node, upload(vec![]), NOW);
        tampered.auth.as_mut().unwrap().signature[0] ^= 1;
        assert_eq!(s.keys(tampered, None, NOW).status(), MbxStatus::MbxUnauthorized);

        let claim = |inbox: [u8; 32]| KeysRequest {
            auth: None,
            op: Some(keys_request::Op::Claim(KeysClaim { inbox_id: inbox.to_vec() })),
        };
        let a = s.keys(claim([7; 32]), None, NOW);
        let b = s.keys(claim([7; 32]), None, NOW);
        let ka = verify_one_time_key(&ik.public(), a.one_time_key.as_ref().unwrap()).unwrap();
        let kb = verify_one_time_key(&ik.public(), b.one_time_key.as_ref().unwrap()).unwrap();
        assert_ne!(ka, kb, "each key is handed out once");
        assert_eq!(a.fallback.unwrap().fallback_key, vec![9; 32]);
        assert_eq!(s.keys(claim([8; 32]), None, NOW).status(), MbxStatus::MbxNoSuchInbox);
        for _ in 0..8 {
            s.keys(claim([7; 32]), None, NOW);
        }
        assert_eq!(s.keys(claim([7; 32]), None, NOW).status(), MbxStatus::MbxRateLimited);
        assert_eq!(s.keys(KeysRequest::default(), None, NOW).status(), MbxStatus::MbxBadRequest);
        // A new hour: claims resume and drain what is left.
        let r = s.keys(claim([7; 32]), None, NOW + 3600);
        assert!(r.one_time_key.is_some());
    }

    // ---- P7 abuse tests: each limit holds against a hostile client. ----

    fn ip(s: &str) -> Option<Caller> {
        Some(Caller::Ip(s.parse().unwrap()))
    }

    fn register_at(s: &mut Service, node: &PeerId, mok: &MailboxKey, from: &str, now: u64) -> MbxStatus {
        s.mailbox(signed_mailbox_request(mok, node, Op::Register(MbxRegister::default()), now), ip(from), now).status()
    }

    #[test]
    fn account_minting_is_rate_limited_per_address() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let q = Quotas { registrations_per_ip_per_hour: 3, ..Quotas::default() };
        let mut s = Service::open_in_memory(node, q).unwrap();
        let keys: Vec<MailboxKey> = (0..5).map(|_| MailboxKey::generate()).collect();
        for k in &keys[..3] {
            assert_eq!(register_at(&mut s, &node, k, "198.51.100.1", NOW), MbxStatus::MbxOk);
        }
        assert_eq!(register_at(&mut s, &node, &keys[3], "198.51.100.1", NOW), MbxStatus::MbxRateLimited);
        // Re-registering an existing account (a new push endpoint) is not a new account.
        assert_eq!(register_at(&mut s, &node, &keys[0], "198.51.100.1", NOW), MbxStatus::MbxOk);
        // Other addresses are unaffected, and the window resets after an hour.
        assert_eq!(register_at(&mut s, &node, &keys[3], "198.51.100.2", NOW), MbxStatus::MbxOk);
        assert_eq!(register_at(&mut s, &node, &keys[4], "198.51.100.1", NOW + 3600), MbxStatus::MbxOk);
    }

    /// docs/TOR_PLAN.md: callers through Tor have no address, so they share
    /// one allowance instead of having none.
    #[test]
    fn tor_callers_share_one_rate_limit() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let q = Quotas { registrations_per_ip_per_hour: 2, ..Quotas::default() };
        let mut s = Service::open_in_memory(node, q).unwrap();
        let mut register = |from: Option<Caller>| {
            let req = signed_mailbox_request(&MailboxKey::generate(), &node, Op::Register(MbxRegister::default()), NOW);
            s.mailbox(req, from, NOW).status()
        };
        assert_eq!(register(Some(Caller::Tor)), MbxStatus::MbxOk);
        assert_eq!(register(Some(Caller::Tor)), MbxStatus::MbxOk);
        assert_eq!(register(Some(Caller::Tor)), MbxStatus::MbxRateLimited);
        assert_eq!(register(ip("198.51.100.1")), MbxStatus::MbxOk, "direct callers are unaffected");
    }

    #[test]
    fn signed_requests_are_rate_limited_per_account() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let q = Quotas { requests_per_account_per_min: 5, ..Quotas::default() };
        let mut s = Service::open_in_memory(node, q).unwrap();
        let (mok, other) = (MailboxKey::generate(), MailboxKey::generate());
        register_with_inbox(&mut s, &node, &mok, [1; 32]); // CreateInbox counts as one
        register_with_inbox(&mut s, &node, &other, [2; 32]);
        let list = || Op::List(MbxList::default());
        for _ in 0..4 {
            assert_eq!(call(&mut s, &node, &mok, list()).status(), MbxStatus::MbxOk);
        }
        assert_eq!(call(&mut s, &node, &mok, list()).status(), MbxStatus::MbxRateLimited);
        assert_eq!(call(&mut s, &node, &other, list()).status(), MbxStatus::MbxOk, "per account, not global");
        // Deposits are anonymous and counted apart: a flooded account still gets mail.
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 10)), MbxStatus::MbxOk);
    }

    #[test]
    fn node_wide_storage_cap_holds_across_accounts() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let e = env(1, 80);
        let n = e.len() as u64;
        let q = Quotas { max_total_bytes: 2 * n + 10, ..Quotas::default() };
        let mut s = Service::open_in_memory(node, q).unwrap();
        let (a, b) = (MailboxKey::generate(), MailboxKey::generate());
        register_with_inbox(&mut s, &node, &a, [1; 32]);
        register_with_inbox(&mut s, &node, &b, [2; 32]);
        assert_eq!(deposit(&mut s, &[1; 32], e.clone()), MbxStatus::MbxOk);
        assert_eq!(deposit(&mut s, &[2; 32], e.clone()), MbxStatus::MbxOk);
        assert_eq!(deposit(&mut s, &[2; 32], e.clone()), MbxStatus::MbxQuota, "a second account can't get past the node cap");
        // Chunks count against the same budget.
        assert_eq!(put(&mut s, &[2; 32], &[7; 64], "10.0.0.9"), MbxStatus::MbxQuota);
        // Deleting frees space at once.
        let ids: Vec<u64> = call(&mut s, &node, &a, Op::List(MbxList::default())).items.iter().map(|i| i.id).collect();
        call(&mut s, &node, &a, Op::Delete(MbxDelete { ids }));
        assert_eq!(deposit(&mut s, &[2; 32], e.clone()), MbxStatus::MbxOk);
        // So does deleting an inbox (its mail cascades away).
        call(&mut s, &node, &b, Op::DeleteInbox(MbxDeleteInbox { inbox_id: vec![2; 32] }));
        assert_eq!(deposit(&mut s, &[1; 32], e.clone()), MbxStatus::MbxOk);
        assert_eq!(deposit(&mut s, &[1; 32], e), MbxStatus::MbxOk);
    }

    #[test]
    fn storage_count_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mailbox.db");
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let mok = MailboxKey::generate();
        let e = env(1, 80);
        let q = Quotas { max_total_bytes: e.len() as u64 + 10, ..Quotas::default() };
        {
            let mut s = Service::open(&path, node, q.clone(), true).unwrap();
            register_with_inbox(&mut s, &node, &mok, [1; 32]);
            assert_eq!(deposit(&mut s, &[1; 32], e.clone()), MbxStatus::MbxOk);
        }
        let mut s = Service::open(&path, node, q, true).unwrap();
        assert_eq!(deposit(&mut s, &[1; 32], e), MbxStatus::MbxQuota);
    }

    #[test]
    fn malformed_inbox_ids_are_refused_before_tracking() {
        let (mut s, _, _) = setup();
        let huge = vec![0xAB; 64 * 1024];
        assert_eq!(deposit(&mut s, &huge, env(1, 10)), MbxStatus::MbxBadRequest);
        assert_eq!(deposit(&mut s, &[1; 31], env(1, 10)), MbxStatus::MbxBadRequest);
        assert_eq!(put(&mut s, &huge, &[1; 10], "10.0.0.1"), MbxStatus::MbxBadRequest);
        let claim = KeysRequest { auth: None, op: Some(keys_request::Op::Claim(KeysClaim { inbox_id: huge.clone() })) };
        assert_eq!(s.keys(claim, None, NOW).status(), MbxStatus::MbxBadRequest);
        assert_eq!(read(&mut s, &huge, b"x", "10.0.0.1").status(), MbxStatus::MbxBadRequest);
        let short_chunk = MbxGetChunk { chunk_id: vec![1; 31], inbox_id: vec![1; 32], token: vec![] };
        let req = MailboxRequest { auth: None, op: Some(Op::GetChunk(short_chunk)) };
        assert_eq!(s.mailbox(req, ip("10.0.0.1"), NOW).status(), MbxStatus::MbxBadRequest);
        assert!(s.per_inbox.map.is_empty() && s.claims.map.is_empty(), "nothing was tracked");
        assert!(s.token_reads.map.is_empty() && s.token_reads_per_ip.map.is_empty());
    }

    #[test]
    fn a_flood_of_random_inbox_ids_cannot_grow_memory() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let q = Quotas { max_tracked: 50, ..Quotas::default() };
        let mut s = Service::open_in_memory(node, q).unwrap();
        let mok = MailboxKey::generate();
        register_with_inbox(&mut s, &node, &mok, [0; 32]);
        for i in 0..500u32 {
            let mut id = [0xFF; 32];
            id[..4].copy_from_slice(&i.to_le_bytes());
            let st = deposit(&mut s, &id, env(1, 10));
            assert!(matches!(st, MbxStatus::MbxNoSuchInbox | MbxStatus::MbxRateLimited), "{st:?}");
        }
        assert!(s.per_inbox.map.len() <= 50);
        // The next window frees the table, and real mail flows again.
        let req = MailboxRequest {
            auth: None,
            op: Some(Op::Deposit(MbxDeposit { inbox_id: vec![0; 32], envelope: env(2, 10) })),
        };
        assert_eq!(s.mailbox(req, ip("10.0.0.2"), NOW + 60).status(), MbxStatus::MbxOk);
    }

    #[test]
    fn key_claims_are_rate_limited_per_address() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let q = Quotas { claims_per_ip_per_hour: 3, ..Quotas::default() };
        let mut s = Service::open_in_memory(node, q).unwrap();
        let mok = MailboxKey::generate();
        register_with_inbox(&mut s, &node, &mok, [7; 32]);
        // Spread over many inbox IDs, so only the per-address limit can stop it.
        let claim = |i: u8| KeysRequest {
            auth: None,
            op: Some(keys_request::Op::Claim(KeysClaim { inbox_id: vec![i; 32] })),
        };
        for i in 0..3 {
            assert_ne!(s.keys(claim(i), ip("203.0.113.5"), NOW).status(), MbxStatus::MbxRateLimited);
        }
        assert_eq!(s.keys(claim(7), ip("203.0.113.5"), NOW).status(), MbxStatus::MbxRateLimited);
        assert_eq!(s.keys(claim(7), ip("203.0.113.6"), NOW).status(), MbxStatus::MbxOk);
    }

    #[test]
    fn stale_and_tampered_signatures_are_refused() {
        let (mut s, node, mok) = setup();
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        // Signed 6 minutes off: outside the ±5 minute window (§7.3).
        for t in [NOW - 360, NOW + 360] {
            let r = signed_mailbox_request(&mok, &node, Op::List(MbxList::default()), t);
            assert_eq!(s.mailbox(r, None, NOW).status(), MbxStatus::MbxUnauthorized);
        }
        // A signature over one op can't be reused for another.
        let mut swapped = signed_mailbox_request(&mok, &node, Op::List(MbxList::default()), NOW);
        swapped.op = Some(Op::Delete(MbxDelete { ids: vec![1] }));
        assert_eq!(s.mailbox(swapped, None, NOW).status(), MbxStatus::MbxUnauthorized);
    }

    // ---- P9 token chunk reads (§5.5.8, §11.1). ----

    fn read_req(inbox: &[u8], token_inbox: &[u8], data: &[u8]) -> MailboxRequest {
        let id = mesh_crypto::chunk_id(data);
        let op = MbxGetChunk {
            chunk_id: id.to_vec(),
            inbox_id: inbox.to_vec(),
            token: mesh_crypto::chunk_read_token(token_inbox, &id).to_vec(),
        };
        MailboxRequest { auth: None, op: Some(Op::GetChunk(op)) }
    }

    /// An unsigned `GetChunk` with the read token for `inbox`.
    fn read(s: &mut Service, inbox: &[u8], data: &[u8], from: &str) -> MailboxResponse {
        s.mailbox(read_req(inbox, inbox, data), ip(from), NOW)
    }

    #[test]
    fn register_advertises_token_chunk_reads() {
        let (mut s, node, mok) = setup();
        let r = call(&mut s, &node, &mok, Op::Register(MbxRegister::default()));
        assert_eq!(r.status(), MbxStatus::MbxOk);
        assert_eq!(r.features & node_features::TOKEN_CHUNK_READ, node_features::TOKEN_CHUNK_READ);
    }

    #[test]
    fn token_read_serves_only_chunks_put_under_that_inbox() {
        let (mut s, node, mok) = setup();
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        let r = call(&mut s, &node, &mok, Op::CreateInbox(MbxCreateInbox { inbox_id: vec![2; 32] }));
        assert_eq!(r.status(), MbxStatus::MbxOk);
        let data = vec![7u8; 1000];
        assert_eq!(put(&mut s, &[1; 32], &data, "10.0.0.1"), MbxStatus::MbxOk);

        // A group member holding the inbox ID reads it without any MOK.
        let r = read(&mut s, &[1; 32], &data, "10.0.0.2");
        assert_eq!((r.status(), r.chunk), (MbxStatus::MbxOk, data.clone()));

        // Every refusal is the same answer: a flipped token, the deposit token,
        // a token for another inbox, the owner's other inbox, an unknown
        // inbox, a chunk that isn't stored.
        let id = mesh_crypto::chunk_id(&data);
        let mut flipped = read_req(&[1; 32], &[1; 32], &data);
        if let Some(Op::GetChunk(g)) = flipped.op.as_mut() {
            g.token[0] ^= 1;
        }
        let mut deposit_token = read_req(&[1; 32], &[1; 32], &data);
        if let Some(Op::GetChunk(g)) = deposit_token.op.as_mut() {
            g.token = mesh_crypto::chunk_deposit_token(&[1; 32], &id).to_vec();
        }
        let from = ip("10.0.0.2");
        let refusals = [
            s.mailbox(flipped, from, NOW),
            s.mailbox(deposit_token, from, NOW),
            s.mailbox(read_req(&[1; 32], &[2; 32], &data), from, NOW),
            read(&mut s, &[2; 32], &data, "10.0.0.2"),
            read(&mut s, &[9; 32], &data, "10.0.0.2"),
            read(&mut s, &[1; 32], b"never stored", "10.0.0.2"),
        ];
        for (i, r) in refusals.iter().enumerate() {
            assert_eq!(r.status(), MbxStatus::MbxUnauthorized, "case {i}");
            assert_eq!(r.error, "no such chunk for this token", "case {i}");
            assert!(r.chunk.is_empty(), "case {i}");
        }

        // The signed owner path is unchanged, and an unsigned read without an
        // inbox ID is still refused.
        assert_eq!(get(&mut s, &node, &mok, &data).chunk, data);
        let bare = MbxGetChunk { chunk_id: id.to_vec(), ..Default::default() };
        let r = s.mailbox(MailboxRequest { auth: None, op: Some(Op::GetChunk(bare)) }, None, NOW);
        assert_eq!(r.status(), MbxStatus::MbxUnauthorized);

        // A deleted chunk is gone for token readers too.
        call(&mut s, &node, &mok, Op::DeleteChunks(MbxDeleteChunks { chunk_ids: vec![id.to_vec()] }));
        assert_eq!(read(&mut s, &[1; 32], &data, "10.0.0.2").status(), MbxStatus::MbxUnauthorized);
    }

    #[test]
    fn token_reads_are_rate_limited_per_inbox_and_per_address() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let q = Quotas { token_reads_per_inbox_per_min: 3, token_reads_per_ip_per_min: 5, ..Quotas::default() };
        let mut s = Service::open_in_memory(node, q).unwrap();
        let mok = MailboxKey::generate();
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        let data = vec![7u8; 100];
        assert_eq!(put(&mut s, &[1; 32], &data, "10.0.0.1"), MbxStatus::MbxOk);

        // Per inbox: 3 a minute, whichever address asks.
        for from in ["10.0.0.2", "10.0.0.3", "10.0.0.4"] {
            assert_eq!(read(&mut s, &[1; 32], &data, from).status(), MbxStatus::MbxOk);
        }
        assert_eq!(read(&mut s, &[1; 32], &data, "10.0.0.5").status(), MbxStatus::MbxRateLimited);

        // Per address: spread over unknown inbox IDs, so only the address limit stops it.
        for i in 10..15u8 {
            assert_eq!(read(&mut s, &[i; 32], &data, "10.0.0.9").status(), MbxStatus::MbxUnauthorized);
        }
        assert_eq!(read(&mut s, &[20; 32], &data, "10.0.0.9").status(), MbxStatus::MbxRateLimited);
        assert_eq!(read(&mut s, &[20; 32], &data, "10.0.0.8").status(), MbxStatus::MbxUnauthorized);

        // The next window resets both.
        let r = s.mailbox(read_req(&[1; 32], &[1; 32], &data), ip("10.0.0.9"), NOW + 60);
        assert_eq!((r.status(), r.chunk), (MbxStatus::MbxOk, data));
    }

    #[test]
    fn token_read_tables_stay_bounded() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let q = Quotas { max_tracked: 50, ..Quotas::default() };
        let mut s = Service::open_in_memory(node, q).unwrap();
        for i in 0..500u32 {
            let mut id = [0xEE; 32];
            id[..4].copy_from_slice(&i.to_le_bytes());
            let st = read(&mut s, &id, b"x", "10.0.0.1").status();
            assert!(matches!(st, MbxStatus::MbxUnauthorized | MbxStatus::MbxRateLimited), "{st:?}");
        }
        assert!(s.token_reads.map.len() <= 50);
    }
}
