# P3 demo: two laptops, one VPS node

The done-criterion from BUILD_PLAN.md P3: two laptops on different networks (one on a phone hotspot) exchange text through one VPS node, covering direct, relay and mailbox paths.
`cargo test -p mesh-core --test network` checks the same three paths on one machine.

## 1. The node (VPS)

```bash
cargo build --release -p mesh-node
./target/release/mesh-node --data-dir /var/lib/mesh-node \
  --external /ip4/<VPS-IP>/udp/4001/quic-v1 --external /ip4/<VPS-IP>/tcp/4001
```

Open UDP and TCP 4001 in the firewall, for IPv4 and IPv6 (with `ufw`, `sudo ufw allow 4001/udp` and `sudo ufw allow 4001/tcp` cover both when `IPV6=yes`, the default). The node prints a `MESHNODE1:` line; copy it.

If the server has a public IPv6 address, announce it too, so phones on IPv6 networks can reach it directly. The node listens on IPv6 itself (P12-b):

```bash
./target/release/mesh-node --data-dir /var/lib/mesh-node \
  --external /ip4/<VPS-IP>/udp/4001/quic-v1 --external /ip4/<VPS-IP>/tcp/4001 \
  --external /ip6/<VPS-IPv6>/udp/4001/quic-v1 --external /ip6/<VPS-IPv6>/tcp/4001
```
For a permanent install use `deploy/mesh-node.service` or `deploy/Dockerfile`.

## 2. Each laptop

```bash
cargo build --release -p mesh-cli
mesh-cli --data alice init Alice
mesh-cli --data alice nodes add 'MESHNODE1:…'
mesh-cli --data alice card      # prints MESH1:… (and registers its inboxes)
```

Do the same for Bob on the other laptop, then swap cards over any channel:

```bash
mesh-cli --data bob add 'MESH1:<alice card>'
mesh-cli --data alice add 'MESH1:<bob card>'
```

## 3. The three paths

Alice stays online with `mesh-cli --data alice listen`. From Bob:

| Path | Command | Expect |
|---|---|---|
| Direct (hole punched or LAN) | `mesh-cli --data bob send Alice "hi"` | `Sent via Direct` (or `Relay` if hole punching failed) |
| Relay | `mesh-cli --data bob --force-relay send Alice "hi"` (Alice also runs `listen --force-relay`) | `Sent via Relay` |
| Mailbox | stop Alice's `listen`, then `mesh-cli --data bob send Alice "hi"` (or add `--force-mailbox`) | `Sent via Mailbox`; Alice sees it on her next `listen` |

Record whether plain `send` reported Direct or Relay on the hotspot: that is the hole-punching success rate BUILD_PLAN §5 asks us to measure.

`RUST_LOG=info` on either side shows reservations, locator publishing and hole-punch results.
