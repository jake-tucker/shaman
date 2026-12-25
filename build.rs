//! Compiles the executable's half of the updater's test override exactly where the library's build script, which decides
//! how a build is sealed (ADR-0099), compiles in the library's: see `crates/shaman-server/build.rs`.
//!
//! Gives the Windows executables and examples the main-thread stack they have on macOS and Linux, too.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(shaman_updater_test_override)");
    // What `shaman-server`'s build script says of its seal, which Cargo hands a package that depends on it.
    if std::env::var_os("DEP_SHAMAN_SERVER_UPDATER_TEST_OVERRIDE").is_some() {
        println!("cargo::rustc-cfg=shaman_updater_test_override");
    }
    reserve_main_stack();
}

/// Reserves the executable 8 MiB of main-thread stack on Windows, as macOS and Linux give it.
///
/// `shaman` itself runs on a thread of its own with a stack it chose (`shaman::program`), its main thread only waiting
/// for it; this is for whatever else runs on a binary's main thread, as the test stub does, which Windows gives 1 MiB
/// unless the executable asks for more: less than a debug build can need.
fn reserve_main_stack() {
    // The target's, not the host's: a build script runs on the host.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let reserve = match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => "/STACK:8388608",
        _ => "-Wl,--stack,8388608",
    };
    println!("cargo::rustc-link-arg-bins={reserve}");
    // An example's `main` runs there too, whole verification runs among them.
    println!("cargo::rustc-link-arg-examples={reserve}");
}
