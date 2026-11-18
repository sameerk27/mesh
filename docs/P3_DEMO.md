# P3 demo: two laptops, one VPS node, three paths

This is the P3 "done when" check from [BUILD_PLAN.md](BUILD_PLAN.md):

> Two laptops on different networks (one on a phone hotspot) exchange text through one VPS node, covering all three paths: direct, relay and mailbox.

You will:

1. Run `mesh-node` on a VPS. It provides the DHT, the circuit relay and the mailbox.
2. Install the `mesh` CLI on two laptops, called **A** and **B** here.
3. Exchange contact cards.
4. Send one message over each delivery path from PROTOCOL.md §6.4, and record which path carried it.

Placeholders in angle brackets, such as `<VPS_PUBLIC_IP>` and `<NODE_PEER_ID>`, are values you fill in. Nothing in this document is a real address.

---

## 0. What you need

| Item | Notes |
|---|---|
| VPS | Any Linux box with a public IPv4 address. 1 vCPU and 512 MB RAM is enough. |
| Firewall on the VPS | Allow inbound **UDP 4001** (QUIC) and **TCP 4001**. Check both the host firewall (`ufw`/`firewalld`) and the provider's security group. |
| Laptop A | On any network, for example home Wi-Fi. |
| Laptop B | On a **different** network. A phone hotspot is the real test, because it puts B behind carrier NAT. |
| Rust | 1.89 or newer on whatever machine builds the binaries (`rustup` is fine). |
| Clocks | Laptop clocks must be within ±5 minutes of the VPS. Mailbox requests are signed with a timestamp (§7.3). |

A C compiler, `make` and `perl` are also needed, because SQLCipher and OpenSSL are built from source. Most Linux and macOS dev setups already have them. You don't need `protoc`, since it is bundled.

---

## 1. Build

From the repository root:

```bash
cargo build --release -p mesh-node -p mesh-cli
```

This builds two binaries:

- `target/release/mesh-node`, for the VPS
- `target/release/mesh`, for the laptops

Cross-compiling from a laptop to the VPS is often more trouble than it's worth. Building on each target machine, or using the Docker image in §2b, is simpler.

---

## 2. Deploy the node on the VPS

Pick **one** of the two methods.

### 2a. systemd

1. Copy the repository, or just `target/release/mesh-node` and the `deploy/` folder, to the VPS.

2. Install the binary, the unit and the config file:

   ```bash
   sudo install -m 0755 target/release/mesh-node /usr/local/bin/mesh-node
   ```

   ```bash
   sudo install -m 0644 deploy/mesh-node.service /etc/systemd/system/mesh-node.service
   ```

   ```bash
   sudo install -m 0644 deploy/mesh-node.env /etc/default/mesh-node
   ```

3. **Check where the public IP lives.** Run `ip -4 addr` on the VPS.
   - **The public IP appears on an interface** (typical on Hetzner, DigitalOcean, Vultr and Linode): no config change is needed.
   - **It doesn't appear** (typical on AWS, GCP and Azure, which use 1:1 NAT): edit `/etc/default/mesh-node` and set:

     ```
     MESH_NODE_EXTERNAL=/ip4/<VPS_PUBLIC_IP>/udp/4001/quic-v1,/ip4/<VPS_PUBLIC_IP>/tcp/4001
     ```

   Without a correct external address, the relay refuses reservations and the relay path cannot work.

4. Start it:

   ```bash
   sudo systemctl daemon-reload
   ```

   ```bash
   sudo systemctl enable --now mesh-node
   ```

5. Read the node's address from the log:

   ```bash
   sudo journalctl -u mesh-node -o cat | grep -E "running as|MESHNODE1"
   ```

   Expected output:

   ```
   mesh-node 0.1.0 running as <NODE_PEER_ID>
   MESHNODE1:/ip4/<VPS_PUBLIC_IP>/tcp/4001/p2p/<NODE_PEER_ID>,/ip4/<VPS_PUBLIC_IP>/udp/4001/quic-v1/p2p/<NODE_PEER_ID>
   ```

   Keep the whole `MESHNODE1:…` line. The laptops use it in step 3.

The node's identity is stored in `/var/lib/mesh-node/node.key`. It stays the same across restarts and upgrades. If you delete it, the node gets a new PeerId and every client has to re-add the node.

### 2b. Docker

1. Build the image on the VPS, from the repository root:

   ```bash
   docker build -f crates/mesh-node/Dockerfile -t mesh-node .
   ```

2. Run it. Pass `--external` with the VPS's **public** IP, because inside a container the node can only see the container's own address.

   ```bash
   docker run -d --name mesh-node --restart unless-stopped -p 4001:4001/udp -p 4001:4001/tcp -v mesh-node:/data mesh-node --external /ip4/<VPS_PUBLIC_IP>/udp/4001/quic-v1 --external /ip4/<VPS_PUBLIC_IP>/tcp/4001
   ```

3. Read the node's address from the log:

   ```bash
   docker logs mesh-node 2>&1 | grep -E "running as|MESHNODE1"
   ```

### Checkpoint

From a laptop, check that the node's ports are reachable. Testing TCP is enough here, and QUIC is tested for real in step 5.

```bash
nc -vz <VPS_PUBLIC_IP> 4001
```

The command should report the connection as succeeded or open. If it times out, fix the firewall before going on.

---

## 3. Set up both laptops

Run these steps on **A** and on **B**. Use a different `--name` on each.

1. Create an identity that uses the node:

   ```bash
   mesh init --name alice --node 'MESHNODE1:<paste the whole line from step 2>'
   ```

   Expected output: `created identity "alice" in /home/<you>/.mesh`

   State lives in `~/.mesh`. Use `--home <DIR>` or `MESH_HOME` to keep several identities on one machine.

2. Print your card. This also registers the card's mailbox inboxes with the node.

   ```bash
   mesh card
   ```

   Expected output: one line starting with `MESH1:`, about 600 characters long.

   If you see `warning: could not register the card's inboxes`, the node is unreachable. Go back to the step 2 checkpoint.

3. Send that line to the other laptop over any channel: chat, email or a USB stick. A card lets its holder message you, so share it only with the person it is meant for (§4.2).

4. Add the other person's card:

   ```bash
   mesh add 'MESH1:<their card>'
   ```

   Expected output:

   ```
   added contact #1 "bob"
   safety number: 46536 83808 …
   ```

5. **Compare safety numbers.** Both laptops must print the same 60 digits. If they differ, a card was altered on the way. Stop and exchange cards again.

### Checkpoint

On each laptop, run:

```bash
mesh contacts
```

Each laptop should list the other person.

---

## 4. Keep B online

On **B**, the receiver, leave this command running in a terminal:

```bash
mesh -v listen
```

Expected output:

```
bob is online as <B_PEER_ID>
reachable at:
  /ip4/<VPS_PUBLIC_IP>/udp/4001/quic-v1/p2p/<NODE_PEER_ID>/p2p-circuit/p2p/<B_PEER_ID>
  /ip4/<B_LAN_IP>/udp/<port>/quic-v1/p2p/<B_PEER_ID>
  …
listening (Ctrl-C to stop)…
```

**Checkpoint:** at least one `…/p2p-circuit/…` line must appear. That line is B's relay reservation on the node.

If it's missing, and the log shows `relay reservation request failed` or `Reservation(Unsupported)`, the node has no correct external address. Go back to step 2.3 (systemd) or check the `--external` flags (Docker).

---

## 5. The three paths

Run every command in this section on **A**. Write down the line each `send` prints.

### 5.1 Direct

On A, run:

```bash
mesh send bob "hello direct"
```

Expected output is one of these lines:

```
sent directly to bob's device
sent to bob's device via relay
```

The default send tries B's direct addresses first (§6.4 step 2a), then the relay circuit (step 2b). DCUtR hole punching runs over the relayed connection in the background.

When B is on a phone hotspot, a direct dial from A usually fails, because carrier NAT blocks unsolicited inbound traffic. So "via relay" on the first message is normal. If you send again a few seconds later, it may go direct, if hole punching succeeded in the meantime.

Write down which result you got. The hole-punching success rate on carrier NAT is what P3 is meant to measure (BUILD_PLAN.md §5).

To force a clean, deterministic direct result, put both laptops on the same LAN for this one check. Direct dials and mDNS then succeed.

On B, the `listen` terminal shows the message:

```
18:27:38 alice: hello direct
```

Back on A, after a few seconds:

```bash
mesh messages bob
```

The message should show as `[delivered]` or `[read]`. That status comes from B's receipt, not from the transport ACK (§6.4). A's `send` picks up the receipt from A's mailbox before it exits. If it arrived later, the next `mesh send` or `mesh listen` on A fetches it.

### 5.2 Relay

1. On **B**, stop `listen` with Ctrl-C.
2. On **B**, restart it in relay-only mode. B then advertises only its relay circuit and turns off hole punching:

   ```bash
   mesh -v listen --force-relay
   ```

3. On **A**, run:

   ```bash
   mesh send bob "hello relay" --force-relay
   ```

   Expected output: `sent to bob's device via relay`

### 5.3 Mailbox

1. On **B**, stop `listen` with Ctrl-C. B is now offline.
2. On **A**, run:

   ```bash
   mesh send bob "hello mailbox" --force-mailbox
   ```

   Expected output: `deposited in bob's mailbox (their device was not reachable)`

3. On **B**, come back online:

   ```bash
   mesh listen
   ```

   Expected output:

   ```
   fetched 1 envelope(s) from your mailbox
   18:28:03 alice: hello mailbox
   ```

You can also run step 2 without `--force-mailbox`. With B offline, A tries a direct dial and then the relay, and both fail. A then falls back to the mailbox on its own. That takes a few seconds longer, because of the dial timeouts.

### Checkpoint: done criteria

| Path | Command on A | Expected | Result |
|---|---|---|---|
| Direct | `mesh send bob "hello direct"` | `sent directly…` (same LAN) or `…via relay` (carrier NAT, no hole punch yet) | [TBC] |
| Relay | `mesh send bob "hello relay" --force-relay` (B: `listen --force-relay`) | `sent to bob's device via relay` | [TBC] |
| Mailbox | `mesh send bob "hello mailbox" --force-mailbox` (B offline) | `deposited in bob's mailbox…`, then B fetches it | [TBC] |

Finally, repeat the three sends from **B to A**, so that both directions are covered.

---

## 6. Rehearse on one machine first (optional)

Everything above also works on a single machine with a local node. This is a quick way to check a build before touching the VPS.

The automated version of this rehearsal is `cargo test -p mesh-core --test net`. It covers the direct path with a delivery receipt, the relay-only path and the mailbox-only path.

1. Start a local node in its own terminal:

   ```bash
   mesh-node --data-dir /tmp/mesh-node --port 4001
   ```

2. Copy the `MESHNODE1:` line it prints, and set it as `NODE` in your other terminal. Then create two identities:

   ```bash
   mesh --home /tmp/alice init --name alice --node "$NODE"
   ```

   ```bash
   mesh --home /tmp/bob init --name bob --node "$NODE"
   ```

3. Exchange cards:

   ```bash
   mesh --home /tmp/alice add "$(mesh --home /tmp/bob card)"
   ```

   ```bash
   mesh --home /tmp/bob add "$(mesh --home /tmp/alice card)"
   ```

4. Start Bob listening in a third terminal:

   ```bash
   mesh --home /tmp/bob listen
   ```

5. Back in the second terminal, send a message:

   ```bash
   mesh --home /tmp/alice send bob "hello"
   ```

---

## 7. Troubleshooting

| Symptom | Likely cause | Fix |
|---|---|---|
| `mesh card` warns that it could not register inboxes | The node is unreachable | Check the firewall for UDP and TCP 4001, and that the node is running |
| `listen` prints no `p2p-circuit` address | The relay has no external address, so reservations are refused | Set `MESH_NODE_EXTERNAL` or `--external` to the public IP |
| `send` says `not acknowledged within 60s` | Every path failed. One common cause is that B never registered its inboxes. | Run `mesh -v send …` to see the per-path reasons. Run `mesh card` or `mesh listen` on B once while online. |
| Mailbox shows `MbxUnauthorized` | The laptop clock is more than 5 minutes off | Sync the clock with NTP |
| Mailbox shows `MbxNoSuchInbox` | B's card names inboxes that the node doesn't know yet | Run `mesh listen` or `mesh card` on B while online. A's message stays queued and is retried. |
| `locator lookup: …` in `-v` output | B hasn't published a locator yet, or isn't running `listen` | Start `mesh listen` on B and wait for the `reachable at:` lines |

To get more detail, add `-v` (info) or `-vv` (debug) to any command, or set `RUST_LOG`, for example `RUST_LOG=debug,libp2p=info`.

---

## 8. Known limits of the P3 CLI

These are demo-grade choices. P4 and later phases replace them.

- **The database key is a file** (`~/.mesh/db.key`, mode 0600). On Android, the Keystore wraps it (P4).
- **One-shot `send`.** The CLI has no interactive chat. Messages that weren't acknowledged stay queued, and the next `send` or `listen` retries them with backoff (30 s, rising to a 1 h cap).
- **Text only.** Media is P5.
- **No UnifiedPush wake-up.** B has to be running `listen`, or poll later, to receive messages.
- **The node announces its interface addresses** when `--external` isn't set. This is right for a VPS whose public IP is on an interface, and wrong behind NAT. In that case, set `--external`.
