//! Mesh local store: one SQLCipher database per device (PROTOCOL.md §9).
//!
//! The database key is 32 random bytes that Kotlin unwraps from the Android
//! Keystore and passes in; it is used as a raw SQLCipher key, so there is no
//! passphrase KDF. All queries live on [`Db`], which works both on the plain
//! connection ([`Store::db`]) and inside a transaction ([`Store::write`]).

mod changes;
mod db;
mod groups;
mod invites;
mod migrate;
mod types;

use std::path::Path;

use rusqlite::{Connection, ErrorCode};
use zeroize::Zeroizing;

pub use changes::US;
pub use db::Db;
pub use migrate::SCHEMA_VERSION;
pub use types::*;

/// Errors from the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("wrong database key, or not a Mesh database")]
    WrongKey,
    #[error("SQLCipher is not linked; refusing to write an unencrypted database")]
    NoCipher,
    #[error("database schema v{found} is newer than this build supports (v{supported})")]
    TooNew { found: u32, supported: u32 },
    #[error("an identity already exists")]
    IdentityExists,
    #[error("corrupt row: {0}")]
    Corrupt(&'static str),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

pub type Result<T, E = StoreError> = std::result::Result<T, E>;

/// An open, keyed and migrated database.
pub struct Store {
    conn: Connection,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

/// Let the process's first SQLite initialisation finish before any other
/// connection opens. SQLCipher adds its SQL functions (`sqlcipher_export`)
/// while SQLite initialises, and a connection opened on another thread
/// during that first initialisation can come up without them: backups then
/// fail with "no such function: sqlcipher_export" (seen in CI, about 1 run
/// in 80 locally). `Once` makes every opener wait for the first one.
fn sqlite_ready() {
    static READY: std::sync::Once = std::sync::Once::new();
    // A failure here shows up again, with its error, on the real open.
    READY.call_once(|| drop(Connection::open_in_memory()));
}

impl Store {
    /// Open (or create) the database at `path` with the raw 32-byte key.
    pub fn open(path: impl AsRef<Path>, key: &[u8; 32]) -> Result<Self> {
        sqlite_ready();
        Self::init(Connection::open(path)?, key, migrate::MIGRATIONS)
    }

    /// A private in-memory database, for tests and the fake-transport harness.
    pub fn open_in_memory(key: &[u8; 32]) -> Result<Self> {
        sqlite_ready();
        Self::init(Connection::open_in_memory()?, key, migrate::MIGRATIONS)
    }

    fn init(mut conn: Connection, key: &[u8; 32], steps: &[&str]) -> Result<Self> {
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let pragma = Zeroizing::new(format!("PRAGMA key = \"x'{hex}'\";"));
        drop(Zeroizing::new(hex));
        conn.execute_batch(&pragma)?;

        let cipher: Option<String> =
            conn.query_row("PRAGMA cipher_version", [], |r| r.get(0)).ok();
        if cipher.is_none_or(|v| v.is_empty()) {
            return Err(StoreError::NoCipher);
        }
        // The first read is where SQLCipher notices a wrong key.
        match conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)) {
            Ok(_) => {}
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::NotADatabase => {
                return Err(StoreError::WrongKey);
            }
            Err(e) => return Err(e.into()),
        }
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA secure_delete = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;",
        )?;
        migrate::migrate(&mut conn, steps)?;
        Ok(Self { conn })
    }

    /// Read access (and single-statement writes) outside a transaction.
    pub fn db(&self) -> Db<'_> {
        Db::new(&self.conn)
    }

    /// Run `f` in one transaction; commit if it returns `Ok`, roll back otherwise.
    pub fn write<T, E: From<StoreError>>(&mut self, f: impl FnOnce(&Db<'_>) -> Result<T, E>) -> Result<T, E> {
        let tx = self.conn.transaction().map_err(StoreError::from)?;
        let out = f(&Db::new(&tx))?;
        tx.commit().map_err(StoreError::from)?;
        Ok(out)
    }

    /// Current schema version on disk.
    pub fn schema_version(&self) -> Result<u32> {
        migrate::user_version(&self.conn)
    }

    /// Copy the whole database into a new SQLCipher file at `dest`, keyed
    /// with `key` (P7 backups). `dest` must not exist. Without `media`, the
    /// copy drops chunk data: incoming media can be downloaded again while
    /// the sender or mailbox still has it, outgoing media is marked failed.
    pub fn export_to(&self, dest: &Path, key: &[u8; 32], media: bool) -> Result<()> {
        if dest.exists() {
            return Err(StoreError::Corrupt("export target already exists"));
        }
        if media {
            return copy_into(&self.conn, dest, key, self.schema_version()?);
        }
        let copied = self.copy_without_media(dest, key);
        if copied.is_err() {
            let _ = std::fs::remove_file(dest);
        }
        copied
    }

    /// Everything but the chunks' data. That is most of a database, so it
    /// isn't read at all: nobody else gets at the store meanwhile, and the
    /// app makes such a copy every day.
    fn copy_without_media(&self, dest: &Path, key: &[u8; 32]) -> Result<()> {
        // Tables from the same migrations, so their columns match ours.
        drop(Self::open(dest, key)?);
        attach(&self.conn, dest, key)?;
        // Off, since tables don't come in the order they refer to each other.
        let copied = self.conn.execute_batch("PRAGMA foreign_keys = OFF").and_then(|()| copy_tables(&self.conn));
        self.conn.execute_batch("PRAGMA foreign_keys = ON; DETACH DATABASE export")?;
        copied?;
        Self::open(dest, key)?.conn.execute_batch(
            "UPDATE media SET upload = 0, attempts = 0, next_attempt_ms = 0, last_error = NULL,
                 download = CASE WHEN (SELECT outgoing FROM messages WHERE id = media.message_id) THEN 3 ELSE 0 END",
        )?;
        Ok(())
    }

    /// Restore: copy the database at `src` (keyed `src_key`) into a new file
    /// at `dest` keyed `dest_key`, migrating it first if it is older.
    pub fn import_from(src: &Path, src_key: &[u8; 32], dest: &Path, dest_key: &[u8; 32]) -> Result<Self> {
        if dest.exists() {
            return Err(StoreError::Corrupt("restore target already exists"));
        }
        let from = Self::open(src, src_key)?;
        if from.db().identity()?.is_none() {
            return Err(StoreError::Corrupt("backup has no identity"));
        }
        copy_into(&from.conn, dest, dest_key, from.schema_version()?)?;
        drop(from);
        Self::open(dest, dest_key)
    }
}

/// Open the database at `dest`, new or not, as `export` in `conn`.
fn attach(conn: &Connection, dest: &Path, key: &[u8; 32]) -> Result<()> {
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let attach = Zeroizing::new(format!("ATTACH DATABASE ?1 AS export KEY \"x'{hex}'\""));
    drop(Zeroizing::new(hex));
    let path = dest.to_str().ok_or(StoreError::Corrupt("path is not UTF-8"))?;
    conn.execute(&attach, [path])?;
    Ok(())
}

/// Copy every table's rows from `main` into `export`, but not the chunks' data.
fn copy_tables(conn: &Connection) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    let mut stmt = tx.prepare("SELECT name FROM main.sqlite_master WHERE type = 'table'")?;
    let tables = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
    drop(stmt);
    for t in tables {
        // SQLite fills in `sqlite_sequence` on its own, but not with our numbers.
        tx.execute_batch(&format!("DELETE FROM export.{t}"))?;
        let columns = if t == "chunks" { "message_id, idx, chunk_id" } else { "*" };
        let into = if t == "chunks" { "chunks (message_id, idx, chunk_id)".to_string() } else { t.clone() };
        tx.execute_batch(&format!("INSERT INTO export.{into} SELECT {columns} FROM main.{t}"))?;
    }
    tx.commit()
}

/// `sqlcipher_export` everything in `conn` into a new database at `dest`.
fn copy_into(conn: &Connection, dest: &Path, key: &[u8; 32], version: u32) -> Result<()> {
    attach(conn, dest, key)?;
    let r = conn
        .query_row("SELECT sqlcipher_export('export')", [], |_| Ok(()))
        .and_then(|()| conn.execute_batch(&format!("PRAGMA export.user_version = {version};")));
    conn.execute_batch("DETACH DATABASE export")?;
    if r.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    Ok(r?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [0x11; 32];

    #[test]
    fn creates_schema_and_reopens_with_the_right_key_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh.db");
        {
            let store = Store::open(&path, &KEY).unwrap();
            assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
            store.db().add_node("/ip4/203.0.113.7/udp/4001/quic-v1", 1).unwrap();
        }
        let store = Store::open(&path, &KEY).unwrap();
        assert_eq!(store.db().nodes().unwrap().len(), 1);
        drop(store);

        assert!(matches!(Store::open(&path, &[0x22; 32]), Err(StoreError::WrongKey)));
    }

    #[test]
    fn file_on_disk_is_encrypted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh.db");
        let marker = "plaintext-marker-6f1c";
        {
            let store = Store::open(&path, &KEY).unwrap();
            store.db().add_node(marker, 1).unwrap();
            store.db().checkpoint().unwrap();
        }
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            assert!(!bytes.windows(marker.len()).any(|w| w == marker.as_bytes()));
            assert!(!bytes.starts_with(b"SQLite format 3"));
        }
    }

    /// A backup without media has every table, the numbers of the outbox go
    /// on where they were, and only the files' data is missing.
    #[test]
    fn a_copy_without_media_has_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let (path, copy) = (dir.path().join("mesh.db"), dir.path().join("copy.db"));
        let store = Store::open(&path, &KEY).unwrap();
        let db = store.db();
        let contact = db
            .insert_contact(&NewContact {
                identity_key: [1; 32],
                display_name: "Bob".into(),
                card: vec![1],
                card_issued_at: 1,
                state: ContactState::Accepted,
                added_at: 2,
            })
            .unwrap();
        for id in [[1; 16], [2; 16]] {
            db.insert_message(&MessageRow {
                id,
                contact_id: Some(contact),
                outgoing: id == [1; 16],
                kind: MessageKind::Media,
                body: b"manifest".to_vec(),
                reply_to: None,
                sent_at_ms: 10,
                received_at_ms: None,
                status: DeliveryStatus::Sent,
                group: None,
                edited_at_ms: None,
                expires_at_ms: None,
                mentions: Vec::new(),
            })
            .unwrap();
            db.put_chunks(&id, &[([id[0]; 32], vec![7; 100_000])]).unwrap();
            db.insert_media(&id, TransferState::Done).unwrap();
        }
        db.set_setting("kept", Some("yes")).unwrap();
        for _ in 0..3 {
            let seq = db.push_outbox(contact, Some(&[1; 16]), b"envelope", 10).unwrap();
            db.outbox_remove(seq).unwrap();
        }
        let tables = "SELECT count(*) FROM sqlite_master";
        let count = |s: &Store| s.conn.query_row(tables, [], |r| r.get::<_, i64>(0)).unwrap();

        store.export_to(&copy, &[0x22; 32], false).unwrap();
        assert!(std::fs::metadata(&copy).unwrap().len() < 1_000_000);
        let copied = Store::open(&copy, &[0x22; 32]).unwrap();
        assert_eq!((count(&copied), copied.schema_version().unwrap()), (count(&store), SCHEMA_VERSION));
        let c = copied.db();
        assert_eq!(c.messages(contact).unwrap(), db.messages(contact).unwrap());
        assert_eq!(c.setting("kept").unwrap().as_deref(), Some("yes"));
        let p = c.chunk_progress(&[2; 16]).unwrap();
        assert_eq!((p.total, p.have), (1, 0));
        assert_eq!(c.media(&[1; 16]).unwrap().unwrap().download, TransferState::Failed);
        assert_eq!(c.media(&[2; 16]).unwrap().unwrap().download, TransferState::Idle);
        let next = |db: &Db<'_>| db.push_outbox(contact, None, b"envelope", 10).unwrap();
        assert_eq!(next(&c), next(&db));

        // The store goes on as before: deleting a message takes its file along.
        db.delete_message(&[1; 16]).unwrap();
        assert!(db.media(&[1; 16]).unwrap().is_none());
        assert!(store.export_to(&copy, &KEY, false).is_err(), "never overwrites");
        assert!(copy.exists());
    }

    #[test]
    fn migrations_are_incremental_and_refuse_downgrade() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh.db");
        let v1 = &["CREATE TABLE a (x INTEGER);"];
        let v2 = &["CREATE TABLE a (x INTEGER);", "ALTER TABLE a ADD COLUMN y TEXT;"];

        let s = Store::init(Connection::open(&path).unwrap(), &KEY, v1).unwrap();
        s.db().conn().execute("INSERT INTO a (x) VALUES (7)", []).unwrap();
        drop(s);
        // Only step 2 runs; existing data survives.
        let s = Store::init(Connection::open(&path).unwrap(), &KEY, v2).unwrap();
        assert_eq!(s.schema_version().unwrap(), 2);
        let (x, y): (i64, Option<String>) =
            s.db().conn().query_row("SELECT x, y FROM a", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((x, y), (7, None));
        drop(s);
        // Re-running is a no-op.
        Store::init(Connection::open(&path).unwrap(), &KEY, v2).unwrap();
        // An older build must not open a newer schema.
        assert!(matches!(
            Store::init(Connection::open(&path).unwrap(), &KEY, v1),
            Err(StoreError::TooNew { found: 2, supported: 1 })
        ));
    }

    /// v6 rebuilds `messages` with foreign keys off (§5.5.9): the chunks and
    /// media rows that cascade from it must survive, and still cascade after.
    #[test]
    fn v6_keeps_messages_chunks_and_media() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh.db");
        let s = Store::init(Connection::open(&path).unwrap(), &KEY, &migrate::MIGRATIONS[..5]).unwrap();
        assert_eq!(s.schema_version().unwrap(), 5);
        s.db()
            .conn()
            .execute_batch(
                "INSERT INTO contacts (id, identity_key, display_name, card, card_issued_at, state, added_at)
                     VALUES (1, x'01', 'Bob', x'00', 1, 1, 1);
                 INSERT INTO messages (id, contact_id, outgoing, kind, body, reply_to, sent_at_ms, received_at_ms, status)
                     VALUES (x'0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a', 1, 0, 1, x'6869', NULL, 5, 6, 3),
                            (x'0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b', 1, 1, 2, x'00', x'0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a', 7, NULL, 1);
                 INSERT INTO chunks (message_id, idx, chunk_id, data, uploaded) VALUES
                     (x'0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b', 0, x'c0', x'd0', 1), (x'0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b', 1, x'c1', NULL, 0);
                 INSERT INTO media (message_id, download, upload, attempts) VALUES (x'0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b', 2, 1, 3);",
            )
            .unwrap();
        drop(s);

        let s = Store::init(Connection::open(&path).unwrap(), &KEY, migrate::MIGRATIONS).unwrap();
        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
        let db = s.db();
        let msgs = db.messages(1).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!((msgs[0].contact_id, msgs[0].group, msgs[0].body.as_slice()), (Some(1), None, b"hi".as_slice()));
        assert_eq!((msgs[1].reply_to, msgs[1].kind), (Some([0x0a; 16]), MessageKind::Media));
        let count = |sql: &str| -> i64 { db.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count("SELECT count(*) FROM chunks"), 2);
        assert_eq!(count("SELECT count(*) FROM media WHERE upload = 1 AND attempts = 3"), 1);
        assert_eq!(count("SELECT count(*) FROM pragma_foreign_key_check"), 0);
        assert_eq!(count("PRAGMA foreign_keys"), 1);
        // The cascade still works on the rebuilt table.
        db.conn().execute("DELETE FROM messages WHERE id = x'0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b'", []).unwrap();
        assert_eq!(count("SELECT count(*) FROM chunks"), 0);
        assert_eq!(count("SELECT count(*) FROM media"), 0);
    }

    /// v14: whoever waits for us to accept them has us. Of the others we
    /// don't know.
    #[test]
    fn v14_knows_who_asked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh.db");
        let s = Store::init(Connection::open(&path).unwrap(), &KEY, &migrate::MIGRATIONS[..13]).unwrap();
        let insert = "INSERT INTO contacts (id, identity_key, display_name, card, card_issued_at, state, added_at)
                          VALUES (?1, randomblob(32), 'Bob', x'00', 1, ?2, 1)";
        for state in [ContactState::Request, ContactState::Accepted, ContactState::Blocked] {
            s.db().conn().execute(insert, [state.code() + 1, state.code()]).unwrap();
        }
        drop(s);
        let s = Store::init(Connection::open(&path).unwrap(), &KEY, migrate::MIGRATIONS).unwrap();
        let known: Vec<_> = s.db().contacts().unwrap().into_iter().map(|c| (c.state, c.has_us, c.invite)).collect();
        assert_eq!(known.iter().filter(|c| c.1).collect::<Vec<_>>(), [&(ContactState::Request, true, None)]);
        assert_eq!(known.len(), 3);
    }

    /// v15: what was there before means nobody, and muted stays muted.
    #[test]
    fn v15_adds_mentions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh.db");
        let s = Store::init(Connection::open(&path).unwrap(), &KEY, &migrate::MIGRATIONS[..14]).unwrap();
        s.db()
            .conn()
            .execute_batch(
                "INSERT INTO groups (id, group_id, name, epoch, state_hash, state, muted, created_at)
                     VALUES (1, zeroblob(16), 'Hike', 0, zeroblob(32), 2, 1, 1);
                 INSERT INTO messages (id, contact_id, outgoing, kind, body, sent_at_ms, status, group_ref)
                     VALUES (zeroblob(16), NULL, 1, 1, x'6869', 5, 1, 1);",
            )
            .unwrap();
        drop(s);
        let s = Store::init(Connection::open(&path).unwrap(), &KEY, migrate::MIGRATIONS).unwrap();
        let db = s.db();
        let m = db.message(&[0; 16]).unwrap().unwrap();
        assert_eq!((m.body.as_slice(), m.mentions.as_slice()), (b"hi".as_slice(), b"".as_slice()));
        let muted = |db: &Db<'_>| db.group(1).unwrap().map(|g| (g.muted, g.tell_mentions));
        assert_eq!(muted(&db), Some((true, false)));
        db.set_group_tell_mentions(1, true).unwrap();
        assert_eq!(muted(&db), Some((true, true)));
    }

    /// v16: everybody keeps the name in their card until the user says otherwise.
    #[test]
    fn v16_adds_nicknames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh.db");
        let s = Store::init(Connection::open(&path).unwrap(), &KEY, &migrate::MIGRATIONS[..15]).unwrap();
        s.db()
            .conn()
            .execute_batch(
                "INSERT INTO contacts (id, identity_key, display_name, card, card_issued_at, state, added_at)
                     VALUES (1, zeroblob(32), 'Bob', x'00', 1, 1, 1);",
            )
            .unwrap();
        drop(s);
        let s = Store::init(Connection::open(&path).unwrap(), &KEY, migrate::MIGRATIONS).unwrap();
        let db = s.db();
        let name = |db: &Db<'_>| db.contact(1).unwrap().map(|c| (c.name().to_owned(), c.nickname));
        assert_eq!(name(&db), Some(("Bob".into(), None)));
        db.set_contact_nickname(1, Some("Bobby")).unwrap();
        assert_eq!(name(&db), Some(("Bobby".into(), Some("Bobby".into()))));
        // Their own new name doesn't replace ours for them.
        db.update_contact_card(1, b"card", 2, "Robert").unwrap();
        assert_eq!(name(&db), Some(("Bobby".into(), Some("Bobby".into()))));
        db.set_contact_nickname(1, None).unwrap();
        assert_eq!(name(&db), Some(("Robert".into(), None)));
    }

    #[test]
    fn failed_migration_rolls_back_to_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh.db");
        let good = &["CREATE TABLE a (x INTEGER);"];
        let bad = &["CREATE TABLE a (x INTEGER);", "CREATE TABLE b (y INTEGER); SELECT * FROM nope;"];
        drop(Store::init(Connection::open(&path).unwrap(), &KEY, good).unwrap());
        assert!(Store::init(Connection::open(&path).unwrap(), &KEY, bad).is_err());
        let s = Store::init(Connection::open(&path).unwrap(), &KEY, good).unwrap();
        assert_eq!(s.schema_version().unwrap(), 1);
        let has_b: i64 = s
            .db()
            .conn()
            .query_row("SELECT count(*) FROM sqlite_master WHERE name = 'b'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(has_b, 0);
    }

    #[test]
    fn write_rolls_back_on_error() {
        let mut store = Store::open_in_memory(&KEY).unwrap();
        let r: Result<()> = store.write(|db| {
            db.add_node("/dns4/a", 1)?;
            Err(StoreError::Corrupt("boom"))
        });
        assert!(r.is_err());
        assert!(store.db().nodes().unwrap().is_empty());
        assert!(format!("{store:?}").starts_with("Store"));
    }
}
