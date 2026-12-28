# P6 demo: wake-up

The done-criterion from BUILD_PLAN.md P6: with the app swiped away, a message shows a notification within 60 seconds through UnifiedPush (ntfy).

On one machine, `cargo test -p mesh-core --test wake` runs the network half: Bob registers a push endpoint, his client shuts down, Alice sends, and the node POSTs an empty body to a local HTTP listener standing in for ntfy. The test then wakes Bob's client and checks that the message is stored. `cargo test -p mesh-node` covers the rate limit (one push a minute per account, plus one trailing push) and the endpoint checks.

## How a closed app gets messages (PROTOCOL.md §7.5)

1. **Push (default).** A UnifiedPush distributor app on the phone (ntfy, for example) gives Mesh an endpoint URL. Mesh hands it to every mailbox node with `Register`. When an envelope is deposited, the node POSTs an empty body to that URL. The distributor wakes Mesh, which connects, drains its mailboxes, lets delivery receipts out, shows notifications and disconnects. The distributor only ever learns that something arrived.
2. **Every 15 minutes (fallback).** A WorkManager job does the same check. It needs no setup. Android may stretch the interval while the phone is idle (Doze).
3. **Always connected (on by default since 2026-12-26).** A foreground service keeps the connection open all the time. On Android 14 and later it is a `specialUse` service, so the 6-hour `dataSync` limit doesn't apply. It comes back after a reboot, and within about 15 minutes if Android stopped it. Android 12 and later allow that only without battery optimisation; otherwise a notification asks to open Mesh.

Push is rate limited to one per minute per account. The first message after a quiet minute wakes the phone at once. A message that lands within a minute of the previous push waits for the end of that minute.

## 1. The node

Push is off by default (§7.1). Turn it on with `--push`, or `MESH_NODE_PUSH=true` in the systemd unit:

```bash
mesh-node --external /ip4/<public-ip>/udp/4001/quic-v1 --push
```

The node prints `UnifiedPush wake sender on`. It only accepts `https` endpoints on public addresses. To test against a local HTTP server, add `--push-allow-local` (never on a public node: clients could then make it send requests inside your network).

## 2. Phones

Build and install as in docs/P4_DEMO.md. The new build adds the UnifiedPush connector and WorkManager.

1. Install **ntfy** on the receiving phone (F-Droid or Play). Open it once. Its default server, ntfy.sh, works. A self-hosted ntfy server works too: set it as the default server in ntfy's settings before the next step.
2. In Mesh, open **Network**, tap the gear, and under **Push wake-ups** tap **Use ntfy**. The section appears only while Mesh uses a node on a server, since no other node sends push. Within a few seconds the line reads "Using ntfy. 1 of 1 nodes will wake this phone." If it says none of your nodes sends push wake-ups, the node is running without `--push`.
3. On Android 13 and later, allow notifications when asked (or under **Notifications** on the same screen).

**Done-criterion run.**

1. Open the recents screen on the receiving phone and swipe Mesh away. Wait at least a minute, so the 60-second grace period ends and any earlier push window closes.
2. Send a message from the other phone.
3. A notification with the sender's name and text appears on the receiving phone within 60 seconds, typically within a few seconds. Tap it to open the chat.

To watch it happen: `adb logcat -s MeshWake MeshPush WM-WorkerWrapper`.

**Hidden previews.** Turn on **Hide message previews**, swipe Mesh away and send again. The notification reads "1 new message", with no name or text. With previews on, the lock screen still shows only "New message" until the phone is unlocked.

**Always connected.** Turn on **Always connected**. The notification stays after you swipe Mesh away. It says what the connection is: "Connecting to Tor…", "Connected", "No internet connection". Messages arrive at once, including from a node without `--push`. Restart the phone: the service comes back by itself.

**15-minute fallback.** Turn push off, swipe Mesh away and send a message. It shows up at the next periodic check, at most about 15 minutes later on an active phone. The settings screen shows the time of the last check. To force idle and test under Doze:

```bash
adb shell dumpsys deviceidle force-idle
adb shell dumpsys deviceidle unforce
```

## Battery

Profile both modes with Battery Historian before relying on always-connected mode (BUILD_PLAN.md risk table). This has not been done yet:

```bash
adb shell dumpsys batterystats --reset
# use the phone normally for a few hours, then:
adb bugreport bugreport.zip
```

Load `bugreport.zip` into Battery Historian and compare push-only against always-connected.

## Known gaps

- **Up to 60 s for a second message.** The one-push-a-minute limit (§7.5) means a message that arrives within a minute of the previous push waits for the trailing push.
- **VAPID distributors.** Some UnifiedPush servers require VAPID-signed pushes. Mesh nodes don't sign; ntfy doesn't need it. The settings screen says so if a distributor refuses.
- **Google Play.** The `specialUse` service needs a written justification and review on Play (§10.2). The F-Droid/APK build (D2) doesn't.
- **Expedited work quota.** Android grants each app a quota of expedited jobs. If it runs out, a wake-up runs as normal background work, which can be delayed.
- **Not yet run on phones.** The steps above are the acceptance run; until it passes on two real phones, P6 is not done.
