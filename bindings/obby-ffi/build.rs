//! Linker flags the C library needs to run inside a mobile app.

use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let is = |name: &str, value: &str| env::var(name).is_ok_and(|set| set == value);
    if is("CARGO_CFG_TARGET_VENDOR", "apple") {
        // Flutter writes a longer install name into the library when it bundles it.
        println!("cargo::rustc-cdylib-link-arg=-Wl,-headerpad_max_install_names");
    }
    if is("CARGO_CFG_TARGET_OS", "android") {
        // Android 15 devices can have 16 KB pages, and NDK 27 and older align to 4 KB.
        println!("cargo::rustc-cdylib-link-arg=-Wl,-z,max-page-size=16384");
    }
}
