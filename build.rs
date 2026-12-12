//! Seals the updater at compile time (ADR-0099), as `build/seal.rs` decides.
//!
//! A build stamped `SHAMAN_RELEASE_TRACK` — CI's release builds alone — is an official release, `cfg(shaman_release_build)`,
//! and compiles out the updater's test override, `cfg(shaman_updater_test_override)`, which every other build compiles
//! in: a local build, which updates itself from nothing, and one asking for it by the `updater-test-override` feature,
//! for a dry run against a release served locally. A release build asking for the override is refused, here and in
//! `src/updater/access.rs`, so no binary that could follow a release carries a way to redirect it; so is a macOS
//! release build naming no `SHAMAN_APPLE_TEAM_ID`, which would install updates whose code signature it never checked.
//! The target triple a build is for is passed on too, naming the archive of a release it installs.
//!
//! Gives the Windows executable the main-thread stack it has on macOS and Linux, too.

#[path = "build/seal.rs"]
mod seal;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=build/seal.rs");
    println!("cargo::rerun-if-env-changed=SHAMAN_RELEASE_TRACK");
    println!("cargo::rerun-if-env-changed=SHAMAN_APPLE_TEAM_ID");
    println!("cargo::rustc-check-cfg=cfg(shaman_release_build)");
    println!("cargo::rustc-check-cfg=cfg(shaman_updater_test_override)");
    let target = std::env::var("TARGET").expect("cargo names the target");
    let release_track = std::env::var("SHAMAN_RELEASE_TRACK").ok();
    let apple_team_id = std::env::var("SHAMAN_APPLE_TEAM_ID").ok();
    let stamp = seal::Stamp {
        release_track: release_track.as_deref(),
        override_asked: std::env::var_os("CARGO_FEATURE_UPDATER_TEST_OVERRIDE").is_some(),
        target: &target,
        apple_team_id: apple_team_id.as_deref(),
    };
    let sealed = seal::seal(stamp).unwrap_or_else(|refused| panic!("{refused}"));
    if sealed.release_build {
        println!("cargo::rustc-cfg=shaman_release_build");
    }
    if sealed.test_override {
        println!("cargo::rustc-cfg=shaman_updater_test_override");
    }
    println!("cargo::rustc-env=SHAMAN_TARGET_TRIPLE={target}");
    reserve_main_stack();
}

/// Reserves the executable 8 MiB of main-thread stack on Windows, as macOS and Linux give it.
///
/// `shaman` itself runs on a thread of its own with a stack it chose (`src/program.rs`), its main thread only waiting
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
}
