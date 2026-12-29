# Plan: reach the helper through a Tor onion service

**Problem.** A helper can only be reached when its IP address is dialable
from outside. In testing:

- **Jio 5G** worked over IPv6.
- **Home JioFiber Wi-Fi** blocked inbound connections.
- **Address changes:** the phone's IPv6 address changes whenever it moves
  between networks or reconnects. A contact that misses the new card loses
  the mailbox.

**Idea.** The helper also runs a Tor onion service. Its `.onion` address:

- **Stays the same.** It comes from a key the helper keeps, so it doesn't
  depend on the IP address or the network.
- **Needs no inbound connections.** The helper only connects out to the
  public Tor network, so NAT, carrier NAT, IPv4-only networks and routers
  that block inbound connections don't matter.
- **Needs no server of ours.** It uses the public Tor network.

The contact card lists the direct address first and the onion address
second. Contacts dial the direct address first and fall back to Tor only
when that fails.

**Not a goal.** Anonymity. The card still carries the direct IP address,
and PROTOCOL.md §1 already says Mesh doesn't hide who talks to whom. Tor
is used here only so the helper can be reached.

## What already fits

- **Card format.** `MailboxRef.node_addrs` is already a list on the wire
  (mesh-core `core.rs`), so the card format doesn't change. Only the code
  that fills and reads it changes.
- **Address format.** Multiaddr already has `/onion3/<56 chars>:<port>`, so
  storage, QR codes and `peer_of` work as they are.
- **Peer authentication.** Noise still authenticates the peer over the Tor
  stream, so we don't rely on Tor for that.
- **Battery.** The helper only runs on the charger (§7.6), so keeping an
  onion service up there costs nothing that matters. T0–T5 host none on
  everyday phones; T7 does.

## Libraries (state as of Dec 2026, to be confirmed in T0)

- **Arti** (Tor in Rust) is at 2.x and is used as a client in production.
  Hosting onion services works behind the `onion-service-service` feature.
  Arti 2.7's security notes address onion-service operators. I found no
  source saying hosting is marked stable.
- **`libp2p-community-tor`** (umgefahren/libp2p-tor) can dial onion
  addresses and listen on one. A pull request moves it to libp2p 0.57,
  which is our version, and reports that listening on an onion address
  works end to end. I don't know whether it has been merged.
- **Dial timeouts.** Onion dials can take minutes while Tor solves its
  proof-of-work DoS defence. One project hit libp2p's dial timer cancelling
  them (eigenwallet/core#1190), so `/onion3` dials need their own, longer
  timeout.

If the community crate isn't usable on libp2p 0.57, we write our own small
transport in `mesh-net` directly on `arti-client`, roughly 300 lines:

- **Dial:** `TorClient::connect`.
- **Listen:** `launch_onion_service` and `handle_rend_requests`.

## Phases

Each phase builds and is tested in CI. No local builds, per the repo's
working rule.

### T0: Spike (go/no-go)

- Add the Tor transport behind a new `tor` cargo feature in `mesh-net`,
  off by default. Use the community crate, or `arti-client` directly.
- Check that it builds on our MSRV (1.89) and for Android targets, and
  that `unsafe_code = "forbid"` still holds in our own crates.
- **Measure, using the CI APK:**
  - **APK size:** expected +10–15 MB.
  - **Bootstrap:** time from cold start to a published onion service on the
    phone.
  - **Data:** first bootstrap and per hour.
  - **Connection time:** from the other phone to the helper.

**Done when:** a phone on home Wi-Fi with inbound connections blocked
hosts an onion address, and `mesh-cli` on this PC dials it and opens a
mailbox stream. Record the numbers in this file and decide whether to
continue.

### T1: mesh-net transport

- **Config.** Add `NetConfig.tor: Option<TorConfig { state_dir, cache_dir,
  host_onion: bool }>`. When set, the swarm builder adds the Tor transport
  next to TCP and QUIC.
- **Onion key.** Arti keeps it in `state_dir`, so the address survives
  restarts.
  - It is not derived from the device key, so the onion address and PeerId
    stay separate keys.
  - A reinstall gives a new address. The existing card re-send (§7.6.9)
    covers that.
- **Dial timeout.** `/onion3` dials get their own timeout of about 3
  minutes. Every other dial keeps the current one.
- **Inbound limits.** Onion connections have no remote IP, so they can't
  use the `max_per_ip` limit. Give them one shared bucket with its own cap.
  The relay gate and allowlist apply unchanged.
- **Advertising.** Keep the onion address out of Kademlia and AutoNAT. It
  appears only in contact cards.
- **Errors.** Tor failing to start is logged and never fatal. The node
  keeps running on its direct addresses.

**Status (2026-12-22): written, ahead of the T0 decision.** All of it is
behind the `tor` feature except the hand-built transport stack and the
caller-based limits, which every build now uses. See the T1 log below.

### T2: Node and cards

- **Card addresses.** `card_addr()` becomes `card_addrs()`, which returns
  the direct choice from `pick_card_addr` plus the onion address when it's
  published.
- **Storing them.** The own-node record in mesh-core stores a list.
  `MailboxRef` is filled with `node_addrs: addrs` instead of
  `vec![node.addr]`.
- **Using them.** Every place that reads `node_addrs` tries them in order,
  as `agent.rs` already does:
  - `transfer.rs` currently uses `.first()`. Change it to try each.
  - `media.rs` builds `MailboxChunkRef` from a single address. Change it to
    take the list.
- **Re-sending.** A change in the address set, including the onion address
  appearing, triggers the existing card re-send.

**Status (2026-12-22): written.** Without the `tor` feature a card still
lists one address, as before. See the T2 log below.

### T3: Phones dialling out through Tor

- **When.** Phones start Tor lazily: only when a dial to a contact's node
  fails on every direct address and the card has an onion address.
- **How long.** Tor stays up while the app is in the foreground or a sync
  worker is running, and stops 5 minutes after that.
- **Delay.** The first fallback waits about 10–30 seconds for Tor to start.
  Later dials reuse it.
- **State.** Tor's state and cache live in the app's no-backup files
  directory.

**Status (2026-12-22): written, ahead of the T0 decision.** See the T3 log
below. It has not run against the real Tor network yet.

### T4: Android UI

- **Toggle.** Helper settings gets "Reachable through Tor", default on when
  the helper is on. Its explanation: "lets contacts reach this phone on any
  network; a little extra data while charging".
- **Status line.**
  - Tor still starting: "Running: reachable directly / through Tor /
    starting Tor…".
  - Tor failed (for example, the network blocks it): "Tor unavailable on
    this network".
- **Data use.** Show Tor's data use next to the mailbox size.

**Status (2026-12-22): written, ahead of the T0 decision.** See the T4 log
below. It has not run on a phone yet.

### T5: Docs and tests

- **PROTOCOL.md.**
  - Add a §7.6 subsection on the onion address: when it's published, the
    order of addresses in the card, and the dial timeout.
  - Note in §11 that the card now also leaks the onion address to
    contacts, which is harmless.
- **CI tests.** These don't need the Tor network:
  - card address ordering;
  - the onion dial timeout;
  - the shared inbound bucket.
- **Network test.** One `#[ignore]` integration test that runs against the
  real Tor network, run by hand.
- **Phone test (P8_DEMO.md, section 5):**
  1. The helper is on home Wi-Fi, which blocks inbound connections.
  2. The second phone is on 5G.
  3. A message sent while the first phone's app is closed reaches the
     helper through Tor.
  4. Then the helper's network changes, and the message still arrives
     without anyone re-sharing the QR code.

**Status (2026-12-22): written.** The network test and the phone test have
not been run yet. See the T5 log below.

### T6: Robust helper

Gaps found when reviewing T0–T5 for the plain case: two phones, no server.

- A phone's own mailbox on a contact's helper is reached only at the
  helper's direct address. On a blocking network, mail flows one way.
- When a helper moves, contacts' cards follow, but our own account on it
  doesn't, and neither do the people who write to us there.
- Which of two phones' helpers carries the mail depends on who scanned
  first. It should be one's own.

**Status (2026-12-22): written.** See the T6 and T7 log below. It has not
run on a phone or against the real Tor network yet.

### T7: App to app, no server at all

- **Each phone hosts its own onion service,** and its address goes into the
  contact card. Two people install the app, add each other, and write to
  each other on any network.
- **Contacts only.** Nobody but an accepted contact can use the address.
- **No contact code without a node** is no longer true: the address
  replaces the mailbox in the card.
- **Not our own Tor network.** One would need relays that somebody runs
  all the time: servers again, and with few users no cover. The public
  network needs none of ours.

**Status (2026-12-22): written.** See the T6 and T7 log below. It has not
run on a phone or against the real Tor network yet.

## Risks

| Risk | Effect | Mitigation |
|---|---|---|
| Arti onion hosting is not marked stable | Bugs, API churn | Feature-gated. The node keeps running if Tor fails. Pin the Arti version and update deliberately |
| Community crate behind libp2p 0.57 | Blocks T1 | Write our own transport on `arti-client` (≈300 lines) |
| Tor blocked on some networks | No fallback there | Status line says so. Bridges (obfs4/Snowflake) could be added later |
| APK +10–15 MB | Bigger download | Measure in T0. Per-ABI splits already help |
| Slow onion connections (seconds, up to minutes under PoW) | Slow first sync | Direct addresses are always tried first. Tor is only the fallback |
| Inbound abuse through the onion address | Load on the helper | Same allowlist as direct connections, plus a shared inbound cap |
| Strangers reach a phone through its onion address (T7) | Load, probing | Only accepted contacts get past the handshake. A new address after each block |
| An onion service on a phone that isn't charging (T7) | Battery, data | Runs only with the app's networking. Can be turned off. Cost not measured: [TBC] |

## T0 log

**Build findings (2026-12-05):**

- **The community crate can't be used.** Its libp2p 0.57 version is merged
  but not on crates.io, which still has 0.4.1. It also pins Arti 0.47,
  whose `rusqlite` (<0.41) needs a `libsqlite3-sys` that can't share a
  build with ours.
- **Arti 0.49 fits.** Its `rusqlite` 0.42 links the same `libsqlite3-sys`
  0.40 as our 0.43, verified with `cargo tree`.
- **So the transport is our own,** in `crates/mesh-net/src/tor.rs`, adapted
  from the crate and cut down to `/onion3` only.
- **Rust version.** Arti 0.49 needs Rust 1.92. CI uses stable.
- **Dependencies.** No native-tls. OpenSSL comes in only through our
  existing vendored SQLCipher. Arti adds 256 crates to `Cargo.lock`.

**How to try it:**

| Where | What it does |
|---|---|
| `mesh-node --tor` (built with `--features tor`) | Hosts an onion service on `--port`. Its key is kept in `<data-dir>/tor`. |
| `mesh-cli --tor` | Dials `/onion3` node addresses. |
| APK from CI job `android` (then `android-tor`, branch `tor-spike`) | The helper hosts an onion service. Its address is logged under tag `mesh` ("listening on our onion service"). |

**Known gaps:**

- **First request:** mesh-core's 15 s request timeout covers the first
  dial, so the first request through Tor may time out while Tor connects.
  Later ones reuse the connection.
- **Onion dials were cut off at 10 s** in every APK built up to 7545f45.
  libp2p's `SwarmBuilder` wraps all transports in one 10 s timeout, so the
  spike's own 180 s never applied. Fixed in T1. Phone measurements of the
  connection time need an APK that has the fix; the bootstrap, publishing
  and data measurements don't depend on it.

**Measurements:**

- **APK size: +11.06 MB (+21%),** within the expected +10–15 MB. CI run
  51121864996 (7545f45), the same code built both ways, arm64-v8a only,
  debug APK with the Rust library built `--release`:

  | | Without `tor` | With `tor` | Delta |
  |---|---|---|---|
  | APK file | 51.87 MB | 62.93 MB | +11.06 MB |
  | `libmesh_ffi.so` before packaging | 36.77 MB | 54.62 MB | +17.85 MB |
  | CI artifact (the APK, zipped again) | 36.89 MB | 41.47 MB | +4.58 MB |

- Time until Tor connects: pending (phone test).
- Time until the onion service is published: pending (phone test).
- First connection from mesh-cli: pending (phone test).
- Data used per hour: pending (phone test).

## T1 log

What differs from the T1 plan above, and why:

- **Config** is `TorConfig { dir, onion_port }`. The state and cache
  directories are both under `dir`.
- **Transport stack.** `transport.rs` builds what `SwarmBuilder` built,
  except that Tor sits outside the 10 s timeout: 180 s to dial, 60 s for an
  inbound handshake. Raising the shared timeout instead would have let
  stalled direct handshakes hold a node's inbound slots for as long.
- **Inbound limits.** `ConnLimits::max_tor` caps open connections through
  Tor, all callers together: 256 on nodes, a guess to revisit with real
  numbers. The mailbox's per-IP request limits treat all Tor callers as one
  address too; before this they skipped them.
- **Advertising.** The swarm never reports the onion address as a listen
  address, so identify and AutoNAT don't see it. It is in
  `Addresses::onion`, for T2. Two leaks needed their own filter: identify
  offers the address a peer reports seeing us at (`unadvertised.rs`), and
  Kademlia stores the address of each node it connects to.
- **Errors.** Tor retries every minute until it connects, and stops with
  the node. A build without the feature still refuses a Tor config.

**Still open:**

- ~~Unfinished inbound handshakes through Tor share `max_pending_incoming`
  (512) with direct ones.~~ Closed in P13-b: `max_pending_tor` (128) keeps
  callers who stall through Tor from taking every place.
- All Tor callers share one request allowance, so one abusive caller can
  use it up for the others. Direct callers are unaffected.
- The Kademlia filter has no test, and nothing here has run against the
  real Tor network yet.

## T2 log

What differs from the T2 plan above, and why:

- **Listed from launch, not once published.** The onion address never
  changes, so waiting would only mean a second card for every contact.
  Contacts try the direct address first either way.
- **Only next to a direct address.** A helper with no direct address at all
  is offline, so nothing is re-sent until it has one again.
- **Stored as a setting, not a column.** Phones refuse a database newer
  than their build. A migration here would lock a test phone out of
  `master` builds, and could clash with `master`'s next one if this work is
  dropped.
- **Media transfers** move to a node's next address only when the first
  gives errors, not when the node answers that it lacks a chunk.
- **Bootstrapping** skips onion addresses from contacts' cards.
- **`mesh-node --tor`** prints its onion address separately from the
  `MESHNODE1:` code, because clients would add it as a second node.

**Still open:**

- ~~A contact who keeps their own mailbox on our helper still stores only
  its direct address.~~ Closed with T6: `take_node` keeps every address, and
  `follow_nodes` keeps them current.
- The media fallback from one address to the next has no test.
- A card with the onion address is about 130 bytes longer, so its QR code
  is denser. Check that it still scans well in the phone test.

## T3 log

How it works, and what differs from the T3 plan above:

- **Order.** A message or media transfer tries every direct address of all
  the contact's mailboxes first, then their onion addresses. A mailbox that
  refused is not asked again at its other address.
- **Starting.** The app's Tor client connects at its first onion dial. The
  helper keeps its own client, which connects at once because it hosts.
- **Stopping.** Tor stops with the app's networking, about 1 minute after
  the app leaves the screen, not 5. A wake-up in the background ends sooner.
  While networking stays up ("always connected"), Tor pauses 5 minutes after
  its last connection closed, and the next dial wakes it.
- **Waiting.** A request through Tor gets 90 seconds. The dial itself may
  take 3 minutes and carries on, so the next attempt can use its connection.
- **Background wake-ups** normally give queued messages 10 seconds to leave.
  They wait up to 2 minutes more while one may still go through Tor. A
  contact who stays unreachable is retried less and less often, down to once
  an hour, so wake-ups don't start Tor every 15 minutes for them.
- **Adding a contact** doesn't wait for Tor. If no direct address answers,
  the first session uses the card's fallback key instead of a one-time key,
  as it already does for any node that can't be reached.
- **Log.** Under tag `mesh`, "connected through Tor" gives the seconds a
  dial took, including starting Tor.

**Still open:**

- A phone that is also a helper runs two Tor clients, each with its own
  copy of the network directory. Sharing one would save data and memory.
  Not before two phones can test it: each client's directory holds the key
  of its own onion address, and losing one in the move cuts off everyone who
  has that address.
- Only the order, the timeouts and the pause have tests. The way from a
  failed direct dial to a delivery through Tor needs the phone test.

## T4 log

How it works, and what differs from the T4 plan above:

- **Two switches, not one** (changed by T7, see below). "Reachable through Tor" (Settings, Help the
  network) is the planned one for the helper. "Use Tor when needed"
  (Settings, Staying reachable) turns off the T3 fallback for the app's own
  messages and media. Both are on by default, and both are hidden in builds
  without the `tor` feature.
- **Switching the helper's Tor** restarts the helper, with the same key and
  address. Contacts get the card again without the onion address, or with it.
- **Status line.** "Reachable through Tor" appears once Arti says the
  published service can be reached, not when it is launched. "Tor
  unavailable on this network" appears when Arti reports that it is blocked:
  after a minute and six failed connections at the earliest. It is Arti's
  best guess, not a certainty.
- **Publishing anew is not down.** Arti publishes the service again every
  hour or two, and when it changes its introduction points. It calls the
  service "bootstrapping" all the while: up to a minute before it uploads,
  then until the slowest directory has answered, or five minutes. It can
  also last until the next upload, up to two hours: a service is published
  for two time periods, and when only the second one is due, Arti 0.49
  finds the first in order, stops there (`upload_all` returns instead of
  going on) and reports nothing. What it published for the current period
  holds for three hours, so contacts still get in. Mesh calls this
  *renewing* and shows it as reachable, for up to 130 minutes, or one
  minute once introduction points fail. After a longer cut it takes a new
  upload. From Arti's source; seen on a phone on 2026-12-25, where the
  line said "Connecting to Tor…" for minutes.
- **One more state.** If Tor can't start on the phone at all, the line says
  so instead of blaming the network.
- **Data use** counts the TCP connections to Tor relays, both ways, since
  the helper started. Arti has no such counter, so ours sits under it. IP
  and TCP headers are not included. The line also gives the time, so it
  answers T0's "data per hour" question.
- **Restarting.** Arti locks the onion service's files, and the old helper
  lets go of them in the background. The new one waits for that, up to 2
  seconds.

**Still open:**

- Data use covers the helper only, not the app's own Tor client.
- Arti remembers that it once connected. If the network starts to block Tor
  later, the line can go back to "starting Tor…" instead of "unavailable".

## T5 log

- **PROTOCOL.md** describes the onion address in §7.6.10, and what it
  reveals in §11.
- **Not quite harmless.** The plan said that contacts knowing the onion
  address does no harm. It does leak one thing: the address never changes,
  so anyone who ever had the card, a blocked contact included, can keep
  checking whether the helper is online. Before, they lost track of it when
  its IP changed. §11 now lists this. The network can also see that the
  phone uses Tor.
- **Correction.** T5 said the onion address and the IP addresses are kept
  apart. They weren't: identify told every caller through Tor our IP
  addresses. T6 turns identify off on those connections.
- **CI tests.** The three planned ones came with T1–T3:

  | Planned | Test |
  |---|---|
  | Card address ordering | `card_lists_the_onion_address_after_the_direct_one`, `onion_addresses_come_after_every_direct_one` |
  | Onion dial timeout | `onion_dials_have_their_own_timeout` |
  | Shared inbound bucket | `tor_callers_share_one_bucket` |

- **Network test:** `crates/mesh-net/tests/tor_network.rs`. It publishes a
  phone's service. A stranger with a second Tor client is kept out at the
  door, leaves a letter (PROTOCOL.md §6.7) and gets in once accepted. A
  restart checks that the address stays. CI only compiles it. To run it on a PC:

  ```bash
  cargo test -p mesh-net --features tor --test tor_network -- --ignored --nocapture
  ```

  `crates/mesh-core/tests/tor_invite.rs` does the same with two complete
  apps: one adds the other's code, asks, is accepted, and they write.

- **Phone test:** docs/P8_DEMO.md, section 5, with a table for the numbers
  T0 needs. There is no P9_DEMO.md, and P8 is where phone nodes are tested.

## T6 and T7 log

How it works is in PROTOCOL.md §6.6, §7.6.9 and §7.6.10. What is worth
knowing besides:

- **Contacts only** is checked in the swarm (`mesh-net/src/onion_gate.rs`),
  right after the handshake proves who calls. It asks the contact list each
  time, so a block counts at once. A photographed QR code gets nobody in,
  except to leave one contact request in the letterbox (PROTOCOL.md §6.7).
- **One code is enough** since P13-f: whoever adds it asks through the
  letterbox, and is let in once the other side accepts. With a code from an
  older app both still have to add each other.
- **It is for reachability first.** The gate is for Tor callers. A phone
  that is reachable at an IP address is reachable there as before, and
  someone with its code can send a contact request.
- **The helper's switch is off by default now.** A helper takes mail from
  people its owner may not know, so its address can't be contacts-only.
  With T7 two people don't need it to reach each other. It still helps as a
  mailbox while the everyday phone is off.
- **The app's Tor** runs with the app's networking now, not on demand,
  because an onion service has to be up to be reached.
- **Same Wi-Fi.** Phones found each other through mDNS before, but nothing
  dialled what it found, and many Android phones drop multicast without a
  lock. Both are fixed.

| What | Test |
|---|---|
| Two phones, no node at all | `phones_without_any_node` |
| Only contacts get in, also after a block | `only_allowed_peers_call_through_tor`, `blocking_rotates_the_locator_secret` |
| Groups never get the address | `groups_never_get_our_phones_address`, `a_device_address_replaces_the_mailbox` |
| No IP address to callers through Tor | `connections_through_tor_are_left_alone` |
| A contact's helper moves | `we_follow_a_contacts_node`, `a_contacts_node_moves` |
| Mail at a helper's second address | `mail_is_fetched_at_a_nodes_second_address` |

CI has no Tor network, so these stand in for it with local addresses. The
real thing is docs/P8_DEMO.md, section 5.

**Known gaps:**

- Battery and data cost on an everyday phone aren't measured.
- Both phones have to be online at the same time. Without "Always
  connected", that means both have Mesh open, or their 15-minute checks
  overlap.
- In a group, members who aren't contacts reach each other only through a
  member in between (PROTOCOL.md §5.5.7), who has to be online too.
- Media through Tor is slow: two chunks at a time.
- Someone with the address can see that the phone is online. Tor's client
  authorization (Arti calls it restricted discovery) would hide that.
- After meeting through Tor, two phones don't move to a direct connection.

## Order and size

T0 is the decision point and should take a few days of CI iterations.
T1–T2 are the core change. T3–T4 are mostly Android work. T5 runs
alongside. If T0 shows the size or bootstrap cost is too high, stop there.
In that case, the fallback is a small stable relay node, as PROTOCOL.md
§7.1 already allows.
