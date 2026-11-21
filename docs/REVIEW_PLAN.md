# Code Review and Remediation Plan

Review date: 2026-11-20. Scope: the whole workspace at `caea255` (Rust core, node, FFI, Android app), read against PROTOCOL.md v0.1.
Status markers: **Fixed** (on this branch, with a test), **Planned** (phase and owner TBC).

## Summary

The architecture is sound and the crypto choices are conservative: vodozemac for Olm/Megolm, sealed sender with a fresh ephemeral key per envelope, an Argon2id-wrapped backup, and SQLCipher keyed from the Android Keystore. Clippy is clean under `-D warnings`. Fuzz targets cover every untrusted decoder. Most defects are in **failure paths**: what happens when a receive fails halfway, when a restore happens, or when the disk is unhappy. Some are also places where the spec says MUST and the code doesn't yet.

## Findings

| # | Severity | Area | Finding | Status |
|---|---|---|---|---|
| R1 | High | core receive | After an Olm message decrypted, any payload-level error (bad padding, an unknown receipt kind from a newer client, a malformed `reply_to`) failed the whole transaction. The ratchet advance and a new inbound session were rolled back, and the mailbox then deleted the envelope. A new session could be lost entirely: the one-time key was already gone from the in-memory account, so the sender's later pre-key messages failed too. | **Fixed**: payload handling runs in a savepoint; the session and `seen` mark always persist; a bad payload is `Dropped`. |
| R2 | High | core receive | `create_inbound` mutates the in-memory `OlmAccount` before the intro card is verified. On a rejected envelope the DB rolled back but memory didn't, so memory and disk diverged until the next account save. The `lock()` comment ("every write is a transaction, so carrying on is safe") isn't true for in-memory `Me`/`GroupMemory`. | **Fixed**: any failed receive reloads the account from the store. |
| R3 | High | mailbox sync | `sync_account` deleted every fetched envelope whatever the error, including disk-full and SQLCipher errors. Transient local failure meant permanent message loss. | **Fixed**: store/IO/no-identity errors leave the envelope on the node and stop the batch. |
| R4 | High | backup | Restoring rolls Olm sessions back; the next send reused sending-chain positions the old phone had already used (message-key reuse; the contact also drops them as replays). This was documented but not mitigated. | **Fixed**: migration v7 adds `sessions.receive_only`. Restore marks every session receive-only, so the first send opens a fresh session with our card. |
| R5 | Medium | privacy | §6.3 requires rotating the locator secret when a contact is removed. Nothing rotates it: `block_contact` keeps LS, so a blocked contact can still find the user's current IP through the DHT. There is no remove-contact API. | **Fixed**: blocking a contact who had our card rotates LS, sends the new card to the remaining contacts, and overwrites the old records with an empty signed locator. |
| R6 | Medium | spec gaps | The fallback key never rotated (§5.2), so the key in every card ever handed out stayed valid for good. *Correction to the first review:* device, mailbox and profile changes already reach contacts as a re-sent signed card (`ContactIntro`, used by §7.6.9), and nothing yet changes the DK or display name, so the separate `DeviceUpdate`/`ProfileUpdate`/`MailboxUpdate` bodies have nothing to carry today. | **Fixed**: weekly rotation; contacts get the new card, groups an `update_card` commit, nodes the new `KeyUpdate`; one previous key is kept. DK rotation itself is still open (P10-b). |
| R7 | Medium | crypto hygiene | `curve25519_secret()` serialises the whole Olm account to JSON on **every** received envelope to pull out one key. Copies of all account secrets (identity, fallback, one-time keys) are left unzeroised on the heap, and it costs O(account size) per message. The Olm identity key is also reused for sealed-sender ECDH (cross-protocol key reuse; HKDF domain separation mitigates it, but it is not ideal). | Partly fixed: the secret is read once per loaded account and cached (x25519-dalek wipes it on drop). The one JSON copy made then is overwritten in place before it is freed. A dedicated sealing key (protocol v2) is still planned (P10-c). |
| R8 | Medium | reliability | "Held" envelopes (group traffic that arrives before its commit or intro) live only in memory for up to 1 h, after the mailbox copy is deleted. A process kill on Android loses them. Anyone holding a card can fill the 512-slot queue and evict legitimate entries. | **Fixed**: migration v8 holds envelopes (by hash) and payloads (per contact) on disk. Envelopes are released only once placed or rejected for good, and anything held is retried at start-up. The caps are 32 per sender and 1,024 overall, oldest first, kept 7 days like `group_pending`. A new contact from an intro now triggers a retry; before, a message that overtook its intro waited for an unrelated roster change. A flood of envelopes spoofing many sender IKs can still push out others, within the node's per-inbox deposit limit. |
| R9 | Medium | node | All mailbox and keys requests run synchronously on SQLite under one `std::Mutex` inside the swarm event loop (no `spawn_blocking`). One slow query stalls every peer. The quota `sum(size)` read every envelope blob, because `size` sits after `data` in the row. | Partly fixed: covering indexes `(mok, size)`. Planned (P10-e): move service calls to a blocking pool; keep per-account byte counters. |
| R10 | Medium | Android | `MeshRepository` (Keystore unwrap, SQLCipher open, migrations) is built on the main thread in `Application.onCreate`. That risks a cold-start ANR. If `DbKey.load` throws, the app crashes on every launch with no recovery screen. | Planned (P10-f) |
| R11 | Low | Android | The UI reloads whole lists on every core event (`version` bump), including transfer progress. It is fine at small scale and gets janky with groups and media. | Planned (P10-f) |
| R12 | Low | backup | The KDF parameter ceiling read from a backup file was 1 GiB of Argon2 memory, enough to get the app OOM-killed while opening a crafted file. | **Fixed**: 256 MiB ceiling. |
| R13 | Low | groups | §5.5.5 says receivers track the highest Megolm index per session and drop replays. The index is ignored; `message_id` dedup hides this for display only. | Planned (P10-d) |
| R14 | Low | core | `add_contact` on an existing *Request* contact sets Accepted without queuing the held delivery receipts that `accept_contact` sends. | Planned |
| R15 | Low | hygiene | The Kotlin `ByteArray` holding the SQLCipher key isn't wiped after use, and `DbKey` writes its temp file without fsync. *Correction:* the review also listed the store's hex key string, but `Store::init` already wipes it (`Zeroizing`). | Planned |
| R16 | Test | CI | `groups::message_before_its_key_waits_for_it` was flaky under parallel load (3 of 12 runs failed). It read the DB, which commits before events are emitted, then drained the event queue. | **Fixed**: waits for the event. 10 of 10 parallel runs passed after the fix. |
| R17 | Medium | core events | Found by CI on this branch, already on `master`: events were emitted after the state lock was released, so a message's status could reach the UI out of order (`Mailbox` then `Queued`, `Delivered` then `Sent`). The group sends even woke the outbox worker before emitting `Queued`. It reproduced in 1 of 8 runs of the 1000-message test on 2 CPUs. | **Fixed**: every transaction emits its events before releasing the lock and wakes workers afterwards; 10 of 10 runs passed on 2 CPUs. |
| R18 | Medium | store | Found by CI on this branch, already on `master`: SQLCipher adds `sqlcipher_export` while SQLite first initialises. A connection opened on another thread during that window comes up without it, so a backup export fails ("no such function: sqlcipher_export"). It reproduced 1 time in 80 runs of the core tests. | **Fixed**: the process's first open runs alone behind a `Once`; 0 failures in 200 runs. |
| R19 | High | push wake-ups | Found by CI on this branch, already on `master`: if the push endpoint changed while a mailbox `Register` was in flight (Android sets it at start-up, just as the first sync runs), the finished register marked the account registered with the old endpoint and wiped the re-register flag. The node then never learned the endpoint, so the phone was never woken by push, silently. It reproduced 2 times in 25 runs of the wake test on 2 CPUs. | **Fixed**: a register is recorded only if the endpoint it carried is still current; otherwise the account stays unregistered and another sync is triggered. 0 failures in 25 runs. |

## Remediation phases

**P10-a · Locator secret rotation (R5).** Done on this branch. Blocking an accepted contact rotates LS in the same transaction, queues our new card (`ContactIntro`) to every remaining accepted contact, and keeps the old LS until the agent has overwritten its DHT records (epochs `e−1..e+1`) with an empty, IK-signed locator. Rotation is immediate, with no grace period: contacts who haven't received the new card yet lose the direct path and use the mailbox until it arrives. That trades a little latency for not leaking the IP. Still open: a separate `remove_contact` (block covers the privacy need).

**P10-b · Key and device updates (R6).** Fallback rotation is done on this branch. Still open, size M: DK rotation (a new libp2p identity means restarting the swarm, then announcing the new DK in the card), and a user-facing rename that re-sends the card. Rotating the fallback key on every use, as well as weekly, is optional hardening.

**P10-c · Sealed-sender key handling (R7).** Caching and scrubbing are done on this branch. Still open: give cards a dedicated sealing key so the Olm identity key isn't reused for sealed sender. That is a wire change, so it goes in protocol v2 (§12) and is recorded in §13.

**P10-d · Durable held queue and Megolm replay (R8, R13).** The held queue is done on this branch. Still open: store `max_index` per inbound Megolm session and drop indexes at or below it (allowing for the out-of-order window) (R13).

**P10-e · Node concurrency (R9).** Size M. Run `Service` calls in `spawn_blocking`, keep per-account byte counters in memory (seeded at start), and add a load test with N concurrent depositors.

**P10-f · Android start-up and rendering (R10, R11).** Size M. Lazy-init `MeshRepository` off the main thread behind a splash state. Add a recovery screen on key or DB failure (restore from backup, or reset). Move to per-conversation flows instead of global reloads.

## QA run on this branch

| Check | Result |
|---|---|
| `cargo clippy --workspace --all-targets -- -D warnings` | Pass |
| `cargo test --workspace --no-fail-fast` | Pass: 180 tests, 0 failures |
| Group suite under parallel load (`--test-threads=6`, 10 runs) | Pass: 10 of 10 (it failed 3 of 12 before R16) |
| R1 and R4 regression tests with the fix reverted | Fail as expected, so the tests catch the bug |
| `cargo llvm-cov -p mesh-crypto --fail-under-lines 85` | Not run locally (tool not installed); CI runs it |
| Android `assembleDebug` | Not run locally: this environment blocks `dl.google.com` (no SDK/NDK). CI's `android` job builds the APK. |

New tests: `core::tests::an_unusable_payload_is_dropped_without_losing_the_session` (R1), the extended `backup::tests::backup_restores_identity_contacts_and_messages_under_a_new_key` (R4, end to end: the contact reads messages from both the old and the restored phone), `db::tests::savepoint_undoes_only_its_own_writes` and `db::tests::restored_sessions_are_never_used_for_sending`.
