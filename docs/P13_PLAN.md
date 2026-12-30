# P13 · Delivery without servers

Goal: a new user installs Mesh, adds a friend, and chats on any network, **with no server run by us or by them**. Tor carries the messages. Phones hold mail for each other when someone is away.

**Decided 2026-12-25:** no project servers. Tor is the main route between networks, not a fallback. This closes D22 (default nodes: none) and D28 (Tor in the main build: yes). `DEFAULT_NODES` stays empty. People may still add a node of their own; nothing may depend on one.

Written against `tor-spike` at `e04dad1` plus uncommitted changes. Builds on [TOR_PLAN.md](TOR_PLAN.md) T6 and T7. Sizes: S = 1–2 days, M = 3–5 days, L = 1–2 weeks, for one developer.

## 1. What Tor gives us, and what it can't

Tor's volunteer relays replace our **relay**: they connect two phones on any network. They don't replace our **mailbox**: Tor stores nothing. Without a mailbox, both phones have to be online at the same moment.

| Situation | Today on `tor-spike` | After P13 |
|---|---|---|
| Both apps open | Works through Tor (not yet run on phones) | Same, measured |
| Receiver's app closed, phone on | Waits for "Always connected", or for both phones' 15-minute checks to overlap | Sender wakes the receiver (P13-c) |
| Receiver's phone off, sender stays reachable | Waits on the sender's phone | Same |
| The two are never online together | Waits, possibly for days | A friend's phone holds it (P13-d) |
| Group | Doesn't work without a mailbox | Works through Tor (P13-e) |

**The last limit stays:** if nobody's phone is online to hold a message, it waits. WhatsApp doesn't have that limit, because it has servers. The app must say so plainly: "Waiting for Bob to come online".

## 2. Gaps

| # | Gap | Evidence |
|---|---|---|
| J1 | Tor delivery has never run on a phone | Every result in P8_DEMO.md §5 is [TBC] |
| J2 | Tor is only in the `tor-spike` build | `tor` feature; CI job `android-tor` (now part of `android`) |
| J3 | A closed app is mostly unreachable | PROTOCOL §6.6, "Limits" |
| J4 | Only mailbox nodes send push wake-ups | `mesh-node/src/push.rs`; with no node there is no push |
| J5 | Groups need a mailbox | PROTOCOL §6.6; group cards never carry the phone's onion address |
| J6 | Both people must add each other before anything arrives | `onion_gate.rs` refuses everyone who isn't an accepted contact |
| J7 | Two phones that both change address while apart lose each other | PROTOCOL §6.6, "Limits" |

## 3. Phases

### P13-a · Prove it on two phones (J1) · S, plus a night of device time

Go or no-go for everything after it. Run P8_DEMO.md §5 on two phones and two networks, and fill in its table.

| Measure | Target |
|---|---|
| App start to "Connected · through Tor" | Under 30 s after the first run |
| First message, both apps open | Under 60 s |
| Later messages, both apps open | Under 5 s |
| "Always connected" overnight, off the charger | Under 10% battery [target is a guess; confirm] |

If battery is far worse, "Always connected" can't stay on for everyone, and P13-c matters more. You give the go-ahead before any phone is used.

### P13-b · Tor in the main build (J2) · M

**Status (2026-12-25):** in `master`. Done: Tor in
every Android build, the handshake cap, the wording, and what waiting
messages say. Open: one shared Tor client (after P13-a: moving a
key wrongly would change a phone's address). Instead of being offered,
"Always connected" is on by default since 2026-12-26; its battery cost
is still to be measured in P13-a. Settings asks to skip battery
optimisation. Delivery
between two phones is still untested. CI builds arm64 only, so Tor on
armeabi-v7a and x86_64 has never been built.

| Task | Area | Size |
|---|---|---|
| Commit and merge `tor-spike` into `master`; build the APK with `tor` by default. About +11 MB. | CI, android | S |
| Give unfinished Tor handshakes their own cap, so stalled ones can't block direct callers (open in the T1 log) | mesh-net | S |
| One Tor client per phone, shared by app and helper (open in the T3 log) | mesh-net, mesh-ffi | M |
| Wording: Tor first. Remove "add a community node" from onboarding, the chats strip and the contact-code screen; nodes move to an advanced section | android | S |
| "Always connected" is on by default; Settings names its battery cost (once P13-a has measured it) and asks to skip battery optimisation | android | S |
| Waiting messages say who they wait for | android | S |

### P13-c · The sender wakes the receiver (J3, J4) · L, needs D26

With no node to send a push, the **sender's phone** sends it:

1. Bob gives his push address to accepted contacts only, inside an encrypted message. It is never in his QR code or in a group card.
2. Alice's message can't be delivered, so her phone sends an empty wake-up to Bob's push address.
3. Bob's phone wakes, starts Tor and connects to his recent contacts. The existing code does this already (`wake`, `greet`).
4. Alice's phone sees the connection and sends what waits (`send_waiting`, also existing).

| Task | Area | Size |
|---|---|---|
| New encrypted message with the push address; a support flag in the card, since older versions silently ignore unknown messages | mesh-proto, mesh-core | S |
| Move the push sender out of `mesh-node` so phones can use it, with its checks: `https` only, public addresses only, no redirects | mesh-node, new shared crate | S |
| Send a wake-up when delivery fails: at most one a minute per contact, then back off | mesh-core | S |
| Name the waking contact, so Bob connects to Alice first even if she isn't among his 8 most recent. The hint must be unreadable to the push service. | mesh-core | S |
| Keep Alice's phone online about 3 minutes after an undelivered send. Today it goes offline about 1 minute after the app closes. | android | S |
| New push address after blocking or removing a contact, sent to everyone else | mesh-core, android | S |

**This isn't fully serverless.** A push service (ntfy, or Google) is still involved. It is someone else's, it carries no messages, and Mesh works without it, only slower. It learns that Bob's phone was woken and, unless the wake-up goes through Tor, Alice's IP address. Check whether ntfy.sh accepts requests from Tor.

**D26: which push service?**

| Choice | For the user | Who learns something |
|---|---|---|
| ntfy or another UnifiedPush app (**recommended first**) | Must install a second app | That app's server |
| Google (FCM), as an optional extra | Nothing to install | Google |
| None | Turn on "Always connected", or wait | Nobody |

Google requires signed pushes (VAPID), so each contact would need a key that can wake Bob's phone. Test this in a spike before offering it. "Always connected" stays the option that involves nobody.

### P13-d · Friends' phones hold mail (never online together) · M

**Status (2026-12-25):** reading the code showed that rows 1 and 4 already work (`take_node`, `follow_nodes`; `Outcome::Held` in `outbox.rs`). Rows 2 and 3 are written: a button after scanning, the same offer in the chat for someone who turns on helper mode later, and a one-time suggestion that says what helper mode does. Not yet run on phones.

Helper mode already stores encrypted mail for contacts while the phone charges on Wi-Fi, and can be reached through Tor. What was missing:

| Task | Area | Size |
|---|---|---|
| Someone who uses a friend's helper keeps its onion address too, not only the direct one (open in the T2 log). Without it they can't collect their mail from another network. | mesh-core | S |
| After adding a contact who runs a helper, offer it: "Bob can hold messages for you while you're offline" | android | S |
| Suggest helper mode to people with Tor on, explaining that its address lets others see when the helper is online | android | S |
| Send to the mailbox when the receiver can't be reached, **and** keep trying directly; check for duplicates | mesh-core | S |

A helper can't read the messages. In `friends` scope it knows which contacts use it. One friend with an old phone on a charger covers a whole circle.

### P13-e · Groups through Tor (J5) · L

**Status (2026-12-29):** option A is built, photos included (PROTOCOL §5.5.7 and §5.5.8). Not yet tried on phones; the steps are in CHAT_DEMO.md.

Group members may not be each other's contacts, and today group cards hide the phone's onion address on purpose.

| Option | How | Cost |
|---|---|---|
| **A. Pass through members (recommended)** | Members who are contacts deliver to each other, and a shared contact, usually an admin, passes on sealed copies for the rest | Slower; needs a member in between who is online. Nobody's address is revealed. |
| B. A second onion address per group | Each phone hosts one more service per group, for members only | Direct, but more battery and data for each group |
| C. Put the phone's address in group cards | Simplest | Every member could see when you are online, contact or not. Rejected. |

Write the design into PROTOCOL §5.5 first and review it; then build. Media between members who aren't contacts is a second step.

**D29:** A or B. Recommendation: A, with a friend's helper as mailbox where there is one.

### P13-f · Adding someone in one step (J6, J7) · M

**Status (2026-12-29):** the pass is built and tested without a phone: Alice sends her code once, Bob adds it, she accepts, and she never needs his. How it works is in PROTOCOL §6.7. Tried over the real Tor network with two complete apps on a PC (`mesh-core/tests/tor_invite.rs`): with Tor running, the request is there after 4 s, and what Bob wrote 8 s after Alice accepts. Open: a try on two phones. The link isn't started.

| Task | Area | Size |
|---|---|---|
| **Invite pass:** a one-time secret in the code. It lets one stranger through the Tor door to deliver a contact request and nothing else. It ends on first use, or after 7 days. | mesh-crypto, mesh-net, mesh-core | M |
| Limits on callers, checked before any other work. Not a lockout after failed passes, as planned at first: a stranger could then shut everybody out with wrong ones, and 128 random bits can't be guessed anyway. | mesh-net | S |
| Shareable link carrying the card after `#`, so the web host never sees it. A static page is enough (GitHub Pages, for example); it isn't part of message delivery. | android, web | S |
| ~~**Lost contacts:** keep the old onion address for 7 days after a change, except after blocking or removing someone~~ Nothing to build: the address changes only then, or on a new phone, which doesn't have the old one's key. | | |

This is security-critical, so the gate stays as it is and lets only contacts in. The pass has a port of its own, where nothing but one contact request can be left. The abuse tests are in `mesh-net/src/letterbox.rs` and `mesh-core/tests/invites.rs`, and the fuzz target is `contact_request`.

**Phone test.** Two phones on different networks, no node, **Use Tor when needed** on, neither has the other:

| Step | What should happen |
|---|---|
| 1. Alice sends her code from Add a contact. Bob copies the message and pastes it | Bob reads that Alice gets a request, and isn't asked to send his code |
| 2. Bob writes "hi" | His chat says that the request is on its way, then that Alice has it |
| 3. Alice accepts the request | "hi" arrives, and the note in Bob's chat goes away |
| 4. Both remove each other. Bob adds a new code of Alice's and waits until she has his request. Before she accepts, he removes her and adds the same code again | The chat says that her code no longer works, and offers to send his |
| 5. Bob sends his code from there. Alice pastes it | Both can write |
| 6. Alice leaves her code on the screen while a third person, or Bob after removing her, adds it | A few seconds later she shows another code |
| 7. Bob turns **Use Tor when needed** off, removes Alice and adds a new code of hers | He reads that the request may not get there without Tor, with a way to Settings. Once Tor is on, she gets it |

Write down how long 2 and 3 take. Both phones have to be on the new version.

## 4. Order

1. Commit the current work and get CI green.
2. **P13-a.** Stop and rethink if it fails.
3. **P13-b.**
4. **P13-d:** small, and it closes the worst gap with no outside service.
5. **P13-c** (D26).
6. **P13-f.**
7. **P13-e** (D29).

About 6–8 weeks for one developer, plus device time. Builds and tests run in CI.

## 5. Acceptance

Two phones on different networks, with **no node added on either**:
1. Install, add each other and chat, with no mention of nodes.
2. Close Bob's app and send: he is notified within 2 minutes with push or "Always connected", in 19 of 20 tries.
3. Turn Bob off, send, turn Alice off, then turn Bob on: the message arrives from Carol's helper.
4. A stranger with an old code gets nothing through.
5. A group of three where two aren't contacts: everyone gets every message once.

## 6. Risks

| Risk | What we do |
|---|---|
| Arti's onion hosting isn't marked stable | Pin the version; run the ignored network test by hand before each release |
| Networks and countries that block Tor | Same Wi-Fi and direct connections still work; say so in the app. Bridges later. |
| Battery | P13-a measures it before we promise anything |
| Slow photos and videos through Tor | Measure; it moves two chunks at a time today |
| No servers means no calls between networks for now | Tor is probably too slow for good calls. Calls would need direct connections. |

## 7. Dropped from the first draft

- Two project servers, their monitoring and DNS names.
- Google push signed by nodes.
- Merging one server's UDP and TCP addresses into one node. Still worth fixing for people who run a node, but it no longer blocks delivery. From reading: `add_node` stores each address separately, so one server can take several of a card's three mailbox places.

## 8. Sources

- UnifiedPush embedded FCM distributor: <https://unifiedpush.org/kdoc/embedded_fcm_distributor/>
- ntfy limits: <https://docs.ntfy.sh/config/>
