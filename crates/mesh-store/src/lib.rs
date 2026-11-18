//! Mesh local store: one SQLCipher database per device (PROTOCOL.md §9).
//!
//! The database key is 32 random bytes that Kotlin unwraps from the Android
//! Keystore and passes in; it is used as a raw SQLCipher key, so there is no
//! passphrase KDF. All queries live on [`Db`], which works both on the plain
//! connection ([`Store::db`]) and inside a transaction ([`Store::write`]).

mod db;
mod migrate;
mod types;

use std::path::Path;

use rusqlite::{Connection, ErrorCode};
use zeroize::Zeroizing;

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

impl Store {
    /// Open (or create) the database at `path` with the raw 32-byte key.
    pub fn open(path: impl AsRef<Path>, key: &[u8; 32]) -> Result<Self> {
        Self::init(Connection::open(path)?, key, migrate::MIGRATIONS)
    }

    /// A private in-memory database, for tests and the fake-transport harness.
    pub fn open_in_memory(key: &[u8; 32]) -> Result<Self> {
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
        copy_into(&self.conn, dest, key, self.schema_version()?)?;
        if !media {
            let copy = Self::open(dest, key)?;
            copy.conn.execute_batch(
                "UPDATE chunks SET data = NULL, uploaded = 0;
                 UPDATE media SET upload = 0, attempts = 0, next_attempt_ms = 0, last_error = NULL,
                     download = CASE WHEN (SELECT outgoing FROM messages WHERE id = media.message_id) THEN 3 ELSE 0 END;
                 VACUUM;",
            )?;
        }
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

/// `sqlcipher_export` everything in `conn` into a new database at `dest`.
fn copy_into(conn: &Connection, dest: &Path, key: &[u8; 32], version: u32) -> Result<()> {
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let attach = Zeroizing::new(format!("ATTACH DATABASE ?1 AS export KEY \"x'{hex}'\""));
    drop(Zeroizing::new(hex));
    let path = dest.to_str().ok_or(StoreError::Corrupt("path is not UTF-8"))?;
    conn.execute(&attach, [path])?;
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
