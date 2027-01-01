# Mesh Protocol Specification

**Status:** Draft v0.1, for review. Nothing here is implemented yet.
**Date:** 2026-11-17
**Scope:** 1:1 messaging (text, images, video) between Android phones over the internet with no central server. Group chat is drafted in §5.5 (P9); local BLE mesh comes later (§13).

Words in **MUST / SHOULD / MAY** follow RFC 2119.

---

## 1. Goals and non-goals

### Goals

1. **No accounts.** A user is a keypair made on the device. No phone number, no email.
2. **No central server.** Any infrastructure is a *community node*: one open-source binary that anyone can run. Nodes only ever handle ciphertext, and users choose which nodes they rely on.
3. **End-to-end encryption with forward secrecy**, including for messages waiting on a node while the recipient is offline.
4. **Works on mobile data**, behind carrier-grade NAT, with the recipient's phone switched off.
5. **Media works**: images and video up to sensible size caps, resumable, and verifiable chunk by chunk.
6. **Reuses audited crypto.** We don't write our own ratchet.

### Non-goals (v1)

- Anonymity against a global network observer. Use Tor or a VPN if you need that; §11 lists what leaks.
- Multi-device sync, voice and video calls. (Group chats were a v1 non-goal; they are now drafted for P9 in §5.5.)
- iOS. The Rust core is portable, but v1 targets Android only.
- Hiding the fact that someone uses Mesh.

---

## 2. Terminology

| Term | Meaning |
|---|---|
| **Identity key (IK)** | Long-term Ed25519 keypair. *Is* the user. Never leaves the device. |
| **Device key (DK)** | Ed25519 keypair the libp2p transport uses. Its public half is the libp2p `PeerId`. Signed by IK and rotatable. |
| **Contact card** | Signed bundle shared by QR code: IK public key, a prekey, a locator secret, and mailbox details. |
| **Session** | An Olm (Double Ratchet) session between two identities. |
| **Envelope** | The outer, network-visible unit: an encrypted session message plus routing data. |
| **Community node** | Anything running `mesh-node`: a server, or a phone in helper or dedicated mode (§7.6). It can act as DHT bootstrap, relay, and mailbox. |
| **Phone node** | `mesh-node` embedded in the Android app (§7.6). |
| **Mailbox** | A store-and-forward inbox on a community node that holds envelopes for an offline user. |
| **Locator record** | An encrypted DHT record saying where a user's device can be reached right now. |

---

## 3. Architecture

```
┌──────────────── Android app ────────────────┐
│ Kotlin + Jetpack Compose UI                  │
│ Foreground service · UnifiedPush receiver    │
│ Android Keystore (wraps the DB key)          │
├──────────── UniFFI boundary ────────────────┤
│ mesh-core (Rust)                             │
│  identity · contacts · sessions (vodozemac)  │
│  envelopes · media chunker · SQLCipher store │
│  libp2p swarm: QUIC/TCP, Kademlia, relay,    │
│  DCUtR, AutoNAT, Mesh protocols              │
└──────────────────────────────────────────────┘
                 │  QUIC / TCP+Noise
┌──────────────── mesh-node (Rust) ───────────┐
│ same libp2p stack + Kademlia server mode     │
│ circuit relay v2 server · mailbox service    │
│ optional UnifiedPush wake-up sender          │
└──────────────────────────────────────────────┘
```

Crates (one Cargo workspace):

| Crate | Purpose |
|---|---|
| `mesh-proto` | Protobuf schemas (prost) and wire types |
| `mesh-crypto` | Identity, cards, sealing, and media encryption; wraps vodozemac |
| `mesh-net` | libp2p behaviours and the Mesh protocol handlers |
| `mesh-core` | Store, the send/receive pipeline, and the public API |
| `mesh-ffi` | UniFFI bindings for Kotlin |
| `mesh-cli` | Desktop test client |
| `mesh-node` | Community node binary |

---

## 4. Identity and contacts

### 4.1 Keys held by each user

| Key | Algorithm | Purpose | Rotation |
|---|---|---|---|
| IK | Ed25519 | Root identity; signs everything else | Never (a new IK means a new identity) |
| DK | Ed25519 | libp2p PeerId and transport authentication | On demand and on reinstall; announced to contacts |
| Olm identity keys | Curve25519 + Ed25519 (vodozemac `Account`) | Session establishment | Never; bound to IK by signature |
| One-time keys / fallback key | Curve25519 | Olm session establishment | One-time keys are used once; the fallback key rotates weekly |
| Locator secret (LS) | 32 random bytes | Derives and encrypts DHT locator records (§6.3) | When a contact is removed |
| Mailbox owner key (MOK) | Ed25519, one per mailbox | Authenticates the user to a mailbox without revealing IK | On mailbox change |

**Why DK and IK are separate:** the PeerId is visible to every DHT node and relay the phone talks to. If the PeerId *were* the identity, any relay could link a user's IP history to their identity forever. With a separate DK, the user can rotate DK to break that link. Contacts follow the rotation because the new DK arrives in our re-sent `ContactCard` (a `ContactIntro`, signed by IK) and groups get an `update_card` commit; until then, contacts find the new DK in our locator (§6.3), which IK also signs. A separate `DeviceUpdate` body isn't needed. Rotation is on demand (Settings → Network ID): the app restarts networking on the new key and re-pushes its paired nodes' allowlists. A contact's app re-pushes its phone nodes' allowlists when our new card arrives, so their `friends`-scope nodes accept the new DK from then on; mail never depends on it, because mailboxes authenticate by IK.

### 4.2 Contact card

```protobuf
message ContactCard {
  uint32 version = 1;              // = 1
  bytes  identity_key = 2;         // IK public, 32 bytes
  string display_name = 3;         // optional, user-chosen, ≤ 64 bytes UTF-8
  bytes  device_key = 4;           // current DK public
  bytes  olm_curve25519 = 5;       // vodozemac Account identity key
  bytes  olm_ed25519 = 6;
  bytes  fallback_key = 7;         // Curve25519, so a first message needs no prekey server
  bytes  locator_secret = 8;       // LS, 32 bytes
  repeated MailboxRef mailboxes = 9;  // up to 3; may be empty only with device_addrs
  uint64 issued_at = 10;           // unix seconds
  uint32 features = 11;            // bit 0: groups (§5.5); bit 1: changes (§5.6)
  repeated string device_addrs = 12;  // up to 2 onion addresses of the phone itself (§6.6)
  bytes  invite_pass = 13;         // 16 bytes or empty; only in a code, next to device_addrs (§6.7)
}
message MailboxRef {
  repeated string node_addrs = 1;  // multiaddrs of the community node
  bytes  inbox_id = 2;             // 32 bytes, unique to this contact (§7.2)
}
message SignedContactCard {
  bytes card = 1;                  // serialized ContactCard
  bytes signature = 2;             // Ed25519(IK, "mesh/card/v1" || card)
}
```

**QR encoding:** `MESH1:` followed by Base45 of `SignedContactCard`, in QR alphanumeric mode. Expected size is about 400–600 bytes, which fits a version 15–20 QR at error-correction level M.

**In a message:** `MESH1-` followed by Base32 (RFC 4648, no padding) of the same `SignedContactCard`. Base45 has spaces, `*` and `.` in it, which other apps change: they join double spaces, take `**` for bold or make a link. Letters and digits arrive as they were sent, and the code is only about 7% longer. Whoever adds a contact may paste the whole message: the app takes the first `MESH1-` code in it, or else the first `MESH1:` one.

**Two ways to add a contact:**
- **In person (recommended):** each person scans the other's QR. Both sides then hold full cards and can message straight away.
- **One-way or remote:** Alice sends her card as a `MESH1-` code in a message over another channel. Bob adds it, and his first message carries his own card (§5.3). Alice sees a "new contact request" and must accept it before anything is shown. Accepting sends Bob her card, so that he knows. Through Tor alone (§6.6) the request goes into her letterbox, with the invite pass from her code (§6.7). The card is a capability: anyone holding it can message Alice's mailbox inbox, so the app warns before a card is shared remotely.

### 4.3 Verification

**Safety number:** 60 decimal digits made from `SHA-512(sorted(IK_a, IK_b))`, shown together with a QR. Scanning in person marks the contact *verified*. If IK changes for an existing contact, the contact is blocked until the user re-verifies. (Normally this can't happen, because a new IK is a new identity.)

---

## 5. End-to-end encryption

### 5.1 Library choice

We use **vodozemac**, Matrix's Rust implementation of Olm (an X3DH-style handshake plus the Double Ratchet). It is Apache-2.0 licensed and was audited by Least Authority in 2022.

Alternatives we rejected:
- **libsignal:** best in class, but AGPL-3.0, which would force the whole app to be AGPL. Revisit if that's acceptable to you, since it also offers PQXDH.
- **Writing our own:** no.

### 5.2 Session setup

1. When Bob adds Alice, he has her `olm_curve25519` and `fallback_key` from her card.
2. Bob creates an outbound Olm session with `Account::create_outbound_session(alice_identity, alice_fallback_key)`.
3. Bob's first message is an Olm *pre-key message*. Alice creates the inbound session from it.
4. Every later message is a normal ratchet message.

**Fallback keys versus one-time keys:** cards are static, so they can't carry fresh one-time keys. A fallback key works but has weaker replay protection for the very first message. To compensate, each mailbox also hosts an **optional key-bundle endpoint** (§7.4), where Alice uploads up to 50 one-time keys signed by IK. Bob SHOULD try to fetch one first and use the card's fallback key only if that fails. Alice rotates her fallback key **weekly** (P10). The new key reaches contacts in a fresh `ContactIntro` card over their Olm sessions, reaches each group as an `update_card` commit that keeps her group inboxes, and reaches her mailbox nodes in the `KeyUpdate` sent with every key upload. vodozemac keeps the previous fallback key, so a card stays usable for one more week. A card two rotations old (8–14 days) only works if a one-time key can still be claimed. Rotating on every use, rather than weekly, is left for later: a weekly rotation already bounds how long a fallback key is exposed.

**Post-quantum:** out of scope for v1. When vodozemac or a suitable licence for libsignal PQXDH is available, we'll add a hybrid handshake as protocol version 2.

### 5.3 Plaintext payloads

This is everything inside the ratchet:

```protobuf
message Payload {
  bytes  message_id = 1;           // 16 random bytes
  uint64 sent_at_ms = 2;           // sender clock, used for display only
  optional bytes reply_to = 3;
  uint32 expire_after_s = 5;       // §5.6: disappears after this long; 0 = never
  Mentions mentions = 6;           // §5.5.13: whom a group message means
  oneof body {
    Text          text = 10;
    MediaManifest media = 11;      // §8
    Receipt       receipt = 12;    // delivered / read, lists message_ids
    ProfileUpdate profile = 13;    // the sender's photo (§5.6)
    DeviceUpdate  device = 14;     // new DK, signed by IK
    KeyUpdate     keys = 15;       // new fallback key, signed by IK
    MailboxUpdate mailbox = 16;    // new MailboxRef list for this contact
    ContactIntro  intro = 17;      // sender's SignedContactCard (first contact)
    Typing        typing = 18;     // ephemeral: only over a live connection, never stored
    Reaction      reaction = 25;   // §5.6
    Edit          edit = 26;
    Delete        delete = 27;
    ChatTimer     timer = 28;
  }
  bytes padding = 99;              // see below
}
```

**Padding:** the serialized Payload is padded to the next bucket of 256 B, 1 KiB, 4 KiB, or 16 KiB, so ciphertext length doesn't reveal message length. The maximum Payload is 64 KiB. Anything bigger goes in a media manifest. Only a `GroupForward` (§5.5.7) may be larger, as it holds a whole envelope: it is padded to 128 KiB when it doesn't fit in 64.

**Ordering and deduplication:** receivers deduplicate by `message_id`. Conversations are displayed in `(sent_at_ms, message_id)` order, with a "sent earlier" marker when a message arrives more than 5 minutes out of order.

### 5.4 Envelope (network-visible)

```protobuf
message Envelope {
  uint32 version = 1;              // = 1
  bytes  sealed = 2;               // see below
}
```

`sealed` is **sealed-sender**:
`XChaCha20-Poly1305(key = HKDF(ECDH(ephemeral, recipient_olm_curve25519)), plaintext = Inner)`, with the ephemeral public key prepended. In other words, a fresh ephemeral sender key is used for every envelope.

```protobuf
message Inner {
  bytes sender_identity_key = 1;
  uint32 olm_message_type = 2;     // 0 = pre-key, 1 = normal, 2 = Megolm group message (§5.5.6)
  bytes olm_ciphertext = 3;
}
```

The result is that a mailbox or relay sees only *an inbox ID, a size bucket, and a time*. It never learns who sent the envelope, and it can't link two envelopes from the same sender to each other through their content. Nor does the connection tell it: the sender makes that under a throwaway key, not its DK (§7.2). The mailbox does see the IP address the connection comes from, unless that is through Tor.

### 5.5 Group chats (P9, draft for review)

**Why.** Groups are the most-asked-for feature after media, and §13 left the choice of Megolm or MLS open. This section picks one and fits groups onto what already exists: pairwise Olm sessions, sealed envelopes, the outbox, mailboxes and the chunk store. Decisions D8–D14 in BUILD_PLAN.md are settled: the defaults were accepted on 2026-11-20.

#### 5.5.1 Crypto: Megolm over pairwise Olm

| | Megolm (vodozemac) | MLS (`openmls`) |
|---|---|---|
| New dependency | None: `vodozemac::megolm` is already in the tree, and was in the 2022 audit | `openmls` plus its crypto provider and storage traits |
| Needs ordered commits | No. Each sender's key goes out over Olm whenever it changes | **Yes.** Every member must process commits in one agreed order. That normally needs a delivery service, which we don't have; with members offline for days, forks are routine |
| Offline members | Fine: a key share is just one more Olm message in their mailbox | A member who misses a commit can't decrypt anything later until it catches up |
| Forward secrecy | Per sender session: receivers can't go back before the index they were given | Per epoch, stronger |
| Post-compromise security | Only when the sender rotates (§5.5.5) | Built in, on every commit |
| Cost per message | One Megolm encryption, then N−1 sealed envelopes (fan-out) | One encryption, but still N−1 deposits here, because mailboxes are per user |
| Group size | Fan-out cost grows with N; fine to about 50 | Scales to thousands, which we can't deliver anyway |

**Choice: Megolm**, each member holding one outbound session and sharing its key with every other member over the existing pairwise Olm sessions (the "sender keys" design of Signal and Matrix). MLS's main win, post-compromise security, depends on an ordering service that a serverless design doesn't have, and its other win, scaling, doesn't help when every message is fanned out per mailbox anyway. Revisit MLS when there's multi-device (§13) or a group size above 50 (D9).

#### 5.5.2 Group identity and roster

- A group is a random 16-byte **`group_id`** chosen by its creator.
- Its **state** is: `group_id`, `epoch` (u64, starts at 0), `name` (≤ 64 bytes), an optional avatar (a `MediaManifest`), the members, and `parent_hash`. Each member is `{identity_key, role, card, joined_epoch}`. Roles are **admin** and **member**; the creator starts as the only admin.
- Every member is reached through a **group card**: a normal `ContactCard` with an **empty `locator_secret`** and **one fresh inbox ID per group** on each of the member's mailboxes, signed for that group. It never carries `device_addrs` (§6.6), and receivers refuse one that does. A member who uses no mailbox has a card without any; other members then write to them through somebody in between (§5.5.7):
  `SignedGroupCard.signature = Ed25519(IK, "mesh/gcard/v1" || group_id || card)`.
  Binding the card to `group_id` stops an admin from replaying a member's card into another group. One inbox per group (not per member) keeps a group card the same for everyone, and leaving the group simply deletes that inbox (§7.2).
- **State hash.** `state_hash = BLAKE3("mesh/gstate/v1" || group_id || u64_be(epoch) || lp(name) || lp(avatar) || u32_be(n) || for each member in IK order: IK || u8(role) || BLAKE3(card) || u64_be(joined_epoch) || parent_hash)`, with `lp` as in §7.6.9. It's defined on these fields, not on protobuf bytes, so every client computes the same value.
- **Members who aren't contacts.** Two members may never have scanned each other's QR codes. Each holds the other only as a **group peer**: a contacts row with a new state 3 that the Contacts screen doesn't list and the P8 allowlist doesn't include. They get an Olm session from the group card (fallback key, or a one-time key claimed with the group inbox ID, §7.4), so the whole 1:1 pipeline is reused. An incoming pre-key message from an IK that is in one of our rosters is accepted as that group peer without a contact request. A group peer who later swaps QR codes in person becomes a normal contact (state 1) in place.
- **Without a locator secret**, non-contacts can't find each other's IP (D10). Traffic between them goes through mailboxes, through a member in between (§5.5.7), or directly only over a connection that already exists (§6.4 step 1, e.g. on the same LAN through mDNS). Contacts use the full §6.4 path as now.
- Members' group cards say whether they support groups: `ContactCard.features` (new field 11), bit 0 = groups. The app only offers contacts with that bit in the member picker. **Bit 2** says that the app passes envelopes on (§5.5.7) and takes a group card without a mailbox. Apps from before refuse such a card, and with it every later commit. So nobody makes a commit or an invite, or accepts one, that would put such a card and an app without bit 2 in the same group.

#### 5.5.3 Membership changes (commits)

Every change is a **`GroupCommit`** from epoch `e` to `e+1`, signed by its author and fanned out over pairwise Olm to every member of both the old and the new state (so a removed member learns it was removed).

```
commit_hash = BLAKE3(GroupCommit with signature empty)
signature   = Ed25519(author IK, "mesh/gcommit/v1" || commit_hash)
```

A receiver applies a commit only if all of these hold:
1. `epoch` = its current epoch + 1, and `parent_hash` = its current `state_hash`. A commit from further ahead waits (up to 64 per group) while the receiver asks the author for the missing ones with `GroupSync`.
2. The author is a member at the parent epoch.
3. An **admin** may make any change. A **member** may only change its own entry: leave, or replace its own card (new mailboxes, DK or fallback key).
4. Every added card verifies under its IK and names this `group_id`; the group stays within the size cap (D9); at least one admin remains. The last admin can only leave in a commit that also promotes someone.
5. The `state_hash` in the commit equals the hash of the state after applying it.

Changes: `add` (a member with its signed group card), `remove`, `set_role`, `name`, `avatar`, `update_card`.

**Concurrent commits.** There is no server to order them, so two admins (or an admin and a leaving member) may both commit on epoch `e`. Rule: **the commit with the smaller `commit_hash` wins.** A client that applied the loser rolls back to `e` (it keeps the last 16 states), applies the winner, and drops anything built on the loser. Messages that wait for somebody whom the loser had added stay in the queue, as that change is mostly made again at once. If the loser was its own commit, it re-issues whatever changes are still valid as `e+1`. Rollback never un-rotates a Megolm session (§5.5.5): rotating too often is harmless. A client further off catches up with `GroupSync`: whoever it asks sends the first 32 commits it lacks, as far as they still have all of them (they keep 64) and they fit in one payload. If there are more, an admin adds a snapshot. A client that got further but not all the way asks again.

**Snapshots prove nothing by themselves.** The hash and the card signatures in one hold for any roster that somebody puts together from cards they have. So a snapshot in a `GroupSync` is taken only from someone who is an admin **in the state the receiver has**, and still is one in the snapshot; anybody else's is dropped. An admin could make all of those changes with commits anyway. The receiver then does what the commits would have made it do (§5.5.4 step 7, §5.5.5), and writes a system line for each difference, without saying who made it. So a member can't catch up any more once the commits it lacks are gone and none of the others who were an admin then is one now. Then an admin has to remove them, they have to leave the group on their own phone, and the admin invites them again. An invite to a group that the receiver is in changes nothing by itself, as anybody can write one, but if it is from a later epoch, the app tells the user in the chat what to do.

**Split views.** A malicious admin could send different commits to different members. Every group message carries the sender's `(epoch, state_hash)` (`GroupRef`, §5.5.6). A receiver at the same epoch with a different hash, or at a higher epoch than the sender for more than an hour, sends the sender a `GroupSync`; if the conflict stays after syncing, the app shows "this group is out of sync" with the admin whose commit differs. No silent winner.

#### 5.5.4 Create, invite, join, leave, remove

1. **Create.** The creator makes epoch 0 holding only itself as admin, and a group inbox on each of its mailboxes, if it has any. Without one it needs an onion address (§6.6), or nobody could reach it.
2. **Invite** (admins only, D11). The admin sends each invitee, over their pairwise Olm session, a `GroupInvite` holding a `GroupSnapshot` (the full current state) and who added each member (§5.5.7). An admin can only invite its own contacts, because it needs an Olm session with them. The invitee checks the snapshot's `state_hash` and every card signature.
3. The invitee's app shows the invite like a contact request (§4.2): group name, who invited them, and **every member's name**, since joining shows its IK, name and mailboxes to all of them. Nothing is created until the user accepts. Joining never happens automatically.
4. **Accept.** The invitee makes its group inboxes and group card and returns a `GroupJoin { accept, card }` to the inviting admin. Declining sends `accept = false` with no card. If the answer got lost, the admin can invite them again: an app that is still waiting to be added answers a second invite from the same admin, or from another admin it knows, by itself.
5. **Add.** The admin commits `add`. Every member that applies it starts an Olm session with the new member if it has none, and sends it the **current** key of its outbound Megolm session (§5.5.5). The new member can therefore read from that point on, not earlier (D12).
6. **Leave.** A member commits its own removal, fans it out, deletes its group inboxes once the commit has gone out, and drops its Megolm sessions for the group. History stays on the phone unless the user deletes it.
7. **Remove.** An admin commits `remove`. Every member that applies it stops sending to the removed member, marks its own outbound session for rotation, and from then on **drops** group messages from that IK. Messages it sent before the removal but that arrive afterwards are lost for that receiver. Accepting them would let a removed member keep posting with backdated epochs.
8. Group commits and invites are system lines in the conversation ("Alice added Bob", "Carol left"), so a member added by a rogue admin is always visible.

#### 5.5.5 Megolm sessions and rotation

- Each member keeps **one outbound Megolm session per group**. Its key goes to every other member in a pairwise **`GroupKey`** (`group_id`, `session_id`, the vodozemac `SessionKey` exported at the current index, and the sender's epoch).
- A member **rotates** (new outbound session, `GroupKey` to every current member) before its next send after any of these: a member was removed or left, whether by a commit, in a snapshot, or because the change that added them lost a fork; its own group card changed; 100 messages on the session; 7 days since the session started. Adding a member doesn't need a rotation: the newcomer gets the key at the current index.
- Rotation is lazy (at the next send), so a quiet member costs nothing.
- **Receiving keys.** A `GroupKey` is accepted only over an Olm session with an IK that is in the roster, and is stored against `(group_id, sender IK, session_id)`. That binds the Megolm signing key to the sender, which sealed sender alone does not do (§5.4).
- **Order.** The `GroupKey` and the first message under a new session are queued for each member in that order in the same per-contact outbox FIFO (§6.4), so they normally arrive in order. If a message arrives first, it waits in `group_pending` (at most 7 days and 1,000 envelopes per group), and the receiver may send the sender one `GroupKeyRequest` per session per hour. The sender answers only with the key at the index it originally shared with that member, recorded in `megolm_shares`.
- **Old inbound sessions** are kept for 30 days after the sender rotates, for late messages, then deleted. Receivers record **every Megolm index opened** per session (migration v9, `megolm_seen`) and drop a second copy of an index as a replay. A high-water mark would also drop real messages, because fan-out delivers them out of order.

#### 5.5.6 Group messages on the wire

A group message is a normal `Payload` (§5.3) with `group` set, padded to the same buckets, encrypted **once** with the sender's outbound Megolm session, then **sealed separately for each member** (§5.4) with a new `Inner.olm_message_type` value:

| `olm_message_type` | `olm_ciphertext` holds |
|---|---|
| 0, 1 | Olm, as now |
| **2** | a serialized `GroupCiphertext { group_id, session_id, ciphertext /* vodozemac MegolmMessage */ }` |

Old clients reject type 2, and they can't be in groups anyway (they have no `features` bit). Control traffic stays pairwise Olm: `GroupInvite`, `GroupJoin`, `GroupCommit`, `GroupKey`, `GroupKeyRequest`, `GroupSync`, `GroupForward`, and receipts.

Additions to `mesh.proto` (fields only added, §12):

```protobuf
message ContactCard {
  // … fields 1–10 as in §4.2
  uint32 features = 11;              // bit 0: groups (§5.5)
}

message Payload {
  // … fields as in §5.3
  GroupRef group = 4;                // set on every Megolm-encrypted payload
  oneof body {
    // … 10–18 as in §5.3
    GroupInvite     group_invite = 19;
    GroupJoin       group_join = 20;
    GroupCommit     group_commit = 21;
    GroupKey        group_key = 22;
    GroupKeyRequest group_key_request = 23;
    GroupSync       group_sync = 24;
  }
}

message Receipt {
  // … fields 1–2 as now
  bytes group_id = 3;                // set for receipts of group messages
}

message GroupRef {
  bytes  group_id = 1;               // 16 bytes
  uint64 epoch = 2;                  // the sender's view
  bytes  state_hash = 3;
}

message GroupCiphertext {            // Inner.olm_ciphertext when olm_message_type = 2
  bytes group_id = 1;
  bytes session_id = 2;
  bytes ciphertext = 3;              // vodozemac MegolmMessage
}

enum GroupRole {
  GROUP_ROLE_UNSPECIFIED = 0;
  GROUP_ROLE_MEMBER = 1;
  GROUP_ROLE_ADMIN = 2;
}

message SignedGroupCard {
  bytes card = 1;                    // serialized ContactCard, locator_secret empty
  bytes group_id = 2;
  bytes signature = 3;               // Ed25519(IK, "mesh/gcard/v1" || group_id || card)
}

message GroupMember {
  bytes  identity_key = 1;
  GroupRole role = 2;
  SignedGroupCard card = 3;
  uint64 joined_epoch = 4;
}

message GroupSnapshot {
  bytes  group_id = 1;
  uint64 epoch = 2;
  string name = 3;
  MediaManifest avatar = 4;          // optional
  repeated GroupMember members = 5;  // sorted by identity_key
  bytes  parent_hash = 6;
  bytes  state_hash = 7;
}

message GroupInvite {
  GroupSnapshot state = 1;
  repeated GroupAdder adders = 2;    // of the members in `state` (§5.5.7)
}

message GroupAdder {
  bytes identity_key = 1;
  bytes added_by = 2;
}

message GroupForward {               // Payload.group_forward = 29
  bytes  group_id = 1;
  bytes  to = 2;                     // the member's IK
  bytes  envelope = 3;               // serialized Envelope, sealed for them
  uint32 hops = 4;                   // how many more members may take it on
}

message GroupJoin {
  bytes  group_id = 1;
  bool   accept = 2;
  SignedGroupCard card = 3;          // only when accept
  uint64 invite_epoch = 4;           // the snapshot's epoch
}

message GroupChange {
  oneof change {
    GroupMember     add = 1;
    bytes           remove = 2;      // identity_key
    GroupRoleChange set_role = 3;
    string          name = 4;
    MediaManifest   avatar = 5;
    SignedGroupCard update_card = 6; // the author's own card
  }
}
message GroupRoleChange {
  bytes identity_key = 1;
  GroupRole role = 2;
}

message GroupCommit {
  bytes  group_id = 1;
  uint64 epoch = 2;                  // parent epoch + 1
  bytes  parent_hash = 3;
  repeated GroupChange changes = 4;
  bytes  author = 5;                 // IK
  uint64 created_at_ms = 6;
  bytes  state_hash = 7;             // after applying
  bytes  signature = 8;              // Ed25519(author, "mesh/gcommit/v1" || commit_hash)
}

message GroupKey {
  bytes  group_id = 1;
  bytes  session_id = 2;
  bytes  session_key = 3;            // vodozemac SessionKey (signed by the Megolm key)
  uint64 epoch = 4;
}

message GroupKeyRequest {
  bytes group_id = 1;
  bytes session_id = 2;
}

// Request: have_epoch only. Answer: the first commits after have_epoch if the
// sender still has them, and an admin's snapshot if that isn't all.
message GroupSync {
  bytes  group_id = 1;
  uint64 have_epoch = 2;
  repeated GroupCommit commits = 3;
  GroupSnapshot snapshot = 4;
  repeated GroupAdder adders = 5;    // with a snapshot
}
```

**Size.** A Payload is at most 64 KiB (§5.3), and a `GroupSnapshot` carries every member's card (about 650 bytes each). That is one reason for the 50-member cap (D9): 50 cards fit in about 33 KiB with room for the rest.

#### 5.5.7 Delivery, status and receipts

- **Fan-out.** Sending to a group of N writes N−1 outbox rows, one per other member, with the same `message_id`. Each goes through §6.4 and the P8 rules (§7.6.9) unchanged, except that the deposit goes to that member's **group inbox** for this group, picked from their group card (a new `outbox.group_id` column says which). Pairwise group control traffic goes the same way.
- **Without a node (P13-e).** A phone lets in only its owner's contacts (§6.6), and not every member is one. What is for a member we have no way to, neither as a contact nor through a mailbox, goes to a **member in between**: the envelope, already sealed for the member it is for, travels inside a pairwise `GroupForward`. That covers everything in a group: messages, keys, commits and receipts.
  - **Who is in between.** An admin can only add their own contacts, so whoever added a member can reach them. Every phone notes the author of each `add` commit, and learns the earlier ones from `GroupInvite` and `GroupSync`. We ask, in this order: who added the member, who added that one, and so on; who added us; any admin. It has to be somebody in the roster whose app has bit 2, and whom we reach ourselves. A wrong `GroupAdder` only makes us ask somebody else.
  - **What they do.** They pass the envelope on as it is to a contact, or wrap it again for the next one, at most 3 times and never back. Both the sender and the receiver must be in the group, or in one of its last 16 states, so that a removed member still hears of it. They keep at most 16 MiB for each member and 64 MiB in all, and drop the rest. What they pass on waits in queues of its own and goes after their own messages.
  - **Copies.** The outbox always keeps the envelope for the member itself, and whoever is in between gets a copy. The original goes once somebody has taken a copy who is *on the way*: one of those who added the member, that one, and so on, up to us or to somebody we came to the group through in the same manner. Each of them has the next one as a contact. Any other admin may have no way to the member, so after they took a copy, somebody on the way gets one too, and until then we keep the original. At most 4 copies of ours wait for the same phone at a time, and 4 for each member we pass on for, so that what we write to its owner doesn't wait behind many more. When we can't get through to them twice in a row, their copies go to the next one who can help.
  - **When a contact can't be reached.** They may be offline, or have deleted us. After two failed tries in a row, whatever those were for, a member in between gets a copy of what waits for them in the group. We go on trying to deliver our messages directly until their receipt comes, as whoever took the copy may drop it, or be gone; and everything else (changes, commits, keys, receipts) until somebody on the way has it. Whichever arrives second is dropped as a duplicate (§5.4). An invite and the answer to one always go directly: only members pass on, and only between members.
  - **When nobody is in between,** messages wait. Group info shows it, and that adding each other as contacts helps.
- **Status.** A copy that a member in between has counts as deposited, not as sent. An outgoing group message shows the lowest status across members ("sent" once every member's copy has an ACK or a deposit), and its info sheet lists each member's status.
- **Receipts** go **only to the author**, pairwise over Olm, as a `Receipt` with `group_id` set, not to the whole group. That's N−1 receipts per message instead of (N−1)². Read receipts are sent in groups too (D14), unless the user turned them off; that switch covers 1:1 chats as well, and `DELIVERED` receipts are always sent. While it is off, the user isn't shown others' either: a `READ` that arrives counts as `DELIVERED`.
- **Typing** isn't sent in groups in P9. In a 1:1 chat it goes only over a connection that is already open, only when nothing else is queued for that contact, and is never queued, deposited or stored. The user can turn it off, which also hides what others send. A receiver forgets it after a few seconds or when a message arrives.
- **Blocking** a group peer drops their group messages and stops our fan-out to them, but doesn't remove them from the roster; only an admin can do that.
- **Muting** a group is local (no notifications); leaving is the only way to stop the traffic.

#### 5.5.8 Media in groups

The manifest (§8.2) goes inside the Megolm payload, so the chunks are encrypted once with one `file_key` for everyone.

1. **Direct:** each member fetches chunks from the sender over `/mesh/chunk`, as now. Chunk IDs are unguessable, so the sender serves them to any peer that asks.
2. **Via mailbox (D13).** Uploading every chunk to every member's mailbox would cost N−1 times the file. Instead the sender uploads **once, to its own mailbox**, under its own group inbox (`PutChunk` already accepts the sender's own inbox ID). Members then read with a new **token read**: `MbxGetChunk` gains `inbox_id = 2` and `token = 3`, where `token = HMAC-SHA256(inbox_id, "mesh/chunk-read" || chunk_id)`. The node serves a chunk without a MOK signature only if the chunk was put under that inbox and the token checks. The manifest's `sources` list the sender's mailboxes and its group inbox. Chunks expire with the normal 7-day chunk TTL; the sender can't know when everyone has fetched them.
3. **Older nodes** don't know the token read. A node that supports it says so in `MailboxResponse.features` (new field 7, bit 0) on Register. If none of the sender's mailboxes does, the sender falls back to uploading to each member's group inbox, and only for files up to 5 MB; larger files go direct only.
4. The mailbox video cap (25 MB, §8.1) applies to groups too.
5. **Without a node,** a member who isn't the sender's contact asks up to 3 members in between (§5.5.7) who are its own contacts, over `/mesh/chunk`. They have the chunks once they loaded the photo themselves.

#### 5.5.9 Storage (migration v6)

v6 comes after P8's v5, so P9 starts only once P8 is committed.

| Change | Purpose |
|---|---|
| `groups (id, group_id UNIQUE, name, avatar, epoch, state_hash, parent_hash, state /* 0 invited, 1 joined, 2 left, 3 removed */, muted, created_at)` | One row per group, including pending invites |
| `group_members (group_id → groups, identity_key, contact_id → contacts, role, card, joined_epoch, PK(group_id, identity_key))` | Current roster; `contact_id` points at a contact or group-peer row |
| `group_states (group_id, epoch, state_hash, snapshot, PK(group_id, epoch))` | The last 16 states, for fork rollback and `GroupSync` |
| `group_commits (group_id, epoch, commit_hash, commit, applied)` | The last 64 commits, and commits waiting for a gap to fill |
| `group_inboxes (group_id, inbox_id, node_id)` | Our own group inboxes; deleted on leave |
| `megolm_outbound (group_id PK, session_id, pickle, created_ms, sent_count, rotate)` | Our sending session |
| `megolm_shares (group_id, session_id, member_ik, first_index)` | Which index each member was given (answers to `GroupKeyRequest`) |
| `megolm_inbound (group_id, sender_ik, session_id, pickle, received_ms, retired_ms)` | Others' sessions; the indexes opened are in `megolm_seen` (v9), which goes with its session |
| `group_pending (hash PK, group_id, sender_ik, session_id, inner, received_ms)` | Messages waiting for their key |
| `group_receipts (message_id, member_ik, kind, at_ms)` | Per-member status of our group messages |
| `contacts.state` value 3 = group peer | Members we reach only through a group |
| `group_adders (group_ref, identity_key, added_by)`, v12 | Who added whom (§5.5.7) |
| `outbox.member`, `outbox.passed_from`, `outbox.copy_of` (nullable), v12 | Whom an envelope is for in the end, who gave it to us to pass on, and the entry it is a copy of |
| `outbox.hops`, `contacts.missed`, v12 | How many more members may take it on, and whether we couldn't reach this contact lately (§5.5.7) |
| `outbox.unsure`, v12 | Whether only somebody has taken a copy who may have no way to the member (§5.5.7) |
| `messages.mentions`, `groups.tell_mentions`, v15 | Whom a message means, as serialized `Mentions`, and whether that is told though the group is muted (§5.5.13) |
| `contacts.nickname`, v16 | What the user calls a contact, if not by the name in their card (§9) |
| `messages.group_id`, `messages.sender_ik`, `outbox.group_id` (nullable) | Group conversations; for an outgoing group message `contact_id` is the first other member at send time and `sender_ik` is NULL |

Keeping `messages.contact_id` NOT NULL avoids rebuilding the `messages` table, which SQLite can't change in place without switching foreign keys off (and `chunks`/`media` cascade from it).

#### 5.5.10 Core and FFI

Core (`mesh-core`), mirroring the 1:1 calls:

```rust
fn create_group(&self, name: &str, members: &[ContactId]) -> Result<GroupId>;  // epoch 0, then invites
fn invite_to_group(&self, group: GroupId, members: &[ContactId]) -> Result<()>;
fn accept_group_invite(&self, group: GroupId) -> Result<()>;
fn decline_group_invite(&self, group: GroupId) -> Result<()>;
fn leave_group(&self, group: GroupId) -> Result<()>;
fn remove_group_member(&self, group: GroupId, member: &IdentityKey) -> Result<()>;
fn set_group_role(&self, group: GroupId, member: &IdentityKey, role: GroupRole) -> Result<()>;
fn rename_group(&self, group: GroupId, name: &str) -> Result<()>;
fn send_group_text(&self, group: GroupId, text: &str, reply_to: Option<MessageId>) -> Result<MessageId>;
fn send_group_media(&self, group: GroupId, prepared_path: &str, mime: &str) -> Result<MessageId>;
fn mark_group_read(&self, group: GroupId, up_to: MessageId) -> Result<()>;
fn groups(&self) -> Result<Vec<GroupView>>;
fn group_members(&self, group: GroupId) -> Result<Vec<GroupMemberView>>;
fn group_messages(&self, group: GroupId) -> Result<Vec<MessageView>>;
fn message_receipts(&self, id: MessageId) -> Result<Vec<MemberReceiptView>>;
```

New events: `GroupInvite(GroupView)`, `GroupChanged(GroupId)` (roster, name, role, out-of-sync). `MessageView` gains `group: Option<GroupId>` and `sender_name`. The FFI exports the same calls on `MeshCore` and adds `on_group_invite` and `on_group_changed` to `EventListener`.

#### 5.5.11 Android screens

- **Chats:** groups sit in the same list as 1:1 chats, with a group avatar and the last sender's name.
- **New group:** pick contacts with the groups bit, then a name; the chat opens at once and shows "waiting for Bob and Carol to join".
- **Group conversation:** `Conversation.kt` in group mode: sender names on incoming bubbles, system lines for commits, a per-message info sheet with each member's status.
- **Group info:** members with roles and "not a contact" markers, who passes our messages on to them or that nobody can, add, remove, make admin, rename, mute, leave.
- **Group invite:** like the contact request screen, listing every member before the user joins.

#### 5.5.12 Limits we accept

- No post-compromise security within a sender session: whoever steals a member's inbound sessions reads that sender's later messages until it rotates (≤ 100 messages or 7 days, and on every removal).
- Members learn of a removal at different times. Until a member applies the commit, it keeps sending to the removed member with its old session.
- A removed member still knows the other members' group inbox IDs and can deposit junk there. Receivers drop it unread (the sender isn't in the roster). A member who is bothered can rotate its group inbox with an `update_card` commit.
- Concurrent commits fork briefly. The losing change is redone automatically, but users may see a change appear, vanish and reappear.
- A member in between learns who in the group writes to whom, when, and the size bucket. They can't read it, but they can drop it; the sender then sees no "delivered".
- Without a node, a message waits until the sender's phone, one in between and the receiver's have been online in turn. If the only member in between leaves, the others have to add each other.
- An envelope that its receiver can't open, for example after a restore, isn't reported back through a member in between. The receiver asks for the key or the missing commits instead.
- Mailbox operators who host several members of one group see deposits land in their inboxes within seconds of each other and can guess that those inboxes belong to one group.

#### 5.5.13 Mentions

```protobuf
message Mentions { repeated Mention members = 1; }   // ≤ 50, in order, not overlapping
message Mention {
  bytes  identity_key = 1;   // the member's IK
  uint32 start = 2;          // of the "@", in bytes of UTF-8
  uint32 length = 3;         // with the "@", ≤ 128 bytes
}
```

A text, a photo's caption or an edit in a group can mean members: "@" and their name. The name is part of the text, so an app that doesn't know this field shows the same words. `Payload.mentions` says which pieces of the text stand for whom.

- **It goes inside the Megolm payload,** like the text. Only members can read who is meant, and they know every member's IK from the roster already.
- **Who counts.** The sender's app names only members of the group, and never the sender. A receiver leaves out a mention that doesn't fit the text (not starting with "@", cutting a letter in half, overlapping the one before, with a line break) and keeps the message. The words are the sender's choice: a modified app can write "@Bob" and mean Carol. So a tap on a name shows who is behind the IK, by the name the receiver knows them by.
- **While writing,** whoever was picked from the list stays meant, whatever is written behind the name: otherwise somebody called "Bob can you" would catch "@Bob can you help?". A name that was typed by hand, or that stands in a draft opened again, goes by the words, and the longest name counts. An "@" in an e-mail or web address means nobody.
- **An edit** replaces the mentions with its own, also when the words stay the same. Nobody is notified of an edit.
- **Two members of the same name** have the start of their ID behind it, "@Sam (7KQ2)", so the words alone tell them apart; all of it if the start is the same too. So does a name that already looks like that.
- **The user's own name for a contact** (§9) never goes into the text. The list offers them under it, and writes the name they chose themselves.
- **Forwarded and shared texts** mean nobody in the chat they go to.
- **Muted groups** stay silent, also for whoever is meant. A switch in the group's info lets those messages through. It is local, like muting.
- In a 1:1 chat the field is ignored.

### 5.6 After a message was sent

```protobuf
message Reaction  { bytes message_id = 1; string emoji = 2; }   // ≤ 64 bytes; empty = taken back
message Edit      { bytes message_id = 1; string text = 2; }    // the new text, or a media message's caption
message Delete    { bytes message_id = 1; }
message ChatTimer { uint32 seconds = 1; }                       // 0 = off, else 60 s to 1 year
message ProfileUpdate { …; optional bytes photo = 3; }          // WebP or JPEG ≤ 32 KiB; empty = none any more
```

These travel like any payload: over Olm in a 1:1 chat, over Megolm in a group (`ProfileUpdate` only 1:1). They have no status of their own, and nobody acknowledges them.

- **Feature bit.** An app that knows this section sets bit 1 of `ContactCard.features`. An older app drops the payloads without a word, so nothing here is sent to a contact without the bit, and a caption goes to them as a text message after the photo. In a group everything is sent; members with an older app go on seeing a message as it was. An app that learned the bit through an update sends its cards again (§5.2) once.
- **Who may.** Anyone in the chat may react, with one emoji each. Only the author may edit or delete a message, within **two days** of sending it. Receivers check all of this themselves: the message must be in the chat the change came through, and the two days are the difference between the author's own two `sent_at_ms`, so late delivery doesn't count.
- **Order.** Of two reactions by one person, or two edits, the one with the later `sent_at_ms` counts. A change can arrive before its message (sent directly while the message waits in a mailbox): it is kept for 30 days, at most 200 per contact, and applied when the message arrives.
- **Deleted for everyone** leaves an empty row, so a late copy doesn't bring the message back; its text, file, thumbnail and reactions go. It is a request to the other phones. A modified app can keep what it received.
- **Timer.** `ChatTimer` sets how long messages last that are sent *from then on*, for both sides; the later setting counts. "Later" goes by the `sent_at_ms` of the settings: whoever makes one gives it a time after the last one they know, and a time more than a day ahead counts as a day ahead. In a group only an admin's is accepted. Each message says itself how long it lasts, in `expire_after_s`. It disappears that long after sending on the sender's phone, and after arriving on the others, so nobody loses a message for having been offline. One that others still get from the sender's phone (queued, held for a direct try, or a file on its way to a mailbox) waits until they don't, and a file that left late stays for up to an hour more. Whoever may have missed the setting (joined later, was invited again, restored a backup) takes it from the first message written since; in a group, from an admin's.
- **Photos** go to accepted contacts only, once per photo, and again when a contact opens a new session. They are never in a card: cards are in QR codes, and group members who aren't contacts have them.

Pinning, the archive, search, drafts and muting are local. Search goes through the encrypted store, newest first; there is no index to leak anything.

---

## 6. Transport and reachability

### 6.1 libp2p stack

| Component | Setting |
|---|---|
| Transports | QUIC v1 (preferred), plus TCP with Noise XX and Yamux as fallback. Builds with the `tor` feature also use Tor onion services (§6.6, §7.6.10) |
| Kademlia | Protocol `/mesh/kad/1.0.0`, which keeps us **separate from the IPFS DHT**. Phones run in *client mode*; nodes run in *server mode*. |
| Identify | `/mesh/id/1.0.0` |
| AutoNAT v2 | Works out whether the phone is publicly reachable (almost never, on mobile data) |
| Circuit relay v2 | Phones are clients and keep a reservation on 1–2 community nodes. Nodes are servers. |
| DCUtR | Hole punching, attempted over every relayed connection |
| Ping | 30-second keepalive while in the foreground |
| mDNS | Discovery on the same LAN; free direct connections at home and in the office |

### 6.2 Mesh protocols

| Protocol | Pattern | Purpose |
|---|---|---|
| `/mesh/msg/1.0.0` | request-response | Deliver one `Envelope` directly; the reply is an ACK, also for one the receiver can't read (§6.4) |
| `/mesh/chunk/1.0.0` | request-response | Fetch media chunks by ID (§8) |
| `/mesh/mailbox/1.0.0` | request-response | Deposit, list, fetch, delete, register (§7) |
| `/mesh/keys/1.0.0` | request-response | Upload and fetch one-time key bundles (§7.4) |

All requests and responses are length-prefixed protobuf. The maximum frame size is 1 MiB.

### 6.3 Locator records (finding a contact's phone)

The aim: **only contacts** can find or read where a user is.

```
epoch       = floor(unix_time / 86400)                        // daily
record_key  = HMAC-SHA256(LS, "mesh/loc/key" || epoch)        // DHT key
record_enc  = HKDF(LS, info = "mesh/loc/enc" || epoch)        // 32-byte AEAD key
record_val  = XChaCha20-Poly1305(record_enc, Locator)
```

```protobuf
message Locator {
  bytes  device_key = 1;           // current DK, so contacts can spot a rotation
  repeated string addrs = 2;       // direct addrs (if any) + relay circuit addrs:
                                   // /ip4/…/udp/…/quic-v1/p2p/<relay>/p2p-circuit/p2p/<DK>
  uint64 published_at = 3;
  bytes  signature = 4;            // Ed25519(IK) over fields 1–3
}
```

- A phone publishes for epochs `e` and `e+1` whenever its addresses change, and at least every 6 hours while it is running. The record TTL is 36 hours.
- Because `record_key` depends on LS, outsiders can't compute it. DHT nodes see only random keys and opaque blobs.
- Readers MUST check the IK signature, because DHT nodes can return any value they like.
- **Limitation:** every contact shares one LS, so a removed contact can still locate the user until LS is rotated. Blocking or removing a contact therefore triggers an LS rotation and a `ContactCard` refresh sent to every remaining accepted contact. Records under the old LS live up to 36 hours, so the phone also overwrites them for epochs `e−1`, `e` and `e+1` with an **empty locator** (no addrs, signed by IK, newer `published_at`). Readers take the newest record, so the blocked contact finds no address. The old LS is kept only until that overwrite succeeds. Contacts still holding the old card fall back to the mailbox until the new card reaches them.

### 6.4 Delivery algorithm (sender side)

```
send(envelope, contact):
  1. If a live connection to contact.DK exists → /mesh/msg. Done on ACK.
  2. Dial where mDNS found them on this network. Otherwise look up the locator
     record (cached for ≤ 10 min).
     a. Dial the direct addrs (3 s timeout).
     b. Dial the relay circuit addrs. DCUtR tries to upgrade in the background.
     c. On connect → /mesh/msg. Done on ACK.
  3. Otherwise → deposit at the first mailbox in contact.mailboxes that accepts,
     at a direct address.
     Done on a deposit ACK (shown as "sent", not "delivered").
  4. Otherwise, through Tor, if this build can (§6.6, §7.6.10):
     a. Dial contact.device_addrs → /mesh/msg. Done on ACK.
     b. Deposit at the onion address of a mailbox, as in step 3.
  5. Otherwise → queue locally and retry with exponential backoff
     (30 s → 1 h cap; 5 min cap for a contact with device_addrs), and
     immediately when the network changes or the contact connects to us.
```

"Delivered" ticks come from a `Receipt` payload, never from a transport ACK.

**Envelopes the receiver can't read** (sealed for a session a restored phone doesn't have, §9) get an ACK that says `unreadable`. Refusing them would hold up everything behind them in the sender's queue. A sender who gets that answer to a 1:1 message encrypts it again on its newest session, at once and then with the backoff above, and immediately when the contact opens a new session. The `message_id` stays, so nothing shows twice. Anything else the receiver couldn't read (a card, a receipt, a reaction) is dropped, and a group message is marked as failed, to be sent again by hand. Only a fault of the receiver's own, such as a full disk, is answered with a refusal and tried again unchanged. In a mailbox there is nobody to answer: there an unreadable envelope is discarded.

### 6.5 Relay limits

rust-libp2p's default circuit relay limits (about 2 minutes and 128 KiB per circuit) are designed for hole-punch coordination, not for carrying data. `mesh-node` raises them to **10 minutes and 8 MiB per circuit**, configurable. Traffic larger than that, such as most media, goes direct when hole punching works, and through the mailbox's chunk store (§8.3) when it doesn't.

### 6.6 Phone to phone through Tor (optional)

In builds with the `tor` feature, and while **Use Tor when needed** is on, the phone itself hosts a Tor onion service. Two contacts then reach each other on any network with no Mesh server in between: no node, no relay, no helper. Tor's own volunteer relays carry the traffic, which stays encrypted end to end (§5) and inside Noise.

- **The address** is `/onion3/<56 characters>:4001`, in `ContactCard.device_addrs`, without `/p2p/`: the peer there is `device_key`. Only onion addresses are allowed in this field, because an IP address in a card would outlive the locator (§6.3). A card with one needs no mailbox, so a fresh install can make its code once Tor has started for the first time.
- **Contacts only.** The phone asks for every caller through Tor whether its PeerId, proven by the Noise handshake, belongs to an accepted contact. Anyone else is disconnected before any Mesh protocol starts: strangers, contact requests, group peers and blocked contacts. If the contact list can't be read, nobody gets in. Therefore **both people must have each other as contacts** before messages go this way. A contact request has a way of its own (§6.7).
- **Who gets the address.** Whoever gets the contact card: it is in the QR code and in cards to accepted contacts. It is never in a group card (§5.5.2), the DHT, identify, AutoNAT or DCUtR.
- **Identify is off through Tor.** Identify tells the other side all our IP addresses. On connections through Tor neither side offers it.
- **Blocking or removing** a contact replaces the address together with LS (§6.3). Networking restarts, which also cuts their open connection, and the remaining contacts get the new card.
- **A rotated DK.** The one who changed it is refused until the contact has their new card. So the contact's dial accepts whichever PeerId answers at the onion address, which is as trustworthy as the signed card it came from. Envelopes are sealed to the contact's IK either way.
- **Coming online.** Nothing in between keeps mail, so a message waits on the sender's phone. When a phone comes online or changes network, it connects to the 8 contacts it wrote with last, unless its own cards name an always-on mailbox. A contact who sees the connection sends at once what waits. The background check every 15 minutes does the same.
- **Limits.** Both phones have to be online at the same time. In a group, members who aren't contacts write to each other through a member in between (§5.5.7). Two phones that both get a new address while the other is offline lose each other until they scan again. Android stops the service with the app's networking, so without **Always connected** a phone is reachable only while Mesh is open or checking.

### 6.7 The letterbox: a contact request through Tor

Bob has Alice's code, Alice doesn't have his, and neither has a node. Her phone turns him away (§6.6), so his request can't reach her. The **letterbox** takes that one request. It is not a way through the door: nothing of what a contact may do can be reached from it.

- **The pass.** Each code that Alice shows or sends carries a fresh `invite_pass`: 16 random bytes, inside the signed card. It lets one contact request in, once, within **7 days**. It is only in a code, never in a card for a contact or a group. Her phone keeps `BLAKE3-derive("mesh/pass/v1", pass)`, when it ends, and which letter used it. It keeps the 200 newest. The app replaces a code on the screen once its pass is used or a day old. A code that also names a mailbox lets others in without the pass, so the app doesn't say that it works once.
- **Where.** Port **4002** of the phone's onion service. The door is on every other port. A stream to 4002 is never given to libp2p, so no Noise handshake, no PeerId and no Mesh protocol is involved. Tor itself encrypts the stream end to end and proves that Alice's phone answers, because her signed card names the onion address, which is a public key. The letter inside is sealed to her as always (§5.4).
- **The exchange.** The caller sends everything at once, so it takes one round trip:

```
caller → phone   version (1 byte, = 1) || pass (16 bytes) || varint length || Envelope
phone → caller   answer (1 byte): 0 = no, 1 = taken, 2 = try again later
```

- **The pass comes first.** The phone reads 17 bytes and looks the pass up before it reads on. An unknown pass and one that has ended get the same `0`, and the stream ends. If the phone can't look it up just then, the answer is `2`, and the pass is still good.
- **What a letter may be:** the first message of a new Olm session, at most 32 KiB, whose payload is a `ContactIntro` with a card that the sender signed, and no `reply_to`: its IK and Olm key are those the message came from. The phone checks all of that on a copy of its Olm account, before it looks at who the sender is to Alice. Anything else, a group message or a length over 32 KiB for example, gets `0` and ends the pass, so its holder gets one try, not many. A call that breaks off, takes too long or is replaced before the letter is there leaves the pass as it was: that happens to honest callers too. From somebody unknown the letter makes a contact request, as any first message does (§4.2). From a contact it counts as their new card.
- **An answer that got lost.** Bob sends the same envelope again. The phone knows its hash and answers `1` again, also if the envelope came another way first, such as through a helper phone. That it has seen the envelope isn't enough: it also remembers junk in the name of somebody blocked, so it notes separately which ones were contact requests. Any other letter with that pass gets `0`.
- **What the answer gives away.** Once a letter has passed these checks, the answer is `1`, whatever Alice's phone then makes of it. So somebody she has blocked gets the same answer as anyone else, also for a request made to go wrong later, and she sees nothing. A letter that only names them as the sender gets `0`, like all junk, so nobody can ask this way whom she has blocked. What a blocked person sends is decrypted like anybody's before it is dropped, so it uses up the same one-time keys and leaves the same sessions as from any other contact. A newer card that names another Olm key is taken from nobody (§4.1): one from a blocked person is dropped, and with a second key they could notice that.
- **Nothing in a request is used before Alice accepts it.** Its card can name any address, so her phone connects to none of them, nor to the nodes in it (§7.6.7). That also holds if the two share a group: until she accepts, only their group card counts (§5.5.7).
- **What Bob's phone does.** His first envelope for Alice, with his card, is the request. While the pass may work, it goes before anything else he has for her, and into the letterbox once no direct way and no mailbox at a direct address worked. Everything else waits, unless a helper phone has the request already: then the rest may go there too. After a `1` the app says that Alice has to accept. After a `0`, or after 7 days, it says that her code no longer works and offers to send his: then both add each other, as without a pass. The request may still arrive another way, on the same Wi-Fi for example; then the app says so.
- **When the request can't leave yet.** Without an address of his own Bob has nothing to put in his card. His phone keeps the pass and sends the request once it has an address. It also makes up for a request that is missing because the app was closed too early. If a code didn't work and Bob adds another of Alice's, that one's pass is tried, even if the code is older.
- **When Alice accepts,** her phone sends Bob her card. It has his address from the request, and his phone lets her in, as he has added her. If he was offline, his phone connects to her when it is back, as it does to other contacts (§6.6). What waits on his side goes out over that connection. Only a card tells his app that she has him: group traffic from her doesn't, as members needn't be contacts. If she had him already, her phone answers the request with her card by itself. If an older card of hers still waits for him, a new one follows it.
- **Blocking or removing a contact** ends every pass, because the codes out there name the old onion address. Whoever adds one of them after that gets no answer at all, and their app says after 7 days that the code no longer works. Restoring a backup ends every pass too. Declining a request doesn't.

**Limits.** All callers look alike through Tor, so these count for all of them together, and never for contacts, who use the door:

| Abuse | Limit |
|---|---|
| Guessing passes | 128 random bits. There is no lockout after wrong ones: it would protect nothing, and let anyone who knows the address shut the letterbox for everybody |
| Callers who send nothing, or slowly | 8 at once, 30 seconds for the pass, 60 for the letter. When all places are taken, a new caller takes that of the one who has been there longest without a valid pass. Looking up a pass can't be cut off, so at most 8 lookups run at once; whoever comes on top gets `2` |
| Holding a place with a valid pass | One caller for each pass. The last to come replaces the one before, so nobody can keep the pass from the person it was meant for by staying on the line |
| Large or malformed letters | 32 KiB, checked before memory is set aside; one letter for each pass |

**Whoever gets the code can use the pass:** somebody who photographed it, or who reads the messages it was sent in. All they get is one contact request, which Alice can decline, but Bob's then fails, and he learns it. They could as well have given Bob a code of their own; the safety number (§4.3) shows that. Anyone who knows the onion address can keep the letterbox busy with wrong passes. Requests then arrive late; contacts notice nothing.

**Storage (migration v13):** `invite_passes (id, ends_ms, used_by)` has the passes we gave out, by their hash. `invites (contact_id, pass, ends_ms, state, request)` has the one from a contact's code until we get their card: 1 = on its way, 2 = delivered, 3 = refused; `request` is the outbox entry it is for. `contacts.has_us` (migration v14) is 1 once their card came over a session: then they have us as a contact, or asked to, and the app needn't offer to send them our code. It goes back to 0 when we add them again, or when a request of ours arrives or is refused, until they answer.

---

## 7. Community nodes and mailboxes

### 7.1 Node roles

`mesh-node` is a single binary. Each role is toggled in the config:

| Role | Default | Cost to the operator |
|---|---|---|
| DHT server and bootstrap | on | Small |
| Circuit relay | on | Bandwidth (capped, see §6.5) |
| Mailbox | on | Disk and bandwidth (quotas, §7.3) |
| UnifiedPush wake sender | off | Tiny |

The app ships a default list of bootstrap nodes run by the project and lets users add or remove nodes, including by scanning a node QR code (`MESHNODE1:` plus the multiaddrs). There is no node directory or reputation system in v1.

### 7.2 Inboxes

- Alice registers with a mailbox using her MOK, a key unique to that mailbox, so the operator never sees her IK.
- She creates **one inbox ID per contact** (32 random bytes) and puts that ID in the card she gives the contact. Remote cards get a fresh inbox ID each time they are shared.
- **Blocking** a contact deletes their inbox, so their deposits are refused. As when removing them, we stop using any node of theirs that no other contact offers, and our groups then get our new group card.
- **Removing** a contact deletes their inbox too, along with the chat, open group invites to them and any node of theirs that no other contact offers (our groups then get our new group card). It is local: nobody tells them. The phone remembers the IK and the IDs of the sessions it had with them, because their app may go on sending: what comes on those sessions, or can't be decrypted, is dropped with an ACK, since a refusal would hold up the sender's queue. Only a session they opened since, starting with their card, is a contact request: they scanned the code again. Someone who shares a group stays as a group peer (§5.5.2) and keeps the sessions, for the group's sake; a card on one of those is no request either. Scanning a newer code of a contact or group peer opens a new session, which carries our current card. While a request of theirs waits, scanning accepts it, and our card goes out on their session.
- The operator learns how many inboxes Alice has, when they receive mail, and Alice's IP and DK when she polls. It does not learn who the senders are (sealed sender, §5.4) or her identity.
- **Senders come as strangers.** Everything that isn't signed with one's own MOK goes to the node over a connection of its own: `Deposit`, `PutChunk`, `GetChunk` by token, and claiming a one-time key. That connection uses a fresh key pair, made for this one node and thrown away once the connection has been idle for a minute (five while the phone uses Tor). It only dials, and through Tor it has circuits of its own. So the node sees a PeerId it has never seen and never will again, not the sender's DK, which a friend's node could put a name to (§7.6.4). What it can still do is compare IP addresses and times: a sender whose own mailbox is on the same node, and who isn't using Tor, polls from the same address.

### 7.3 Mailbox operations

| Op | Auth | Notes |
|---|---|---|
| `Register(MOK_pub, push_endpoint?)` | Signature by MOK | Creates the account |
| `CreateInbox(inbox_id)` / `DeleteInbox` | MOK | Up to 1,000 inboxes per account |
| `Deposit(inbox_id, Envelope)` | **None**; knowing the inbox ID is the capability | Rate limited per inbox and per source IP |
| `List(since_cursor)` | MOK | Returns envelope IDs and sizes across all of the owner's inboxes |
| `Fetch(ids)` / `Delete(ids)` | MOK | The client deletes after storing locally |
| `PutChunk` / `GetChunk`, `DeleteChunks` | Deposit token (§8.3) / MOK | Chunk store for media; the node checks `chunk_id = BLAKE3(data)` |
| `GetChunk` by token (P9 draft) | Read token over an inbox ID (§5.5.8) | Lets group members fetch chunks the sender put under its own group inbox |

Every MOK-authenticated request carries `Ed25519(MOK, "mesh/mbx/v1" || node_peer_id || op || timestamp || body_hash)`. Timestamps more than ±5 minutes off are rejected.

**Default quotas** (operator-tunable): 64 MiB of envelopes per account, 30-day envelope TTL, 512 MiB of chunks per account, 7-day chunk TTL, and a maximum of 256 KiB per envelope.

### 7.4 Key bundles

Alice MAY upload up to 50 Olm one-time keys signed by IK, plus her current fallback key, to each mailbox. Anyone who holds an inbox ID can claim *one* key, and the claimed key is deleted. This protects the first message better than a fallback key alone (§5.2).

### 7.5 Waking a sleeping phone

Android stops background apps from listening on the network, so the app uses three tiers:

1. **Foreground service** while the user has the app open, and optionally always on, at a battery cost. See §10.2 for the service-type question.
2. **UnifiedPush:** at `Register`, Alice MAY give the mailbox a UnifiedPush endpoint. On each deposit, the mailbox POSTs an **empty** body to it, rate limited to one push per 60 seconds per account. The app wakes, connects, and fetches. The push distributor learns only that "something arrived". A deposit inside the 60-second window is not dropped: the node sends one trailing push when the window ends. The node only accepts `https` endpoints whose host resolves to public addresses (no redirects), so clients can't aim it at the operator's own network. The `Register` response says whether the node will push (`MailboxResponse.push`); the role is off unless the operator turns it on.
3. **Periodic WorkManager** job every 15 minutes as a fallback. This is the minimum interval Android allows, and it is not guaranteed under Doze.

FCM is not used. A user who wants to rely on Google can choose a UnifiedPush distributor that uses FCM, such as the FCM gateway option in ntfy.

### 7.6 Phone nodes (P8, draft for review)

**Why.** A network that only works when someone rents a Linux server ends up depending on whoever pays for the servers, which in practice means one company. Goal 2 (§1) only holds if ordinary users can carry the node roles. So `mesh-node` also runs **inside the Android app**, in two modes. Project-run nodes stay in the default list, but only as a fallback (§7.6.7).

#### 7.6.1 Modes

| Mode | Where | Runs when | Roles | Who may use it |
|---|---|---|---|---|
| **Off** | any phone | — | none (plain client) | — |
| **Helper** | the user's everyday phone | Only while **plugged in and on unmetered Wi-Fi** (charging or held at a charge limit), or on any network if the owner allows mobile data | Mailbox always; DHT server and relay only while reachable (§7.6.3) | The owner's contacts (`friends` scope) |
| **Dedicated** | a spare phone left plugged in at home | Always, starting at boot | All roles of §7.1, push sender optional | `friends` (default) or `open` |

A dedicated node is a separate install of the same APK. At first launch the user picks **"Use this phone as a node"** instead of creating an identity. That phone never holds an IK or any chats.

Requiring charging is a deliberate choice. A phone on the charger is not in Doze, so it can keep sockets open without wake-lock tricks, and it isn't using its own battery. Requiring unmetered Wi-Fi keeps other people's traffic off the owner's data plan.

**Mobile data (opt-in).** Many mobile networks give phones a public IPv6 address and let inbound connections through (tested on Jio in Dec 2026: inbound TCP and UDP both reached the phone), while most home Wi-Fi gives no public address. So turning the helper on checks the active network first. On Wi-Fi it suggests switching to mobile data, even when the Wi-Fi has a global IPv6 address, because home routers usually block inbound IPv6 (a phone on Jio 5G couldn't reach a helper on JioFiber); on mobile data with a global address it asks whether to use it. A helper lists its unconfirmed public listen address in cards when it has no confirmed address or relay, so with no server at all contacts can still dial it. Mobile data stays off unless the owner agrees, because it spends their data plan, and turning the helper off clears the choice. Phones and nodes listen on IPv6 as well as IPv4 (best effort: a host without IPv6 just skips it).

#### 7.6.2 Node key and process

- An embedded node uses **its own node key** (`node.key` in a separate directory), never the phone's DK. If the node's PeerId were the DK, everyone using the node could link the owner's chat traffic to the node's address. This matches the reason for DK ≠ IK in §4.1.
- It runs as a second libp2p swarm on the core's existing Tokio runtime and listens on its own port (default 4001, falling back to a random port). It keeps `mailbox.db` in app-private storage. That file holds only sealed envelopes and chunks, so it sits outside SQLCipher, like on a server.
- Phone defaults in `Quotas`: **helper**: 512 MiB total, 32 MiB per account, 14-day TTL, at most 50 accounts. **Dedicated**: total chosen at setup (default 4 GiB), other limits as for servers. All §11.1 limits apply unchanged.

#### 7.6.3 Reachability

A node is only fully useful if others can dial it, and most phones can't be dialled. The node tries these in order and reports the result as its **reachability**:

1. **Public IPv6.** Use it if AutoNAT v2 confirms inbound connections work. Many home routers firewall inbound IPv6, so this check is required.
2. **Port mapping on the home router** with UPnP-IGD, NAT-PMP or PCP (the `libp2p-upnp` behaviour), then confirm with AutoNAT.
3. **Unreachable.** The node keeps a relay reservation on another node and serves **mailbox only**, through that circuit.

| Reachability | Mailbox | DHT (Kademlia) | Relay server |
|---|---|---|---|
| Public (1 or 2) | yes | **server mode** | yes, `friends`-scoped (§7.6.4) |
| Unreachable (3) | yes, through a relay circuit; media chunks are capped by §6.5, so larger media goes to the recipient's other mailboxes | client mode | no |

Kademlia switches between client and server mode whenever reachability changes (`Behaviour::set_mode`). Phones that come and go are normal for the DHT: records are already replicated (`kad_replication`) and re-published every 6 hours (§6.3).

#### 7.6.4 Scopes: `friends` and `open`

`open` is today's behaviour: anyone can register, limited only by §11.1.

`friends` limits *registration and relay reservations*, not deposits:

- **Register** MUST carry a `FriendProof`. The node accepts it only if `identity_key` is on its **allowlist**:
  ```protobuf
  message FriendProof {                // in MbxRegister, field 2
    bytes  identity_key = 1;           // registering user's IK
    uint64 timestamp = 2;              // ±5 min, as in §7.3
    bytes  signature = 3;              // Ed25519(IK, "mesh/mbx/friend/v1" || node_peer_id || MOK_pub || timestamp)
  }
  ```
  A friend's node therefore learns the registering user's IK, which a stranger's node never does (§7.2). That's acceptable here because the operator is already their contact.
- **Deposit stays unauthenticated.** Knowing the inbox ID is still the capability, so sealed sender (§5.4) is unchanged. The node knows its users' DKs, but no sender shows theirs (§7.2).
- **Relay reservations** are accepted only from DKs of allowlisted contacts. Anyone may open a circuit *to* a reserved peer, because that's how strangers who hold a friend's card reach them.
- **Allowlist source.** In helper mode it's the owner's contacts (all of them, or those the owner ticks), read straight from the core. In dedicated mode the paired owner pushes it (§7.6.5).

#### 7.6.5 Setup and pairing (dedicated mode)

1. The spare phone shows a **pairing QR**: `MESHNODE2:` + Base45 of `NodePairing { repeated string addrs; bytes node_peer_id; bytes pair_secret /* 32 B */; }`. Older apps can't read `MESHNODE2:`. The screen also shows the `MESHNODE1:` code, so they can add the node in `open` scope.
2. The owner scans the QR on their everyday phone. The node is added to their node list (§7.1), and the owner's IK becomes the node's **admin** over `/mesh/admin/1.0.0` (request-response). The first request is authenticated with `HMAC(pair_secret, …)`, and every later request is signed by the admin IK. The pair secret is single-use.
3. The admin can:
   - push the allowlist, signed by IK
   - read stats: reachability, accounts, storage used, uptime
   - switch the scope
   - unpair
   Several admins (for example a family) are allowed. Each new admin is added by an existing one.
4. The node phone asks for the battery-optimisation exemption, starts at boot (`RECEIVE_BOOT_COMPLETED`), and uses the `specialUse` foreground service type (§10.2).

Helper mode has no pairing. It's one switch in Settings → **Help the network**, which explains what the phone will share (§11).

#### 7.6.6 Choosing and using mailboxes

Phone mailboxes come and go, so client behaviour changes in four places:

- **Availability hint.** Add `uint32 availability = 3` to `MailboxRef`, with values 0 = unknown, 1 = always-on (server or dedicated), 2 = intermittent (helper). Old clients ignore the field.
- **Picking mailboxes.** A user keeps 1–3 mailboxes (§4.2). The app SHOULD include at least one always-on mailbox if it knows of one. It fills the rest with friends' nodes ranked by observed uptime, and announces changes with `MailboxUpdate`.
- **Sending** (changes §6.4 step 3). Senders try always-on mailboxes before intermittent ones. If the only accepted deposit went to an intermittent mailbox, the sender **keeps retrying direct delivery** with the §6.4 backoff until a `Receipt` arrives. The receiver de-duplicates by `message_id` (§5.3), so a second copy is harmless.
- **Receiving.** The phone polls **every** mailbox it registered with, not just the first.

#### 7.6.7 Bootstrapping without project nodes

- Every `MailboxRef.node_addrs` in the card of a contact we accepted adds a **bootstrap candidate**. Two people who swap QR codes in person, where one of them has a reachable phone node, can then talk with no project infrastructure at all.
- The app caches the addresses of nodes it reached successfully in the `nodes` table and tries them before the shipped defaults.
- mDNS (§6.1) still connects phones on the same network directly.
- The shipped default nodes stay as a last resort. They're needed for a first contact made remotely (a `mesh:` link) when neither side has a reachable node. The project's job is to make them **replaceable**, not to remove them.

#### 7.6.8 Limits we accept

- A phone node exposes the owner's **home IP** to everyone who uses it, including strangers depositing to the owner's contacts. The setup screen says so.
- Helper mailboxes disappear when the owner unplugs. Messages deposited there wait until the owner charges again, which is why §7.6.6 keeps direct retries going.
- An unreachable phone node gives the network mailbox space only, not relay capacity. Relay capacity still comes from publicly reachable nodes, whether phones on IPv6 or UPnP, or servers.
- Android may kill a helper node at any time. Both modes have to tolerate a hard stop: SQLite with WAL, and no in-memory-only state that matters.

#### 7.6.9 Wire details (P8)

These fill in what §7.6.4–7.6.6 leave open. Field numbers are in `mesh.proto`.

- **`MBX_FRIENDS_ONLY` (10).** A `friends`-scoped node answers Register without a valid, allowlisted `FriendProof` with this status. It also answers every later signed op of an account whose IK has left the allowlist; the account's mail stays until it expires.
- **When a client sends a `FriendProof`.** A proof reveals the IK, so the client sends it only to its own paired node, always, and to a node it took from a contact's card, only after that node answered `MBX_FRIENDS_ONLY`. Nodes added by hand or shipped with the app never get one.
- **`/mesh/admin/1.0.0`.** `AdminRequest { admin_key, timestamp_ms, signature, pair_mac, op }`, where `signature = Ed25519(IK, "mesh/admin/v1" || lp(node_peer_id) || lp(op) || u64_be(timestamp_ms) || BLAKE3(body))` and `lp(x) = u32_be(len(x)) || x`. `Pair` also carries `pair_mac = HMAC-SHA256(pair_secret, "mesh/admin/v1" || same message)`. The node keeps the last `timestamp_ms` of every admin on disk and accepts only strictly larger ones (and only within ±5 min), so a captured request can't be replayed, even after a restart. Ops: `Pair`, `Allowlist` (replaces the sending admin's entries: `{identity_key, device_key}`, at most 5,000), `Stats`, `Scope`, `Unpair` (removes the sender and its entries), `AddAdmin`. Every OK answer carries `NodeStats`. With no admin left, the node makes a new pair secret.
- **The `FriendProof` message.** `Ed25519(IK, "mesh/mbx/friend/v1" || lp(node_peer_id) || MOK_pub || u64_be(timestamp))`.
- **Allowlist.** Admins are always allowed. A helper phone's own allowlist is the owner plus every accepted contact (IK and the DK from their card), refreshed every minute and on every accept, block or removal. Paired nodes get the same list from the owner on pairing, on every contact change, and every 30 minutes.
- **Reachability.** `Public` means the swarm has a confirmed external address that isn't a relay circuit: AutoNAT v2 confirms public IPv6 and identify-observed addresses, and `libp2p-upnp` confirms a mapping only when the router's own WAN address is global (a router behind carrier NAT reports "non-routable"). `Unreachable` once UPnP fails, or after 90 s with nothing confirmed. It can go back to `Public` at any time. On each change, Kademlia switches mode and the relay gate opens or closes.
- **Relay gate.** A reservation rate limiter on the relay server: it refuses every reservation while the node isn't public, and in `friends` scope any peer whose PeerId isn't an allowlisted DK.
- **Intermittent deposits.** An outbox entry whose only accepted deposit went to an intermittent mailbox stays in the outbox as *held*: its status shows "in their mailbox", it is retried over the direct paths only (§6.4 backoff), and it no longer blocks the envelopes behind it. A receipt, a direct ACK or the 30-day limit removes it.
- **The helper in its owner's cards.** A running helper node joins its owner's node list as "own" with availability 2, so the owner's cards list it and contacts can take it. The owner registers there with a proof, like at a paired node.
- **Taking a contact's node (P12-c).** A contact's card *offers* its mailboxes with a non-zero `availability`. They are shown on the contact's info screen and added to our list (kind "contact") only when the user taps Use. The exception: with no enabled node at all, adding the contact takes up to 3 of its offers, because without a node nobody could leave us a message while we are offline. Either way, the user can stop using one there. Mailbox choice (§7.6.6) then ranks always-on nodes first and the rest by uptime: the share of recent mailbox syncs that reached the node, counts halved past 64.
- **The helper's address.** The helper is listed at a confirmed public address, else a relay circuit, else a LAN address; never loopback or Android's 464XLAT shim (192.0.0.0/29). Only a public IP counts as `Public` reachability: a private address can be "confirmed" by a peer on the same LAN or in the same app. The address is checked again when the helper starts, 3 s after every network change, and every minute.
- **Telling contacts it moved.** When the helper's address changes, each accepted contact who may hold it (an inbox on the helper, or only our QR card) gets our card again in a `ContactIntro`. A card for a known contact reuses the inbox already bound to them on each node, so only the address changes. The receiver keeps a card with a newer `issued_at`, or the same `issued_at` and different bytes (cards arrive in order over the Olm session). The card is signed by IK, so this is used instead of an unsigned `MailboxUpdate`, which stays unused. Old app versions accept it like any newer card.
- **One card waits.** An address can change many times while a contact is offline. Whatever changes our card (this, a new name, §6.3, …), only one card waits in the outbox per contact: if one is still unsent, it is marked as outdated, and the card as it is by then goes out once that one has left. The waiting card is neither dropped nor replaced: what is queued behind it may need it, and envelopes that never arrive use up the 40 skipped message keys that vodozemac keeps. Of the cards that are *held* (see "Intermittent deposits"), the first and the newest are kept.
- **Following a contact's node.** A node taken from a contact's card moves when that contact's newer card lists the same PeerId at other addresses: we keep our account and inboxes there, and re-send our own card to the contacts who hold the old addresses. Only the contact we took the node from can move it. A node taken before this existed isn't followed until it is taken again.
- **Not yet.** A group card (§5.5.2) isn't re-sent when the helper moves; an `update_card` commit would do it. A paired node serves all accepted contacts; choosing a subset is not built.

#### 7.6.10 Reaching a helper through Tor (optional)

Many networks let no connection in, so contacts can't reach a helper there directly. In builds with the `tor` feature, a helper also hosts a Tor onion service, which needs only outgoing connections. It is there for reachability, not anonymity: the card still names the direct address. Dedicated nodes don't host one. The design and its open points are in docs/TOR_PLAN.md.

- **The address** is `/onion3/<56 characters>:<port>/p2p/<PeerId>`. Its key is separate from the node key and stays in the node's directory, so the address survives restarts and network changes. A reinstall gives a new one.
- **In the card.** `MailboxRef.node_addrs` lists the direct address first and the onion address second, from the moment the service is launched. A helper without any direct address is offline, and its card stays as it was. Turning Tor on or off re-sends the card like any other address change (§7.6.9).
- **Nowhere else.** The onion address stays out of identify, Kademlia, AutoNAT and DCUtR, and out of the bootstrap candidates of §7.6.7. Identify doesn't run on connections through Tor, so a caller doesn't learn the helper's IP addresses from it.
- **Open to anyone who has the address,** and off by default. Unlike the phone itself (§6.6), a helper takes mail from people who write to its owner's contacts, whom the owner may not know. They can deposit, and nothing more.
- **Our own mailbox there.** A client uses every address of a node it took from a contact's card, for its own syncs and media too.
- **Order.** A sender tries every direct address of all the contact's mailboxes first, then the onion addresses. It skips onion addresses if it can't dial them. Media chunks follow the same order.
- **Timeouts.** A request to an onion address gets 90 s instead of 15 s. The dial itself may take 180 s and carries on after the request gave up, so the next attempt can use its connection. Claiming a one-time key (§7.4) never waits for Tor; the fallback key is used instead.
- **Security.** Noise authenticates the peer inside the Tor stream, as on every transport. The allowlist and scope (§7.6.4) apply unchanged.
- **Limits.** Tor hides the caller's IP, so all callers through Tor count as one: at most 256 connections, and one share of every per-IP limit in §11.1.
- **Reachability** (§7.6.3) doesn't change. A helper reachable only through Tor stays `Unreachable`: it holds mail but offers no relay or DHT server.
- **When Tor runs.** The helper's runs as long as the helper. The app's own (§6.6) runs as long as the app's networking. The owner can turn off each of them.

---

## 8. Media

### 8.1 Preparing media on the device (before encryption)

| Type | Pipeline | Caps (v1 defaults) |
|---|---|---|
| Image | Decode → strip EXIF and all metadata → longest side 2048 px → WebP (quality 80) | ~1 MB typical, 10 MB hard cap |
| GIF, moving WebP | As is, or it would stand still, but only the parts that are needed to show it: no comments, XMP, EXIF or colour profile, and nothing behind its end. One that stands still, or is broken, is an image. | 25 MB |
| Video | Media3 Transformer → H.264/AAC, 720p, about 1.5 Mbps, metadata stripped | 3 minutes / 50 MB direct; 25 MB if it has to go through a mailbox |
| Voice message | Recorded in the app: AAC, mono, 44.1 kHz, about 32 kbps, as a bare ADTS stream, which has no room for metadata | 10 minutes, about 2.5 MB |
| File/other | As is | 25 MB |

A voice message is `mime` `audio/aac` with `duration_ms` and no `file_name` (§8.2); a sound file sent as a file has a name. An app without voice messages shows it as a file.

A GIF is `mime` `image/gif` and a moving WebP `image/webp`, both with `width`, `height` and a thumbnail of the first picture, and without `file_name`. An app that can't play them shows that picture.

A "send original" option skips recompression but keeps the metadata stripping and the caps.

### 8.2 Encryption and chunking

1. `file_key` = 32 random bytes; `file_nonce_prefix` = 16 random bytes.
2. Split the plaintext into 64 KiB chunks. Chunk *i* is encrypted as `XChaCha20-Poly1305(file_key, nonce = file_nonce_prefix || u64_be(i), aad = u64_be(total_chunks) || is_last)`. Including the chunk count and last-chunk flag stops truncation and reordering.
3. `chunk_id = BLAKE3(ciphertext_chunk)`.
4. The manifest is sent inside the ratchet:

```protobuf
message MediaManifest {
  string mime = 1;
  uint64 plaintext_size = 2;
  bytes  file_key = 3;
  bytes  file_nonce_prefix = 4;
  repeated bytes chunk_ids = 5;    // in order
  bytes  plaintext_blake3 = 6;     // final integrity check
  bytes  thumbnail = 7;            // ≤ 8 KiB WebP, shown before download
  uint32 width = 8; uint32 height = 9; uint32 duration_ms = 10;
  repeated MailboxChunkRef sources = 11;  // where to fetch chunks if the sender is offline
  string file_name = 12;           // files only: photos and videos are sent without one
}
```

`file_name` is a suggestion from the sender. The receiver uses only its last path component, without control or text-direction characters, shortened to 200 bytes. An older app ignores the field.

A random key per file means the same photo sent twice produces different chunk IDs. Nobody can confirm "Alice sent this known file" by comparing hashes.

### 8.3 Transfer

1. **Direct:** the recipient requests chunk IDs over `/mesh/chunk` from the sender's DK, with up to 8 requests in flight. Each chunk's hash is checked on arrival.
2. **Via mailbox:** if the manifest itself did not go over a direct connection (it was deposited at a mailbox, or sent over a relay circuit, which is capped at 8 MiB, §6.5), the sender uploads the chunks to the **recipient's** mailbox using `PutChunk`. Uploading is authorised by a deposit token derived from the inbox ID: `HMAC-SHA256(inbox_id, "mesh/chunk" || chunk_id)`. The manifest's `sources` field lists the recipient's mailboxes, set when the manifest is sealed. The recipient tries the sender's device first, then these sources, and deletes the chunks (`DeleteChunks`) once it has them all.
3. **Resume:** both sides record which chunk IDs they've finished, so a transfer interrupted by a network change carries on where it stopped.
4. Downloads over mobile data follow user settings (auto-download images on Wi-Fi only, and so on).

---

## 9. Local storage

- **SQLCipher** database through `rusqlite` with the `bundled-sqlcipher` feature. It holds contacts, sessions (vodozemac pickles), messages, the outbox, and chunk state.
- The DB key is 32 random bytes, **wrapped by an Android Keystore AES-256-GCM key** (StrongBox when available) and stored in app-private storage. The Rust core never sees the Keystore key; Kotlin unwraps the DB key at startup and passes it across UniFFI.
- Media chunks are stored still encrypted with their `file_key`. Decrypted files are written to app-private cache only when shown, or exported when the user saves them.
- The user can give a contact **another name**. It is kept in the contact's row and in backups, shown instead of the name in their card, and never sent to anybody.
- Optional **app lock** (fingerprint, face or the device credential) covers the UI after a chosen time in the background, and sets `FLAG_SECURE` so chats stay out of recents and screenshots. It does **not** gate unwrapping the DB key: background wake-ups (§7.5) must decrypt and store messages while the phone is locked in a pocket, which a user-authentication-bound Keystore key would prevent. The DB key stays bound to this device's Keystore.
- **Backups:** Android auto-backup is disabled for all of this. Instead the user can export an **encrypted backup** (P7):

  ```text
  "MESHBAK1" | m_kib u32 | t u32 | p u32 | salt[16] | nonce[24] | AEAD(K, nonce, aad = all before) of (backup_key[32] ‖ BLAKE3(db)[32]) | db
  K   = Argon2id(passphrase, salt, m_kib, t, p)        defaults 64 MiB, 3 passes, 1 lane
  db  = SQLCipher copy of the whole database (sqlcipher_export) keyed with the random backup_key
  ```

  Restore checks the hash before opening anything, refuses KDF parameters above 256 MiB / 16 passes / 8 lanes, then re-keys the copy under the new device's Keystore-wrapped key. It runs only on a fresh install. It drops the old phone's push endpoint and marks every mailbox account for re-registration. Media chunks are left out unless the user asks for them.

  **Restoring rolls the Olm sessions back** to when the backup was made. Sending on them again would reuse message keys, so restore marks every session receive-only and makes every group's sender session (§5.5.5) start anew. When the core first opens it sends our card to every contact, which opens a new session with each, and asks the members of our groups for the commits since the backup (`GroupSync`, §5.5.3). Until that arrives, people go on writing on the old sessions: what they send there can be read only if the old phone hadn't moved the ratchet on after the backup. A message that comes straight to the phone and can't be read is encrypted again by its sender (§6.4); one that waited in a mailbox is lost. The weekly fallback key rotation, which commits to every group, waits a day, since a commit on an old state could undo newer ones.

  What a restore can't bring back: messages and contacts from after the backup, and first messages from people who claimed a one-time key (§7.4) that the old phone uploaded after the backup. Backups are for moving to a new phone or replacing a lost one (restore once, and stop using the old phone), not for keeping two devices in sync. This is listed for the external review (§11, weakness 6).

  **Automatic backups** (Settings) write the same file every day or week to a folder the user picks and keep the last few. The passphrase is stored for this, wrapped by a Keystore key of its own; whoever can read the app's memory or use its Keystore keys has the messages anyway, but the stored passphrase would also open copies of the file kept elsewhere.

---

## 10. Android integration

### 10.1 UniFFI API sketch

```rust
#[uniffi::export]
impl MeshCore {
    #[uniffi::constructor] fn open(data_dir: String, db_key: Vec<u8>, listener: Box<dyn EventListener>) -> Result<Arc<Self>>;
    fn create_identity(&self, display_name: String) -> Result<()>;
    fn my_contact_card_qr(&self) -> Result<String>;
    fn add_contact(&self, qr_or_link: String) -> Result<ContactId>;
    fn safety_number(&self, contact: ContactId) -> Result<String>;
    fn send_text(&self, contact: ContactId, text: String, reply_to: Option<MessageId>) -> Result<MessageId>;
    fn send_media(&self, contact: ContactId, prepared_path: String, mime: String) -> Result<MessageId>;
    fn mark_read(&self, contact: ContactId, up_to: MessageId) -> Result<()>;
    fn on_network_changed(&self);           // called from ConnectivityManager
    fn on_wake(&self);                      // from push / WorkManager: connect, drain mailboxes, sleep
    fn set_foreground(&self, fg: bool);     // keepalive and reservation policy
}

#[uniffi::export(callback_interface)]
trait EventListener {
    fn on_message(&self, msg: MessageView);
    fn on_status(&self, id: MessageId, status: DeliveryStatus);   // queued/sent/delivered/read/failed
    fn on_transfer_progress(&self, id: MessageId, done: u64, total: u64);
    fn on_contact_request(&self, req: ContactRequestView);
}
```

The core runs its own Tokio runtime on background threads. Every call from Kotlin is non-blocking.

### 10.2 Foreground service type (needs your decision)

From Android 14, every foreground service must declare a type. None of them fits a P2P messenger perfectly:
- `dataSync`: limited to 6 hours a day on Android 15 and later.
- `specialUse`: no time limit, but Google Play requires a written justification and review.
- Distributing outside Play (F-Droid or a direct APK) avoids the review.

**Proposal:** use `specialUse` for the optional "always connected" mode, and make UnifiedPush plus WorkManager the default, so the app works without a persistent service.

---

## 11. Threat model

| Adversary | Can learn | Cannot |
|---|---|---|
| **Passive network observer** (ISP, Wi-Fi) | That you use Mesh (libp2p traffic to known nodes), timing and volume; that you use Tor, while your phone or helper does (§6.6, §7.6.10) | Content, who you talk to (unless they also watch the peer) |
| **Community node operator** (relay or mailbox) | Your IP and DK, inbox count, when mail arrives, envelope size buckets, the IP a deposit comes from (not through Tor), and that two peers are connected through its relay (their PeerIds) | Content, your IK, the IK or DK of whoever leaves mail |
| **Friend's phone node** (`friends` scope, §7.6.4) | Everything a community node operator learns, **plus your IK** (from `FriendProof`) | Content; who deposits to you, except by guessing from an IP address it knows |
| **Everyone using your phone node** | Your home IP and when your node is online (§7.6.8); with Tor, an address for it that stays the same (§7.6.10) | Your DK or IK (the node has its own key, §7.6.2) |
| **DHT participants** | Your PeerId and IP (when you query), random record keys | Who you are, who your contacts are, locator contents |
| **Contact** (including a malicious one) | Your current IP, if a direct connection is made; your locator until LS rotates; when you are online | Your other contacts |
| **Someone who obtained your contact card** | Can message you (and you can block them), and can locate you until LS rotates; whether your phone is online, from its onion address (§6.6); with a code whose pass is unused, send one contact request through Tor (§6.7) | Read your past messages; get in at the onion address: it lets only accepted contacts in |
| **Tor relays** | That someone uses an onion service, timing and volume | Which phones, content, your IP and the address together |
| **Push distributor** | That something arrived, and when | Anything else |
| **Group member** (including a malicious one, §5.5) | Every member's IK, group display name, DK and mailbox addresses; group messages from when it joined; can deposit to every member's group inbox | Messages from before it joined; other members' IPs, unless they are also its contacts (no locator secret in group cards); forging another member's messages (Megolm signatures); members' other contacts |
| **Group admin** (malicious) | Everything a member learns; can add, remove and rename. Every change is a system line all members see, though one who was far behind isn't told which admin made it | Reading history through a member it adds; forging a member's card; showing members different rosters without the app flagging "out of sync" (§5.5.3) |
| **Removed group member** | Group messages sent before the senders rotated; can keep depositing junk to group inboxes (dropped unread) | Anything sent after each sender's next rotation |
| **Mailbox operator hosting several members of one group** | That those inboxes receive deposits within seconds of each other, so probably share a group | Who sent them, other than their IP address; the group's name or roster |
| **Stolen phone, locked** | Nothing, if the DB key is gated by Keystore and the device is encrypted | — |
| **Stolen phone, unlocked, or malware** | Everything. Out of scope. | — |
| **Sybil / eclipse attack on the DHT** | Can block locator lookups (denial of service) | Forge locators (they're signed), read them (they're encrypted) |

**Known weaknesses we accept in v1:**
1. Direct P2P connections expose your IP to your contacts. The app has no setting to prevent this: it tries a direct connection first, and Tor only when that and the mailboxes fail (§6.4). `mesh-cli --force-relay` dials through relays only, but it is a switch for testing.
2. Relays see that two PeerIds talked. Rotating DK limits how long this can be linked.
3. Fallback-key first messages have weaker replay protection (§5.2).
4. No post-quantum protection.
5. The sealed-sender scheme and the rest of this design are **unreviewed**. Get an external review before calling this secure.
6. A restored backup rolls Olm sessions back (§9). What people wrote on the old sessions after the backup may not decrypt; new sessions replace them as soon as the restored phone is online.
7. App lock covers the UI only; it is not a cryptographic barrier (§9). The "stolen phone, locked" row depends on the device lock, not on the app lock.
8. Running a phone node publishes your home IP to its users, and a `friends`-scope node learns its users' IKs (§7.6.4, §7.6.8).
9. Groups (§5.5): Megolm has no post-compromise security within a sender session; members apply a removal at different times; concurrent membership changes fork briefly before the deterministic rule settles them (§5.5.12).
10. A helper's onion address never changes (§7.6.10). Anyone who ever had your card, a contact you blocked included, can keep checking whether your helper is online after its IP has changed. They learn nothing else from it. Turning Tor off for the helper, the default, ends it.
11. The phone's own onion address (§6.6) shows whoever has it that the phone is online, although they are turned away. Blocking a contact replaces it; a photographed QR code doesn't. Tor's own client authorization would hide this too, and isn't built.

### 11.1 Node abuse limits (P7)

All operator-tunable in `Quotas` / `ConnLimits`; defaults in brackets. Each has a test in `mesh-node` or `mesh-net`. Callers through Tor share one "source IP" (§7.6.10).

| Abuse | Limit |
|---|---|
| Minting accounts to multiply the storage quota | New accounts per source IP per hour [20]; node-wide disk budget for envelopes + chunks [16 GiB, `--storage-gib`] |
| Flooding an inbox / probing for inbox IDs | Deposits per inbox per minute [120] and per IP per minute [600]; unknown IDs count too |
| Draining one-time keys | Claims per inbox per hour [10] and per IP per hour [120] |
| Using token reads as free file hosting (P9 draft, §5.5.8) | Token reads per inbox per minute [600] and per IP per minute [1,200]; chunks still count against the uploader's quota and 7-day TTL |
| Hammering signed operations | Signed requests per account per minute [1,200] |
| Memory growth from random keys | Inbox IDs must be 32 bytes before any table sees them; each rate-limit table holds at most 100,000 keys between sweeps |
| Connection floods | libp2p connection limits on nodes: 8,192 established inbound, 512 pending, 32 per peer; 512 direct inbound per IP (loose, for carrier NAT); 256 inbound through Tor in all (§7.6.10); 64 concurrent streams per protocol per connection |
| Oversized frames | 1 MiB per frame, checked before allocation (§6.2) |
| Replayed / stale signatures | ±5 min timestamp window; signature covers node, op and body hash (§7.3) |
| Registering on someone's phone node (P8) | `friends` scope: a fresh `FriendProof` for an allowlisted IK, bound to the node and the MOK |
| Holding a phone's relay (P8) | Reservations only while public, and in `friends` scope only for allowlisted DKs |
| Replaying admin requests (P8) | Strictly increasing per-admin `timestamp_ms`, kept on disk; single-use pair secret |
| Filling a helper phone (P8) | 50 accounts, 32 MiB each, 512 MiB in all, 14-day TTL (§7.6.2) |

---

## 12. Versioning and compatibility

- Every top-level message carries `version`. Receivers MUST reject versions they don't know, and the app shows "update needed".
- Libp2p protocol IDs carry a semantic version, so new versions are negotiated side by side.
- Protobuf fields are only ever added, never renumbered.

---

## 13. Later work (not v1)

1. **Local mesh:** BLE (reusing SocialMesh's Android driver approach) and Wi-Fi Direct, with store-and-forward between phones that are physically close.
2. **Multiple devices:** extra DKs per IK, with per-device Olm sessions (like Matrix).
3. **Groups:** drafted in §5.5 for P9 (Megolm over pairwise Olm). MLS stays a later option for multi-device or groups over 50.
4. **Encrypted backup and restore.**
5. **Post-quantum hybrid handshake.**
6. **Node directory and health checks** so users can discover community nodes.

---

## 14. Build milestones

| # | Milestone | Done when |
|---|---|---|
| M1 | `mesh-crypto` + `mesh-proto` | Cards sign and verify; Olm sessions round-trip; sealed envelopes and media chunks pass test vectors |
| M2 | `mesh-net` + `mesh-cli` | Two laptops on different networks exchange text through one `mesh-node` (DHT + relay + mailbox) |
| M3 | Android app (text) | Two phones on mobile data add each other by QR and chat, including while one is offline |
| M4 | Media | Images and video go through direct and mailbox paths, with resume after a network switch |
| M5 | Wake-up | UnifiedPush and WorkManager deliver within a minute when the app is closed |
| M6 | Hardening | Keystore wrapping, threat model review, fuzzing of protobuf parsers, external crypto review |
| M7 | Phone nodes | Two phones on different carriers chat through a spare phone at home acting as the only node (§7.6) |
| M8 | Group chat | Three phones, two of which aren't each other's contacts, chat and share an image in one group; a removed member can't read what follows (§5.5) |

---

## 15. Open questions for review

1. **Licence:** vodozemac (Apache-2.0) or libsignal (AGPL-3.0, with PQXDH)? This spec assumes vodozemac.
2. **Distribution:** Google Play (needs `specialUse` justification) or F-Droid/APK first?
3. **Default nodes:** who runs the first 2–3 community nodes, and where?
4. **Contact discovery:** is QR/link-only acceptable, or do you want optional username lookup? A username lookup would need a registry, which reintroduces a central point.
5. **Video caps:** are 3 minutes and 50 MB direct / 25 MB via mailbox right for your users?
6. **Relay-only mode by default?** It's more private (contacts don't learn your IP) but slower and costs node bandwidth.
7. **Phone nodes (§7.6):** should helper mode be suggested during onboarding, or stay hidden in Settings? Should helper phones relay at all, or only hold mail? Should a dedicated node default to `friends` or to `open`?
8. **Groups (§5.5):** Megolm or MLS, group size cap, whether non-contacts in a group may find each other's IP, who may add members, history for new members, mailbox media upload, and read receipts. These are D8–D14 in BUILD_PLAN.md. **Decided 2026-11-20: the defaults there.**
