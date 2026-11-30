# P8 demo: phone nodes

The goal from BUILD_PLAN.md P8: the network keeps working when nobody runs a server. Decisions D5–D7 use their defaults: helper mode is suggested once after onboarding and stays off until accepted, helper phones only relay while reachable and in `friends` scope, and a dedicated node starts in `friends` scope.

| Task | Where | Checked by |
|---|---|---|
| Protobuf: `FriendProof`, `MailboxRef.availability`, `NodePairing`, `/mesh/admin` | `mesh.proto`, `mesh-crypto/src/node_admin.rs` | `cargo test -p mesh-crypto node_admin`; new types in the `proto_decode` fuzz target |
| Reachability: UPnP, AutoNAT-confirmed status, Kademlia mode follows it | `mesh-net` `net.rs` (`update_reachability`), `config.rs` (`NetConfig::phone_node`) | `cargo test -p mesh-net phone_node_without_confirmed_address_is_unreachable` |
| Relay reservations limited to allowlisted PeerIds | `mesh-net` `RelayGate` | `relay_reservations_only_for_allowlisted_peers` (real swarms) |
| `friends` / `open` scope, `FriendProof` on Register | `mesh-node/src/service.rs` | `cargo test -p mesh-node service::admin` |
| `/mesh/admin/1.0.0`: pair, allowlist, stats, scope, unpair, add admin | `mesh-node/src/service/admin.rs` | same, including replay and single-use pairing |
| Embeddable node: own `node.key`, phone quotas, port fallback, restart | `mesh-node/src/lib.rs` (`NodeConfig::phone`, `RunningNode::stop`) | `embedded_node_restarts_and_falls_back_to_a_free_port` |
| Mailbox choice by availability and uptime; direct retries after an intermittent-only deposit; poll every mailbox | `mesh-core` `core.rs` (`pick_mailboxes`), `outbox.rs` (held entries), `wire.rs` | `mailboxes_prefer_always_on_then_uptime`, `intermittent_mailbox_keeps_direct_retries` |
| Bootstrap from cached and contacts' nodes before shipped defaults | `mesh-core/src/agent.rs` (`Agent::start`) | Manual, below |
| FFI: `start_node`, `stop_node`, `local_node`, `pair_node`, paired-node info/scope/unpair | `mesh-ffi/src/lib.rs` | `phone_node_modes` |
| Helper mode (Settings → Help the network) | `android/…/core/PhoneNode.kt` (`HelperNodeWorker`), `ui/screens/PhoneNode.kt` | Manual, below |
| Dedicated mode, status screen with pairing QR, start at boot, battery prompt | `NodeService`, `NodeSetupScreen`, `NodeStatusScreen`, `BootReceiver` | Manual, below |
| Pair by scanning `MESHNODE2:`; node on the Network screen | `Scan.kt`, `SafetyAndNetwork.kt`, `PairedNodeDialog` | Manual, below |
| Abuse tests: unlisted IK, stale proof, unlisted relay reservation, admin replay | `mesh-node`, `mesh-net` | the tests above |

The whole flow also runs on one machine: `cargo test -p mesh-core --test phone_node` pairs a dedicated phone node in `friends` scope, has Bob find it in Alice's card, refuses a stranger, carries mail through it and unpairs.

## 1. What is not built yet

- **`MailboxUpdate` is not sent; a re-signed card is (P12-d).** When the nodes your card names change, every accepted contact gets your card again (`ContactIntro`). That covers adding, pairing or removing a node, and the helper's first start. No need to show your code again. Using a node a contact offers (P12-c: contact info → Use) triggers it too. A QR code you printed or posted keeps the nodes it had.
- **Choosing which contacts a node serves.** A paired node and a helper serve all your accepted contacts.
- **Node addresses that change.** Cards carry a node's addresses, not just its PeerId. A helper that moves sends contacts its new address (§7.6.9). A paired node or a server whose IP changes doesn't yet: remove it and add it again under the new address, and contacts get the new card (P12-d).

## 2. Phones

Build and install as in docs/P4_DEMO.md. You need three phones: Alice, Bob and a spare phone, plus a home router. Remove every community node from Alice and Bob first (Network → delete), so nothing depends on a server.

**Dedicated node (done-criterion 1).**
1. On the spare phone, at first launch, tap **Spare phone? Use this phone as a node**. Pick the storage, read the home-IP note, tap **Start the node**, and allow Mesh to run in the background when Android asks.
2. The status screen shows a pairing QR and, after up to 90 seconds, its reachability: **Reachable** (router did UPnP, or public IPv6) or **Not reachable from outside**.
3. On Alice's phone: Network → **Scan a node's QR code** → scan the pairing QR. The result says "Paired"; the node shows as "your node · mailbox". Tap it for its live stats and the **Open to anyone** switch. The spare phone now says "Paired".
4. Alice shows her code; Bob scans it. Bob's Network screen now lists "a contact's node". Bob shows his code; Alice scans it. Within a few seconds Alice's allowlist reaches the node and Bob's mailbox registers there ("mailbox" on his node row).
5. Put both phones on mobile data from different carriers. Chat. Then check all three paths on the contact info screen ("How messages reach …"):
   - **Direct**: both apps open.
   - **Relay through the spare phone**: only while it is reachable. Hole punching usually upgrades this to direct; to see the relay, put one phone on a network that blocks inbound UDP.
   - **Mailbox**: swipe Bob's app away and turn on airplane mode; Alice sends; Bob comes back; the message arrives from the spare phone.
6. Restart the spare phone: the node starts again by itself after boot.

**Helper mode (done-criterion 2).**
1. Bob: Settings → **Help the network** on (or accept the suggestion after onboarding). Plug Bob's phone in on Wi-Fi: the setting shows "Running …" within a minute and a "Helping the network while charging" notification appears. Bob's Network screen lists "this phone's helper", and his code now includes it.
2. Alice (with no other node) scans Bob's new code. Having no node, she takes Bob's helper as a mailbox ("a contact's phone" on her Network screen; with a node of her own she'd tap Use on Bob's contact info, P12-c). Then she shows her code to Carol.
3. Alice goes offline. Carol messages Alice: it shows "In Alice's mailbox". Alice comes back and gets it from Bob's phone.
4. Unplug Bob first, then repeat step 3: Carol's message waits as "In Alice's mailbox" but stays in Carol's outbox. It arrives once Bob plugs in again, or as soon as Carol's direct retry reaches Alice.

**Router without UPnP (done-criterion 3).** Turn UPnP off on the router (or use a phone hotspot without it) and restart the spare phone's node (Stop being a node is not needed: restart the phone). After 90 seconds it reports **Not reachable from outside**. It still holds mail, through a relay reservation on one of its bootstrap nodes, and refuses relay reservations and DHT server mode (its relay gate is shut and Kademlia is in client mode). With no other node anywhere, an unreachable spare phone can only be reached on the same Wi-Fi.

Measure how many routers do UPnP while you test (BUILD_PLAN.md risks): note "Reachable" or not for each router you try.

**Status:** the Rust paths are covered by the tests in the table; the phone demos above have not been run yet.

## 3. Threat model rows added in P8

| Adversary | What the code does |
|---|---|
| Friend's phone node | Learns your IK only if it is your paired node, or a contact's node that insists on `friends` scope. |
| Everyone using your phone node | Sees your home IP (said on the setup and helper screens); never your DK or IK: the node has its own key in `<data>/node/node.key`. |
| Stranger with your card | Can still deposit (sealed sender), but can't register on or relay through a `friends` node. |
| Someone who captured an admin request | Can't replay it: per-admin timestamps only go up, and are stored. |

## 4. Wi-Fi lock with the screen off (P11-c, finding A3)

**Question.** Does the Wi-Fi lock a phone node holds keep inbound connections alive with the screen off? On Android 10+ the node takes `WIFI_MODE_FULL_LOW_LATENCY`, which as we understand it only takes effect with the app in front and the screen on. `WIFI_MODE_FULL_HIGH_PERF` is the older mode, deprecated in Android 10; we understand it stops working on Android 14. Neither point is confirmed, so we measure.

**You need:**
- Two phones with the debug build: one on Android 10–13, one on Android 14 or later.
- A laptop on the same Wi-Fi.
- USB debugging on.

Run each phone through the three modes, 30 minutes each, screen off.

**Steps (per phone, per mode):**

1. Set the mode: `LOW_LATENCY`, `HIGH_PERF` or `NONE`. A missing or unknown value means the default: `LOW_LATENCY` on Android 10+, `HIGH_PERF` before.

   ```bash
   adb shell run-as org.mesh.android.debug sh -c 'echo HIGH_PERF > files/wifi_lock'
   ```

2. Make it a dedicated node (onboarding → "Spare phone? Use this phone as a node") or restart its node: Stop being a node, then set it up again. The mode is read when the node starts.

3. Check which lock it took. Expected: `node locks held: wake lock, Wi-Fi lock HIGH_PERF`.

   ```bash
   adb logcat -s MeshLocks
   ```

4. Note the phone's Wi-Fi address and node port. Tap "Code for older Mesh apps" and read the `/ip4/<address>/tcp/<port>` part, usually port 4001.

5. Plug the phone into the charger, turn the screen off, and leave it.

6. From the laptop, try a TCP connection every 30 seconds for 30 minutes. Replace `<PHONE_IP>` and `<PORT>`.

   ```bash
   for i in $(seq 1 60); do printf '%s ' "$(date +%T)"; nc -z -w 5 <PHONE_IP> <PORT> && echo ok || echo FAIL; sleep 30; done | tee wifi-lock-<phone>-<mode>.log
   ```

7. Count the failures.

   ```bash
   grep -c FAIL wifi-lock-<phone>-<mode>.log
   ```

**Results** (fill in):

| Phone (model, Android version) | Mode | Failed probes (of 60) | Notes |
|---|---|---|---|
| [TBC] | LOW_LATENCY | [TBC] | |
| [TBC] | HIGH_PERF | [TBC] | |
| [TBC] | NONE | [TBC] | |
| [TBC] | LOW_LATENCY | [TBC] | |
| [TBC] | HIGH_PERF | [TBC] | |
| [TBC] | NONE | [TBC] | |

**Then:** `Locks` (`android/app/src/main/java/org/mesh/android/core/PhoneNode.kt`) defaults to whichever mode had the fewest failures on each API level. If no mode helps on Android 14+, the node setup screen should say so: keep the screen on, or rely on a relay.
