# Android debug signing in CI

## Why updates fail

Android installs an APK over an existing app only if both are signed with the same key. The app has no signing configuration, so Gradle signs debug builds with `~/.android/debug.keystore`. Each GitHub Actions runner starts empty and generates a new random keystore, so every CI build carries a different signature. Installing one over the last then fails with:

> App not installed as package conflicts with an existing package.

## Debug builds have their own package

Debug builds use the application ID `org.mesh.android.debug`. If a clean install still says "package conflicts with an existing package", something on the phone still holds the old ID `org.mesh.android` with another key: a copy in Android 15's Private Space, a work profile, Secure Folder or a "second space", or an unrelated app with that package. The installer shows the same message for a conflicting permission or provider name, and every such name here derives from the application ID. A separate debug ID avoids all of that, and lets a debug build sit beside a release build.

## Fix: one fixed debug key, kept as a repository secret

The `android` job in `.github/workflows/ci.yml` writes the secret `DEBUG_KEYSTORE_B64` to `~/.android/debug.keystore` before building, and points Gradle there with `ANDROID_USER_HOME`: GitHub's runners set `XDG_CONFIG_HOME`, where Gradle would look first. After the build it checks that the APK is signed with that key. It skips both steps while the secret doesn't exist.

Do **not** commit the keystore. Whoever holds it can build an APK that installs over Mesh as an "update" and reads its data. Treat it like any signing key.

1. Generate the keystore on your own machine. It uses Gradle's default debug alias and passwords, so no Gradle change is needed:

   ```bash
   keytool -genkeypair -v -keystore mesh-debug.keystore -storepass android -alias androiddebugkey -keypass android -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Mesh Debug"
   ```

2. Base64-encode it:

   ```bash
   base64 -w0 mesh-debug.keystore > mesh-debug.keystore.b64
   ```

   On macOS, use `base64 -i mesh-debug.keystore -o mesh-debug.keystore.b64`.

3. In GitHub, open the repository's **Settings → Secrets and variables → Actions → New repository secret**. Name it `DEBUG_KEYSTORE_B64` and paste the contents of `mesh-debug.keystore.b64`.

4. Store `mesh-debug.keystore` somewhere safe, such as a password manager, and delete the local `.b64` file.

Once the secret is set, every later CI build is signed with the same key and installs as an update. **One more uninstall is needed:** the app on the phone today was signed by a random runner key, so the first build with the fixed key can't update it either. Export a Mesh backup first (Settings), uninstall, install, and restore it during setup.

## Release builds

Release builds need their own key, separate from this debug one and never in the repository or in CI logs. Make it once, and keep it and its password somewhere safe: without it, nobody who installed Mesh can update it.

```bash
keytool -genkeypair -v -keystore mesh-release.jks -alias mesh -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=Mesh"
```

The name in `-dname` is in every APK, for anyone to read, so it says only "Mesh".

CI builds the release APK without a signature (artifact `mesh-release-unsigned`), and the key stays on its owner's computer. Sign it there; `apksigner` is in the Android SDK's `build-tools` and asks for the password:

```bash
apksigner sign --ks mesh-release.jks --ks-key-alias mesh --out mesh.apk app-release-unsigned.apk
apksigner verify --print-certs mesh.apk
```

On that computer, `./gradlew assembleRelease` can also build and sign in one go, when these environment variables are set. Without the first one, release builds come out unsigned.

| Variable | Value |
|---|---|
| `MESH_RELEASE_KEYSTORE` | Full path of the keystore |
| `MESH_RELEASE_STORE_PASSWORD` | Its password |
| `MESH_RELEASE_KEY_ALIAS` | `mesh`, as above |
| `MESH_RELEASE_KEY_PASSWORD` | Only if the key has a password of its own |

## Version numbers

Android installs an update only if its version code isn't lower than the installed one. CI builds use the number of the workflow run, so a later build always updates an earlier one, and an older APK doesn't install over a newer one without uninstalling Mesh first (make a backup). Builds made by hand have version code 1; set `GITHUB_RUN_NUMBER` to give them another.
