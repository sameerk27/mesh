plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val meshAbis = (findProperty("meshAbis") as String).split(",").map { it.trim() }.filter { it.isNotEmpty() }
// Cargo features for mesh-ffi: Tor, unless switched off (gradle.properties).
val meshFeatures = (findProperty("meshFeatures") as String?).orEmpty().trim()

// The release key stays outside the repository (docs/ANDROID_SIGNING.md).
// Without it, release builds come out unsigned.
val releaseKeystore: String? = System.getenv("MESH_RELEASE_KEYSTORE")?.takeIf { it.isNotBlank() }

android {
    namespace = "org.mesh.android"
    compileSdk = 35
    ndkVersion = "27.2.12479018"

    defaultConfig {
        applicationId = "org.mesh.android"
        minSdk = 26 // D4
        targetSdk = 35
        // Goes up with every CI build; 1 when built by hand.
        versionCode = System.getenv("GITHUB_RUN_NUMBER")?.toIntOrNull() ?: 1
        versionName = "0.1.0"
        // Only ABIs the Rust core was built for; others would crash at load.
        ndk { abiFilters += meshAbis }
    }

    signingConfigs {
        if (releaseKeystore != null) {
            create("release") {
                storeFile = file(releaseKeystore)
                storePassword = System.getenv("MESH_RELEASE_STORE_PASSWORD")
                keyAlias = System.getenv("MESH_RELEASE_KEY_ALIAS")
                keyPassword = System.getenv("MESH_RELEASE_KEY_PASSWORD") ?: storePassword
            }
        }
    }

    buildTypes {
        // Debug builds are their own app (org.mesh.android.debug): they can't
        // collide with anything holding org.mesh.android (a hidden copy in
        // Private Space or a "second space", or another app's package), and
        // they sit beside a release build. See docs/ANDROID_SIGNING.md.
        debug {
            applicationIdSuffix = ".debug"
            versionNameSuffix = "-debug"
        }
        release {
            signingConfig = signingConfigs.findByName("release")
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures {
        compose = true
    }
    testOptions {
        // JVM unit tests (src/test): framework calls such as Log return
        // defaults instead of throwing. The tests cover app logic, not Android.
        unitTests.isReturnDefaultValues = true
    }
    packaging {
        resources.excludes += "/META-INF/{AL2.0,LGPL2.1}"
        // cargo-ndk copies every cdylib in the graph; only mesh_ffi is ours.
        jniLibs.excludes += "**/libif_watch.so"
    }
    sourceSets["main"].apply {
        jniLibs.srcDir(layout.buildDirectory.dir("rustJniLibs"))
        java.srcDir(layout.buildDirectory.dir("generated/uniffi"))
    }
}

kotlin {
    jvmToolchain(17)
}

// ───────────── Rust core: cargo-ndk + UniFFI bindings ─────────────
//
// The Rust workspace is the repository root (one level up). The core is
// always built in release mode: debug libp2p/OpenSSL builds are huge and slow.

val repoRoot: File = rootDir.parentFile
val rustJniLibs = layout.buildDirectory.dir("rustJniLibs")
val uniffiOut = layout.buildDirectory.dir("generated/uniffi")

val cargoNdk by tasks.registering(Exec::class) {
    group = "rust"
    description = "Builds libmesh_ffi.so for $meshAbis with cargo-ndk"
    workingDir = repoRoot
    inputs.dir(repoRoot.resolve("crates"))
    inputs.dir(repoRoot.resolve("vendor"))
    inputs.files(repoRoot.resolve("Cargo.toml"), repoRoot.resolve("Cargo.lock"))
    inputs.property("abis", meshAbis)
    inputs.property("features", meshFeatures)
    outputs.dir(rustJniLibs)
    // An ANDROID_NDK_HOME already set wins (see docs/P4_DEMO.md for Windows paths).
    doFirst {
        if (System.getenv("ANDROID_NDK_HOME").isNullOrEmpty()) {
            environment("ANDROID_NDK_HOME", android.ndkDirectory.absolutePath)
        }
    }
    val args = mutableListOf("cargo", "ndk", "-P", "26", "-o", rustJniLibs.get().asFile.absolutePath)
    meshAbis.forEach { args += listOf("-t", it) }
    args += listOf("build", "--release", "-p", "mesh-ffi")
    if (meshFeatures.isNotEmpty()) args += listOf("--features", meshFeatures)
    commandLine(args)
}

val uniffiBindings by tasks.registering(Exec::class) {
    group = "rust"
    description = "Generates the Kotlin bindings for mesh-ffi"
    dependsOn(cargoNdk)
    workingDir = repoRoot
    inputs.dir(rustJniLibs)
    inputs.file(repoRoot.resolve("crates/mesh-ffi/uniffi.toml"))
    outputs.dir(uniffiOut)
    // This builds a host binary: drop the Android-only OpenSSL/target overrides
    // so the host keeps its own Perl and target directory.
    doFirst {
        listOf("OPENSSL_SRC_PERL", "PERL5LIB", "CARGO_TARGET_DIR").forEach { environment.remove(it) }
    }
    val lib = rustJniLibs.get().asFile.resolve("${meshAbis.first()}/libmesh_ffi.so")
    commandLine(
        "cargo", "run", "-q", "-p", "mesh-ffi", "--features", "bindgen", "--bin", "uniffi-bindgen", "--",
        "generate", "--library", lib.absolutePath, "--language", "kotlin", "--no-format",
        "--out-dir", uniffiOut.get().asFile.absolutePath,
    )
}

tasks.named("preBuild") { dependsOn(uniffiBindings) }

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2025.06.01")
    implementation(composeBom)
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    debugImplementation("androidx.compose.ui:ui-tooling")

    implementation("androidx.core:core-ktx:1.16.0")
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.9.1")
    implementation("androidx.lifecycle:lifecycle-process:2.9.1")
    implementation("androidx.navigation:navigation-compose:2.9.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")

    // Wake-up (P6, §7.5): UnifiedPush instead of FCM, plus WorkManager's
    // 15-minute fallback. Neither needs Google Play Services (D2).
    implementation("org.unifiedpush.android:connector:3.3.5")
    implementation("androidx.work:work-runtime-ktx:2.10.5")

    // Media (P5, §8.1): Transformer re-encodes video to 720p H.264; ExoPlayer
    // plays it back; ExifInterface reads image rotation on API < 28.
    val media3 = "1.6.1"
    implementation("androidx.media3:media3-transformer:$media3")
    implementation("androidx.media3:media3-effect:$media3")
    implementation("androidx.media3:media3-common:$media3")
    implementation("androidx.media3:media3-exoplayer:$media3")
    implementation("androidx.media3:media3-ui:$media3")
    implementation("androidx.exifinterface:exifinterface:1.3.7")

    // UniFFI's Kotlin bindings call into libmesh_ffi.so through JNA.
    implementation("net.java.dev.jna:jna:5.17.0@aar")

    // QR: ZXing encodes and decodes (no Play Services, so F-Droid can ship it, D2).
    implementation("com.google.zxing:core:3.5.3")
    val camerax = "1.4.2"
    implementation("androidx.camera:camera-camera2:$camerax")
    implementation("androidx.camera:camera-lifecycle:$camerax")
    implementation("androidx.camera:camera-view:$camerax")
    implementation("androidx.camera:camera-video:$camerax") // camera-view brings it along anyway

    // JVM unit tests: ./gradlew testDebugUnitTest
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.10.2")
}
