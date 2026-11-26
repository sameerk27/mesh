# P11 · Android review follow-ups

Based on: the second Android review (2026-11-26), read against `master` at `06297fd` after PRs #5–#7.
Sizes as in [BUILD_PLAN.md](BUILD_PLAN.md): S = 1–2 days, M = 3–5 days, L = 1–2 weeks (one developer).
Status markers: **Planned**, **Fixed** (with a test or a device check), **Decision** (needs an answer first).

## Findings

| # | Severity | Area | Finding | Phase |
|---|---|---|---|---|
| A1 | High | performance | Every core event reloads the whole conversation. `messages()` and `group_messages()` have no limit (`mesh-store/src/db.rs:444`, `:491`), and every `MessageItem` carries its thumbnail (up to 8 KiB) across the FFI. Receipts, status changes, messages in other chats, and a download's progress (once a second, `MeshRepository.kt:560`) all re-copy it. The media viewer loads the whole chat to find one message (`Media.kt:350`). Contact info loads it to show the first incoming message (`Contacts.kt:161`). | P11-a |
| A2 | Medium | privacy | The video viewer never pauses: audio carries on in the background and behind the app lock. No audio focus handling either. `Media.kt:439` | P11-b |
| A3 | Medium | phone node | On API 29+ the node takes `WIFI_MODE_FULL_LOW_LATENCY`, which as we understand it only works with the app in front and the screen on, so it likely does nothing for a node. `PhoneNode.kt:61`. Not confirmed: needs a device test. | P11-c |
| A4 | Medium | product gap | A failed message can't be retried. There is no way to delete a message or a chat, or to unblock a contact (the UI says "can't be undone yet"). Nothing for these in the core or the FFI. | P11-d |
| A5 | Low–Med | stability | "Send original" decodes a photo at full size (`MediaPrep.kt:99`). A 50 MP photo is a 200 MB bitmap: out of memory on cheap phones. | P11-b |
| A6 | Low | trust | Any scan in Add contact marks the contact verified "in person", but a photographed or screenshotted QR code scans the same way. `Scan.kt:206` | P11-e (D15) |
| A7 | Low | intents | `MainActivity` is exported and acts on `EXTRA_CONTACT` from any app: another app can open a chat, which sends read receipts when the app lock is off. `MainActivity.kt:114` | P11-e |
| A8 | Low | battery | In always-connected mode `client.connection()` is polled every 4 s with no screen visible. `MeshRepository.kt:346` | P11-b |
| A9 | Low | privacy | Turning on "Hide previews" leaves notifications already showing names and text. `Notifier.kt` | P11-b |
| A10 | Low | app lock | Exporting a backup and turning the app lock off don't ask for the fingerprint or screen lock. | P11-e (D16) |

## Decisions needed

| # | Decision | Default if no answer |
|---|---|---|
| D15 | Auto-verify on scan (A6) | Keep auto-verify, but ask once on the result sheet: "Did you scan this from their phone, in person?" Yes marks verified; No adds them unverified. |
| D16 | Re-authenticate for sensitive actions (A10) | Yes, when the device has a screen lock: backup export, app lock off, Network ID rotation. |
| D17 | Largest "Send original" photo (A5) | Longest side 4096 px. Anything larger fails the 10 MB cap at WebP 100 anyway. |
| D18 | Delete scope (A4) | This phone only. The protocol has no remote delete, and the UI says so. |
| D19 | Unblock (A4) | Contact goes back to Accepted. They get our current card (the locator secret was rotated at block, R5), so they can find us again. Their old inboxes stay retired; new ones come with the card. |

## Phases

Order: P11-b and P11-e first (small and independent), P11-c in parallel (device time only), then P11-a, then P11-d. P11-d's UI uses P11-a's message window, so it goes last.

### P11-a · Paged conversations (A1) · M

**Status: done on this branch.** Rust is tested here; the Kotlin half is built by CI and hasn't been checked on a device yet. Two changes from the task list below:
- The once-a-second `refresh()` during a transfer stays. A transfer that fails part-way may not send any event, and with paging a reload costs only the loaded window.
- The speed check is a query-plan test (`pages_are_index_range_scans`: an index range, no temporary sort) instead of a timing assertion, which would be flaky in CI.

| Task | Area | Size |
|---|---|---|
| `messages_page(contact, before: Option<(sent_at_ms, id)>, limit)` and the group variant: `ORDER BY sent_at_ms DESC, id DESC LIMIT ?`, on the existing `messages_by_conversation` and `messages_by_group` indexes. No migration. | mesh-store | S |
| `first_incoming(contact)` for contact info. `message(id)` already exists (`db.rs:437`). | mesh-store | S |
| Core and FFI: `messages_page`, `group_messages_page`, `message(id)`, `first_incoming`. The old full-list calls stay for `mesh-cli` only. | mesh-core, mesh-ffi | S |
| Thumbnails leave `MediaItem`: add `has_thumbnail: bool` and a `thumbnail(id) -> Vec<u8>` call. Kotlin keeps a decoded `LruCache` keyed by message id. | mesh-ffi, android | S |
| `ChatWindow` in Kotlin: holds the loaded messages (latest 50, plus older pages loaded on scroll). Updates by event instead of reloading: `onMessage` inserts, `onStatus(id)` and a finished transfer fetch `message(id)`, `onResync` and `onGroupChanged` reload the window. Progress comes from `repo.transfers` only, so remove the once-a-second `refresh()` from `onTransferProgress`. | android | M |
| Move Conversation, group Conversation, the media viewer (`message(id)`) and contact info (`first_incoming`) onto it. | android | S |
| Tests: page order with equal `sent_at_ms` (tie on `id`), no gap or duplicate across page boundaries, group pages exclude 1:1 messages. A core test with 5,000 messages: one page < 5 ms. | mesh-store, mesh-core | S |

**Done when:**
1. The store and core tests pass, and `cargo clippy --workspace --all-targets -- -D warnings` is clean.
2. On a device, a chat with 5,000 messages (1,000 with media, seeded with `mesh-cli`) opens in under 300 ms. Scrolling to the top loads older pages without jumps, and a burst of 50 receipts doesn't stall typing.
3. During a 50 MB download, the progress ring moves smoothly and the conversation isn't reloaded (check with a log line in the loader).

### P11-b · Small Android fixes (A2, A5, A8, A9) · S

**Status: done on this branch** with the defaults D15–D17. CI builds it; the device checks below haven't been run yet.

| Task | File | Size |
|---|---|---|
| A2: pause the player on `ON_STOP` (lifecycle observer in `VideoPlayer`) and whenever `repo.lock.locked` is true. `setAudioAttributes(…, handleAudioFocus = true)` and `setHandleAudioBecomingNoisy(true)`. | `ui/screens/Media.kt` | S |
| A5: decode "original" photos at most D17 px on the longest side (default 4096), not `Int.MAX_VALUE`. Update the dialog text ("full resolution up to 4096 px"). | `core/MediaPrep.kt`, `ui/screens/Media.kt` | S |
| A8: run the connection poller only while `uiVisible`. `MeshApp`'s process `onStart`/`onStop` start and stop it. Screens that need it already read `repo.connection`. | `core/MeshRepository.kt`, `MeshApp.kt` | S |
| A9: when "Hide previews" is turned on, cancel every active chat and request notification. Use `NotificationManager.activeNotifications` with the ID ranges, because the in-memory `lines` map is lost after a process restart. | `core/Notifier.kt`, `ui/screens/Settings.kt` | S |

**Done when (device):**
1. Play a video, press Home: the audio stops. Play again, let the app lock: the audio stops and is still paused after unlocking.
2. "Send original" with a 50 MP photo on a 3 GB-RAM phone: it sends, with no crash.
3. Always-connected on, screen off for 30 minutes: no `connection()` calls in logcat.
4. With two chat notifications showing, turn on "Hide previews": both disappear.

### P11-c · Node Wi-Fi lock (A3) · S (device time)

**Status: ready to run.** Debug builds take the lock mode from `files/wifi_lock`, written with `adb shell run-as`, so the test needs no rebuild. The node logs the lock it took (tag `MeshLocks`). The steps and results table are in [P8_DEMO.md §4](P8_DEMO.md).

Verify before changing code.

| Task | Size |
|---|---|
| Test matrix: one API 29–33 phone and one API 34+ phone as a dedicated node, screen off, on the charger, 30 minutes. For each of `LOW_LATENCY`, `HIGH_PERF` and no Wi-Fi lock, log inbound connection failures from `mesh-cli` every 30 s. | S |
| Pick the lock per API level from the results. If none helps on 34+, say so in [P8_DEMO.md](P8_DEMO.md) and on the node setup screen (keep the screen on, or use Ethernet or a relay). | S |

**Done when:** the results table is in P8_DEMO.md, and `Locks` takes the lock that measured best on each API level.

### P11-d · Retry, delete, unblock (A4) · M

**Status: done on this branch**, with the defaults D18 and D19. The Rust side is tested here; CI builds the Kotlin, and it hasn't been checked on a device. Changes from the task list below:
- **Group retry is on the message info sheet**, as "Send again to N members". A group message's bubble shows the best status any member reached, so a copy that failed for some members doesn't show there. The retry is a fresh Megolm encryption under the current session, sent only to the failed members still in the group, with the same message ID.
- **No `MessageDeleted` event.** Deleting only ever starts from this phone, so the app reloads after the call. The `ChatWindow` falls back to a fresh page if its oldest message is gone.
- **Deleting a message also drops its unsent envelope.** Olm handles the gap: the receiver skips that message key.

| Task | Area | Size |
|---|---|---|
| `resend(message_id)`: outgoing and `Failed` only. Explicit `Failed → Queued` in the store (`can_advance_to` correctly forbids it for receipts, so add a separate path), and a fresh envelope from the stored body: the old one was removed from the outbox when it failed (`outbox.rs:117`). Groups: re-send only to members whose status is `Failed`. Media: re-send the manifest, re-upload the chunks if they are still in the store, otherwise refuse with a clear error. | mesh-store, mesh-core | M |
| `delete_message(id)` and `delete_chat(contact)`: local only (D18). Remove media chunks, receipts and `group_status` rows, and the outbox entry if it hasn't been sent yet. | mesh-store, mesh-core | S |
| `unblock_contact(id)`: per D19. Back to Accepted, queue our current card (`ContactIntro`), re-push phone-node allowlists. | mesh-core | S |
| FFI calls for all of the above. A `MessageDeleted` event, so other screens drop the message. | mesh-ffi | S |
| Android: long-press a message (Copy, Retry when failed, Delete), "Delete chat" in contact and group info, "Unblock" in contact info. Confirm before deleting. Replace "This can't be undone yet" with the real choice. | android | M |
| Tests: resend after a forced failure reaches the contact exactly once (fake transport); a deleted message's chunks are gone from the DB; after unblock both sides can message again, and the unblocked contact can find our locator. | mesh-core | S |

**Done when:** the tests pass. On two phones: block, unblock and chat again. Force a failure (flight mode past the retry cap), retry, and the message arrives once.

### P11-e · Intents and re-authentication (A6, A7, A10) · S

**Status: done on this branch** with the defaults D15–D17. CI builds it; the device checks below haven't been run yet.

| Task | File | Size |
|---|---|---|
| A7: add a non-exported `<activity-alias>` (`.OpenChat`) targeting `MainActivity`. Notifications use the alias, and `openFrom` acts on `EXTRA_CONTACT` only when `intent.component` is the alias. Other apps can't start a non-exported alias, so the launcher entry can't be used to open a chat. | `AndroidManifest.xml`, `MainActivity.kt`, `core/Notifier.kt` | S |
| A10 (D16): a shared `confirmUser(reason)` built on the existing `BiometricPrompt` / `KeyguardManager` path. Called before backup export, turning the app lock off, and rotating the Network ID. Skipped when the device has no screen lock. | `MainActivity.kt`, `ui/screens/Security.kt`, `ui/screens/Settings.kt` | S |
| A6 (D15): the "in person?" question on the Added sheet. `addContact(code, verified)` already takes the flag. | `ui/screens/Scan.kt` | S |

**Done when:**
1. `adb shell am start -n <pkg>/org.mesh.android.MainActivity --el org.mesh.android.CONTACT 1` opens the app on Chats, not the chat. A notification tap still opens the chat.
2. Backup export and turning the lock off each ask for the fingerprint or PIN first. Cancelling changes nothing.
3. Answering "No" on the scan sheet leaves the contact unverified.

## Timeline (one developer)

| Phase | Days | Depends on |
|---|---|---|
| P11-b | 2 | none |
| P11-e | 2 | D15, D16 |
| P11-c | 1 + device time | two test phones |
| P11-a | 5 | none |
| P11-d | 5 | P11-a (message window), D18, D19 |

About 3 weeks in total. P11-b and P11-e can go out as one PR this week. P11-a and P11-d get a PR each.

## Second pass: screens the first review skimmed (2026-11-26)

Groups, Chats, Contacts, Settings, the phone-node screens and Safety/Network were read in full. No high-severity issues. The group screens guard against double taps and warn before joining. Group peers never appear as contacts. The safety number is only offered as matching when there is one to compare.

| # | Severity | Finding | Status |
|---|---|---|---|
| A11 | Medium | Switching a paired node to "Open to anyone" was a single tap with no confirmation. It exposes the owner's home IP address and storage to the whole network. | **Fixed**: asks first and says so. |
| A12 | Low | Unblocking a contact request that was blocked makes them a contact and sends our card (D19), which in effect accepts a request the user never accepted. | **Fixed**: Unblock confirms and says what it does. |
| A13 | Low | Removing a node ignored errors, so a failed removal looked like it worked. Unpair closed its dialog even on failure, hiding the error. | **Fixed**: both errors are shown. |
| A14 | Low | The battery-exemption prompt (helper mode) leaves the app without telling the app lock, so with "Immediately" the user is locked out on return. | **Fixed**: `leavingOnPurpose()` first. |
| A15 | Low | The spare phone shows its pairing QR code until someone pairs. The first phone to scan it, even from a photo, gets admin of the node. | **Fixed** with the D20 default: the code shows only after a tap, and hides again after 5 minutes. |
| A16 | Low | "Stop being a node" on the spare phone needs no authentication: anyone holding it can stop the node. | **Fixed** with the D21 default: it asks for the phone's screen lock first, as A10 does. A phone without a screen lock has nothing to check against. |

## Not covered by this review

Groups, Chats, Contacts, Settings, the phone-node screens and Safety/Network were only skimmed, so a pass over them should come before beta. There are no Android unit or instrumented tests (`android/app/src/` has only `main`). Adding a `test/` source set for `ChatWindow` (P11-a) and `AppLock` timing would be a cheap start.
