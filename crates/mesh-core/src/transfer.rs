//! The media transfer worker (PROTOCOL.md §8.3), run by [`crate::Agent`].
//!
//! - **Download** (incoming, once requested): fetch missing chunks from the
//!   sender's device over `/mesh/chunk`, then from the mailbox chunk stores
//!   named in the manifest's `sources`: our own inboxes with our mailbox key,
//!   a group sender's inboxes with a read token (§5.5.8), and at last from the
//!   members in between, if the sender isn't our contact. Afterwards the
//!   copies in our own mailboxes are deleted.
//! - **Upload** (outgoing, when the manifest went through a mailbox or a
//!   relay): `PutChunk` every chunk into the recipient's mailbox, authorised
//!   by its deposit token.
//!
//! Onion addresses are tried after every direct one (docs/TOR_PLAN.md).
//!
//! Up to 8 chunk requests are in flight per transfer, fewer through Tor. Every chunk is checked
//! against the manifest (BLAKE3 ID and AEAD tag) before it is stored, and the
//! store records which chunks are done, so an interrupted transfer (app
//! closed, network switched) resumes where it stopped. Failed attempts back
//! off from 10 s to 30 min; a network change retries at once.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesh_crypto::{MailboxKey, chunk_deposit_token, chunk_read_token, decrypt_chunk};
use mesh_net::mailbox::signed_mailbox_request;
use mesh_net::{Multiaddr, is_onion};
use mesh_proto::{ChunkRequest, MailboxRequest, MbxDeleteChunks, MbxGetChunk, MbxPutChunk, MbxStatus, mailbox_request};
use mesh_store::{ContactId, MessageId, TransferState};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::agent::Shared;
use crate::core::now_ms;
use crate::media::Job;
use crate::outbox::backoff;
use crate::transport::Route;
use crate::wire::{ONION_REQUEST, Path, dial_order, request_timeout};

/// Chunk requests in flight per transfer (§8.3).
pub const IN_FLIGHT: usize = 8;
/// The same through Tor. Every request has the same 20 s (libp2p), and more
/// of them would share a slow circuit and all run out of it.
const IN_FLIGHT_TOR: usize = 2;
/// Transfers running at once.
const MAX_JOBS: usize = 3;
const REQUEST: Duration = Duration::from_secs(30);
const RETRY_BASE: Duration = Duration::from_secs(10);
const RETRY_CAP: Duration = Duration::from_secs(30 * 60);
/// Give up after this many attempts in a row without progress (≈ a day).
const MAX_ATTEMPTS: u32 = 60;
/// Stop using a source after this many errors in one pass.
const MAX_ERRORS: u32 = 3;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// Longest sleep with nothing due, as a safety net.
const IDLE: Duration = Duration::from_secs(60);

fn unix_now() -> u64 {
    now_ms() / 1000
}

pub(crate) async fn run(s: Arc<Shared>) {
    let mut running: HashSet<MessageId> = HashSet::new();
    let mut tasks: JoinSet<MessageId> = JoinSet::new();
    loop {
        let (jobs, next_due) = s.core.media_jobs().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "reading media transfers failed");
            (Vec::new(), None)
        });
        for job in jobs {
            if running.len() >= MAX_JOBS {
                break;
            }
            if running.insert(job.row.message_id) {
                let s = s.clone();
                tasks.spawn(async move {
                    let id = job.row.message_id;
                    run_job(&s, job).await;
                    id
                });
            }
        }
        // Work that is due now is running or waiting for a free slot: either
        // way a finishing task wakes us, so only sleep for future work.
        let now = now_ms();
        let sleep = match next_due {
            Some(d) if d > now => Duration::from_millis(d - now).min(IDLE),
            _ => IDLE,
        };
        tokio::select! {
            _ = s.core.media_changed() => {}
            Some(done) = tasks.join_next(), if !tasks.is_empty() => match done {
                Ok(id) => { running.remove(&id); }
                Err(_) => {
                    // A transfer panicked; we can't tell which, so start over.
                    running.clear();
                    tasks.abort_all();
                }
            },
            _ = tokio::time::sleep(sleep) => {}
        }
    }
}

enum Outcome {
    Done,
    Failed(String),
    Retry { progressed: bool, error: String },
}

async fn run_job(s: &Shared, job: Job) {
    let id = job.row.message_id;
    let (download, outcome) = if !job.row.outgoing && job.row.download == TransferState::Pending {
        (true, download(s, &job).await)
    } else if job.row.outgoing && job.row.upload == TransferState::Pending {
        (false, upload(s, &job).await)
    } else {
        return;
    };
    let set = |state| if download { s.core.set_download(&id, state) } else { s.core.set_upload(&id, state) };
    let total = job.manifest.plaintext_size;
    let res = match outcome {
        Outcome::Done => {
            // State first: a listener reacting to the event must see it.
            let r = set(TransferState::Done);
            s.core.emit_transfer(id, job.row.contact_id, total, total);
            r
        }
        Outcome::Retry { progressed, error } if progressed || job.row.attempts + 1 < MAX_ATTEMPTS => {
            let attempts = if progressed { 1 } else { job.row.attempts + 1 };
            let at = now_ms() + backoff(attempts, RETRY_BASE, RETRY_CAP).as_millis() as u64;
            tracing::debug!(error = %error, attempts, "media transfer will retry");
            s.core.media_retry_later(&id, progressed, at, &error)
        }
        Outcome::Retry { error, .. } | Outcome::Failed(error) => {
            tracing::info!(error = %error, download, "giving up on media transfer");
            let r = set(TransferState::Failed);
            // Reported as done < total, so the UI shows it as stopped.
            let have = s.core.chunk_progress(&id).map(|p| p.have).unwrap_or(0);
            s.core.emit_transfer(id, job.row.contact_id, u64::from(have) * mesh_crypto::CHUNK_SIZE as u64, total);
            r
        }
    };
    if let Err(e) = res {
        tracing::warn!(error = %e, "saving media transfer state failed");
    }
}

/// Throttled `Event::Transfer` emitter.
struct Progress<'a> {
    s: &'a Shared,
    id: MessageId,
    contact: Option<ContactId>,
    total_chunks: u32,
    size: u64,
    done: u32,
    last: Option<Instant>,
}

impl Progress<'_> {
    fn tick(&mut self) {
        self.done += 1;
        if self.last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            self.last = Some(Instant::now());
            let bytes = if self.done >= self.total_chunks {
                self.size
            } else {
                (u64::from(self.done) * mesh_crypto::CHUNK_SIZE as u64).min(self.size)
            };
            self.s.core.emit_transfer(self.id, self.contact, bytes, self.size);
        }
    }
}

fn in_flight(addr: &Multiaddr) -> usize {
    if is_onion(addr) { IN_FLIGHT_TOR } else { IN_FLIGHT }
}

/// Run `f` over `items` with up to `at_once` running, handing each result to
/// `on`. When `on` returns false, no new requests start; those in flight finish.
async fn pump<T, F, Fut>(items: Vec<(u32, [u8; 32])>, at_once: usize, f: F, mut on: impl FnMut(u32, T) -> bool)
where
    T: Send + 'static,
    F: Fn(u32, [u8; 32]) -> Fut,
    Fut: Future<Output = T> + Send + 'static,
{
    let mut queue = items.into_iter();
    let mut set = JoinSet::new();
    let mut go = true;
    loop {
        while go && set.len() < at_once {
            let Some((idx, cid)) = queue.next() else { break };
            let fut = f(idx, cid);
            set.spawn(async move { (idx, fut.await) });
        }
        match set.join_next().await {
            None => break,
            Some(Ok((idx, r))) => go &= on(idx, r),
            Some(Err(e)) => tracing::warn!(error = %e, "chunk request task failed"),
        }
    }
}

/// What one chunk request returned.
enum Got {
    Data(Vec<u8>),
    /// The source doesn't have it (yet).
    Missing,
    Error(String),
}

/// Fetch `missing` chunks from one source, verifying and storing each.
/// Returns the last error seen, if any.
async fn fetch_from<F, Fut>(
    s: &Shared,
    job: &Job,
    progress: &mut Progress<'_>,
    missing: Vec<(u32, [u8; 32])>,
    at_once: usize,
    fetch: F,
) -> Option<String>
where
    F: Fn([u8; 32]) -> Fut,
    Fut: Future<Output = Got> + Send + 'static,
{
    let id = job.row.message_id;
    let mut errors = 0;
    let mut last_error = None;
    pump(missing, at_once, |_, cid| fetch(cid), |idx, got| {
        match got {
            Got::Data(data) => match decrypt_chunk(&job.manifest, u64::from(idx), &data) {
                Ok(pt) => {
                    drop(zeroize::Zeroizing::new(pt));
                    match s.core.store_chunk(&id, idx, &data) {
                        Ok(()) => progress.tick(),
                        Err(e) => {
                            errors += 1;
                            last_error = Some(format!("store: {e}"));
                        }
                    }
                }
                Err(e) => {
                    errors += 1;
                    last_error = Some(format!("bad chunk {idx}: {e}"));
                }
            },
            Got::Missing => {}
            Got::Error(e) => {
                errors += 1;
                last_error = Some(e);
            }
        }
        errors < MAX_ERRORS
    })
    .await;
    last_error
}

/// Fetch `missing` chunks from a phone, if we can connect to it. Returns the
/// last error seen, if any.
async fn fetch_from_phone(
    s: &Shared,
    job: &Job,
    progress: &mut Progress<'_>,
    missing: Vec<(u32, [u8; 32])>,
    route: &Route,
) -> Option<String> {
    let Some((peer, path)) = s.transport.connect(route).await else { return Some("sender unreachable".into()) };
    let (at_once, patience) = if path == Path::Tor { (IN_FLIGHT_TOR, ONION_REQUEST) } else { (IN_FLIGHT, REQUEST) };
    let net = s.net.clone();
    let fetch = move |cid: [u8; 32]| {
        let net = net.clone();
        async move {
            let req = ChunkRequest { chunk_id: cid.to_vec() };
            match timeout(patience, net.fetch_chunk(peer, Vec::new(), req)).await {
                Ok(Ok(r)) if r.found => Got::Data(r.data),
                Ok(Ok(_)) => Got::Missing,
                Ok(Err(e)) => Got::Error(format!("direct: {e}")),
                Err(_) => Got::Error("direct: timeout".into()),
            }
        }
    };
    fetch_from(s, job, progress, missing, at_once, fetch).await
}

async fn download(s: &Shared, job: &Job) -> Outcome {
    let id = job.row.message_id;
    let m = &job.manifest;
    let missing = match s.core.missing_chunks(&id) {
        Ok(v) => v,
        Err(e) => return Outcome::Retry { progressed: false, error: e.to_string() },
    };
    let total = m.chunk_ids.len() as u32;
    let before = missing.len();
    let mut progress = Progress {
        s,
        id,
        contact: job.row.contact_id,
        total_chunks: total,
        size: m.plaintext_size,
        done: total - before as u32,
        last: None,
    };
    let mut errors = Vec::new();
    let mut missing = missing;

    // 1. Direct from the sender's device.
    if !missing.is_empty() {
        // A group peer has no locator secret: that takes an open connection,
        // or being on the same network (D10).
        match job.row.contact_id.map(|c| s.core.contact_route(c)) {
            Some(Ok(route)) => {
                errors.extend(fetch_from_phone(s, job, &mut progress, missing, &route).await);
                missing = s.core.missing_chunks(&id).unwrap_or_default();
            }
            _ => errors.push("sender unreachable".into()),
        }
    }

    // 2. The mailbox chunk stores the sender uploaded to: our own inboxes
    // (1:1), read with our mailbox key, or the sender's own inboxes for a
    // group, read with a token (§5.5.8).
    let mut stores = Vec::new();
    for src in &m.sources {
        match s.core.account_for_inbox(&src.inbox_id) {
            Ok(Some((addrs, mok))) => {
                stores.push((src, addrs, Some(Arc::new(MailboxKey::from_secret_bytes(&mok)))));
            }
            Ok(None) => stores.push((src, src.node_addrs.clone(), None)),
            Err(_) => {}
        }
    }
    let mut answered = HashSet::new();
    for (i, node, addr) in dial_order(stores.iter().map(|(_, addrs, _)| addrs), s.transport.tor()) {
        if missing.is_empty() {
            break;
        }
        // Its other addresses lead to the same node.
        if answered.contains(&i) {
            continue;
        }
        let (src, _, mok) = &stores[i];
        let (patience, at_once) = (request_timeout(&addr, REQUEST), in_flight(&addr));
        let (net, mok, inbox) = (s.net.clone(), mok.clone(), src.inbox_id.clone());
        let fetch = move |cid: [u8; 32]| {
            let (net, mok, addr, inbox) = (net.clone(), mok.clone(), addr.clone(), inbox.clone());
            async move {
                let req = match &mok {
                    Some(mok) => {
                        let op = mailbox_request::Op::GetChunk(MbxGetChunk {
                            chunk_id: cid.to_vec(),
                            ..Default::default()
                        });
                        signed_mailbox_request(mok, &node, op, unix_now())
                    }
                    None => MailboxRequest {
                        auth: None,
                        op: Some(mailbox_request::Op::GetChunk(MbxGetChunk {
                            chunk_id: cid.to_vec(),
                            token: chunk_read_token(&inbox, &cid).to_vec(),
                            inbox_id: inbox,
                        })),
                    },
                };
                match timeout(patience, net.mailbox(node, vec![addr], req)).await {
                    Ok(Ok(r)) if r.status() == MbxStatus::MbxOk && !r.chunk.is_empty() => Got::Data(r.chunk),
                    Ok(Ok(r)) if r.status() == MbxStatus::MbxOk => Got::Missing,
                    Ok(Ok(r)) => Got::Error(format!("mailbox: {:?} {}", r.status(), r.error)),
                    Ok(Err(e)) => Got::Error(format!("mailbox: {e}")),
                    Err(_) => Got::Error("mailbox: timeout".into()),
                }
            }
        };
        let failed = fetch_from(s, job, &mut progress, missing, at_once, fetch).await;
        missing = s.core.missing_chunks(&id).unwrap_or_default();
        match failed {
            Some(e) => errors.push(e),
            // No error: the node answered for every chunk.
            None => {
                answered.insert(i);
            }
        }
    }

    // 3. In a group: whoever passes messages on from the sender to us. They
    // have what they loaded themselves (§5.5.8).
    if !missing.is_empty() {
        for route in s.core.chunk_helpers(&id).unwrap_or_default() {
            if missing.is_empty() {
                break;
            }
            errors.extend(fetch_from_phone(s, job, &mut progress, missing, &route).await);
            missing = s.core.missing_chunks(&id).unwrap_or_default();
        }
    }

    if missing.is_empty() {
        delete_from_mailboxes(s, job).await;
        return Outcome::Done;
    }
    if errors.is_empty() {
        errors.push(format!("{} chunks not available yet", missing.len()));
    }
    Outcome::Retry { progressed: missing.len() < before, error: errors.join("; ") }
}

/// The download is complete: free the recipient's mailbox space (best effort;
/// the node's TTL removes anything left, §7.3).
async fn delete_from_mailboxes(s: &Shared, job: &Job) {
    for src in &job.manifest.sources {
        let Ok(Some((addrs, mok))) = s.core.account_for_inbox(&src.inbox_id) else { continue };
        // Not worth starting Tor for: only where we are connected already.
        let mut at = None;
        for (_, node, addr) in dial_order([&addrs], s.transport.tor()) {
            if !is_onion(&addr) || s.net.connections(node).await.is_ok_and(|c| !c.is_empty()) {
                at = Some((node, addr));
                break;
            }
        }
        let Some((node, addr)) = at else { continue };
        let mok = MailboxKey::from_secret_bytes(&mok);
        for ids in job.manifest.chunk_ids.chunks(400) {
            let op = mailbox_request::Op::DeleteChunks(MbxDeleteChunks { chunk_ids: ids.to_vec() });
            let req = signed_mailbox_request(&mok, &node, op, unix_now());
            if !matches!(timeout(REQUEST, s.net.mailbox(node, vec![addr.clone()], req)).await, Ok(Ok(_))) {
                break;
            }
        }
    }
}

/// How one `PutChunk` went.
enum Put {
    Stored,
    /// Worth retrying later (network, rate limit).
    Transient(String),
    /// This mailbox won't take it (inbox gone, quota): try the next source.
    Refused(String),
}

async fn upload(s: &Shared, job: &Job) -> Outcome {
    let id = job.row.message_id;
    let m = &job.manifest;
    let todo = match s.core.chunks_to_upload(&id) {
        Ok(v) => v,
        Err(e) => return Outcome::Retry { progressed: false, error: e.to_string() },
    };
    if todo.is_empty() {
        return Outcome::Done;
    }
    let total = m.chunk_ids.len() as u32;
    let before = todo.len();
    let mut progress = Progress {
        s,
        id,
        contact: job.row.contact_id,
        total_chunks: total,
        size: m.plaintext_size,
        done: total - before as u32,
        last: None,
    };
    let mut todo = todo;
    let mut transient = Vec::new();
    let mut refused = Vec::new();
    let mut answered = HashSet::new();
    for (i, node, addr) in dial_order(m.sources.iter().map(|src| &src.node_addrs), s.transport.tor()) {
        if todo.is_empty() {
            break;
        }
        // Its other addresses lead to the same node.
        if answered.contains(&i) {
            continue;
        }
        let src = &m.sources[i];
        let (patience, at_once) = (request_timeout(&addr, REQUEST), in_flight(&addr));
        let inbox = src.inbox_id.clone();
        let (net, core) = (s.net.clone(), &s.core);
        let put = |idx: u32, cid: [u8; 32]| {
            let data = core.chunk_at(&id, idx).ok().flatten();
            let (net, addr, inbox) = (net.clone(), addr.clone(), inbox.clone());
            async move {
                let Some(data) = data else { return Put::Refused("chunk missing locally".into()) };
                let op = mailbox_request::Op::PutChunk(MbxPutChunk {
                    token: chunk_deposit_token(&inbox, &cid).to_vec(),
                    inbox_id: inbox,
                    chunk_id: cid.to_vec(),
                    data,
                });
                let req = MailboxRequest { auth: None, op: Some(op) };
                match timeout(patience, net.mailbox(node, vec![addr], req)).await {
                    Ok(Ok(r)) => match r.status() {
                        MbxStatus::MbxOk => Put::Stored,
                        MbxStatus::MbxRateLimited | MbxStatus::MbxInternal => {
                            Put::Transient(format!("mailbox: {:?}", r.status()))
                        }
                        st => Put::Refused(format!("mailbox: {st:?} {}", r.error)),
                    },
                    Ok(Err(e)) => Put::Transient(format!("mailbox: {e}")),
                    Err(_) => Put::Transient("mailbox: timeout".into()),
                }
            }
        };
        let mut errors = 0;
        let mut this_refused = None;
        pump(todo, at_once, put, |idx, r| match r {
            Put::Stored => {
                if let Err(e) = s.core.mark_uploaded(&id, idx) {
                    tracing::warn!(error = %e, "recording an uploaded chunk failed");
                }
                progress.tick();
                true
            }
            Put::Transient(e) => {
                errors += 1;
                transient.push((i, e));
                errors < MAX_ERRORS
            }
            Put::Refused(e) => {
                this_refused = Some(e);
                false
            }
        })
        .await;
        if errors == 0 {
            // Taken or refused here: what failed at its other addresses is moot.
            transient.retain(|(j, _)| *j != i);
        }
        if errors == 0 || this_refused.is_some() {
            answered.insert(i);
        }
        refused.extend(this_refused);
        todo = s.core.chunks_to_upload(&id).unwrap_or_default();
    }
    if todo.is_empty() {
        return Outcome::Done;
    }
    let mut transient: Vec<String> = transient.into_iter().map(|(_, e)| e).collect();
    let progressed = todo.len() < before;
    if transient.is_empty() && !refused.is_empty() && !progressed {
        // Every mailbox refused outright (inbox deleted, quota): the
        // recipient can still fetch directly from us while we're online.
        return Outcome::Failed(refused.join("; "));
    }
    transient.extend(refused);
    if transient.is_empty() {
        transient.push("no usable mailbox".into());
    }
    Outcome::Retry { progressed, error: transient.join("; ") }
}
