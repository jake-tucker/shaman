use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=swift/se_bridge.swift");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "aarch64".into());
    let swift_arch = match arch.as_str() {
        "aarch64" => "arm64",
        other => other,
    };
    let deployment = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "11.0".into());
    let target = format!("{swift_arch}-apple-macos{deployment}");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let lib_path = out_dir.join("libshaman_se_bridge.a");

    let mut swiftc = Command::new("xcrun");
    swiftc
        .arg("swiftc")
        .arg("-emit-library")
        .arg("-static")
        .arg("-parse-as-library")
        .arg("-module-name")
        .arg("ShamanSEBridge")
        .arg("-target")
        .arg(&target)
        .arg("-swift-version")
        .arg("6");
    if env::var("PROFILE").as_deref() == Ok("release") {
        swiftc.arg("-O");
    }
    swiftc
        .arg("-o")
        .arg(&lib_path)
        .arg("swift/se_bridge.swift");

    let status = swiftc.status().expect("failed to invoke xcrun swiftc");
    assert!(status.success(), "xcrun swiftc failed with {status}");

    let info_out = Command::new("xcrun")
        .args(["swiftc", "-target", &target, "-print-target-info"])
        .output()
        .expect("failed to invoke xcrun swiftc -print-target-info");
    assert!(
        info_out.status.success(),
        "swiftc -print-target-info failed"
    );
    let info: serde_json::Value =
        serde_json::from_slice(&info_out.stdout).expect("parse swiftc target info json");
    if let Some(paths) = info
        .get("paths")
        .and_then(|p| p.get("runtimeLibraryPaths"))
        .and_then(|v| v.as_array())
    {
        for p in paths.iter().filter_map(|v| v.as_str()) {
            println!("cargo:rustc-link-search=native={p}");
        }
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=shaman_se_bridge");
    println!("cargo:rustc-link-lib=framework=CryptoKit");
    println!("cargo:rustc-link-lib=framework=Security");
    println!("cargo:rustc-link-lib=framework=Foundation");
}
