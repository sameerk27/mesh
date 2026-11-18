# P5 demo: media

The done-criterion from BUILD_PLAN.md P5: a 50 MB video sends directly, and a 20 MB video sends through the mailbox. Switching from Wi-Fi to LTE mid-transfer resumes without starting over.

On one machine, `cargo test -p mesh-core --test media` covers all three with a few MB each: a direct download from the sender's device, a transfer through the recipient's mailbox chunk store while the sender is offline, and a download interrupted half-way that resumes from the chunks already stored. `cargo test -p mesh-node` covers the chunk store itself (deposit token, hash check, quota, rate limit, TTL).

## How media moves (PROTOCOL.md §8)

1. The app prepares the file (§8.1). Photos are resized to 2048 px and saved as WebP 80, which drops EXIF. Videos are converted to 720p H.264/AAC at about 1.5 Mbps.
2. `send_media` encrypts the file into 64 KiB chunks, stores them encrypted, and queues the manifest like any other message. The manifest's `sources` name the recipient's own mailboxes.
3. The recipient's transfer worker fetches missing chunks from the sender's device over `/mesh/chunk`, with 8 requests in flight. If the sender can't be reached, it fetches them from the mailbox chunk store instead.
4. If the manifest went through a mailbox or a relay (relays cap circuits at 8 MiB, §6.5), the sender also uploads every chunk to the recipient's mailbox with `PutChunk`. Each upload is authorised by the deposit token `HMAC(inbox_id, "mesh/chunk" || chunk_id)`.
5. Every chunk is checked against the manifest (BLAKE3 ID and AEAD tag) before it is stored, and the store records which chunks are done. An interrupted transfer therefore carries on where it stopped: on the next attempt, on restart, or at once when the network changes.

## 1. Desktop: the CLI

Set up a node and two clients as in docs/P3_DEMO.md (`init`, `nodes add`, `card`, `add`). Then make test files:

```bash
head -c 50000000 /dev/urandom > big.mp4      # 50 MB
head -c 20000000 /dev/urandom > mid.mp4      # 20 MB
```

**Direct (50 MB).** Keep Bob listening; received files are saved to `<data>/downloads/`:

```bash
mesh-cli --data bob listen
mesh-cli --data alice send-file Bob big.mp4
```

Bob prints `transfer …%` lines, then `saved …/downloads/<id>.mp4`. Check it with `cmp big.mp4 bob/downloads/<id>.mp4`. Alice stays online while Bob fetches; `--wait` sets how long (default 600 s).

**Mailbox (20 MB).** Stop Bob first. Then:

```bash
mesh-cli --data alice --force-mailbox send-file Bob mid.mp4
```

Alice prints `In Bob's mailbox; they will get it from there.` and exits. Start Bob with `mesh-cli --data bob --force-mailbox listen`. He fetches the manifest from his mailbox, then the chunks from the chunk store, and saves the file. The mailbox copies are deleted after the download. The node keeps any it doesn't get for 7 days (`--chunk-ttl-days`), within 512 MiB per account (`--chunk-quota-mib`).

**Resume.** Start the 50 MB direct transfer again and press Ctrl-C in Bob's `listen` half-way through. Run `listen` again: the first progress line starts at the percentage where it stopped, not at 0.

## 2. Phones

Build and install as in docs/P4_DEMO.md. The new build adds Media3 and ExifInterface; the first build downloads them.

1. In a conversation, tap the paperclip, then **Photo or video**. The picker needs no storage permission. Confirm in the dialog; **Send original size** skips the resize.
2. The recipient sees the thumbnail at once. Photos download automatically; videos download automatically on Wi-Fi only; files never do. Change these rules under **Network → Auto-download**. Anything not downloaded shows a download button with its size.
3. Tap a downloaded photo or video to open the viewer: pinch to zoom photos; videos play with ExoPlayer. The save button writes a copy wherever you choose. The decrypted copy lives in the app cache only while the viewer is open.

**Done-criterion runs:**

- *50 MB direct:* both phones open, on the same Wi-Fi or with hole punching working. Record a long video at a high bit rate or pick one, and send it with **Send original size** so it stays near 50 MB. Check that the conversation header says "direct connection".
- *20 MB through the mailbox:* turn the recipient's phone off (or close the app and wait 60 s). Send a 20 MB video. The bubble shows "Copying to their mailbox"; wait for it to finish, then turn the sender off too. Turn the recipient back on: the video arrives from the mailbox.
- *Wi-Fi → LTE:* start a large direct download, then turn Wi-Fi off on the recipient. The ConnectivityManager hook calls `on_network_changed`, which retries the transfer at once over LTE (direct, or through the mailbox if the sender uploaded it). The progress ring continues from where it was.

## Known gaps

- **Video metadata.** Transformer re-encodes the streams, but whether every container-level field is dropped (for example an `©xyz` location atom some cameras write) has not been checked. Check a converted file from each test phone with `exiftool` before relying on it. Photos are safe: they are re-encoded from pixels.
- **Sender must stay online for direct transfers.** A recipient who can't reach the sender (and who got the manifest directly) waits until the sender is back. Mailbox upload only happens when the manifest itself did not go over a direct connection.
- Transfers run only while the app is open. Background wake-up is P6.
- The 64 MiB core limit is above the 50 MB video cap. The manifest's chunk list must fit in one 64 KiB payload, which allows about 100 MB.
