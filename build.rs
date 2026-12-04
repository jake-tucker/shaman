//! Seals the updater at compile time (ADR-0099).
//!
//! A build stamped `SHAMAN_RELEASE_TRACK` — CI's release builds alone — is an official release, `cfg(shaman_release_build)`,
//! and compiles out the updater's test override, `cfg(shaman_updater_test_override)`, which every other build compiles
//! in: a local build, which updates itself from nothing, and one asking for it by the `updater-test-override` feature,
//! for a dry run against a release served locally. A release build asking for the override is refused in
//! `src/updater/access.rs`, so no binary that could follow a release carries a way to redirect it. The target triple a
//! build is for is passed on too, naming the archive of a release it installs.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=SHAMAN_RELEASE_TRACK");
    println!("cargo::rustc-check-cfg=cfg(shaman_release_build)");
    println!("cargo::rustc-check-cfg=cfg(shaman_updater_test_override)");
    let release = std::env::var_os("SHAMAN_RELEASE_TRACK").is_some();
    let override_asked = std::env::var_os("CARGO_FEATURE_UPDATER_TEST_OVERRIDE").is_some();
    if release {
        println!("cargo::rustc-cfg=shaman_release_build");
    }
    if !release || override_asked {
        println!("cargo::rustc-cfg=shaman_updater_test_override");
    }
    let target = std::env::var("TARGET").expect("cargo names the target");
    println!("cargo::rustc-env=SHAMAN_TARGET_TRIPLE={target}");
}
