# Running a Mesh server node

A server node lets phones on mobile data, and behind home or carrier NAT, find each other, relay their first connection and hold mail while a phone is off. Two phones on mobile data can't chat without one. See [P12_PLAN.md](P12_PLAN.md) §1.

This is a systemd install built from source. For Docker, see `deploy/Dockerfile`. Commands assume Ubuntu 22.04 or 24.04. Values in `<...>` are yours to fill in.

## 0. Before you start

| Check | Why |
|---|---|
| A server with a **public IPv4 address** (and IPv6 if your provider gives one) | Phones must reach it from anywhere |
| 1 vCPU, **2 GB RAM** for the build (1 GB works with the swap in step 3), 20 GB disk | The first build compiles OpenSSL and SQLCipher. The node keeps up to 16 GiB of mail and media by default (`--storage-gib`) |
| SSH access with `sudo` | Every step below |
| Read access to the repository | If it's private, have a GitHub token or deploy key ready for step 4 |
| You may open **UDP and TCP port 4001** in the provider's firewall | Phones connect on it |

**Who is affected if it goes wrong:** only this server and the phones you point at it. Nothing on your phones changes until you add the node there (step 14).

**What the node can see:** the IP addresses of phones that connect, how many inboxes each account has, and when mail arrives. Never message content, and never who sent a message (sealed sender), only the IP address it came from. A server node is open to anyone by default, within the abuse limits of PROTOCOL §11.1.

## 1. Connect

```bash
ssh <user>@<SERVER_IP>
```

Check: you have a shell prompt on the server.

## 2. Install build tools

```bash
sudo apt-get update
```

```bash
sudo apt-get install -y build-essential perl make git curl pkg-config
```

Check: `gcc --version` and `perl -v` both print a version.

## 3. Add swap (only with less than 2 GB RAM)

Check how much memory there is:

```bash
free -h
```

If the total is under 2 GB, add 2 GB of swap:

```bash
sudo fallocate -l 2G /swapfile && sudo chmod 600 /swapfile && sudo mkswap /swapfile && sudo swapon /swapfile
```

Check: `free -h` now shows a 2.0G swap line.

## 4. Get the code

```bash
git clone https://github.com/sameerk27/mesh.git
```

```bash
cd mesh
```

Check: `ls` shows `Cargo.toml`, `crates`, `deploy` and `docs`.

## 5. Install Rust (1.89 or newer)

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
```

```bash
source "$HOME/.cargo/env"
```

Check: `rustc --version` prints 1.89 or later.

## 6. Build the node

This takes a while the first time, often 10–30 minutes on a small server.

```bash
cargo build --release -p mesh-node --locked
```

Check: the build ends with `Finished` and this prints a file of a few MB:

```bash
ls -lh target/release/mesh-node
```

## 7. Create the service user

```bash
sudo useradd --system --home /var/lib/mesh-node --shell /usr/sbin/nologin mesh
```

Check: `id mesh` prints a uid and gid.

## 8. Install the binary and the service

```bash
sudo install -m 755 target/release/mesh-node /usr/local/bin/
```

```bash
sudo install -m 644 deploy/mesh-node.service /etc/systemd/system/
```

```bash
sudo systemctl daemon-reload
```

Check: `systemctl cat mesh-node` prints the unit.

## 9. Find the public address

Look it up in your provider's console, or:

```bash
curl -4 -s https://ifconfig.me; echo
```

Write it down as `<SERVER_IP>`. If the server also has a public IPv6 address, note it as `<SERVER_IPv6>`. You only need it once the node listens on IPv6 (P12-b, PR #9).

## 10. Tell the node its public address

```bash
sudo systemctl edit mesh-node
```

In the editor, between the comment lines, add the following and save:

```ini
[Service]
Environment=MESH_NODE_EXTERNAL=/ip4/<SERVER_IP>/udp/4001/quic-v1,/ip4/<SERVER_IP>/tcp/4001
```

Optional, so phones wake within a minute when mail arrives (UnifiedPush):

```ini
Environment=MESH_NODE_PUSH=true
```

Check: `systemctl cat mesh-node` shows your `Environment=` lines at the end.

## 11. Open the firewall on the server

Allow SSH first, so turning the firewall on doesn't lock you out:

```bash
sudo ufw allow 22/tcp
```

```bash
sudo ufw allow 4001/udp
```

```bash
sudo ufw allow 4001/tcp
```

```bash
sudo ufw enable
```

Check: `sudo ufw status` lists `22/tcp`, `4001/udp` and `4001/tcp` as `ALLOW`.

## 12. Open the provider's firewall

In the provider's web console (often called a "security group" or "cloud firewall"), allow inbound **UDP 4001** and **TCP 4001** from anywhere (`0.0.0.0/0`, and `::/0` for IPv6).

Check: the rules show in the console. If you skip this, step 15 fails even though step 11 worked.

## 13. Start the node

```bash
sudo systemctl enable --now mesh-node
```

Check: this shows `active (running)`:

```bash
systemctl status mesh-node --no-pager
```

## 14. Copy the node code

```bash
journalctl -u mesh-node --no-pager | grep MESHNODE1
```

Expected: one line starting `MESHNODE1:/ip4/<SERVER_IP>/...`. Copy all of it, without spaces or line breaks.

If it shows only `127.0.0.1` or a private address (`10.x`, `172.16–31.x`, `192.168.x`), step 10 didn't apply. Check `systemctl cat mesh-node`, then run `sudo systemctl restart mesh-node`.

## 15. Check it's reachable from outside

From a computer that **isn't** the server:

```bash
nc -z -w 5 <SERVER_IP> 4001 && echo "TCP 4001 open"
```

Expected: `TCP 4001 open`. This checks TCP only; UDP is checked by the phones in step 16.

## 16. Add it on the phones

On each phone: Network → paste the `MESHNODE1:` code → **Add node**. Then:
1. The node shows "Connected", and the Network screen headline says reachable.
2. Swap contact codes (scan in person, or send them in a message).
3. Send a message with both phones on mobile data.

## 17. Back up the node key

The node's identity is `/var/lib/mesh-node/node.key`. If you lose it, the node gets a new address (PeerId), and every contact card that names it stops working until people add it again. Copy it somewhere safe:

```bash
sudo cp /var/lib/mesh-node/node.key ~/node.key.backup && sudo chown "$USER" ~/node.key.backup
```

Then copy `~/node.key.backup` off the server, for example with `scp` from your computer, and delete it from the server's home folder.

## 18. Make it a default node in the app (optional)

So that every install uses it with no setup (P12-a), add one address from the `MESHNODE1:` line to `DEFAULT_NODES` in `crates/mesh-ffi/src/lib.rs`. Use the UDP (`/quic-v1`) one, and keep the `/p2p/<PeerId>` part:

```rust
const DEFAULT_NODES: &[&str] = &["/ip4/<SERVER_IP>/udp/4001/quic-v1/p2p/<PEER_ID>"];
```

Then build and ship the app. Installs add it on their next start. Its address and PeerId must then stay fixed: keep `node.key` (step 17) and a static IP, or every install keeps dialling an address that no longer works.

## Updating

From the `mesh` folder, run each in turn:

```bash
git pull
```

```bash
cargo build --release -p mesh-node --locked
```

```bash
sudo install -m 755 target/release/mesh-node /usr/local/bin/
```

```bash
sudo systemctl restart mesh-node
```

`node.key` and `mailbox.db` stay in `/var/lib/mesh-node`, so the code and the PeerId don't change.

## Rollback (remove the node)

Phones that use it fall back to their other nodes. Remove it from each phone first (Network → delete).

```bash
sudo systemctl disable --now mesh-node
```

```bash
sudo rm /etc/systemd/system/mesh-node.service && sudo rm -rf /etc/systemd/system/mesh-node.service.d && sudo systemctl daemon-reload
```

```bash
sudo rm /usr/local/bin/mesh-node
```

To delete the stored mail and the node key too (this can't be undone):

```bash
sudo rm -rf /var/lib/mesh-node
```

```bash
sudo ufw delete allow 4001/udp
```

```bash
sudo ufw delete allow 4001/tcp
```

## Troubleshooting

| Symptom | Likely cause | Check |
|---|---|---|
| The service keeps restarting | Port taken, or the data directory isn't writable | `journalctl -u mesh-node -n 50 --no-pager` |
| The code shows a private IP | `MESH_NODE_EXTERNAL` isn't set | `systemctl cat mesh-node` |
| Step 15 fails | The provider's firewall | Step 12 |
| Phones stay "Connecting…" | UDP blocked somewhere; TCP still works but is slower | Provider firewall UDP rule; `sudo ufw status` |
| The build is killed | Out of memory | Step 3 (swap) |
