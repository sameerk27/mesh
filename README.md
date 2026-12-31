# Mesh

Mesh is an Android messenger without accounts and without a central server. Phones write to each other directly, or through Tor when they are on different networks. Messages are end-to-end encrypted, and nobody has to run a server for it to work.

> **Mesh is experimental.** Nobody outside the project has reviewed its security, and it has had little use on real phones. Don't rely on it where a leaked or lost message could hurt someone.

## What it does

- **No accounts.** You are a key pair made on your phone. There is no phone number, email address or sign-up.
- **Adding people.** Scan each other's QR code, or send your code in a message. Whoever adds it sends you a contact request.
- **Messages.** Text, photos, videos, GIFs, voice messages and files, with replies, reactions, edits, delete for everyone and disappearing messages.
- **Groups** of up to 50 people, with mentions.
- **On your phone.** The database is encrypted. There is an optional app lock, and you can make encrypted backups.

## What it doesn't do

- **Both phones have to be online at the same time**, because no server holds mail. Until then a message waits on the sender's phone. With **Always connected** on, a phone can also be reached while Mesh is closed. A friend's phone or a node of your own can hold mail, if you want that.
- There are no calls, no iPhone app, and no way to use one identity on several devices.
- It doesn't hide that you use Mesh or Tor. A contact can see your IP address when the connection to them is direct.
- There is no protection against future quantum computers.

The [threat model](docs/PROTOCOL.md#11-threat-model) lists who can learn what, and the weaknesses we know of.

## How far it is

| Part | State |
|---|---|
| Messages between two phones | Worked in a first test |
| Two phones on different networks, through Tor | Works between two copies of the core on a PC, over the real Tor network. Not confirmed on phones yet |
| Adding someone with only one code, and groups without a node | Covered by automated tests. Not tried on several phones yet |
| Processors | CI builds and tests for 64-bit ARM (`arm64-v8a`) only |
| Releases | None yet. You have to build the app yourself |

## How a message travels

Mesh tries these in order:

1. **Directly**, on the same Wi-Fi or over the internet.
2. **Into a mailbox** on a node, if the receiver uses one. This is optional, and no node is built in.
3. **Through Tor**, to an onion service on the receiver's phone. Only accepted contacts get in. Anyone else who has your code can leave one contact request and nothing more.
4. If none of that works, the message **waits** on the sender's phone, which tries again.

One-to-one chats use Olm (the Double Ratchet) and groups use Megolm, both from [vodozemac](https://github.com/matrix-org/vodozemac). The connections use [libp2p](https://github.com/libp2p/rust-libp2p) and [Arti](https://gitlab.torproject.org/tpo/core/arti), the Tor Project's Rust implementation.

## Build it

### Android app

You need Android 8.0 or newer on the phone, and on the computer:

- JDK 17
- Android SDK with platform 35, build tools 35.0.0 and NDK 27.2.12479018
- Rust 1.89 or newer
- Perl and `make`, because OpenSSL is built from source

```bash
rustup target add aarch64-linux-android
cargo install cargo-ndk --locked
cd android
./gradlew assembleDebug -PmeshAbis=arm64-v8a
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

The first build takes a while. Windows needs [a few extra steps](docs/P4_DEMO.md#building-on-windows).

### Core and tests

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

`mesh-cli` is a small test client for the desktop; [docs/P3_DEMO.md](docs/P3_DEMO.md) shows how to use it. To run a node of your own, see [docs/SERVER_SETUP.md](docs/SERVER_SETUP.md).

## What is where

| Folder | Contents |
|---|---|
| `android/` | The app: Kotlin and Jetpack Compose |
| `crates/mesh-core` | Sending and receiving, contacts, groups |
| `crates/mesh-crypto` | Identity, contact cards and encryption, on top of vodozemac |
| `crates/mesh-net` | libp2p, Tor, and finding other phones |
| `crates/mesh-store` | The encrypted database (SQLCipher) |
| `crates/mesh-proto` | The wire format |
| `crates/mesh-ffi` | Kotlin bindings for the core |
| `crates/mesh-node` | The optional node: mailbox, relay and lookup |
| `crates/mesh-cli` | Desktop test client |
| `crates/mesh-fuzz`, `fuzz/` | Fuzz targets |
| `docs/` | [The protocol](docs/PROTOCOL.md), plans and test guides |

## Licence

Mesh is under the [Apache License 2.0](LICENSE). Code taken from other projects is listed in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
