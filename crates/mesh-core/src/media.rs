//! Media messages on the core side (PROTOCOL.md §8): encrypt a prepared
//! file into chunks and queue its manifest, track transfer state, and turn a
//! complete set of chunks back into a file. Moving chunks over the network
//! is [`crate::transfer`]'s job; this module never awaits.
//!
//! Chunks stay encrypted with the file key in the store (§9); plaintext is
//! only written when the app exports a file to show or save it.

use std::io::{BufReader, Write};
use std::path::Path;

use mesh_crypto::{CHUNK_SIZE, chunk_count, decrypt_chunk, encrypt_stream};
use mesh_proto::{MailboxChunkRef, MediaManifest, Message, payload::Body};
use mesh_store::{
    ChunkProgress, ContactId, ContactState, Db, DeliveryStatus, GroupRef, GroupState, MediaRow, MessageId, MessageKind,
    MessageRow, TransferState,
};

use crate::core::{State, card_of, check_direct, enqueue, id16, now_ms, payload};
use crate::groups::Cx;
use crate::changes;
use crate::event::{Event, MediaStatus, MessageView, ReactionView};
use crate::mentions::{self, NewMention};
use crate::{CoreError, MeshCore, Result};

/// Largest file the core sends or accepts. §8.1 caps video at 50 MB; the
/// manifest's chunk list must also fit in one 64 KiB payload.
pub const MAX_MEDIA_BYTES: u64 = 64 * 1024 * 1024;
/// Largest manifest thumbnail (§8.2: ≤ 8 KiB WebP).
pub const MAX_THUMBNAIL: usize = 8 * 1024;

/// What the app knows about a prepared file (§8.1), sent in the manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaMeta {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u32,
    /// ≤ 8 KiB WebP, shown before the download finishes.
    pub thumbnail: Vec<u8>,
    /// What a file is called; empty for photos and videos, whose names give
    /// away when they were taken.
    pub file_name: String,
    /// What the user wrote under it. Goes as a message of its own to an app
    /// that doesn't know captions (§5.6).
    pub caption: String,
    /// Whom the caption means, in a group (§5.5.13).
    pub mentions: Vec<NewMention>,
    /// The message this one answers.
    pub reply_to: Option<MessageId>,
}

/// Longest file name kept, in bytes. File systems stop at 255.
const MAX_FILE_NAME: usize = 200;

/// A file name as it may be shown and offered for saving. The sender chose
/// it, so: no path, nothing invisible that makes it read as another name
/// (`gpj.exe` drawn right to left), not hidden, and not endless. `None` if
/// nothing is left.
pub fn clean_file_name(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let misleading = |c: char| {
        c.is_control()
            || matches!(c, '\u{61C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
    };
    let shown: String = base.chars().filter(|&c| !misleading(c)).collect();
    let shown = shown.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if shown.is_empty() {
        return None;
    }
    // Shorten the name, not the ending that says what it is.
    let (stem, ending) = match shown.rfind('.') {
        Some(dot) if shown.len() - dot <= 16 => shown.split_at(dot),
        _ => (shown, ""),
    };
    let mut end = stem.len().min(MAX_FILE_NAME - ending.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!("{}{ending}", &stem[..end]))
}

/// Validate an incoming manifest and return its chunk IDs.
pub(crate) fn check_manifest(m: &MediaManifest) -> Result<Vec<[u8; 32]>> {
    if m.plaintext_size > MAX_MEDIA_BYTES {
        return Err(CoreError::Rejected("media larger than the limit"));
    }
    if m.chunk_ids.len() as u64 != chunk_count(m.plaintext_size) {
        return Err(CoreError::Rejected("manifest chunk count does not match its size"));
    }
    if m.file_key.len() != 32 || m.file_nonce_prefix.len() != 16 || m.plaintext_blake3.len() != 32 {
        return Err(CoreError::Rejected("manifest key fields"));
    }
    if m.thumbnail.len() > MAX_THUMBNAIL {
        return Err(CoreError::Rejected("manifest thumbnail too large"));
    }
    m.chunk_ids
        .iter()
        .map(|i| i.as_slice().try_into().map_err(|_| CoreError::Rejected("chunk id")))
        .collect()
}

/// Plaintext bytes covered by the first `n` of `total` chunks.
fn bytes_of(n: u32, total: u32, size: u64) -> u64 {
    if n >= total { size } else { (u64::from(n) * CHUNK_SIZE as u64).min(size) }
}

/// A message row as the UI sees it, with transfer state for media and the
/// author's name for incoming group messages.
pub(crate) fn view(db: &Db<'_>, row: MessageRow) -> Result<MessageView> {
    let id = row.id;
    let mentions = mentions::view(db, &row.mentions)?;
    let author = if row.group.is_some() && !row.outgoing { row.contact_id } else { None };
    let mut v = MessageView::try_from(row)?;
    v.mentions = mentions;
    if let Some(c) = author {
        v.sender_name = db.contact(c)?.map(|c| c.name().to_owned());
    }
    for r in db.reactions(&id)? {
        let name = if r.contact == mesh_store::US { None } else { db.contact(r.contact)?.map(|c| c.name().to_owned()) };
        v.reactions.push(ReactionView { contact: r.contact, name: name.unwrap_or_default(), emoji: r.emoji });
    }
    if let crate::MessageBody::Media(m) = &v.body
        && let Some(x) = db.media(&id)?
    {
        let p = db.chunk_progress(&id)?;
        v.media = Some(MediaStatus {
            download: x.download,
            upload: x.upload,
            have_bytes: bytes_of(p.have, p.total, m.plaintext_size),
            uploaded_bytes: bytes_of(p.uploaded, p.total, m.plaintext_size),
            total_bytes: m.plaintext_size,
        });
    }
    Ok(v)
}

/// One transfer the worker should run now, with what it needs to run it.
#[derive(Debug, Clone)]
pub(crate) struct Job {
    pub row: MediaRow,
    pub manifest: MediaManifest,
}

impl MeshCore {
    /// Encrypt a prepared file (§8.1 is the app's job) and queue its
    /// manifest. The chunks are stored encrypted; the recipient pulls them
    /// from this device over `/mesh/chunk`, or from their mailbox if the
    /// manifest had to go through it (§8.3). Blocking: call off the UI thread.
    pub fn send_media(&self, contact: ContactId, path: &Path, mime: &str, meta: MediaMeta) -> Result<MessageId> {
        if meta.thumbnail.len() > MAX_THUMBNAIL {
            return Err(CoreError::Rejected("thumbnail larger than 8 KiB"));
        }
        let file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        if size > MAX_MEDIA_BYTES {
            return Err(CoreError::MediaTooLarge);
        }
        // Sources: the recipient's own mailboxes, where we upload if needed.
        let to = self.contact(contact)?;
        let captions = changes::supports_changes(&to);
        let sources: Vec<MailboxChunkRef> = card_of(&to)?
            .mailboxes
            .into_iter()
            .map(|m| MailboxChunkRef { node_addrs: m.node_addrs, inbox_id: m.inbox_id })
            .collect();

        // Encrypt without holding the store lock.
        let mut chunks = Vec::with_capacity(chunk_count(size) as usize);
        let mut manifest = encrypt_stream(BufReader::new(file), size, mime, |id, ct| {
            chunks.push((id, ct));
            Ok(())
        })?;
        manifest.width = meta.width;
        manifest.height = meta.height;
        manifest.duration_ms = meta.duration_ms;
        manifest.thumbnail = meta.thumbnail;
        manifest.file_name = clean_file_name(&meta.file_name).unwrap_or_default();
        manifest.sources = sources;
        if captions {
            manifest.caption.clone_from(&meta.caption);
        }

        let mut p = payload(Body::Media(manifest.clone()), meta.reply_to);
        let id = id16(&p.message_id, "message_id")?;
        {
            let mut st = self.inner.lock();
            let State { store, me, .. } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            store.write(|db| {
                let c = db.contact(contact)?.ok_or(CoreError::NoSuchContact)?;
                check_direct(&c)?;
                p.expire_after_s = changes::lasting(db, contact)?;
                db.insert_message(&MessageRow {
                    id,
                    contact_id: Some(contact),
                    outgoing: true,
                    kind: MessageKind::Media,
                    body: manifest.encode_to_vec(),
                    reply_to: meta.reply_to,
                    sent_at_ms: p.sent_at_ms,
                    received_at_ms: None,
                    status: DeliveryStatus::Queued,
                    group: None,
                    edited_at_ms: None,
                    expires_at_ms: changes::expiry(p.expire_after_s, p.sent_at_ms),
                    mentions: Vec::new(),
                })?;
                db.put_chunks(&id, &chunks)?;
                db.insert_media(&id, TransferState::Done)?;
                enqueue(db, me, &c, p, Some(&id))
            })?;
            // Under the lock, before the outbox worker can move it on.
            self.emit(Event::Status { id, contact, status: DeliveryStatus::Queued });
        }
        self.wake();
        if !captions && !meta.caption.is_empty() {
            self.send_text(contact, &meta.caption, None)?;
        }
        Ok(id)
    }

    /// Encrypt a prepared file once and send its manifest to a group
    /// (§5.5.8). Members fetch the chunks from this device, or from our own
    /// mailbox inboxes for the group, which the manifest lists as sources:
    /// when a copy goes through a mailbox we upload each chunk once, there.
    /// Blocking: call off the UI thread.
    pub fn send_group_media(&self, group: GroupRef, path: &Path, mime: &str, meta: MediaMeta) -> Result<MessageId> {
        if meta.thumbnail.len() > MAX_THUMBNAIL {
            return Err(CoreError::Rejected("thumbnail larger than 8 KiB"));
        }
        let file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        if size > MAX_MEDIA_BYTES {
            return Err(CoreError::MediaTooLarge);
        }
        let captions = self.group(group)?.supports_changes;
        let sources = {
            let st = self.inner.lock();
            let db = st.store.db();
            let g = db.group(group)?.ok_or(CoreError::NoSuchGroup)?;
            if g.state != GroupState::Joined {
                return Err(CoreError::NotInGroup);
            }
            let nodes = db.nodes()?;
            db.group_inboxes(group)?
                .into_iter()
                .filter_map(|(inbox, node)| {
                    nodes
                        .iter()
                        .find(|n| n.id == node)
                        .map(|n| MailboxChunkRef { node_addrs: n.addrs(), inbox_id: inbox.to_vec() })
                })
                .collect::<Vec<_>>()
        };

        let mut chunks = Vec::with_capacity(chunk_count(size) as usize);
        let mut manifest = encrypt_stream(BufReader::new(file), size, mime, |id, ct| {
            chunks.push((id, ct));
            Ok(())
        })?;
        manifest.width = meta.width;
        manifest.height = meta.height;
        manifest.duration_ms = meta.duration_ms;
        manifest.thumbnail = meta.thumbnail;
        manifest.file_name = clean_file_name(&meta.file_name).unwrap_or_default();
        manifest.sources = sources;
        if captions {
            manifest.caption.clone_from(&meta.caption);
        }

        let mut p = payload(Body::Media(manifest.clone()), meta.reply_to);
        let mut events = Vec::new();
        let id = {
            let mut st = self.inner.lock();
            let State { store, me, groups } = &mut *st;
            let me = me.as_mut().ok_or(CoreError::NoIdentity)?;
            let id = store.write(|db| {
                p.mentions = mentions::ours(db, &me.ik.public(), group, &manifest.caption, &meta.mentions)?;
                let id = Cx::new(db, me, groups, &mut events).send_message(
                    group,
                    p,
                    MessageKind::Media,
                    manifest.encode_to_vec(),
                )?;
                db.put_chunks(&id, &chunks)?;
                db.insert_media(&id, TransferState::Done)?;
                Ok::<_, CoreError>(id)
            })?;
            // Under the lock, before the outbox worker can move it on.
            self.emit(Event::Status { id, contact: 0, status: DeliveryStatus::Queued });
            (id, self.emit_all(events))
        };
        let (id, media) = id;
        self.wake_after(media);
        if !captions && !meta.caption.is_empty() {
            self.send_group_text_with(group, &meta.caption, None, &meta.mentions)?;
        }
        Ok(id)
    }

    /// Download an incoming media message (the user tapped it, or the app's
    /// auto-download rules allow it). Also retries a failed download.
    pub fn request_download(&self, id: &MessageId) -> Result<()> {
        {
            let st = self.inner.lock();
            let db = st.store.db();
            let m = db.media(id)?.ok_or(CoreError::NotMedia)?;
            if m.outgoing || m.download == TransferState::Done {
                return Ok(());
            }
            db.set_download(id, TransferState::Pending)?;
        }
        self.inner.media_wake.notify_one();
        Ok(())
    }

    /// Transfer state of a media message.
    pub fn media_status(&self, id: &MessageId) -> Result<MediaStatus> {
        self.message(id)?.and_then(|m| m.media).ok_or(CoreError::NotMedia)
    }

    /// Decrypt a complete media message to `dest` (app-private cache or a
    /// user-chosen file, §9), checking the whole-file hash. Writes to a
    /// temporary name first, so `dest` is never half-written.
    pub fn export_media(&self, id: &MessageId, dest: &Path) -> Result<()> {
        let manifest = self.manifest(id)?;
        let total = manifest.chunk_ids.len() as u32;
        let tmp = dest.with_extension("part");
        let result = (|| {
            let mut out = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
            let mut hasher = blake3::Hasher::new();
            for i in 0..total {
                let ct = self.inner.lock().store.db().chunk_at(id, i)?.ok_or(CoreError::MediaIncomplete)?;
                let pt = zeroize::Zeroizing::new(decrypt_chunk(&manifest, u64::from(i), &ct)?);
                hasher.update(&pt);
                out.write_all(&pt)?;
            }
            out.flush()?;
            if hasher.finalize().as_bytes().as_slice() != manifest.plaintext_blake3.as_slice() {
                return Err(CoreError::Crypto(mesh_crypto::CryptoError::Decrypt));
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok(std::fs::rename(&tmp, dest)?),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    // ───────────── for the transfer worker ─────────────

    pub(crate) fn manifest(&self, id: &MessageId) -> Result<MediaManifest> {
        let row = self.inner.lock().store.db().message(id)?.ok_or(CoreError::NotMedia)?;
        if row.kind != MessageKind::Media {
            return Err(CoreError::NotMedia);
        }
        Ok(MediaManifest::decode(row.body.as_slice())?)
    }

    /// Transfers due now, and when the next one is due.
    pub(crate) fn media_jobs(&self) -> Result<(Vec<Job>, Option<u64>)> {
        let st = self.inner.lock();
        let db = st.store.db();
        let mut jobs = Vec::new();
        for row in db.media_due(now_ms())? {
            let Some(m) = db.message(&row.message_id)? else { continue };
            // Nothing moves for contacts we haven't accepted or have blocked;
            // in a group, for authors we blocked or groups we're not in.
            let contact = match row.contact_id {
                Some(c) => db.contact(c)?,
                None => None,
            };
            let allowed = match m.group {
                Some(g) => {
                    db.group(g)?.is_some_and(|g| g.state == GroupState::Joined)
                        && contact.is_none_or(|c| c.state != ContactState::Blocked)
                }
                None => contact.is_some_and(|c| c.state == ContactState::Accepted),
            };
            if !allowed {
                continue;
            }
            jobs.push(Job { row, manifest: MediaManifest::decode(m.body.as_slice())? });
        }
        Ok((jobs, db.media_next_due()?))
    }

    pub(crate) fn missing_chunks(&self, id: &MessageId) -> Result<Vec<(u32, [u8; 32])>> {
        Ok(self.inner.lock().store.db().missing_chunks(id)?)
    }

    pub(crate) fn chunks_to_upload(&self, id: &MessageId) -> Result<Vec<(u32, [u8; 32])>> {
        Ok(self.inner.lock().store.db().chunks_to_upload(id)?)
    }

    pub(crate) fn chunk_at(&self, id: &MessageId, idx: u32) -> Result<Option<Vec<u8>>> {
        Ok(self.inner.lock().store.db().chunk_at(id, idx)?)
    }

    /// Store a fetched chunk. The caller has already checked it against the
    /// manifest (`decrypt_chunk` verifies both its ID and its AEAD tag).
    pub(crate) fn store_chunk(&self, id: &MessageId, idx: u32, data: &[u8]) -> Result<()> {
        self.inner.lock().store.db().store_chunk(id, idx, data)?;
        Ok(())
    }

    pub(crate) fn mark_uploaded(&self, id: &MessageId, idx: u32) -> Result<()> {
        Ok(self.inner.lock().store.db().mark_uploaded(id, idx)?)
    }

    pub(crate) fn chunk_progress(&self, id: &MessageId) -> Result<ChunkProgress> {
        Ok(self.inner.lock().store.db().chunk_progress(id)?)
    }

    pub(crate) fn set_download(&self, id: &MessageId, s: TransferState) -> Result<()> {
        Ok(self.inner.lock().store.db().set_download(id, s)?)
    }

    pub(crate) fn set_upload(&self, id: &MessageId, s: TransferState) -> Result<()> {
        Ok(self.inner.lock().store.db().set_upload(id, s)?)
    }

    pub(crate) fn media_retry_later(&self, id: &MessageId, progressed: bool, at_ms: u64, error: &str) -> Result<()> {
        Ok(self.inner.lock().store.db().media_retry_later(id, progressed, at_ms, error)?)
    }

    /// Our mailbox account (node addresses, MOK seed) for one of our inboxes.
    pub(crate) fn account_for_inbox(&self, inbox_id: &[u8]) -> Result<Option<(Vec<String>, [u8; 32])>> {
        Ok(self.inner.lock().store.db().account_for_inbox(inbox_id)?)
    }

    /// `contact` is `None` for our own group media (reported as 0).
    pub(crate) fn emit_transfer(&self, id: MessageId, contact: Option<ContactId>, done: u64, total: u64) {
        self.emit(Event::Transfer { id, contact: contact.unwrap_or(0), done, total });
    }

    /// Wait until media transfers may have changed.
    pub(crate) async fn media_changed(&self) {
        self.inner.media_wake.notified().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_cleaned() {
        let clean = clean_file_name;
        assert_eq!(clean("Report 2026.pdf").as_deref(), Some("Report 2026.pdf"));
        assert_eq!(clean("été – 夏.txt").as_deref(), Some("été – 夏.txt"));
        assert_eq!(clean("../../etc/passwd").as_deref(), Some("passwd"));
        assert_eq!(clean("C:\\Users\\me\\a.doc").as_deref(), Some("a.doc"));
        assert_eq!(clean("photo\u{202E}gpj.exe").as_deref(), Some("photogpj.exe"));
        assert_eq!(clean("a\nb\0.txt").as_deref(), Some("ab.txt"));
        assert_eq!(clean(" .hidden ").as_deref(), Some("hidden"));
        for nothing in ["", "/", "..", " . ", "dir/", "\u{200B}"] {
            assert_eq!(clean(nothing), None, "{nothing:?}");
        }
        // Too long: the ending stays, and no character is cut in half.
        let long = clean(&format!("{}.pdf", "é".repeat(5_000))).unwrap();
        assert!(long.len() <= MAX_FILE_NAME && long.ends_with("é.pdf"), "{long}");
        assert!(clean(&"é".repeat(5_000)).unwrap().len() <= MAX_FILE_NAME);
    }

    #[test]
    fn manifest_checks() {
        let enc = mesh_crypto::encrypt_media(&vec![1u8; CHUNK_SIZE + 1], "image/webp").unwrap();
        assert_eq!(check_manifest(&enc.manifest).unwrap().len(), 2);
        let mut m = enc.manifest.clone();
        m.chunk_ids.pop();
        assert!(check_manifest(&m).is_err());
        let mut m = enc.manifest.clone();
        m.plaintext_size = MAX_MEDIA_BYTES + 1;
        assert!(check_manifest(&m).is_err());
        let mut m = enc.manifest.clone();
        m.thumbnail = vec![0; MAX_THUMBNAIL + 1];
        assert!(check_manifest(&m).is_err());
        let mut m = enc.manifest.clone();
        m.file_key.pop();
        assert!(check_manifest(&m).is_err());
        let mut m = enc.manifest;
        m.chunk_ids[0].pop();
        assert!(check_manifest(&m).is_err());
    }

    #[test]
    fn bytes_of_chunks() {
        let size = 2 * CHUNK_SIZE as u64 + 10;
        assert_eq!(bytes_of(0, 3, size), 0);
        assert_eq!(bytes_of(2, 3, size), 2 * CHUNK_SIZE as u64);
        assert_eq!(bytes_of(3, 3, size), size);
        assert_eq!(bytes_of(1, 1, 5), 5);
    }
}
