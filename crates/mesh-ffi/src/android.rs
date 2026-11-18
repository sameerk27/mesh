//! Android-only setup that UniFFI (which loads us through JNA) can't do.
//!
//! libp2p's DNS transport uses hickory-resolver, which on Android asks the
//! system for its DNS servers over JNI. It finds the JavaVM and app Context
//! through `ndk-context`, which panics if nobody initialised it. The app
//! calls [`Java_org_mesh_android_core_NativeContext_init`] once at startup,
//! before opening the client, so DNS follows the phone's own settings
//! (including Private DNS) instead of a hard-coded public resolver.

use std::ffi::c_void;

use jni_sys::{JNIEnv, JavaVM, jclass, jobject};

/// `org.mesh.android.core.NativeContext.init(Context)`: hand the JavaVM and a
/// global reference to the application Context to `ndk-context`. The global
/// reference is kept for the life of the process.
///
/// # Safety
/// Called by the JVM with a valid `env` and a live `context` object.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_org_mesh_android_core_NativeContext_init(
    env: *mut JNIEnv,
    _class: jclass,
    context: jobject,
) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: `env` is the calling thread's valid JNIEnv; the function
        // table entries are always present on Android.
        unsafe {
            let table = &**env;
            let mut vm: *mut JavaVM = std::ptr::null_mut();
            let Some(get_vm) = table.GetJavaVM else { return };
            if get_vm(env, &mut vm) != 0 || vm.is_null() {
                return;
            }
            let Some(new_global) = table.NewGlobalRef else { return };
            let global = new_global(env, context);
            if global.is_null() {
                return;
            }
            ndk_context::initialize_android_context(vm.cast::<c_void>(), global.cast::<c_void>());
        }
    });
}
