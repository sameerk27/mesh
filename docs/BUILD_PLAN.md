# Mesh Build Plan

Based on: [PROTOCOL.md](PROTOCOL.md) v0.1 and the 14-screen mockup canvas.
Rule: each phase ends with a demo that runs. Don't start the next phase until that demo passes.

## 0. Decisions needed before Phase 1

| # | Decision | Default if no answer |
|---|---|---|
| D1 | Crypto library | vodozemac (Apache-2.0) |
| D2 | Distribution | F-Droid/APK first, Google Play later |
| D3 | Who hosts the first 2 nodes | Two small VPSs, 1 vCPU / 1 GB each |
| D4 | Minimum Android version | API 26 (Android 8.0) |
| D5 | Helper mode: suggested at onboarding, or Settings only (P8) | Suggested once in Chats after the first contact, off until accepted |
| D6 | Helper phones relay traffic, or hold mail only (P8) | Relay only when reachable, `friends` scope |
| D7 | Default scope of a dedicated node (P8) | `friends` |
| D8 | Group crypto: Megolm (vodozemac, already used) or MLS (`openmls`) (P9) | Megolm over pairwise Olm (§5.5.1) |
| D9 | Largest group (P9) | 50 members: fan-out costs N−1 envelopes per message, and the roster must fit in one 64 KiB payload |
| D10 | Can group members who aren't contacts find each other's IP for direct delivery? (P9) | No: no locator secret in group cards; they reach each other through mailboxes |
| D11 | Who may add members (P9) | Admins only; any member may leave |
| D12 | Do new members see messages from before they joined? (P9) | No |
| D13 | Group media through mailboxes (P9) | Upload once to the sender's own mailbox, read by token (small `mesh-node` change); per-member upload up to 5 MB only when no node supports it |
| D14 | Read receipts in groups (P9) | Delivered and read receipts, sent only to the author; a Settings switch turns read receipts off |

## 1. Toolchain (one-time setup)

- Rust stable with targets `aarch64-linux-android`, `armv7-linux-androideabi`, `x86_64-linux-android`
- `cargo-ndk`, Android Studio, NDK r27+, JDK 17
- `protoc` (only if using prost-build; otherwise use the vendored build)
- SQLCipher's OpenSSL is built from source (`bundled-sqlcipher-vendored-openssl`). Linux and the Android NDK need only `perl` and `make`. Windows needs a native Perl (Strawberry Perl), because Git's MSYS Perl is rejected; point `OPENSSL_SRC_PERL` at it in the git-ignored `.cargo/config.toml`. The first build compiles OpenSSL (about 30 minutes on Windows); later builds reuse it.
- CI: GitHub Actions running `cargo test`, `cargo clippy -D warnings`, and the Android `assembleDebug` build

## 2. Repository layout

```
mesh/
  Cargo.toml              # workspace
  crates/
    mesh-proto/           # .proto + prost
    mesh-crypto/          # card, seal, media AEAD, vodozemac wrapper
    mesh-store/           # SQLCipher (rusqlite bundled-sqlcipher)
    mesh-net/             # libp2p swarm + /mesh/* protocols
    mesh-core/            # pipeline, outbox, events, public API
    mesh-ffi/             # UniFFI
    mesh-cli/             # test client
    mesh-node/            # community node
  android/                # Kotlin + Compose app
  docs/
```

## 3. Phases

Sizes: S = 1–2 days, M = 3–5 days, L = 1–2 weeks (one developer).

### P1 · Crypto core (M1) · L
| Task | Crate | Size |
|---|---|---|
| Protobuf schemas from §4.2, §5.3, §5.4, §6.3, §8.2 | mesh-proto | S |
| Identity: IK and DK generation, DK certificate signed by IK | mesh-crypto | S |
| ContactCard: sign, verify, encode `MESH1:` Base45 | mesh-crypto | S |
| Olm wrapper: account, outbound and inbound sessions, pickling | mesh-crypto | M |
| Sealed-sender Envelope seal and open | mesh-crypto | S |
| Payload padding buckets | mesh-crypto | S |
| Media chunk AEAD, BLAKE3 IDs, manifest | mesh-crypto | M |
| Safety number (60 digits) | mesh-crypto | S |

**Done when:** `cargo test` passes round-trip tests for card, session, envelope and media, plus tamper tests (a flipped byte must fail). Coverage of `mesh-crypto` is at least 85%.

### P2 · Storage + core pipeline · M
| Task | Size |
|---|---|
| SQLCipher schema: identity, contacts, sessions, messages, outbox, chunks, nodes | S |
| Migrations (refinery or a hand-rolled `user_version`) | S |
| Outbox state machine: queued → sent → mailbox → delivered → read / failed | M |
| Event bus (tokio broadcast) for the FFI callback | S |

**Done when:** an in-memory test sends 1,000 messages between two cores over a fake transport, with no losses and no duplicates.

### P3 · Network + node + CLI (M2) · L
| Task | Crate | Size |
|---|---|---|
| Swarm: QUIC, TCP+Noise+Yamux, identify, ping, mDNS | mesh-net | S |
| Kademlia `/mesh/kad/1.0.0`: client mode on phones, server mode on nodes | mesh-net | S |
| AutoNAT v2, relay v2 client, DCUtR | mesh-net | M |
| Locator records: derive key, publish, look up, verify signature | mesh-net | M |
| `/mesh/msg`, `/mesh/chunk` request-response | mesh-net | M |
| Mailbox server: register, inbox, deposit, list, fetch, delete, quotas, TTL (SQLite) | mesh-node | L |
| `/mesh/keys` one-time-key bundles | mesh-node | S |
| Relay server with limits of 10 min / 8 MiB | mesh-node | S |
| Delivery algorithm from §6.4 | mesh-core | M |
| CLI: `init`, `card`, `add`, `send`, `listen`, `nodes` | mesh-cli | S |
| Dockerfile and systemd unit for the node | mesh-node | S |

**Done when:** two laptops on different networks (one on a phone hotspot) exchange text through one VPS node, covering all three paths: direct, relay and mailbox. Use `--force-relay` and `--force-mailbox` flags to test each path.

### P4 · Android app, text only (M3) · L
| Task | Screens | Size |
|---|---|---|
| UniFFI bindings + Gradle task running cargo-ndk | — | M |
| Keystore-wrapped DB key, passed to `MeshCore.open` | — | S |
| Compose theme (colours and type from the canvas) | all | S |
| Onboarding / create identity | 1 | S |
| Chats list + connection strip | 2 | S |
| Conversation (text, ticks, mailbox notice) | 3, 11 | M |
| My QR + scan (CameraX + ML Kit or ZXing) | 4, 7 | M |
| Contact request flow | 8 | S |
| Contacts list + contact info + block | 9, 12 | S |
| Safety number | 5 | S |
| Foreground service while the app is open, plus a ConnectivityManager hook | — | S |

**Done when:** two phones on mobile data from different carriers add each other by QR and chat. Messages still arrive after one phone is switched off and back on.

### P5 · Media (M4) · L
| Task | Screens | Size |
|---|---|---|
| Image pipeline: strip EXIF, 2048 px, WebP 80 | 10 | S |
| Video pipeline: Media3 Transformer, 720p H.264 | 10 | M |
| Chunk transfer: 8 in flight, resume, progress events | 3 | M |
| Mailbox chunk store with deposit token | node | M |
| Media viewer + auto-download rules | 3, 6 | S |

**Done when:** a 50 MB video sends directly, and a 20 MB video sends through the mailbox. Switching from Wi-Fi to LTE mid-transfer resumes without starting over.

### P6 · Wake-up (M5) · M
| Task | Screens | Size |
|---|---|---|
| UnifiedPush connector; node POSTs an empty push on deposit | 13 | M |
| WorkManager 15-minute fallback | 13 | S |
| `specialUse` always-on mode | 13 | S |
| Notifications with the hidden-preview option | 14 | S |

**Done when:** with the app swiped away, a message shows a notification within 60 seconds through UnifiedPush (ntfy).

### P7 · Hardening (M6) · L — see [P7_DEMO.md](P7_DEMO.md)
| Task | Size |
|---|---|
| App lock (BiometricPrompt) + auto-lock timer (screen 14) | S |
| Encrypted backup: Argon2id + export/import (screen 14) | M |
| `cargo fuzz` on every protobuf decoder and on envelope open | M |
| Rate limits and abuse tests on the node | S |
| Network screen with live stats + add node by QR (screen 6) | S |
| External crypto review (booked, not in-house) | — |

**Done when:** fuzzers run for 24 hours with no crash, and all items in the threat model (§11) are checked off or listed as accepted.

### P8 · Phone nodes (M7) · L — see [PROTOCOL.md §7.6](PROTOCOL.md) and [P8_DEMO.md](P8_DEMO.md)
Goal: the network keeps working when nobody runs a server. Decide D5–D7 first.

| Task | Crate / area | Size |
|---|---|---|
| Protobuf: `FriendProof` in `MbxRegister`, `MailboxRef.availability`, `NodePairing`, `/mesh/admin` request and response | mesh-proto | S |
| Reachability: `libp2p-upnp` port mapping, AutoNAT-confirmed status, Kademlia `set_mode` client ↔ server on each change | mesh-net | M |
| Relay reservations limited to an allowlist of PeerIds | mesh-net | S |
| `friends` / `open` scope: check `FriendProof` against the allowlist on Register | mesh-node | S |
| `/mesh/admin/1.0.0`: pair once with `pair_secret`, then IK-signed allowlist push, stats, scope, unpair | mesh-node | M |
| Embeddable node: start and stop on an existing runtime, own `node.key`, phone quota profiles, survives being killed (WAL) | mesh-node | S |
| Mailbox choice by availability and uptime; direct retries continue after an intermittent-only deposit; poll every mailbox | mesh-core | M |
| Bootstrap from contacts' `node_addrs` and from cached reachable nodes before the shipped defaults | mesh-core | S |
| FFI: `start_node(mode)`, `stop_node`, `node_info` (reachability, accounts, storage), pairing QR, `pair_node(code)` | mesh-ffi | S |
| Helper mode: Settings → **Help the network**; WorkManager (charging + unmetered) starts the service, which stops when either condition ends | android | M |
| Dedicated mode: "Use this phone as a node" at first launch, status screen with pairing QR, start at boot, battery-optimisation prompt, `specialUse` service | android | M |
| Pair a node by scanning `MESHNODE2:`; choose which contacts it serves; show the node in the Network screen (6) | android | S |
| Abuse tests for the new paths: unlisted IK registers, stale `FriendProof`, unlisted relay reservation, admin replay | mesh-node, mesh-net | S |

**Done when:**
1. With **no VPS node** in either app, two phones on mobile data from different carriers add each other by QR and chat. The only node is a spare phone in dedicated mode on home Wi-Fi with UPnP. All three paths work: direct, relayed through the spare phone, and its mailbox.
2. Helper mode: Bob's phone is charging on Wi-Fi with helper mode on, and Alice uses it as a mailbox. Carol messages Alice while Alice is off; the message is held on Bob's phone and arrives when Alice comes back. If Bob unplugs first, the message arrives once Bob plugs in again or Carol's direct retry reaches Alice.
3. On a router without UPnP, the spare phone reports itself as unreachable, keeps serving mail through a relay, and stops offering relay or DHT server mode.

### P9 · Group chat (M8) · L — see [PROTOCOL.md §5.5](PROTOCOL.md)
Goal: chats with up to 50 people, no server and no new crypto library. D8–D14: defaults accepted on 2026-11-20. Start only after P8 is committed: migration v6 follows P8's v5, and P8 also changes `Nav.kt`, `Settings.kt` and the core.

| Task | Crate / area | Size |
|---|---|---|
| Protobuf: `ContactCard.features`, `Payload.group` and bodies 19–24, `Receipt.group_id`, `GroupCiphertext`, `MbxGetChunk` token fields, `MailboxResponse.features` | mesh-proto | S |
| Megolm wrapper: outbound and inbound sessions, export at current index, pickling, replay check by index | mesh-crypto | S |
| Group card sign and verify (`mesh/gcard/v1`); commit hash and signature (`mesh/gcommit/v1`); state hash | mesh-crypto | S |
| Group state machine: apply and validate commits, member-only-self rule, fork rule (smaller hash wins) with 16-state rollback, gaps and `GroupSync` | mesh-core | L |
| Migration v6: groups, members, states, commits, group inboxes, Megolm tables, pending, receipts, group-peer contact state, `group_id` columns | mesh-store | M |
| Invite, join, leave, remove, roles, rename; group peers as contacts state 3; accept pre-keys from rostered IKs | mesh-core | M |
| Send: Megolm once, seal per member, outbox fan-out to group inboxes; lazy rotation (removal, 100 messages, 7 days); `GroupKey` before the first message | mesh-core | M |
| Receive: Inner type 2, pending until the key arrives, `GroupKeyRequest`, out-of-sync detection | mesh-core | M |
| Receipts to the author only; per-member status; aggregate status | mesh-core | S |
| Group media: upload once to the sender's group inbox, token read on the node, per-member fallback ≤ 5 MB | mesh-core, mesh-node | M |
| FFI: group calls, `GroupView`, `GroupMemberView`, `MemberReceiptView`, `on_group_invite`, `on_group_changed`, `MessageView.group` | mesh-ffi | S |
| Android: groups in Chats, New group, group mode in Conversation (names, system lines, info sheet), Group info, Group invite | android | L |
| Tests: fork convergence, removed member can't decrypt, key-before-message reordering, split-view detection, token-read limits | mesh-core, mesh-node | M |

**Done when:**
1. A fake-transport test with 5 cores: everyone sends 200 messages in one group with shuffled delivery, no losses and no duplicates. Two admins commit on the same epoch and every core ends on the same `state_hash`.
2. Three phones on mobile data: Alice has Bob and Carol as contacts, but Bob and Carol aren't each other's contacts. Alice makes a group with both. All three chat, Carol's messages reach Bob through his mailbox while Bob is switched off, and an image reaches Bob from Carol's mailbox after Carol has gone offline.
3. Alice removes Carol. Carol's app shows that she was removed, and envelopes for the group captured on Carol's mailbox after that point don't decrypt with Carol's stored sessions (checked with `mesh-cli`).
4. A contact on an older build, without the groups bit, isn't offered in the member picker.

### P11 · Android review follow-ups · L — see [P11_PLAN.md](P11_PLAN.md)
Paged conversations, the video viewer pause, the node Wi-Fi lock check, retry/delete/unblock, and intent and re-authentication hardening (findings A1–A10). About 3 weeks.

### P12 · Nodes that just work · L — see [P12_PLAN.md](P12_PLAN.md)
Default nodes ship with the app, IPv6 is turned on, contacts' nodes are shown and chosen rather than taken silently, and cards stay current. Install and chat over Wi-Fi or mobile data with no setup. About 3 weeks of code, plus standing up the default nodes.

## 4. Timeline (one full-time developer)

| Phase | Weeks | Total |
|---|---|---|
| P1 | 2 | 2 |
| P2 | 1 | 3 |
| P3 | 3 | 6 |
| P4 | 3 | 9 |
| P5 | 2.5 | 11.5 |
| P6 | 1.5 | 13 |
| P7 | 2 | 15 |
| P8 | 3 | 18 |
| P9 | 3.5 | 21.5 |

Expect about 15 weeks to a beta, 18 weeks to one that works without project servers, and about 21.5 weeks with group chat. P3 is the riskiest phase (NAT traversal), so allow +2 weeks of buffer there.

## 5. Risks

| Risk | Mitigation |
|---|---|
| Hole punching fails on carrier NAT | Relay plus mailbox fallback already in the design; measure the success rate in P3 |
| UniFFI + Tokio problems on Android | Start the runtime once in `open`, and make every FFI call non-blocking |
| vodozemac API changes | Pin the version and keep the wrapper thin |
| Battery drain | Always-on mode is on by default since 2026-12-26 and can be turned off; its overnight cost is still to be measured (P13-a) |
| Google Play rejects `specialUse` | Ship on F-Droid first; Play gets the UnifiedPush-only build |
| Few home routers allow UPnP, and IPv6 inbound is firewalled (P8) | Unreachable phone nodes still serve mail through a relay; measure reachability rates in the P8 demo; project nodes stay as the fallback |
| Phone node exposes the owner's home IP (P8) | Explained on the setup screen; `friends` scope by default keeps the audience small |
| Concurrent group commits fork and confuse users (P9) | Deterministic fork rule plus a convergence test with shuffled delivery; most groups have one admin |
| Group fan-out drains battery and mailbox quota (P9) | 50-member cap, receipts to the author only, media uploaded once (D13) |

## 6. Working method to save tokens and time with Claude

- **One phase per session.** Start each session with: "Implement P<n> from docs/BUILD_PLAN.md."
- **Done criteria are the tests.** Write the tests first, then the code, and don't let tests be deleted to make a build pass.
- **Point at specific sections:** "per PROTOCOL.md §6.3" rather than re-explaining.
- **Keep CI green** before moving on, and commit after each task row.
