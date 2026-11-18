//! Host tool: `cargo run -p mesh-ffi --features bindgen --bin uniffi-bindgen --
//! generate --library <libmesh_ffi.so> --language kotlin --out-dir <dir>`.
//! The Android Gradle build runs this after cargo-ndk.

fn main() {
    uniffi::uniffi_bindgen_main()
}
