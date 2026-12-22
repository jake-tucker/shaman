//! Builds `swift/Enclave.swift` into a static library the crate links, on macOS alone: elsewhere it does nothing, so
//! no Linux or Windows build ever looks for `swiftc`.
//!
//! The library links only what every Mac it runs on carries in the dyld shared cache — CryptoKit, Security,
//! Foundation and the Swift runtime under `/usr/lib/swift` — so the binary needs no entitlement, no provisioning
//! profile and no `LC_RPATH`, and runs from anywhere as a bare executable or inside an app bundle alike (ADR-0097).

use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

/// The oldest macOS Shaman runs on, as Rust's own `aarch64-apple-darwin` target sets it.
/// `scripts/check-macos-linkage.sh` reads it from this line, to check the binary asks for exactly it.
const MINIMUM_MACOS: (u32, u32) = (11, 0);

/// The oldest macOS SDK that carries Secure Enclave ML-DSA APIs (`SecureEnclave.MLDSA87` / `MLDSA65`).
/// `scripts/check-macos-linkage.sh` reads it from this line, so shipping macOS builds cannot silently
/// drop ML-DSA by building against an older SDK.
const MINIMUM_ML_DSA_SDK_MAJOR: u32 = 26;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let source = Path::new("swift/Enclave.swift");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    println!("cargo:rerun-if-env-changed=SDKROOT");
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        other => panic!(
            "Shaman builds the Secure Enclave bridge for arm64 and x86_64 Macs, not {other:?}"
        ),
    };
    let target = format!("{arch}-apple-macos{}", deployment_target());
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let library = out.join("libshaman_macos_enclave.a");

    let sdk_version = output(xcrun().arg("--show-sdk-version"));
    let has_macos_26_sdk =
        parse_sdk_major(&sdk_version).is_some_and(|major| major >= MINIMUM_ML_DSA_SDK_MAJOR);

    let mut swiftc = xcrun();
    swiftc
        .args(["swiftc", "-emit-library", "-static", "-parse-as-library"])
        .args(["-target", &target, "-swift-version", "6", "-O"])
        .args(["-module-name", "ShamanMacosEnclave"])
        // Neither module is used, and each would link a runtime library macOS 11 does not carry.
        .args(["-Xfrontend", "-disable-implicit-concurrency-module-import"])
        .args([
            "-Xfrontend",
            "-disable-implicit-string-processing-module-import",
        ]);
    if has_macos_26_sdk {
        swiftc.args(["-D", "SHAMAN_MACOS_26_SDK"]);
    }
    run(swiftc.arg("-o").arg(&library).arg(source));

    // The library's objects ask the linker for the Swift runtime and its back-deployment shims by name; these are
    // where it finds them. `-L` paths are looked up under the SDK root, so `/usr/lib/swift` finds the SDK's stubs
    // of the runtime the OS carries, whose install names are absolute paths under `/usr/lib/swift`.
    let info = output(xcrun().args(["swiftc", "-target", &target, "-print-target-info"]));
    for path in runtime_library_paths(&info) {
        println!("cargo:rustc-link-search=native={path}");
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=shaman_macos_enclave");
    for framework in ["CryptoKit", "Security", "Foundation"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}

/// `xcrun` for the macOS SDK that `SDKROOT` names, or the selected developer directory's where it names none. Left to
/// its own default, `xcrun` may choose the Command Line Tools' SDK while Xcode is selected, whose version Xcode's
/// `xcodebuild` then cannot read.
fn xcrun() -> Command {
    let mut command = Command::new("xcrun");
    if env::var_os("SDKROOT").is_none_or(|root| root.is_empty()) {
        command.args(["--sdk", "macosx"]);
    }
    command
}

/// Parses the leading major version number from `xcrun --show-sdk-version` (e.g. `"27.2\n"` -> `Some(27)`).
fn parse_sdk_major(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse::<u32>().ok()
}

/// The macOS the library is built for: `MACOSX_DEPLOYMENT_TARGET` where it names one no older than Shaman's minimum,
/// and that minimum otherwise.
fn deployment_target() -> String {
    let chosen = env::var("MACOSX_DEPLOYMENT_TARGET")
        .ok()
        .and_then(|chosen| {
            let mut parts = chosen.trim().split('.').map(str::parse::<u32>);
            let major = parts.next()?.ok()?;
            let minor = parts.next().unwrap_or(Ok(0)).ok()?;
            Some((major, minor))
        });
    let (major, minor) = chosen
        .filter(|chosen| *chosen >= MINIMUM_MACOS)
        .unwrap_or(MINIMUM_MACOS);
    format!("{major}.{minor}")
}

/// `paths.runtimeLibraryPaths` of what `swiftc -print-target-info` printed.
fn runtime_library_paths(info: &str) -> Vec<String> {
    let info: serde_json::Value =
        serde_json::from_str(info).expect("swiftc prints its target as JSON");
    info["paths"]["runtimeLibraryPaths"]
        .as_array()
        .expect("swiftc prints its runtime library paths")
        .iter()
        .map(|path| path.as_str().expect("a path is a string").to_owned())
        .collect()
}

/// Runs `command`, failing the build where it fails.
fn run(command: &mut Command) {
    let status = command.status().unwrap_or_else(|error| {
        panic!(
            "{command:?} could not start ({error}); is Xcode or its Command Line Tools installed?"
        )
    });
    assert!(status.success(), "{command:?} failed: {status}");
}

/// What `command` prints, failing the build where it fails.
fn output(command: &mut Command) -> String {
    let output = command.output().unwrap_or_else(|error| {
        panic!(
            "{command:?} could not start ({error}); is Xcode or its Command Line Tools installed?"
        )
    });
    assert!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("swiftc prints UTF-8")
}
