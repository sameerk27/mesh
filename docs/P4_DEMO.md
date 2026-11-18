# P4 demo: two phones, text only

The done-criterion from BUILD_PLAN.md P4: two phones on mobile data from different carriers add each other by QR and chat. Messages still arrive after one phone is switched off and back on.

`cargo test -p mesh-ffi` covers the FFI layer on one machine (onboarding, reopening the encrypted store, swapping cards, queueing text, blocking).

## 1. Build the APK

Prerequisites (BUILD_PLAN §1): JDK 17, Android SDK with platform 35 and NDK `27.2.12479018`, Rust with the `aarch64-linux-android` target (add `armv7-linux-androideabi` and `x86_64-linux-android` for all ABIs), and `cargo install cargo-ndk`.

```bash
cd android
./gradlew assembleDebug -PmeshAbis=arm64-v8a   # one ABI: faster
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

Gradle runs `cargo ndk` for `mesh-ffi` and then generates the Kotlin bindings (`org.mesh.ffi`) from the built library. CI does the same on Linux and uploads the APK as `mesh-debug-apk`.

### Building on Windows

The first native build compiles OpenSSL for Android and takes about 40 minutes; later builds reuse it. Linux and CI need none of the following. On Windows, OpenSSL's Android build needs three workarounds:

1. **No `(` or spaces in any path the OpenSSL Makefile sees.** It runs the compiler through `sh` without quoting the path, so a user folder such as `SamirKhan(Infrassist` breaks it. Reach the NDK through a junction, and put the Android target dir somewhere plain.
2. **A Unix-style Perl.** Strawberry Perl, which the desktop build needs, is rejected for Android targets. Git's MSYS Perl works once a few pure-Perl modules it lacks are copied in from Strawberry Perl.
3. **A `make`:** a copy of Strawberry's `gmake.exe` works.

One-time setup, from Git Bash:

```bash
B=/c/Users/Public/mesh; S=/c/Strawberry/perl/lib
mkdir -p $B/shim/perl5/{Params,Module/Load,Locale/Maketext,IPC}
cmd //c mklink //J 'C:\Users\Public\mesh\ndk' "$(cygpath -w "$LOCALAPPDATA/Android/Sdk/ndk/27.2.12479018")"
cp $S/Params/Check.pm $B/shim/perl5/Params/
cp $S/Module/Load/Conditional.pm $B/shim/perl5/Module/Load/
cp $S/Locale/Maketext/Simple.pm $B/shim/perl5/Locale/Maketext/
cp $S/IPC/Cmd.pm $B/shim/perl5/IPC/
cp -r $S/ExtUtils $S/Pod $B/shim/perl5/
cp /c/Strawberry/c/bin/gmake.exe $B/shim/make.exe
```

Then, in each Git Bash shell you build from:

```bash
B=/c/Users/Public/mesh
export ANDROID_NDK_HOME=C:/Users/Public/mesh/ndk CARGO_TARGET_DIR=C:/Users/Public/mesh/target \
  OPENSSL_SRC_PERL="C:/Program Files/Git/usr/bin/perl.exe" PERL5LIB='\Users\Public\mesh\shim\perl5' \
  PATH="$B/shim:/usr/bin:$PATH" \
  GRADLE_OPTS=-Djdk.net.unixdomain.tmpdir=C:/Users/Public/mesh-tmp \
  JAVA_TOOL_OPTIONS=-Djdk.net.unixdomain.tmpdir=C:/Users/Public/mesh-tmp \
  MESH_ANDROID_BUILD_DIR=C:/Users/Public/mesh/android-build
cd android && ./gradlew assembleDebug -PmeshAbis=arm64-v8a
adb install -r C:/Users/Public/mesh/android-build/app/outputs/apk/debug/app-debug.apk
```

Notes:
- `PERL5LIB` is drive-relative (`\Users\…`) on purpose: a `C:` prefix gets split at the colon on its way through cargo.
- An explicitly set `OPENSSL_SRC_PERL` takes precedence over `.cargo/config.toml`, so the desktop build still uses Strawberry Perl. The Gradle bindgen task builds a host tool, so it drops these overrides itself.
- `MESH_ANDROID_BUILD_DIR` keeps Gradle output out of OneDrive, which drops `desktop.ini` files into build folders and breaks incremental builds.
- The `jdk.net.unixdomain.tmpdir` setting fixes Gradle's "Unable to establish loopback connection" error, which the JDK raises when the temp path contains `(`.

## 2. One community node

Run a node on a VPS as in [P3_DEMO.md](P3_DEMO.md) §1 and copy its `MESHNODE1:` line. To scan it instead of pasting it, turn it into a QR code, e.g. `qrencode -t ansiutf8 'MESHNODE1:…'`.

## 3. Two phones

On each phone, with mobile data on and Wi-Fi off, using different carriers:

1. **Create identity** (screen 1).
2. **Network** tab → paste or scan the node code → **Add node**. The strip on Chats turns green ("Connected · …") once the node is reached.
3. Phone A: **Chats** → QR icon (screen 4). Phone B: **+** → **Scan their code** (screen 7) → **Start chatting**. B now has A as a verified contact.
4. Swap: B shows its code, A scans it. (If only one side scans, the other side gets a **contact request**, screen 8, when the first message arrives.)
5. Chat (screen 3). Ticks: clock = queued, envelope = in their mailbox, ✓ = sent directly, ✓✓ = delivered, light ✓✓ = read.

## 4. Offline delivery

1. Switch phone B off.
2. Send from A. The message shows "In B's mailbox" (envelope icon).
3. Switch B on and open Mesh. Within about 20 seconds (the mailbox poll while the app is open) the message appears, and A's ticks move to ✓✓.

Also check the offline banner (screen 11): put A in flight mode and send. The bubble is dashed ("Queued"), the dark banner offers **Retry**, and the message goes out by itself when the network comes back (the ConnectivityManager hook retries the outbox at once).

## What P4 does not include yet

- Media (P5), notifications and background wake-up (P6): Mesh is online only while it is open, plus 60 seconds after you leave it.
- App lock, backup, the full Network screen with live stats (P7).
- The canvas fonts (Inter, Space Grotesk): the app uses the system sans-serif until the font files are bundled under `res/font`.
