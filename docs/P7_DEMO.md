# P7 demo: hardening

The done-criterion from BUILD_PLAN.md P7: fuzzers run for 24 hours with no crash, and every item in the threat model (PROTOCOL.md §11) is checked off or listed as accepted.

| Task | Where | Checked by |
|---|---|---|
| App lock + auto-lock timer (screen 14) | `android/…/core/AppLock.kt`, `MainActivity.kt`, `ui/screens/Security.kt` | Manual, below |
| Encrypted backup: Argon2id, export/import (screens 1 and 14) | `mesh-crypto/src/backup.rs`, `mesh-store` `export_to`/`import_from`, `mesh-core/src/backup.rs`, FFI `export_backup`/`restore_backup` | `cargo test -p mesh-crypto -p mesh-core backup` |
| Fuzzing every protobuf decoder and envelope open | `crates/mesh-fuzz` (targets), `fuzz/` (cargo-fuzz) | `cargo test -p mesh-fuzz` in CI; 24 h run below |
| Rate limits and abuse tests on the node | `mesh-node/src/service.rs`, `mesh-net` `ConnLimits` | `cargo test -p mesh-node -p mesh-net` |
| Network screen with live stats + add node by QR (screen 6) | `ui/screens/SafetyAndNetwork.kt`, FFI `node_statuses` | Manual, below |
| External crypto review | Booked outside the team | Not code |

## 1. Fuzzing (24 hours)

The fuzz target bodies live in `crates/mesh-fuzz`, so they build on stable and CI runs each one over its valid seeds plus 3,000 seeded mutations (`tests/smoke.rs`). Set `MESH_FUZZ_ROUNDS=200000` for a longer smoke run.

| Target | Covers |
|---|---|
| `proto_decode` | 18 message types decoded from untrusted bytes, with a decode → encode → decode check |
| `envelope_open` | Envelope decode → sealed-sender open → Olm pre-key/normal decrypt → payload unpad |
| `olm_decrypt` | Olm ciphertexts straight into vodozemac (past the envelope's AEAD) |
| `payload_unpad` | Decrypted payloads |
| `contact_card_qr` | `MESH1:` QR codes and links |
| `locator_open` | DHT record values (anyone can put any bytes) |
| `media_chunk` | A contact's manifest plus a chunk from anyone |
| `mailbox_auth` | Signed node requests, one-time keys, key updates, device certificates |
| `contact_request` | A letter from the letterbox (PROTOCOL §6.7): what passes is a contact request by whoever signed its card |

The coverage-guided run needs Linux (or WSL) with nightly Rust:

```bash
rustup toolchain install nightly
cargo install cargo-fuzz
fuzz/run-all.sh            # all eight targets in parallel, 24 hours
fuzz/run-all.sh 600        # 10-minute check first
```

It seeds `fuzz/corpus/` from valid messages, limits each input to 2 GiB of memory and 10 seconds, and prints `ok` or `CRASH` per target at the end. A crash input lands in `fuzz/artifacts/<target>/`; reproduce it with `cargo +nightly fuzz run <target> <file>`, and add the input as a seed or unit test once it is fixed. Eight targets on an 8-core VPS keep one core each busy for the day.

**Status:** the targets and the stable smoke run are in place and pass. The 24-hour run has not been done yet; it is the remaining step for this done-criterion.

## 2. Node limits

`cargo test -p mesh-node` includes one abuse test per limit in PROTOCOL.md §11.1: account minting per address, signed-request flooding, the node-wide storage cap (across accounts, after deletes and after a restart), malformed inbox IDs, a flood of random inbox IDs against a bounded table, key-claim draining per address, and stale or swapped signatures. `cargo test -p mesh-net` checks the per-IP connection cap with real swarms.

New node flag: `--storage-gib` (or `MESH_NODE_STORAGE_GIB`), default 16, the disk budget for all mailboxes together.

## 3. Phones

Build and install as in docs/P4_DEMO.md.

**App lock.** Settings → Privacy → App lock. It needs a screen lock on the phone; without one, the switch explains that. Pick a time under **Lock** (immediately, 1, 5 or 30 minutes).
1. Leave Mesh for longer than the chosen time and come back: the lock screen covers everything, and the unlock prompt appears (fingerprint, face or PIN on Android 10 and later; the device PIN/pattern screen on 8 and 9).
2. Cancel the prompt: Mesh stays locked; **Unlock** asks again. Back does not get past it.
3. With the lock on, the recent-apps thumbnail is blank and screenshots are blocked.
4. With the lock on and Mesh swiped away, a message still arrives and notifies (the lock covers the screens, not the database, PROTOCOL.md §9).
5. Picking a backup file does not trigger the lock when you return.

**Backup and restore.**
1. Settings → Backup → **Create backup**. Enter a passphrase of 12 or more characters twice; optionally include photos and videos. Choose where to save (Downloads, a USB stick, a cloud folder). The line under the button confirms.
2. On a second phone, or after uninstalling and reinstalling, open Mesh. On the first screen tap **Restore from backup**, pick the file and enter the passphrase. A wrong passphrase says so and changes nothing. Mesh opens with the same identity, contacts and messages, and goes online.
3. Push wake-ups need setting up again on the new phone (Settings → Push wake-ups); the old phone's endpoint is not carried over.
4. Stop using the old phone for this identity. Once online, the restored phone renews its sessions with everyone by itself; what people wrote between the backup and then may not be readable (PROTOCOL.md §11, weakness 6).

**Network screen (6).** Each node shows a status dot and its host, plus whether the connection is direct or relayed, whether the mailbox is registered, whether it pushes, and how many of your inboxes it holds. The list refreshes every few seconds. The summary card adds the phone's network type. Removing a node asks first and says how many contacts reach you through it. **Scan a node's QR code** adds a node from the `MESHNODE1:` QR that `mesh-node` prints.

## 4. Threat model check (PROTOCOL.md §11)

| Adversary | Status after P7 |
|---|---|
| Passive network observer | Unchanged: Noise/QUIC hide content; traffic to known nodes is visible (accepted). |
| Community node operator | Learns what §11 says, nothing more. Now also limited in what it can be made to do by hostile clients (§11.1). |
| DHT participants | Locator records fuzzed (`locator_open`); signature and AEAD checked before use. |
| Contact (malicious) | Every byte a contact controls is fuzzed: envelopes, payloads, manifests, chunks, cards. |
| Someone with your card | Can message you until blocked; key-claim draining limited per inbox and per IP. |
| Push distributor | Unchanged: empty body only. |
| Stolen phone, locked | DB key in Keystore; app lock adds a UI barrier; backups are encrypted with Argon2id and leave out the Keystore key. |
| Stolen phone, unlocked / malware | Out of scope (accepted). App lock helps only if Mesh has been in the background long enough. |
| Sybil / eclipse on the DHT | Denial of service possible (accepted); forged records fail verification. |

Accepted weaknesses 1–7 are listed in PROTOCOL.md §11. The external review has to be booked outside the team; give the reviewer §5.4 (sealed sender), §9 (backup format) and §11.
