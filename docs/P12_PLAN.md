# P12 · Nodes that just work

> **2026-12-25:** no project servers, so default nodes (P12-a, D22) will not ship. Tor takes their place: see [P13_PLAN.md](P13_PLAN.md).

Goal, as asked: install the app and it **works over the internet on Wi-Fi or mobile data, with no setup**. Adding a contact **shows which nodes they offer**, and you choose whether to use them. Read against `master` at `e071d9c` and PROTOCOL.md v0.1.
Sizes as in [BUILD_PLAN.md](BUILD_PLAN.md): S = 1–2 days, M = 3–5 days, L = 1–2 weeks (one developer).

## 1. What has to be true

Two phones on mobile data are almost always behind carrier-grade NAT (CGNAT). Neither can accept an incoming connection, so they can't find or reach each other on their own. To connect, **at least one party that both phones can reach** has to:
- help them find each other (DHT bootstrap);
- carry the first connection (circuit relay);
- coordinate hole punching (DCUtR), which upgrades that connection to direct when the networks allow it;
- hold messages while a phone is off (mailbox).

That party can be a server or a phone node that is reachable (public IPv6, or a home router that maps a port). It can't be two phones that are both behind NAT. "Simple" therefore means the app arrives already knowing reachable nodes, and contacts can add more. It can't mean no nodes at all.

How a message travels once this plan is done:

| Situation | Path | Needs |
|---|---|---|
| Same Wi-Fi | Direct (mDNS) | Nothing |
| Both on networks that allow it (IPv6, open NAT) | Direct | A node only to find each other |
| Typical mobile and home NAT | Relay, then hole punching to direct where it succeeds | A reachable node |
| Strict NAT on both sides | Relay only (capped per circuit, §6.5) | A reachable node |
| The other phone is off | Their mailbox, fetched when it wakes | A mailbox node |

## 2. What the code does today (gaps)

| # | Gap | Evidence | Effect |
|---|---|---|---|
| G1 | **No default nodes ship with the app.** PROTOCOL §7.1 says the app ships project-run bootstrap nodes (D3: two small VPSs), but nothing is wired in. | `NetConfig::client()` has `bootstrap: Vec::new()`; `agent_config()` in `mesh-ffi` adds none; the Android app passes none. | A fresh install has no network at all. |
| G2 | **No contact code without a node.** A card needs at least one mailbox. | `make_card` returns `NoMailboxNode`; the app shows "Add a community node first". | The first thing a new user hits is a dead end that needs a node code from somewhere. |
| G3 | **IPv4 only.** Phones, phone nodes and server nodes listen on `/ip4/0.0.0.0` only. | `NetConfig::client()`, `NetConfig::node()` (used by `phone_node()` and `mesh-node`). | Mobile networks increasingly hand out IPv6. Direct IPv6 paths, and §7.6.3's public-IPv6 route to a reachable phone node, can't happen. |
| G4 | **Contacts' nodes are taken silently.** Adding a contact adopts nodes from their card automatically (availability ≠ 0, while we have fewer than 3), and never tells you. | `adopt_contact_nodes` in `mesh-core/src/core.rs` | You can't see or choose which friends' nodes you rely on. |
| G5 | **Cards go stale.** Pairing, adding or removing a node doesn't re-send your card. Only a helper changing address does. | `docs/P8_DEMO.md` §1; ContactIntro is sent on helper moves only | Contacts keep using nodes you removed, and never learn about new ones ("show your code again"). |
| G6 | **Your phone can't be a node on mobile data.** Helper mode runs only while plugged in on unmetered Wi-Fi; dedicated mode needs a separate phone. | §7.6.1 | Correct for battery and data plans. It means a phone node is a home option, not the fix for "works anywhere". |

## 3. Design

**Three kinds of node, shown as such everywhere:**
- **Default nodes:** shipped with the app (G1). Open scope, so anyone can use them, within the abuse limits of §11.1.
- **Your nodes:** a helper on this phone, a paired spare phone, or a server you added.
- **Contacts' nodes:** nodes a contact offers in their card. Used only once you say yes (G4).

**Start-up order (bootstrap):** nodes you reached before, then your own, then contacts' nodes you accepted, then defaults. This is the order §7.6.7 already gives. The defaults stay as a fallback the user can remove, not a dependency.

**Your card lists up to 3 mailboxes, picked in this order:**
1. Your always-on nodes.
2. Contacts' nodes you accepted, best uptime first.
3. Default nodes, so that a card can always be made (G2).

A new user with no node of their own gets a working code straight away, using a default node.

**Contacts see your nodes.** A card already carries `MailboxRef { node_addrs, inbox_id, availability }`. The change is to show it:
- On contact info: "Alice offers 2 nodes: a home phone (always on) and a helper (sometimes)", each with **Use** / **Stop using**.
- After scanning a code: one line, "Alice offers a node. Use it?"

Nodes in `friends` scope already admit only the owner's accepted contacts (§7.6.4), so using a friend's node needs no setup.

**Cards stay current (G5).** Whenever your node list changes, re-send your card as a `ContactIntro` to every accepted contact. That covers pair, unpair, add, remove, helper on or off, and a change of address. This generalises the helper-move mechanism of §7.6.9.

**IPv6 (G3).** Listen on `/ip6/::/udp/<port>/quic-v1` and `/ip6/::/tcp/<port>` beside IPv4, on clients and nodes. Locators advertise global IPv6 addresses once AutoNAT confirms them.

## 4. Decisions needed

| # | Decision | Default if no answer |
|---|---|---|
| D22 | Who runs the default nodes, how many, and where | [TBC] Two small servers, as D3 planned, in two regions. Operator, provider and cost not decided; no prices without a quote. |
| D23 | Contacts' nodes: used automatically, or only when you say yes | **Only when you say yes**, with a one-line suggestion after adding the contact (as asked). One exception: while you have no node except the defaults, the app suggests the contact's always-on node more prominently. |
| D24 | Default nodes in your card when you have your own node | Only when you have fewer than 3 others, and always last. |
| D25 | How the default list is updated | v1: fixed in the app, changed by app updates. Later: a list signed by the project key and fetched from the default nodes themselves. |

## 5. Phases

### P12-a · Default nodes (G1, G2) · M

**Status: built; waiting for the nodes themselves (D22).**
- **The list:** `DEFAULT_NODES` in `crates/mesh-ffi/src/lib.rs`, empty for now. Going live is one line per node: its `MESHNODE1:` address (docs/SERVER_SETUP.md §18).
- **Node kind:** `NodeKind::Default` (code 4). No migration: the `kind` column takes any integer.
- **Adding them:** on every app start, `MeshCore::seed_default_nodes` adds defaults this install hasn't added before. It remembers every address it has added (setting `default_nodes_seen`), so one the user removed is never added back. A node the user already has keeps its kind. Addresses without `/p2p/` are skipped. Contacts get our card if it changes (P12-d).
- **In our card (D24):** `pick_mailboxes` puts default nodes last, so they fill a card only while we have fewer than three others. A fresh install gets a working code from them.
- **Finding the network:** `Agent::start` dials our nodes, then contacts' nodes, then defaults.
- **Android:** the Network screen lists defaults last as "Mesh default node". Removing one warns that it won't come back.
- **Test:** `default_nodes_fill_in_last_and_stay_removed`: no node, no code; a code from a default; own nodes first; three of our own, no default; a removed default stays removed; an existing node keeps its kind. It fails with the default-last ordering removed.
- **Still to do once nodes exist:** drop the node step from onboarding (P12-e) and run the done criteria in §6.
| Task | Area | Size |
|---|---|---|
| Stand up the default nodes per D22, with `mesh-node` on IPv4 and IPv6 and push on. `deploy/` has the Dockerfile and systemd unit. | ops | S |
| Ship their addresses: a `DEFAULT_NODES` list in `mesh-ffi`, passed as `bootstrap` and stored as node kind `Default` (new kind; migration v10) | mesh-ffi, mesh-store | S |
| `make_card` falls back to default nodes (D24), so a code works at first launch | mesh-core | S |
| Network screen: three sections (Default, Yours, From contacts). Defaults can be turned off, with a warning that this needs another node. | android | S |
| Tests: fresh identity, card made with no user-added node; bootstrap order puts defaults last | mesh-core | S |

### P12-b · IPv6 (G3) · S

**Status: done on this branch.**
- Clients and nodes (phone and server) listen on `/ip6/::` beside `/ip4/0.0.0.0`, on the same port for nodes. libp2p sets `IPV6_V6ONLY`, so the two don't clash.
- IPv6 is best-effort: a host that can't open an IPv6 socket logs it and comes up on IPv4. Any other listen failure, or no listener at all, is still an error.
- The address rules (`is_public_ip`, `is_lan_dialable`) already handled IPv6, so locators and the helper's address pick up confirmed global IPv6 with no further change.
- Tests: `default_listen_addresses_are_dual_stack`, `ipv6_is_best_effort` (it fails with the fallback removed), and `peers_connect_over_ipv6`. That last one returns early on a host without IPv6, as this sandbox is; CI runners have IPv6 loopback.
- Not measured yet: whether mobile carriers let IPv6 connections in (P12-f).
| Task | Area | Size |
|---|---|---|
| Dual-stack listen addresses in `NetConfig::client()` and `NetConfig::node()`; the port fallback covers both | mesh-net | S |
| Locator and helper address choice include confirmed global IPv6. Never link-local or ULA (`fe80::/10`, `fc00::/7`). | mesh-core | S |
| Test: two clients and a node on `::1` deliver directly over IPv6 | mesh-core | S |

### P12-c · Contacts' nodes, visible and chosen (G4) · M

**Status: done on this branch** (D23 as written).
- **Core:** silent adoption is gone. `offered_nodes(contact)` lists the mailboxes a contact's card offers, and which we use. `use_offered_node(contact, addr)` accepts only an address that card offers, from an accepted contact. It goes through `change_nodes`, so our cards follow (P12-d). Stop with `remove_node`.
- **D23's exception:** with no enabled node at all, adding a contact takes up to 3 of their offers. A node-less user couldn't otherwise send their card at all; the phone-node test caught this.
- **FFI:** `offered_nodes`, `use_offered_node`, and the `OfferedNodeItem` record.
- **Android:**
  - Contact info has a "{name} offers N nodes" section with Use / Stop using. Each node shows "Always on" or "A phone: only while it charges on Wi-Fi".
  - The result sheet after scanning a code says when the new contact offers nodes you don't use yet.
- **Tests:** `contacts_nodes_are_offered_and_chosen` (offered not taken, use, an address the card doesn't offer is refused, stop). `paired_phone_node_serves_friends_only` now checks the no-node exception.
- **PROTOCOL §7.6.9** is updated to match.
| Task | Area | Size |
|---|---|---|
| Stop silent adoption. Keep the offered nodes per contact, read from their card, in a new `offered_nodes` view. | mesh-core, mesh-store | S |
| FFI: `offered_nodes(contact)`, `use_offered_node(contact, addr)`, `stop_using_node(id)` | mesh-ffi | S |
| Contact info: an "Offers N nodes" section with Use / Stop using, availability and the contact's name. A one-line suggestion after scanning (D23). | android | M |
| Tests: adding a contact adopts nothing; Use registers a mailbox (with a FriendProof on a `friends` node); Stop using removes it from our cards | mesh-core | S |

### P12-d · Cards that stay current (G5) · S

**Status: done on this branch.**
- `MeshCore::change_nodes` wraps `add_node`, `add_paired_node` and `remove_node`, and `set_own_node` (the helper's first start) does the same check. Each compares the nodes our card names (`pick_mailboxes`) before and after. If they changed, every accepted contact gets our card again as a `ContactIntro`. The card lists fresh inboxes on a new node, and none on a removed one.
- Uptime re-ranking never triggers a re-send.
- Test: `contacts_learn_when_our_nodes_change`. Bob adds a node and Alice's copy of his card names it; he removes it and it's gone. The test fails with the re-send disabled.
- Still open: a node taken from a contact's card on adding them (P12-c), and a paired node or server whose IP changes in place.
| Task | Area | Size |
|---|---|---|
| One `node_list_changed()` path: after pair, unpair, add, remove, helper on or off, and address change, re-send our card to accepted contacts | mesh-core | S |
| Remove the "show your code again" caveats from the docs and UI | docs, android | S |
| Test: Bob removes his node; Alice's next deposit goes to Bob's remaining mailbox | mesh-core | S |

### P12-e · First run and health (G2, G6) · S

**Status: done on this branch, apart from what needs P12-a.**
- **No dead end:** the contact-code screen no longer stops at "Add a community node first". It says "Scan a friend's code first: if they have a node, you can use it" (D23 takes their node), with "Or add a node" beside it.
- **Reachability headline:** the Network screen opens with one line. It says the phone is reachable directly, through a relay, or by mailbox only, or names the problem: offline, no internet, no node, connecting. `reachLine` has a JVM test, `ReachLineTest`.
- **"Run a node":** a section on the Network screen comparing this phone while charging (links to Settings), a spare phone at home and a server, each with what it costs the owner.
- **Waits for P12-a:** dropping the node step from onboarding. Until default nodes ship, a new user needs a friend's node, their own, or a server.
| Task | Area | Size |
|---|---|---|
| Onboarding: name, then straight to the chats list, connected through default nodes. No node step. | android | S |
| Network screen headline: "Reachable through: direct / relay / mailbox only", from `ConnectionInfo` | android | S |
| A short "Run a node" page: helper (home Wi-Fi), spare phone, or a server. Each with what it costs the owner (home IP exposure, power, data). | android, docs | S |

### P12-f · Measure (risk) · S, plus device time
Measure on real phones, with the results kept on the phone and in a demo table. No telemetry.
- Hole-punch success.
- Share of routers that do UPnP.
- Share of mobile networks with usable IPv6.

These decide whether the default nodes need more relay capacity. [TBC] until measured.

## 6. Done when

1. A fresh install on mobile data, with nothing added, makes a contact code at once.
2. Two fresh installs on mobile data from different carriers exchange codes as text and chat both ways within a minute. They see "relay" or "direct" on contact info.
3. Alice adds Bob, whose card offers his home phone node. Alice is asked, taps Use, and her next card lists Bob's node.
4. Bob removes that node. Alice's app stops using it without Bob sharing his code again.
5. On a network with IPv6, two phones that both have global IPv6 connect directly, shown as "direct".

## 7. Order and size

P12-b first (small, independent, removes a hidden limit). Then P12-a; it needs D22, and the servers themselves are outside the code. Then P12-d, P12-c, P12-e. P12-f runs alongside, on devices. About 3 weeks of code, plus the time to stand up the default nodes.

## 8. What this doesn't change

- Encryption, sealed sender and the privacy rules for `friends` nodes (§5, §7.6.4) stay as they are.
- A default node sees what any community node sees: your IP when you connect, how many inboxes you have, and when mail arrives. It never sees who writes to you or what they write.
- Users who don't want the project's nodes can remove them once they have their own or a contact's.
