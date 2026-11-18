//! The mailbox and key-bundle service (§7.2–7.4): pure request → response
//! logic over a SQLite file, independent of the network so it can be tested
//! directly. The node only ever stores ciphertext.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use libp2p::PeerId;
use mesh_net::mailbox::{verify_keys, verify_mailbox};
use mesh_proto::{
    Envelope, KeyUpdate, KeysRequest, KeysResponse, MailboxItem, MailboxRequest, MailboxResponse, MbxStatus, Message,
    PROTOCOL_VERSION, SignedOneTimeKey, keys_request, mailbox_request,
};
use rusqlite::{Connection, OptionalExtension, params};

/// Operator-tunable limits; defaults are §7.3's.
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
        }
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
CREATE TABLE IF NOT EXISTS one_time_keys (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    mok             BLOB    NOT NULL REFERENCES accounts(mok) ON DELETE CASCADE,
    key             BLOB    NOT NULL,
    signature       BLOB    NOT NULL,
    UNIQUE (mok, key)
);
CREATE TABLE IF NOT EXISTS fallback_keys (
    mok             BLOB    PRIMARY KEY REFERENCES accounts(mok) ON DELETE CASCADE,
    key_update      BLOB    NOT NULL
) WITHOUT ROWID;
"#;

/// Fixed-window counters keyed by anything hashable.
struct Windows<K> {
    map: HashMap<K, (u64, u32)>,
}

// Hand-written: `#[derive(Default)]` would demand `K: Default`, which
// `IpAddr` doesn't implement.
impl<K> Default for Windows<K> {
    fn default() -> Self {
        Self { map: HashMap::new() }
    }
}

impl<K: std::hash::Hash + Eq> Windows<K> {
    /// Count one event at `now`; false if `limit` per `window` secs is exceeded.
    fn hit(&mut self, key: K, now: u64, window: u64, limit: u32) -> bool {
        let start = now - now % window.max(1);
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
    per_ip: Windows<IpAddr>,
    claims: Windows<Vec<u8>>,
}

fn resp(status: MbxStatus, error: &str) -> MailboxResponse {
    MailboxResponse { status: status as i32, error: error.to_owned(), ..Default::default() }
}

fn ok() -> MailboxResponse {
    resp(MbxStatus::MbxOk, "")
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
        Ok(Self {
            conn,
            node,
            quotas,
            mailbox_enabled,
            per_inbox: Windows::default(),
            per_ip: Windows::default(),
            claims: Windows::default(),
        })
    }

    fn registered(&self, mok: &[u8; 32]) -> rusqlite::Result<bool> {
        Ok(self.conn.query_row("SELECT 1 FROM accounts WHERE mok = ?1", [mok], |_| Ok(())).optional()?.is_some())
    }

    fn inbox_owner(&self, inbox_id: &[u8]) -> rusqlite::Result<Option<Vec<u8>>> {
        self.conn.query_row("SELECT mok FROM inboxes WHERE inbox_id = ?1", [inbox_id], |r| r.get(0)).optional()
    }

    /// Answer one `/mesh/mailbox` request.
    pub fn mailbox(&mut self, req: MailboxRequest, ip: Option<IpAddr>, now: u64) -> MailboxResponse {
        if !self.mailbox_enabled {
            return resp(MbxStatus::MbxDisabled, "mailbox role is off on this node");
        }
        match self.mailbox_inner(req, ip, now) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "mailbox request failed");
                resp(MbxStatus::MbxInternal, "internal error")
            }
        }
    }

    fn mailbox_inner(&mut self, req: MailboxRequest, ip: Option<IpAddr>, now: u64) -> rusqlite::Result<MailboxResponse> {
        use mailbox_request::Op;
        let Some(op) = req.op.as_ref() else { return Ok(resp(MbxStatus::MbxBadRequest, "no op")) };
        if let Op::Deposit(d) = op {
            return self.deposit(&d.inbox_id, &d.envelope, ip, now);
        }
        let Some(mok) = verify_mailbox(&req, &self.node, now) else {
            return Ok(resp(MbxStatus::MbxUnauthorized, "bad signature or clock"));
        };
        if let Op::Register(r) = op {
            if r.push_endpoint.len() > 2048 {
                return Ok(resp(MbxStatus::MbxBadRequest, "push endpoint too long"));
            }
            self.conn.execute(
                "INSERT INTO accounts (mok, push_endpoint, created_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(mok) DO UPDATE SET push_endpoint = excluded.push_endpoint",
                params![mok, r.push_endpoint, now],
            )?;
            return Ok(ok());
        }
        if !self.registered(&mok)? {
            return Ok(resp(MbxStatus::MbxNotRegistered, "register first"));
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
                self.conn.execute("DELETE FROM inboxes WHERE inbox_id = ?1 AND mok = ?2", params![d.inbox_id, mok])?;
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
                for id in &d.ids {
                    tx.execute("DELETE FROM envelopes WHERE id = ?1 AND mok = ?2", params![*id as i64, mok])?;
                }
                tx.commit()?;
                ok()
            }
            Op::Register(_) | Op::Deposit(_) => unreachable!("handled above"),
        })
    }

    fn deposit(&mut self, inbox_id: &[u8], envelope: &[u8], ip: Option<IpAddr>, now: u64) -> rusqlite::Result<MailboxResponse> {
        if envelope.len() > self.quotas.max_envelope {
            return Ok(resp(MbxStatus::MbxQuota, "envelope too large"));
        }
        match Envelope::decode(envelope) {
            Ok(e) if e.version == PROTOCOL_VERSION && !e.sealed.is_empty() => {}
            Ok(_) => return Ok(resp(MbxStatus::MbxBadRequest, "unsupported envelope version")),
            Err(_) => return Ok(resp(MbxStatus::MbxBadRequest, "not an envelope")),
        }
        if let Some(ip) = ip {
            if !self.per_ip.hit(ip, now, 60, self.quotas.deposits_per_ip_per_min) {
                return Ok(resp(MbxStatus::MbxRateLimited, "too many deposits from this address"));
            }
        }
        // Rate-limit unknown IDs too, so probing for inboxes is slow.
        if !self.per_inbox.hit(inbox_id.to_vec(), now, 60, self.quotas.deposits_per_inbox_per_min) {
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
        self.conn.execute(
            "INSERT INTO envelopes (mok, inbox_id, data, size, deposited_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![mok, inbox_id, envelope, envelope.len() as i64, now],
        )?;
        Ok(ok())
    }

    /// Answer one `/mesh/keys` request.
    pub fn keys(&mut self, req: KeysRequest, now: u64) -> KeysResponse {
        if !self.mailbox_enabled {
            return keys_resp(MbxStatus::MbxDisabled, "mailbox role is off on this node");
        }
        match self.keys_inner(req, now) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "keys request failed");
                keys_resp(MbxStatus::MbxInternal, "internal error")
            }
        }
    }

    fn keys_inner(&mut self, req: KeysRequest, now: u64) -> rusqlite::Result<KeysResponse> {
        match &req.op {
            None => Ok(keys_resp(MbxStatus::MbxBadRequest, "no op")),
            Some(keys_request::Op::Claim(c)) => {
                if !self.claims.hit(c.inbox_id.clone(), now, 3600, self.quotas.claims_per_inbox_per_hour) {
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

    /// Drop envelopes past their TTL and stale rate-limit windows.
    pub fn expire(&mut self, now: u64) -> rusqlite::Result<usize> {
        let cutoff = now.saturating_sub(self.quotas.envelope_ttl.as_secs());
        self.per_inbox.prune(now, 60);
        self.per_ip.prune(now, 60);
        self.claims.prune(now, 3600);
        self.conn.execute("DELETE FROM envelopes WHERE deposited_at < ?1", [cutoff as i64])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::identity::Keypair;
    use mesh_crypto::{IdentityKey, MailboxKey, sign_key_update, sign_one_time_key, verify_one_time_key};
    use mesh_net::mailbox::{signed_keys_request, signed_mailbox_request};
    use mesh_proto::{
        KeysClaim, KeysUpload, MbxCreateInbox, MbxDelete, MbxDeleteInbox, MbxDeposit, MbxFetch, MbxList, MbxRegister,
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
        s.mailbox(req, Some("10.0.0.1".parse().unwrap()), NOW).status()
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
        let long = MbxRegister { push_endpoint: "x".repeat(4096) };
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

    #[test]
    fn ttl_expiry() {
        let (mut s, node, mok) = setup();
        register_with_inbox(&mut s, &node, &mok, [1; 32]);
        deposit(&mut s, &[1; 32], env(1, 10));
        assert_eq!(s.expire(NOW + 86_400).unwrap(), 0);
        assert_eq!(s.expire(NOW + 31 * 86_400).unwrap(), 1);
    }

    #[test]
    fn disabled_mailbox_refuses_everything() {
        let node = Keypair::generate_ed25519().public().to_peer_id();
        let mut s = Service::init(Connection::open_in_memory().unwrap(), node, Quotas::default(), false).unwrap();
        assert_eq!(deposit(&mut s, &[1; 32], env(1, 1)), MbxStatus::MbxDisabled);
        assert_eq!(s.keys(KeysRequest::default(), NOW).status(), MbxStatus::MbxDisabled);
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
        let r = s.keys(signed_keys_request(&mok, &node, upload(vec![[1; 32]]), NOW), NOW);
        assert_eq!(r.status(), MbxStatus::MbxNotRegistered);
        register_with_inbox(&mut s, &node, &mok, [7; 32]);
        let keys: Vec<[u8; 32]> = (1..=60u8).map(|i| [i; 32]).collect();
        let r = s.keys(signed_keys_request(&mok, &node, upload(keys), NOW), NOW);
        assert_eq!((r.status(), r.remaining), (MbxStatus::MbxOk, 50), "capped at 50");
        // A valid signature from a key with no account is "not registered"
        // (as for mailbox ops); a broken signature is "unauthorized".
        let stranger = signed_keys_request(&MailboxKey::generate(), &node, upload(vec![]), NOW);
        assert_eq!(s.keys(stranger, NOW).status(), MbxStatus::MbxNotRegistered);
        let mut forged = signed_keys_request(&mok, &node, upload(vec![]), NOW);
        forged.auth.as_mut().unwrap().signature[0] ^= 1;
        assert_eq!(s.keys(forged, NOW).status(), MbxStatus::MbxUnauthorized);

        let claim = |inbox: [u8; 32]| KeysRequest {
            auth: None,
            op: Some(keys_request::Op::Claim(KeysClaim { inbox_id: inbox.to_vec() })),
        };
        let a = s.keys(claim([7; 32]), NOW);
        let b = s.keys(claim([7; 32]), NOW);
        let ka = verify_one_time_key(&ik.public(), a.one_time_key.as_ref().unwrap()).unwrap();
        let kb = verify_one_time_key(&ik.public(), b.one_time_key.as_ref().unwrap()).unwrap();
        assert_ne!(ka, kb, "each key is handed out once");
        assert_eq!(a.fallback.unwrap().fallback_key, vec![9; 32]);
        assert_eq!(s.keys(claim([8; 32]), NOW).status(), MbxStatus::MbxNoSuchInbox);
        for _ in 0..8 {
            s.keys(claim([7; 32]), NOW);
        }
        assert_eq!(s.keys(claim([7; 32]), NOW).status(), MbxStatus::MbxRateLimited);
        assert_eq!(s.keys(KeysRequest::default(), NOW).status(), MbxStatus::MbxBadRequest);
        // A new hour: claims resume and drain what is left.
        let r = s.keys(claim([7; 32]), NOW + 3600);
        assert!(r.one_time_key.is_some());
    }
}
