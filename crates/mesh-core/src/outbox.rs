//! The outbox worker: sends queued envelopes and drives delivery status
//! (§6.4 step 4, BUILD_PLAN.md P2).
//!
//! Envelopes are sealed when a message is queued, so the ratchet state and
//! the outbox row commit together. Each contact's queue is FIFO and only its
//! head is in flight, which keeps envelopes in ratchet order (vodozemac only
//! keeps 40 skipped message keys). Contacts are served in parallel. What we
//! pass on for a group's members (§5.5.7) queues apart from what is our own,
//! and before each round, members we don't get through to get their share of
//! copies with somebody in between ([`pass_on::hand_out`]).

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use mesh_proto::{MediaManifest, Message};
use mesh_store::{ContactId, ContactState, Db, DeliveryStatus, InviteState, MessageId, OutboxRow, TransferState};
use tokio::task::JoinSet;

use crate::core::{Inner, State, now_ms, send_new_card};
use crate::event::Event;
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
        inner.hand_out(&in_flight, now);
        for mut head in inner.outbox_heads() {
            if in_flight.contains(&head.contact_id) {
                continue;
            }
            if head.next_attempt_ms > now {
                next_due = Some(next_due.map_or(head.next_attempt_ms, |d| d.min(head.next_attempt_ms)));
                continue;
            }
            let Some(mut route) = inner.route(&head) else {
                // It waits for somebody else to take it, but not forever.
                let nowhere = Err(TransportError::Unreachable("no way to them from here".into()));
                inner.on_send_result(&head, None, nowhere, inner.config.retry_cap, false);
                continue;
            };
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
            // Somebody else has it for them, too, so no hurry.
            let cap = if route.device_addrs.is_empty() || head.held || head.copied {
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
    /// [`pass_on::hand_out`], in a transaction of its own.
    pub(crate) fn hand_out(&self, busy: &HashSet<ContactId>, now: u64) {
        let mut st = self.lock();
        let State { store, me, .. } = &mut *st;
        let Some(me) = me.as_mut() else { return };
        if let Err(e) = store.write(|db| pass_on::hand_out(db, me, busy, now)) {
            tracing::warn!(error = %e, "could not hand out copies for group members");
        }
    }

    /// Apply a transport result to the outbox and the message status. `cap`
    /// is the longest to wait before the next try, `sealed_on` the session
    /// that [`Self::seal_again`] used, if it was needed. With `no_mailbox` only
    /// their phone could have taken it.
    pub(crate) fn on_send_result(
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
        // recipient may not reach us for the chunks, so copy them to the
        // mailboxes it names too (§8.3 step 2). Nor does a member get them
        // from us whom somebody else passes it on to.
        let needs_upload = !row.held
            && match result {
                Ok(Delivery::Mailbox | Delivery::IntermittentMailbox | Delivery::Relayed) => true,
                Ok(Delivery::Direct) => row.member.is_some(),
                _ => false,
            };
        let got_through = matches!(result, Ok(d) if d != Delivery::Unreadable);
        let unreachable = matches!(result, Err(TransportError::Unreachable(_)));
        let refused = result == Err(TransportError::PassRefused);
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
            // At once, the way everything else goes: perhaps they have added
            // us meanwhile.
            Err(e @ TransportError::PassRefused) => Outcome::Retry(now, e.to_string()),
            Err(TransportError::Unreachable(e)) => {
                if too_old {
                    Outcome::Fail(format!("expired: {e}"))
                } else {
                    let delay = backoff(row.attempts + 1, self.config.retry_base, cap);
                    Outcome::Retry(now + delay.as_millis() as u64, e)
                }
            }
        };
        let State { store, me, .. } = &mut *st;
        let mut invite = None;
        let changed = store.write(|db| {
            // Our contact request (§6.7), as long as we wait for its answer.
            // Refused with the pass, it may still get there another way.
            let ours = db.invite(row.contact_id)?.filter(|i| i.request == Some(row.seq)).map(|i| i.state);
            let request = ours == Some(InviteState::OnItsWay);
            invite = match &outcome {
                Outcome::Done(_) if ours.is_some() => Some(InviteState::Delivered),
                _ if !request => None,
                Outcome::Fail(_) => Some(InviteState::Refused),
                Outcome::Retry(..) if refused => Some(InviteState::Refused),
                Outcome::Done(_) | Outcome::Retry(..) | Outcome::Held(_) => None,
            };
            if let Some(state) = invite {
                db.set_invite_state(row.contact_id, state)?;
                // They may have asked us once and removed us since. If they
                // still have us, their phone answers with their card.
                db.set_has_us(row.contact_id, false)?;
            }
            // Whether others have to pass on what is for them (§5.5.7). Not
            // after one failure: a phone often is back by the next try.
            if got_through && !request {
                db.set_missed(row.contact_id, false)?;
            } else if unreachable && no_mailbox && row.attempts > 0 {
                db.set_missed(row.contact_id, true)?;
            }
            // Not from `row`: it may have changed while this was on its way.
            let new_card = db.outbox_entry(row.seq)?.is_some_and(|e| e.outdated);
            match &outcome {
                Outcome::Retry(at, e) => {
                    db.outbox_retry_later(row.seq, *at, e)?;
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
            if let Some(original) = row.copy_of
                && let Some(entry) = db.outbox_entry(original)?
            {
                match &outcome {
                    // Whoever took it may not get through to them, unless
                    // they are on the way there. A contact's message we keep
                    // even then, until their receipt comes: they may be back
                    // before it gets to them this way.
                    Outcome::Done(_) => {
                        let sure = match me.as_ref() {
                            Some(me) => pass_on::gets_through(db, &me.ik.public(), row)?,
                            None => false,
                        };
                        let receipt_comes =
                            entry.passed_from.is_none() && entry.message_id.is_some() && is_contact(db, row)?;
                        if sure && !receipt_comes {
                            db.outbox_remove(original)?;
                        } else {
                            db.outbox_copy_taken(original, sure)?;
                        }
                    }
                    Outcome::Fail(_) if too_old => {
                        db.outbox_remove(original)?;
                    }
                    Outcome::Fail(e) => {
                        tracing::info!(error = %e, "a member in between didn't take a copy");
                        // Somebody else first, the next time.
                        db.set_missed(row.contact_id, true)?;
                        let delay = backoff(entry.attempts + 1, self.config.retry_base, cap);
                        db.outbox_copy_lost(original, now + delay.as_millis() as u64)?;
                        return Ok(None);
                    }
                    Outcome::Held(_) | Outcome::Retry(..) => {}
                }
            } else if row.group.is_some() && row.member.is_none() {
                match &outcome {
                    Outcome::Done(_) => {
                        db.outbox_drop_copies(row.seq)?;
                    }
                    // Somebody may still take the copy.
                    Outcome::Fail(_) if db.outbox_has_copy(row.seq)? => return Ok(None),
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
                && names_mailboxes(db, id)?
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
            Err(e) => {
                invite = None;
                tracing::warn!(error = %e, "outbox store operation failed");
            }
        }
        if invite.is_some() {
            let _ = self.events.send(Event::ContactChanged { contact: row.contact_id });
        }
        drop(st);
        if needs_upload {
            self.media_wake.notify_one();
        }
    }
}

/// Whether the member that `copy` is for is a contact of ours.
fn is_contact(db: &Db<'_>, copy: &OutboxRow) -> crate::Result<bool> {
    Ok(db.contact(copy.recipient())?.is_some_and(|c| c.state == ContactState::Accepted))
}

/// Whether the manifest in message `id` names a mailbox that can hold the
/// chunks. Without a node there is none to copy them to.
fn names_mailboxes(db: &Db<'_>, id: &MessageId) -> crate::Result<bool> {
    let Some(m) = db.message(id)? else { return Ok(false) };
    Ok(MediaManifest::decode(m.body.as_slice()).is_ok_and(|m| !m.sources.is_empty()))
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
