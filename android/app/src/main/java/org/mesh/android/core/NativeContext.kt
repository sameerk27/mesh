package org.mesh.android.core

import android.content.Context

/**
 * Hands the JavaVM and application Context to the Rust core (mesh-ffi
 * `android.rs`). libp2p's DNS resolver needs them to read the phone's DNS
 * settings; without this, going online panics. Call once, before
 * [org.mesh.ffi.MeshClient.open].
 */
object NativeContext {
    init {
        // JNA loads the same library later; loading it here first is what
        // lets the JVM find the JNI entry point below.
        System.loadLibrary("mesh_ffi")
    }

    @JvmStatic
    external fun init(context: Context)
}
