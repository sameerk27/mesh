# Mesh Protocol Specification

**Status:** Draft v0.1, for review. Nothing here is implemented yet.
**Date:** 2026-11-17
**Scope:** 1:1 messaging (text, images, video) between Android phones over the internet with no central server. Group chat and local BLE mesh come later (§13).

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
- Group chats, multi-device sync, voice and video calls.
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

**Why DK and IK are separate:** the PeerId is visible to every DHT node and relay the phone talks to. If the PeerId *were* the identity, any relay could link a user's IP history to their identity forever. With a separate DK, the user can rotate DK to break that link. Contacts follow the rotation because the new DK arrives in a `DeviceUpdate` message signed by IK.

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
  repeated MailboxRef mailboxes = 9;  // 1–3 entries
  uint64 issued_at = 10;           // unix seconds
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

**Two ways to add a contact:**
- **In person (recommended):** each person scans the other's QR. Both sides then hold full cards and can message straight away.
- **One-way or remote:** Alice sends her card as a `mesh:` link over another channel. Bob adds it, and his first message carries his own card (§5.3). Alice sees a "new contact request" and must accept it before anything is shown. The card is a capability: anyone holding it can message Alice's mailbox inbox, so the app warns before a card is shared remotely.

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

**Fallback keys versus one-time keys:** cards are static, so they can't carry fresh one-time keys. A fallback key works but has weaker replay protection for the very first message. To compensate, each mailbox also hosts an **optional key-bundle endpoint** (§7.4), where Alice uploads up to 50 one-time keys signed by IK. Bob SHOULD try to fetch one first and use the card's fallback key only if that fails. After Alice uses her fallback key, she rotates it and announces the new one in a `KeyUpdate`.

**Post-quantum:** out of scope for v1. When vodozemac or a suitable licence for libsignal PQXDH is available, we'll add a hybrid handshake as protocol version 2.

### 5.3 Plaintext payloads

This is everything inside the ratchet:

```protobuf
message Payload {
  bytes  message_id = 1;           // 16 random bytes
  uint64 sent_at_ms = 2;           // sender clock, used for display only
  optional bytes reply_to = 3;
  oneof body {
    Text          text = 10;
    MediaManifest media = 11;      // §8
    Receipt       receipt = 12;    // delivered / read, lists message_ids
    ProfileUpdate profile = 13;    // display name, avatar (as media manifest)
    DeviceUpdate  device = 14;     // new DK, signed by IK
    KeyUpdate     keys = 15;       // new fallback key, signed by IK
    MailboxUpdate mailbox = 16;    // new MailboxRef list for this contact
    ContactIntro  intro = 17;      // sender's SignedContactCard (first contact)
    Typing        typing = 18;     // ephemeral: only over a live connection, never stored
  }
  bytes padding = 99;              // see below
}
```

**Padding:** the serialized Payload is padded to the next bucket of 256 B, 1 KiB, 4 KiB, or 16 KiB, so ciphertext length doesn't reveal message length. The maximum Payload is 64 KiB. Anything bigger goes in a media manifest.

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
  uint32 olm_message_type = 2;     // 0 = pre-key, 1 = normal
  bytes olm_ciphertext = 3;
}
```

The result is that a mailbox or relay sees only *an inbox ID, a size bucket, and a time*. It never learns who sent the envelope, and it can't link two envelopes from the same sender to each other through their content.

---

## 6. Transport and reachability

### 6.1 libp2p stack

| Component | Setting |
|---|---|
| Transports | QUIC v1 (preferred), plus TCP with Noise XX and Yamux as fallback |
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
| `/mesh/msg/1.0.0` | request-response | Deliver one `Envelope` directly; the reply is an ACK |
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
- **Limitation:** every contact shares one LS, so a removed contact can still locate the user until LS is rotated. Removing a contact therefore triggers an LS rotation and a `ContactCard` refresh sent to the remaining contacts.

### 6.4 Delivery algorithm (sender side)

```
send(envelope, contact):
  1. If a live connection to contact.DK exists → /mesh/msg. Done on ACK.
  2. Look up the locator record (cached for ≤ 10 min).
     a. Dial the direct addrs (3 s timeout).
     b. Dial the relay circuit addrs. DCUtR tries to upgrade in the background.
     c. On connect → /mesh/msg. Done on ACK.
  3. Otherwise → deposit at the first mailbox in contact.mailboxes that accepts.
     Done on a deposit ACK (shown as "sent", not "delivered").
  4. Otherwise → queue locally and retry with exponential backoff
     (30 s → 1 h cap), and immediately when the network changes.
```

"Delivered" ticks come from a `Receipt` payload, never from a transport ACK.

### 6.5 Relay limits

rust-libp2p's default circuit relay limits (about 2 minutes and 128 KiB per circuit) are designed for hole-punch coordination, not for carrying data. `mesh-node` raises them to **10 minutes and 8 MiB per circuit**, configurable. Traffic larger than that, such as most media, goes direct when hole punching works, and through the mailbox's chunk store (§8.3) when it doesn't.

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
- **Blocking** a contact deletes their inbox, so their deposits are refused. There's no need to rotate anything else.
- The operator learns how many inboxes Alice has, when they receive mail, and Alice's IP when she polls. It does not learn who the senders are (sealed sender, §5.4) or her identity.

### 7.3 Mailbox operations

| Op | Auth | Notes |
|---|---|---|
| `Register(MOK_pub, push_endpoint?)` | Signature by MOK | Creates the account |
| `CreateInbox(inbox_id)` / `DeleteInbox` | MOK | Up to 1,000 inboxes per account |
| `Deposit(inbox_id, Envelope)` | **None**; knowing the inbox ID is the capability | Rate limited per inbox and per source IP |
| `List(since_cursor)` | MOK | Returns envelope IDs and sizes across all of the owner's inboxes |
| `Fetch(ids)` / `Delete(ids)` | MOK | The client deletes after storing locally |
| `PutChunk` / `GetChunk`, `DeleteChunks` | Deposit token (§8.3) / MOK | Chunk store for media; the node checks `chunk_id = BLAKE3(data)` |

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
| **Helper** | the user's everyday phone | Only while **charging and on unmetered Wi-Fi** | Mailbox always; DHT server and relay only while reachable (§7.6.3) | The owner's contacts (`friends` scope) |
| **Dedicated** | a spare phone left plugged in at home | Always, starting at boot | All roles of §7.1, push sender optional | `friends` (default) or `open` |

A dedicated node is a separate install of the same APK. At first launch the user picks **"Use this phone as a node"** instead of creating an identity. That phone never holds an IK or any chats.

Requiring charging is a deliberate choice. A phone on the charger is not in Doze, so it can keep sockets open without wake-lock tricks, and it isn't using its own battery. Requiring unmetered Wi-Fi keeps other people's traffic off the owner's data plan.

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
- **Deposit stays unauthenticated.** Knowing the inbox ID is still the capability, so sealed sender (§5.4) is unchanged and the node still doesn't learn who writes to its users.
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

- Every `MailboxRef.node_addrs` in a contact's card adds a **bootstrap candidate**. Two people who swap QR codes in person, where one of them has a reachable phone node, can then talk with no project infrastructure at all.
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
- **Allowlist.** Admins are always allowed. A helper phone's own allowlist is the owner plus every accepted contact (IK and the DK from their card), refreshed every minute and on every accept or block. Paired nodes get the same list from the owner on pairing, on every contact change, and every 30 minutes.
- **Reachability.** `Public` means the swarm has a confirmed external address that isn't a relay circuit: AutoNAT v2 confirms public IPv6 and identify-observed addresses, and `libp2p-upnp` confirms a mapping only when the router's own WAN address is global (a router behind carrier NAT reports "non-routable"). `Unreachable` once UPnP fails, or after 90 s with nothing confirmed. It can go back to `Public` at any time. On each change, Kademlia switches mode and the relay gate opens or closes.
- **Relay gate.** A reservation rate limiter on the relay server: it refuses every reservation while the node isn't public, and in `friends` scope any peer whose PeerId isn't an allowlisted DK.
- **Intermittent deposits.** An outbox entry whose only accepted deposit went to an intermittent mailbox stays in the outbox as *held*: its status shows "in their mailbox", it is retried over the direct paths only (§6.4 backoff), and it no longer blocks the envelopes behind it. A receipt, a direct ACK or the 30-day limit removes it.
- **The helper in its owner's cards.** A running helper node joins its owner's node list as "own" with availability 2, so the owner's cards list it and contacts can take it. The owner registers there with a proof, like at a paired node.
- **Taking a contact's node.** Adding a contact whose card lists mailboxes with a non-zero `availability` adds those nodes to our list (kind "contact") while we have fewer than 3 enabled nodes. Mailbox choice (§7.6.6) then ranks always-on nodes first and the rest by uptime: the share of recent mailbox syncs that reached the node, counts halved past 64.
- **Not yet.** `MailboxUpdate` is not sent: cards already handed out keep their old mailboxes. A paired node serves all accepted contacts; choosing a subset is not built.

---

## 8. Media

### 8.1 Preparing media on the device (before encryption)

| Type | Pipeline | Caps (v1 defaults) |
|---|---|---|
| Image | Decode → strip EXIF and all metadata → longest side 2048 px → WebP (quality 80) | ~1 MB typical, 10 MB hard cap |
| Video | Media3 Transformer → H.264/AAC, 720p, about 1.5 Mbps, metadata stripped | 3 minutes / 50 MB direct; 25 MB if it has to go through a mailbox |
| File/other | As is | 25 MB |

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
}
```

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
- Optional **app lock** (fingerprint, face or the device credential) covers the UI after a chosen time in the background, and sets `FLAG_SECURE` so chats stay out of recents and screenshots. It does **not** gate unwrapping the DB key: background wake-ups (§7.5) must decrypt and store messages while the phone is locked in a pocket, which a user-authentication-bound Keystore key would prevent. The DB key stays bound to this device's Keystore.
- **Backups:** Android auto-backup is disabled for all of this. Instead the user can export an **encrypted backup** (P7):

  ```text
  "MESHBAK1" | m_kib u32 | t u32 | p u32 | salt[16] | nonce[24] | AEAD(K, nonce, aad = all before) of (backup_key[32] ‖ BLAKE3(db)[32]) | db
  K   = Argon2id(passphrase, salt, m_kib, t, p)        defaults 64 MiB, 3 passes, 1 lane
  db  = SQLCipher copy of the whole database (sqlcipher_export) keyed with the random backup_key
  ```

  Restore checks the hash before opening anything, refuses KDF parameters above 1 GiB / 16 passes / 8 lanes, then re-keys the copy under the new device's Keystore-wrapped key. It runs only on a fresh install. It drops the old phone's push endpoint and marks every mailbox account for re-registration. Media chunks are left out unless the user asks for them.

  **Restoring rolls the Olm sessions back** to when the backup was made. Messages received afterwards still decrypt, since the receiving chain moves forward. But a message sent before hearing from a contact again reuses a sending-chain position that contact has already seen, and the contact can't decrypt it. Backups are therefore for moving phones (restore once, on the new phone, and stop using the old one), not for keeping two devices in sync. This is listed for the external review (§11, weakness 6).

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
| **Passive network observer** (ISP, Wi-Fi) | That you use Mesh (libp2p traffic to known nodes), timing and volume | Content, who you talk to (unless they also watch the peer) |
| **Community node operator** (relay or mailbox) | Your IP, inbox count, when mail arrives, envelope size buckets, and that two peers are connected through its relay (their PeerIds) | Content, sender identity of mailbox deposits, your IK |
| **Friend's phone node** (`friends` scope, §7.6.4) | Everything a community node operator learns, **plus your IK** (from `FriendProof`) | Content, who deposits to you |
| **Everyone using your phone node** | Your home IP and when your node is online (§7.6.8) | Your DK or IK (the node has its own key, §7.6.2) |
| **DHT participants** | Your PeerId and IP (when you query), random record keys | Who you are, who your contacts are, locator contents |
| **Contact** (including a malicious one) | Your current IP, if a direct connection is made; your locator until LS rotates | Your other contacts |
| **Someone who obtained your contact card** | Can message you (and you can block them), and can locate you until LS rotates | Read your past messages |
| **Push distributor** | That something arrived, and when | Anything else |
| **Stolen phone, locked** | Nothing, if the DB key is gated by Keystore and the device is encrypted | — |
| **Stolen phone, unlocked, or malware** | Everything. Out of scope. | — |
| **Sybil / eclipse attack on the DHT** | Can block locator lookups (denial of service) | Forge locators (they're signed), read them (they're encrypted) |

**Known weaknesses we accept in v1:**
1. Direct P2P connections expose your IP to your contacts. A setting can force "relay only", at a speed cost.
2. Relays see that two PeerIds talked. Rotating DK limits how long this can be linked.
3. Fallback-key first messages have weaker replay protection (§5.2).
4. No post-quantum protection.
5. The sealed-sender scheme and the rest of this design are **unreviewed**. Get an external review before calling this secure.
6. A restored backup rolls Olm sessions back (§9). The first message to a contact after a restore may not decrypt until that contact writes first.
7. App lock covers the UI only; it is not a cryptographic barrier (§9). The "stolen phone, locked" row depends on the device lock, not on the app lock.
8. Running a phone node publishes your home IP to its users, and a `friends`-scope node learns its users' IKs (§7.6.4, §7.6.8).

### 11.1 Node abuse limits (P7)

All operator-tunable in `Quotas` / `ConnLimits`; defaults in brackets. Each has a test in `mesh-node` or `mesh-net`.

| Abuse | Limit |
|---|---|
| Minting accounts to multiply the storage quota | New accounts per source IP per hour [20]; node-wide disk budget for envelopes + chunks [16 GiB, `--storage-gib`] |
| Flooding an inbox / probing for inbox IDs | Deposits per inbox per minute [120] and per IP per minute [600]; unknown IDs count too |
| Draining one-time keys | Claims per inbox per hour [10] and per IP per hour [120] |
| Hammering signed operations | Signed requests per account per minute [1,200] |
| Memory growth from random keys | Inbox IDs must be 32 bytes before any table sees them; each rate-limit table holds at most 100,000 keys between sweeps |
| Connection floods | libp2p connection limits on nodes: 8,192 established inbound, 512 pending, 32 per peer; 512 direct inbound per IP (loose, for carrier NAT); 64 concurrent streams per protocol per connection |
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
3. **Groups:** Megolm (also in vodozemac) or MLS (`openmls`).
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

---

## 15. Open questions for review

1. **Licence:** vodozemac (Apache-2.0) or libsignal (AGPL-3.0, with PQXDH)? This spec assumes vodozemac.
2. **Distribution:** Google Play (needs `specialUse` justification) or F-Droid/APK first?
3. **Default nodes:** who runs the first 2–3 community nodes, and where?
4. **Contact discovery:** is QR/link-only acceptable, or do you want optional username lookup? A username lookup would need a registry, which reintroduces a central point.
5. **Video caps:** are 3 minutes and 50 MB direct / 25 MB via mailbox right for your users?
6. **Relay-only mode by default?** It's more private (contacts don't learn your IP) but slower and costs node bandwidth.
7. **Phone nodes (§7.6):** should helper mode be suggested during onboarding, or stay hidden in Settings? Should helper phones relay at all, or only hold mail? Should a dedicated node default to `friends` or to `open`?
