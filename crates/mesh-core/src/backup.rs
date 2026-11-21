//! Encrypted backup and restore (BUILD_PLAN P7, screen 14).
//!
//! A backup is a snapshot of the whole database: identity, contacts, Olm
//! sessions, messages and, optionally, media. The file format is in
//! `mesh_crypto::backup`: a passphrase-wrapped header (Argon2id), then a
//! SQLCipher copy of the database under a random key.
//!
//! **Restoring rolls the Olm sessions back** to when the backup was made.
//! Messages that arrive afterwards still decrypt (the receiving ratchet moves
//! forward), but sending on a restored session could reuse a chain position
//! the old phone already used. So restore marks every session receive-only,
//! and the first message to each contact opens a fresh session (with our
//! card as its first payload). Backups are still meant for moving to a new
//! phone or reinstalling, restored once.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use mesh_crypto::{BACKUP_HEADER_LEN, BackupSecrets, KdfParams};
use mesh_store::Store;

use crate::core::MeshCore;
use crate::error::{CoreError, Result};

/// A sibling of `path` for a temporary file, removed on drop.
struct TempFile(PathBuf);

impl TempFile {
    fn next_to(path: &Path, tag: &str) -> Self {
        let name = format!(
            ".{}.{tag}-{:016x}",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("mesh"),
            u64::from_le_bytes(crate::core::random::<8>())
        );
        Self(path.with_file_name(name))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        for ext in ["-wal", "-shm", "-journal"] {
            let mut p = self.0.clone().into_os_string();
            p.push(ext);
            let _ = std::fs::remove_file(p);
        }
    }
}

fn hash_file(path: &Path) -> Result<[u8; 32]> {
    let mut h = blake3::Hasher::new();
    let mut r = BufReader::new(File::open(path)?);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(*h.finalize().as_bytes())
}

impl MeshCore {
    /// Write an encrypted backup to `dest` (P7). `media` also copies media
    /// chunks, which can make the file large. Takes about a second for the
    /// passphrase KDF plus the copy; call it off the UI thread.
    pub fn export_backup(&self, dest: &Path, passphrase: &str, media: bool) -> Result<()> {
        self.export_backup_with(dest, passphrase, media, KdfParams::default())
    }

    pub(crate) fn export_backup_with(&self, dest: &Path, passphrase: &str, media: bool, kdf: KdfParams) -> Result<()> {
        if passphrase.chars().count() < mesh_crypto::MIN_BACKUP_PASSPHRASE {
            return Err(CoreError::Config(format!(
                "the backup passphrase needs at least {} characters",
                mesh_crypto::MIN_BACKUP_PASSPHRASE
            )));
        }
        if self.identity_key().is_none() {
            return Err(CoreError::NoIdentity);
        }
        let db_key = mesh_crypto::new_backup_key();
        let tmp = TempFile::next_to(dest, "export");
        self.inner.lock().store.export_to(&tmp.0, &db_key, media)?;
        let header = mesh_crypto::seal_backup_header(passphrase, &BackupSecrets { db_key, db_hash: hash_file(&tmp.0)? }, kdf)?;

        // Write next to `dest` and rename, so a failure never leaves half a file.
        let out = TempFile::next_to(dest, "partial");
        {
            let mut w = BufWriter::new(File::create(&out.0)?);
            w.write_all(&header)?;
            std::io::copy(&mut BufReader::new(File::open(&tmp.0)?), &mut w)?;
            w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        std::fs::rename(&out.0, dest)?;
        Ok(())
    }
}

/// Restore a backup into a new database at `db_path`, keyed with `db_key`
/// (the device's Keystore-wrapped key). `db_path` must not exist yet: restore
/// happens instead of creating an identity. Open the core afterwards as usual.
pub fn restore_backup(backup: &Path, passphrase: &str, db_path: &Path, db_key: &[u8; 32]) -> Result<()> {
    let mut r = BufReader::new(File::open(backup)?);
    let mut header = vec![0u8; BACKUP_HEADER_LEN];
    if r.read_exact(&mut header).is_err() || !mesh_crypto::is_backup(&header) {
        return Err(CoreError::Config("this file is not a Mesh backup".into()));
    }
    let secrets = mesh_crypto::open_backup_header(passphrase, &header).map_err(|e| match e {
        mesh_crypto::CryptoError::Decrypt => CoreError::Config("wrong passphrase, or the backup is damaged".into()),
        e => e.into(),
    })?;

    // Copy the database out while hashing it; only a matching hash is opened.
    let tmp = TempFile::next_to(db_path, "restore");
    let mut h = blake3::Hasher::new();
    {
        let mut w = BufWriter::new(File::create(&tmp.0)?);
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            w.write_all(&buf[..n])?;
        }
        w.flush()?;
    }
    if h.finalize().as_bytes() != &secrets.db_hash {
        return Err(CoreError::Config("the backup is damaged".into()));
    }
    let store = Store::import_from(&tmp.0, &secrets.db_key, db_path, db_key)?;
    // The push endpoint belonged to the old phone's distributor; this phone
    // registers its own. And the nodes may have expired our accounts since:
    // register again either way.
    store.db().set_setting(crate::core::PUSH_ENDPOINT, None)?;
    store.db().reregister_all()?;
    // Never encrypt on a rolled-back chain: the next message to each contact
    // opens a fresh session instead (key reuse otherwise, see module docs).
    store.db().retire_sessions_for_sending()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::core::Config;
    use crate::transport::Offline;

    const FAST: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };

    fn core(path: &Path, key: &[u8; 32]) -> MeshCore {
        MeshCore::open(Store::open(path, key).unwrap(), Arc::new(Offline), Config::default()).unwrap()
    }

    #[tokio::test]
    async fn backup_restores_identity_contacts_and_messages_under_a_new_key() {
        let dir = tempfile::tempdir().unwrap();
        let (alice, bob) = (core(&dir.path().join("a.db"), &[1; 32]), core(&dir.path().join("b.db"), &[2; 32]));
        for c in [&alice, &bob] {
            c.add_node("/ip4/203.0.113.7/udp/4001/quic-v1/p2p/12D3KooWLRPJAA5o6Z6nYVWDNKN1wFC6ZhnL6p2bXW2t7ZKGRjvm").unwrap();
        }
        alice.create_identity("Alice").unwrap();
        bob.create_identity("Bob").unwrap();
        alice.set_push_endpoint(Some("https://ntfy.example/old-phone")).unwrap();
        let bob_id = alice.add_contact(&bob.my_contact_card_qr().unwrap()).unwrap();
        alice.send_text(bob_id, "kept in the backup", None).unwrap();

        let file = dir.path().join("mesh.backup");
        assert!(alice.export_backup_with(&file, "short", false, FAST).is_err());
        alice.export_backup_with(&file, "a long passphrase", false, FAST).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        assert!(mesh_crypto::is_backup(&bytes));
        assert!(!bytes.windows(18).any(|w| w == b"kept in the backup"), "the file is encrypted");
        assert!(!bytes.windows(5).any(|w| w == b"Alice"));
        // No temporary files are left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with('.')).count(), 0);

        let restored_path = dir.path().join("restored.db");
        let wrong = restore_backup(&file, "not the passphrase", &restored_path, &[9; 32]);
        assert!(matches!(wrong, Err(CoreError::Config(m)) if m.contains("wrong passphrase")));
        assert!(!restored_path.exists());
        restore_backup(&file, "a long passphrase", &restored_path, &[9; 32]).unwrap();
        assert!(restore_backup(&file, "a long passphrase", &restored_path, &[9; 32]).is_err(), "never overwrites");

        let restored = core(&restored_path, &[9; 32]);
        assert_eq!(restored.identity_key(), alice.identity_key());
        assert_eq!(restored.display_name().as_deref(), Some("Alice"));
        let contacts = restored.contacts().unwrap();
        assert_eq!(contacts.len(), 1);
        let msgs = restored.messages(contacts[0].id).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(restored.mailbox_accounts().unwrap().iter().all(|a| !a.registered), "registers again");
        assert_eq!(restored.push_endpoint().unwrap(), None, "the old phone's push endpoint is dropped");
        // The restored phone can keep talking, on a fresh session: the one
        // restored from the backup may decrypt but never encrypt again (R4).
        restored.send_text(contacts[0].id, "after restore", None).unwrap();
        {
            let st = restored.inner.lock();
            let db = st.store.db();
            let sessions = db.sessions(contacts[0].id).unwrap();
            assert_eq!(sessions.len(), 2, "a new outbound session was opened");
            let sending = db.sending_session(contacts[0].id).unwrap().unwrap();
            assert!(!alice.inner.lock().store.db().sessions(bob_id).unwrap().iter().any(|s| s.session_id == sending.session_id));
        }
        // Bob reads both what the old phone queued and what the new one sent.
        for phone in [&alice, &restored] {
            loop {
                let heads = phone.inner.lock().store.db().outbox_heads().unwrap();
                let Some(h) = heads.into_iter().next() else { break };
                bob.receive(&h.envelope).unwrap();
                phone.inner.lock().store.db().outbox_remove(h.seq).unwrap();
            }
        }
        let alice_at_bob = bob.contacts().unwrap()[0].id;
        let texts: Vec<String> = bob
            .messages(alice_at_bob)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.body {
                crate::MessageBody::Text(t) => Some(t),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"kept in the backup".to_string()), "{texts:?}");
        assert!(texts.contains(&"after restore".to_string()), "{texts:?}");
    }

    #[tokio::test]
    async fn damaged_backups_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let alice = core(&dir.path().join("a.db"), &[1; 32]);
        alice.add_node("/ip4/203.0.113.7/udp/4001/quic-v1/p2p/12D3KooWLRPJAA5o6Z6nYVWDNKN1wFC6ZhnL6p2bXW2t7ZKGRjvm").unwrap();
        alice.create_identity("Alice").unwrap();
        let file = dir.path().join("mesh.backup");
        alice.export_backup_with(&file, "a long passphrase", true, FAST).unwrap();
        let good = std::fs::read(&file).unwrap();

        let mut flipped = good.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 1; // in the database part, past the header
        std::fs::write(&file, &flipped).unwrap();
        let r = restore_backup(&file, "a long passphrase", &dir.path().join("r1.db"), &[9; 32]);
        assert!(matches!(r, Err(CoreError::Config(m)) if m.contains("damaged")));

        std::fs::write(&file, &good[..good.len() - 4096]).unwrap();
        assert!(restore_backup(&file, "a long passphrase", &dir.path().join("r2.db"), &[9; 32]).is_err());

        std::fs::write(&file, b"SQLite format 3\0not a backup").unwrap();
        let r = restore_backup(&file, "a long passphrase", &dir.path().join("r3.db"), &[9; 32]);
        assert!(matches!(r, Err(CoreError::Config(m)) if m.contains("not a Mesh backup")));
        for p in ["r1.db", "r2.db", "r3.db"] {
            assert!(!dir.path().join(p).exists());
        }
    }

    #[tokio::test]
    async fn no_identity_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let c = core(&dir.path().join("a.db"), &[1; 32]);
        assert!(matches!(c.export_backup_with(&dir.path().join("x"), "a long passphrase", false, FAST), Err(CoreError::NoIdentity)));
    }
}
