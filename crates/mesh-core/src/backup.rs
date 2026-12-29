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
//! card as its first payload). Our sender session in each group starts anew
//! too. The core then writes to everyone once by itself (`RESTORED`), so
//! that they stop using the old sessions and send us the group changes we
//! missed. Backups are still meant for moving to a new phone or
//! reinstalling, restored once.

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
    // The codes the old phone gave out lead there, or nowhere.
    store.db().end_invite_passes()?;
    // Never encrypt on a rolled-back chain: the next message to each contact
    // opens a fresh session instead (key reuse otherwise, see module docs).
    store.db().retire_sessions_for_sending()?;
    store.db().retire_group_senders()?;
    // What was set or on its way since the backup, we don't know: messages
    // tell how long they last by now, and our photo goes out again.
    store.db().doubt_timer(None)?;
    for c in store.db().contacts()? {
        crate::changes::share_photo_again(&store.db(), c.id)?;
    }
    // Everyone gets our card when the core opens, so an update has nothing
    // to add to that. The weekly rotation commits to every group, which has
    // to wait until we know what changed there: a commit on an old state can
    // undo newer ones (§5.5.3).
    store.db().set_setting(crate::core::RESTORED, Some("1"))?;
    store.db().set_setting(crate::core::FEATURES_SENT, Some(&crate::core::FEATURES.to_string()))?;
    let rotated = crate::core::now_ms().saturating_sub(crate::core::FALLBACK_ROTATE_MS - ROTATE_AFTER_MS);
    store.db().set_setting(crate::core::FALLBACK_ROTATED_AT, Some(&rotated.to_string()))?;
    Ok(())
}

/// A restored phone rotates its fallback key this long after the restore.
const ROTATE_AFTER_MS: u64 = 24 * 3600 * 1000;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use std::time::Duration;

    use tokio::task::JoinHandle;

    use super::*;
    use crate::core::Config;
    use crate::fake::{FakeNet, Faults};
    use crate::transport::Offline;
    use crate::{GroupState, MessageBody, MessageView};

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
        alice.set_app_setting("always_on", Some("true")).unwrap();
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
        assert_eq!(restored.app_setting("always_on").unwrap().as_deref(), Some("true"), "the app's settings come along");
        assert_eq!(restored.app_setting("unknown").unwrap(), None);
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

    /// A core on the fake net that reads what it is sent: new, or restored
    /// with the identity `known` (which the net has to know before the core
    /// writes to anyone, or their answers get lost).
    fn online(net: &FakeNet, store: Store, name: &str, known: Option<[u8; 32]>) -> (Arc<MeshCore>, JoinHandle<()>) {
        let early = known.map(|ik| net.register(ik, true));
        let core = Arc::new(MeshCore::open(store, net.transport(), Config::default()).unwrap());
        if known.is_none() {
            core.create_identity(name).unwrap();
            core.add_node("/dns4/node.example/udp/4001/quic-v1/p2p/12D3KooWExample").unwrap();
        }
        let mut rx = early.unwrap_or_else(|| net.register(core.identity_key().unwrap(), true));
        let c = core.clone();
        let pump = tokio::spawn(async move {
            while let Some(env) = rx.recv().await {
                if let Err(e) = c.receive(&env) {
                    eprintln!("receive failed: {e}");
                }
            }
        });
        (core, pump)
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// §9: what the old phone did after the backup must not get in the way of
    /// the restored one, in chats or in groups, and the group is brought up
    /// to date without anybody writing in it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restored_phone_catches_up_and_is_understood() {
        fn has(messages: Vec<MessageView>, text: &str) -> bool {
            messages.iter().any(|m| m.body == MessageBody::Text(text.into()))
        }
        let net = FakeNet::new(7, Faults::default());
        let dir = tempfile::tempdir().unwrap();
        let (alice, alice_pump) = online(&net, Store::open(dir.path().join("a.db"), &[1; 32]).unwrap(), "Alice", None);
        let (bob, bob_pump) = online(&net, Store::open_in_memory(&[2; 32]).unwrap(), "Bob", None);
        let to_bob = alice.add_contact(&bob.my_contact_card_qr().unwrap()).unwrap();
        let to_alice = bob.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        let g = alice.create_group("Trip", &[to_bob]).unwrap();
        until("the invite", || bob.groups().unwrap().iter().any(|g| g.state == GroupState::Invited)).await;
        let bg = bob.groups().unwrap()[0].id;
        bob.accept_group_invite(bg).unwrap();
        until("both joined", || {
            let (a, b) = (alice.group(g).unwrap(), bob.group(bg).unwrap());
            a.member_count == 2 && b.state == GroupState::Joined && a.state_hash == b.state_hash
        })
        .await;
        alice.send_group_text(g, "before", None).unwrap();
        until("the first message", || has(bob.group_messages(bg).unwrap(), "before")).await;
        alice.set_timer(to_bob, 7 * 86_400).unwrap();
        until("the timer", || bob.timer(to_alice).unwrap() == 7 * 86_400).await;

        let file = dir.path().join("mesh.backup");
        alice.export_backup_with(&file, "a long passphrase", false, FAST).unwrap();
        // The backup knows nothing of these: the ratchets and the group move on.
        alice.send_group_text(g, "after the backup", None).unwrap();
        alice.rename_group(g, "Long trip").unwrap();
        for i in 0..3 {
            alice.send_text(to_bob, &format!("a{i}"), None).unwrap();
            until("Bob reads it", || has(bob.messages(to_alice).unwrap(), &format!("a{i}"))).await;
            bob.send_text(to_alice, &format!("b{i}"), None).unwrap();
            until("Alice reads it", || has(alice.messages(to_bob).unwrap(), &format!("b{i}"))).await;
        }
        until("the new name", || bob.group(bg).unwrap().name == "Long trip").await;
        bob.set_timer(to_alice, 3600).unwrap();
        until("the new timer", || alice.timer(to_bob).unwrap() == 3600).await;
        until("nothing on its way", || alice.outbox_len().unwrap() == 0 && bob.outbox_len().unwrap() == 0).await;
        alice_pump.abort();
        alice.shutdown().await;

        let path = dir.path().join("restored.db");
        restore_backup(&file, "a long passphrase", &path, &[9; 32]).unwrap();
        let (restored, pump) = online(&net, Store::open(&path, &[9; 32]).unwrap(), "", alice.identity_key());
        assert_eq!(restored.group(g).unwrap().member_count, 2);
        until("the group's changes", || restored.group(g).unwrap().name == "Long trip").await;
        restored.send_group_text(g, "from the new phone", None).unwrap();
        until("Bob reads the group", || has(bob.group_messages(bg).unwrap(), "from the new phone")).await;
        // Bob writes first in the chat: our card has opened a new session.
        assert_eq!(restored.timer(to_bob).unwrap(), 7 * 86_400, "what the backup knew");
        bob.send_text(to_alice, "are you back?", None).unwrap();
        // Bob isn't an admin: what his app says about the group's timer is
        // no more than how long his own message lasts.
        bob.inner.lock().store.db().set_timer(-bg, 60, 1).unwrap();
        bob.send_group_text(bg, "welcome back", None).unwrap();
        until("the new phone reads the chat", || has(restored.messages(to_bob).unwrap(), "are you back?")).await;
        until("the new phone reads the group", || has(restored.group_messages(g).unwrap(), "welcome back")).await;
        assert_eq!((restored.timer(to_bob).unwrap(), restored.timer(-g).unwrap()), (3600, 0));
        for (core, pump) in [(bob, bob_pump), (restored, pump)] {
            pump.abort();
            core.shutdown().await;
        }
    }

    /// §6.4: a restored phone can't read what people wrote while it was being
    /// set up. Their phones encrypt it again, and nothing waits behind it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_was_written_meanwhile_reaches_the_restored_phone() {
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicUsize, Ordering};

        fn texts(core: &MeshCore, contact: i64) -> Vec<String> {
            let text = |m: MessageView| match m.body {
                MessageBody::Text(t) => Some(t),
                _ => None,
            };
            core.messages(contact).unwrap().into_iter().filter_map(text).collect()
        }
        let net = FakeNet::new(11, Faults::default());
        let dir = tempfile::tempdir().unwrap();
        let (alice, alice_pump) = online(&net, Store::open(dir.path().join("a.db"), &[1; 32]).unwrap(), "Alice", None);
        let (bob, bob_pump) = online(&net, Store::open_in_memory(&[2; 32]).unwrap(), "Bob", None);
        let to_bob = alice.add_contact(&bob.my_contact_card_qr().unwrap()).unwrap();
        let to_alice = bob.add_contact(&alice.my_contact_card_qr().unwrap()).unwrap();
        let file = dir.path().join("mesh.backup");
        for i in 0..4 {
            if i == 2 {
                alice.export_backup_with(&file, "a long passphrase", false, FAST).unwrap();
            }
            alice.send_text(to_bob, &format!("a{i}"), None).unwrap();
            until("Bob reads it", || texts(&bob, to_alice).contains(&format!("a{i}"))).await;
            bob.send_text(to_alice, &format!("b{i}"), None).unwrap();
            until("Alice reads it", || texts(&alice, to_bob).contains(&format!("b{i}"))).await;
        }
        until("nothing on its way", || alice.outbox_len().unwrap() == 0 && bob.outbox_len().unwrap() == 0).await;
        alice_pump.abort();
        alice.shutdown().await;

        // Her phone is gone, and there is no mailbox. Bob goes on writing.
        let ik = alice.identity_key().unwrap();
        let _inbox = net.register(ik, false);
        net.set_online(&ik, false);
        bob.send_text(to_alice, "m0", None).unwrap();
        bob.set_timer(to_alice, 7 * 86_400).unwrap(); // not a message: nothing to encrypt again
        bob.send_text(to_alice, "m1", None).unwrap();
        bob.send_text(to_alice, "m2", None).unwrap();
        assert!(bob.outbox_len().unwrap() >= 4);

        // The new phone answers for itself, once its core is open.
        let phone: Arc<OnceLock<Arc<MeshCore>>> = Arc::default();
        let refused = Arc::new(AtomicUsize::new(0));
        let (core, count) = (phone.clone(), refused.clone());
        net.set_device(&ik, move |envelope| {
            let answer = crate::transport::ack(&core.wait().receive(envelope));
            if answer.error == crate::transport::UNREADABLE {
                count.fetch_add(1, Ordering::Relaxed);
            }
            answer
        });
        net.set_online(&ik, true);
        let path = dir.path().join("restored.db");
        restore_backup(&file, "a long passphrase", &path, &[9; 32]).unwrap();
        let restored = Arc::new(MeshCore::open(Store::open(&path, &[9; 32]).unwrap(), net.transport(), Config::default()).unwrap());
        assert!(phone.set(restored.clone()).is_ok());

        until("what Bob wrote meanwhile", || {
            let got = texts(&restored, to_bob);
            ["m0", "m1", "m2"].iter().all(|m| got.iter().filter(|t| t == m).count() == 1)
        })
        .await;
        assert!(refused.load(Ordering::Relaxed) >= 4, "the old session is of no use to the new phone");
        until("nothing left at Bob's", || bob.outbox_len().unwrap() == 0).await;
        bob.send_text(to_alice, "m3", None).unwrap();
        until("the next one", || texts(&restored, to_bob).contains(&"m3".to_string())).await;
        restored.send_text(to_bob, "I'm back", None).unwrap();
        until("Alice's answer", || texts(&bob, to_alice).contains(&"I'm back".to_string())).await;
        bob_pump.abort();
        bob.shutdown().await;
        restored.shutdown().await;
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
