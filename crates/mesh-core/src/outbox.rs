//! The outbox worker: sends queued envelopes and drives delivery status
//! (§6.4 step 4, BUILD_PLAN.md P2).
//!
//! Envelopes are sealed when a message is queued, so the ratchet state and
//! the outbox row commit together. Each contact's queue is FIFO and only its
//! head is in flight, which keeps envelopes in ratchet order (vodozemac only
//! keeps 40 skipped message keys). Contacts are served in parallel. What we
//! pass on for a group's members (§5.5.7) queues apart from what is our own.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use mesh_store::{ContactId, ContactState, DeliveryStatus, OutboxRow, TransferState};
use tokio::task::JoinSet;

use crate::core::{Inner, State, now_ms, send_new_card};
use crate::pass_on;
use crate::transport::{Delivery, TransportError, UNREADABLE};

/// Retry delay after `attempts` failures: `base · 2^(attempts−1)`, capped,
/// plus up to 10% jitter so many queued messages don't retry in lockstep.
pub fn backoff(attempts: u32, base: Duration, cap: Duration) -> Duration {
    let exp = attempts.saturating_sub(1).min(31);
    let delay = base.saturating_mul(1u32 << exp).min(cap);
    let mut r = [0u8; 2];
    getrandom::fill(&mut r).expect("OS random number generator failed");
    let jitter = delay.mul_f64(f64::from(u16::from_le_bytes(r)) / f64::from(u16::MAX) / 10.0);
    delay + jitter
}

/// Longest the worker sleeps: housekeeping is due by then, and a safety net.
const IDLE: Duration = Duration::from_secs(60);

pub(crate) async fn run(inner: Arc<Inner>) {
    let mut in_flight: HashSet<ContactId> = HashSet::new();
    let mut tasks: JoinSet<ContactId> = JoinSet::new();
    while !inner.is_stopping() {
        inner.flush_receipts();
        inner.housekeeping();
        let now = now_ms();
        let mut next_due = inner.expire();
        for mut head in inner.outbox_heads() {
            if in_flight.contains(&head.contact_id) {
                continue;
            }
            if head.next_attempt_ms > now {
                next_due = Some(next_due.map_or(head.next_attempt_ms, |d| d.min(head.next_attempt_ms)));
                continue;
            }
            let Some(mut route) = inner.route(&head) else { continue };
            route.direct_only = head.held;
            let mut sealed_on = None;
            if head.last_error.as_deref() == Some(UNREADABLE) {
                match inner.seal_again(&head) {
                    Ok(Some((envelope, session))) => {
                        head.envelope = envelope;
                        sealed_on = Some(session);
                        // A copy that waits in their mailbox is no use either.
                        head.held = false;
                        route.direct_only = false;
                    }
                    Ok(None) => continue, // deleted meanwhile
                    Err(e) => {
                        tracing::warn!(error = %e, seq = head.seq, "could not encrypt a message again; will retry");
                        continue;
                    }
                }
            }
            // One that is held also waits at their helper, so no hurry.
            let cap = if route.device_addrs.is_empty() || head.held {
                inner.config.retry_cap
            } else {
                inner.config.retry_cap.min(inner.config.retry_cap_onion)
            };
            let no_mailbox = route.mailboxes.is_empty();
            in_flight.insert(head.contact_id);
            let inner = inner.clone();
            tasks.spawn(async move {
                let contact = head.contact_id;
                let round = inner.retry_round.load(Ordering::Relaxed);
                let result = inner.transport.send(route, head.envelope.clone()).await;
                // The network changed meanwhile: failing on the old one is no
                // reason to wait long.
                let cap = if inner.retry_round.load(Ordering::Relaxed) == round { cap } else { inner.config.retry_base };
                inner.on_send_result(&head, sealed_on.as_deref(), result, cap, no_mailbox);
                contact
            });
        }
        let sleep = next_due.map_or(IDLE, |due| Duration::from_millis(due.saturating_sub(now)).min(IDLE));
        tokio::select! {
            _ = inner.wake.notified() => {}
            Some(done) = tasks.join_next(), if !tasks.is_empty() => {
                if let Ok(contact) = done {
                    in_flight.remove(&contact);
                } else {
                    // A send task panicked; we can't tell whose, so recheck all.
                    in_flight.clear();
                    tasks.abort_all();
                }
            }
            _ = tokio::time::sleep(sleep) => {}
        }
    }
    tasks.abort_all();
}

impl Inner {
    /// Apply a transport result to the outbox and the message status. `cap`
    /// is the longest to wait before the next try, `sealed_on` the session
    /// that [`Self::seal_again`] used, if it was needed. With `no_mailbox` only
    /// their phone could have taken it.
    fn on_send_result(
        &self,
        row: &OutboxRow,
        sealed_on: Option<&str>,
        result: Result<Delivery, TransportError>,
        cap: Duration,
        no_mailbox: bool,
    ) {
        let now = now_ms();
        let too_old = Duration::from_millis(now.saturating_sub(row.created_ms)) >= self.config.max_age;
        // A media manifest that didn't go over a direct connection: the
        // recipient may not reach us for the chunks, so copy them to their
        // mailbox chunk store too (§8.3 step 2). Not for a mailbox of whoever
        // passes it on.
        let needs_upload = !row.held
            && row.member.is_none()
            && matches!(result, Ok(Delivery::Mailbox | Delivery::IntermittentMailbox | Delivery::Relayed));
        // Hold the lock until the status event is out, so it is ordered
        // with every other change (a receipt's `Delivered` can't overtake
        // our `Sent`).
        let mut st = self.lock();
        let outcome = match result {
            // As in a mailbox: somebody has it for them.
            Ok(Delivery::Direct | Delivery::Relayed) if row.member.is_some() => Outcome::Done(DeliveryStatus::Mailbox),
            Ok(Delivery::Direct | Delivery::Relayed) => Outcome::Done(DeliveryStatus::Sent),
            Ok(Delivery::Mailbox) => Outcome::Done(DeliveryStatus::Mailbox),
            Ok(Delivery::IntermittentMailbox) => {
                // §7.6.6: it may sit on an unplugged phone; keep trying directly.
                let delay = backoff(1, self.config.retry_base, cap);
                Outcome::Held(now + delay.as_millis() as u64)
            }
            // Their phone came back from a backup, say, without the session
            // this was sealed for. A message is still here to be sealed again.
            // Anything else must not hold up what is behind it.
            Ok(Delivery::Unreadable) if row.message_id.is_none() || row.group.is_some() || too_old => {
                Outcome::Fail(UNREADABLE.into())
            }
            Ok(Delivery::Unreadable) => {
                // At once, as they may have opened a new session already. If it
                // was sealed on the one we'd use again, that takes until they
                // do (`retry_contact_now`).
                let ours = st.store.db().sending_session(row.contact_id).ok().flatten().map(|s| s.session_id);
                let again = sealed_on.is_some() && sealed_on == ours.as_deref();
                let delay = if again { backoff(row.attempts + 1, self.config.retry_base, cap) } else { Duration::ZERO };
                Outcome::Retry(now + delay.as_millis() as u64, UNREADABLE.into())
            }
            Err(TransportError::Rejected(e)) => Outcome::Fail(e),
            Err(TransportError::Unreachable(e)) => {
                if too_old {
                    Outcome::Fail(format!("expired: {e}"))
                } else {
                    let delay = backoff(row.attempts + 1, self.config.retry_base, cap);
                    Outcome::Retry(now + delay.as_millis() as u64, e)
                }
            }
        };
        let State { store, me, groups } = &mut *st;
        // Our own group traffic, straight to the member it is for.
        let to_member = row.group.is_some() && row.member.is_none() && row.passed_from.is_none();
        if to_member && matches!(outcome, Outcome::Done(DeliveryStatus::Sent)) {
            groups.missed.remove(&row.contact_id);
        }
        // Not at once: a phone often is back after one try.
        let try_others = to_member
            && !row.held
            && no_mailbox
            && matches!(outcome, Outcome::Retry(..))
            && (row.attempts > 0 || groups.missed.contains(&row.contact_id));
        let mut copied = false;
        let changed = store.write(|db| {
            // Not from `row`: it may have changed while this was on its way.
            let new_card = db.outbox_entry(row.seq)?.is_some_and(|e| e.outdated);
            match &outcome {
                Outcome::Retry(at, e) => {
                    db.outbox_retry_later(row.seq, *at, e)?;
                    if try_others && let Some(me) = me.as_mut() {
                        match db.savepoint(|db| pass_on::try_others(db, me, row)) {
                            Ok(done) => copied = done,
                            Err(e) => tracing::info!(error = %e, "could not give a copy to another member"),
                        }
                    }
                    return Ok(None);
                }
                Outcome::Held(at) => db.outbox_hold(row.seq, *at)?,
                Outcome::Done(_) | Outcome::Fail(_) => {
                    if !db.outbox_remove(row.seq)? {
                        return Ok(None); // a receipt or block already removed it
                    }
                }
            }
            if new_card
                && let Some(me) = me.as_mut()
                && let Some(c) = db.contact(row.contact_id)?
                && c.state == ContactState::Accepted
                && let Err(e) = db.savepoint(|db| send_new_card(db, me, &c))
            {
                tracing::info!(error = %e, contact = c.id, "could not queue our new card");
            }
            if let Some(original) = row.copy_of {
                match &outcome {
                    Outcome::Fail(_) if db.outbox_copy_lost(original)? => return Ok(None), // still being tried
                    Outcome::Done(_) => {
                        db.outbox_remove(original)?;
                    }
                    _ => {}
                }
            }
            let to = match &outcome {
                Outcome::Done(s) => *s,
                Outcome::Held(_) => DeliveryStatus::Mailbox,
                Outcome::Fail(e) => {
                    tracing::info!(seq = row.seq, error = %e, "giving up on envelope");
                    DeliveryStatus::Failed
                }
                Outcome::Retry(..) => unreachable!("handled above"),
            };
            let Some(id) = &row.message_id else { return Ok(None) };
            if needs_upload
                && let Some(m) = db.media(id)?
                && m.outgoing
                && m.upload == TransferState::Idle
            {
                db.set_upload(id, TransferState::Pending)?;
            }
            if to != DeliveryStatus::Failed {
                crate::changes::leaves(db, id, now)?;
            }
            Ok::<_, crate::CoreError>(db.advance_status(id, row.recipient(), to)?.map(|s| (*id, s)))
        });
        match changed {
            // Our group messages have no single contact (§5.5.7).
            Ok(Some((id, status))) => self.emit_status(id, if row.group.is_some() { 0 } else { row.contact_id }, status),
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "outbox store operation failed"),
        }
        if copied {
            groups.missed.insert(row.contact_id);
        }
        drop(st);
        if needs_upload {
            self.media_wake.notify_one();
        }
    }
}

enum Outcome {
    Done(DeliveryStatus),
    /// Deposited at an intermittent mailbox: status Mailbox, entry kept.
    Held(u64),
    Retry(u64, String),
    Fail(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_from_base_to_cap() {
        let base = Duration::from_secs(30);
        let cap = Duration::from_secs(3600);
        let expect = [30, 60, 120, 240, 480, 960, 1920, 3600, 3600];
        for (i, secs) in expect.into_iter().enumerate() {
            let d = backoff(i as u32 + 1, base, cap);
            let lo = Duration::from_secs(secs);
            assert!(d >= lo && d <= lo + lo / 10, "attempt {}: {d:?}", i + 1);
        }
        assert!(backoff(u32::MAX, base, cap) <= cap + cap / 10);
        assert!(backoff(0, base, cap) >= base);
    }
}
