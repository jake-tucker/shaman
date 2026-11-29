//! `desktop.yml` runs on a pull request that touches the app's crate or any crate of the workspace it depends on, so
//! each such crate must be among the workflow's `paths`. What ships never depends on the root package (ADR-0083); a
//! test may take it as a dev-dependency, and then the workflow runs on a change to Shaman's own source too.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// The workspace's root, two directories above this crate's manifest.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// What the root package is built from beside the workspace's manifest and lock: its source, and the migrations
/// `embed_migrations!` compiles into it.
const ROOT_PACKAGE_SOURCES: [&str; 2] = ["src/**", "migrations/**"];

/// A package of the workspace: the directory it is in, and the workspace packages it depends on by kind.
struct Package {
    dir: PathBuf,
    shipped: Vec<String>,
    dev: Vec<String>,
}

/// Every package of the workspace by name, as `cargo metadata` declares them, which resolves nothing and reaches no
/// network.
fn workspace() -> BTreeMap<String, Package> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
        ])
        .arg(root().join("Cargo.toml"))
        .output()
        .expect("cargo runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("cargo metadata is JSON");
    let packages = metadata["packages"].as_array().expect("packages");
    let names: BTreeSet<&str> = packages.iter().filter_map(|p| p["name"].as_str()).collect();
    packages
        .iter()
        .map(|package| {
            let manifest = Path::new(package["manifest_path"].as_str().expect("a manifest path"));
            let mut shipped = Vec::new();
            let mut dev = Vec::new();
            for dependency in package["dependencies"].as_array().expect("dependencies") {
                let name = dependency["name"].as_str().expect("a dependency's name");
                if !names.contains(name) || dependency["source"].is_string() {
                    continue;
                }
                match dependency["kind"].as_str() {
                    Some("dev") => dev.push(name.to_owned()),
                    _ => shipped.push(name.to_owned()),
                }
            }
            let name = package["name"]
                .as_str()
                .expect("a package's name")
                .to_owned();
            let package = Package {
                dir: manifest.parent().unwrap().canonicalize().unwrap(),
                shipped,
                dev,
            };
            (name, package)
        })
        .collect()
}

/// `name` and every workspace package it depends on in what it ships, directly or through another.
fn shipped_closure(
    workspace: &BTreeMap<String, Package>,
    name: &str,
    found: &mut BTreeSet<String>,
) {
    if found.insert(name.to_owned()) {
        for dependency in &workspace[name].shipped {
            shipped_closure(workspace, dependency, found);
        }
    }
}

/// The paths `desktop.yml` runs on.
fn workflow_paths() -> Vec<String> {
    let workflow = std::fs::read_to_string(root().join(".github/workflows/desktop.yml")).unwrap();
    let mut paths = Vec::new();
    let mut in_paths = false;
    for line in workflow.lines() {
        let trimmed = line.trim();
        if trimmed == "paths:" {
            in_paths = true;
        } else if in_paths && !trimmed.starts_with('#') {
            match trimmed.strip_prefix("- ") {
                Some(path) => paths.push(path.to_owned()),
                None => in_paths = false,
            }
        }
    }
    paths
}

#[test]
fn what_ships_never_depends_on_the_root_package() {
    let workspace = workspace();
    let mut shipped = BTreeSet::new();
    shipped_closure(&workspace, "shaman-desktop", &mut shipped);
    assert!(
        !shipped.contains("shaman"),
        "the app depends on the root package in what it ships: {shipped:?}"
    );
}

#[test]
fn every_crate_the_app_depends_on_starts_its_workflow() {
    let root = root();
    let workspace = workspace();
    let mut depended_on = BTreeSet::new();
    shipped_closure(&workspace, "shaman-desktop", &mut depended_on);
    for dev in &workspace["shaman-desktop"].dev {
        shipped_closure(&workspace, dev, &mut depended_on);
    }
    let paths = workflow_paths();
    for name in depended_on {
        let dir = &workspace[&name].dir;
        let wanted: Vec<String> = if *dir == root {
            ROOT_PACKAGE_SOURCES.iter().map(|&p| p.to_owned()).collect()
        } else {
            let relative = dir.strip_prefix(&root).unwrap();
            vec![format!(
                "{}/**",
                relative.to_string_lossy().replace('\\', "/")
            )]
        };
        for wanted in wanted {
            assert!(
                paths.contains(&wanted),
                "desktop.yml does not run when {wanted} changes, though the app depends on {name}: {paths:?}"
            );
        }
    }
}

#[test]
fn the_app_its_icon_the_lock_and_the_toolchain_start_its_workflow() {
    let paths = workflow_paths();
    for wanted in [
        "crates/shaman-desktop/**",
        // The App icon, which the executable holds and on Windows links in.
        "assets/icon/**",
        // The Nerd Font the window draws Icons in, the phone's, which the executable holds.
        "ios/ShamanUI/Sources/ShamanUI/Resources/Fonts/**",
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
    ] {
        assert!(
            paths.iter().any(|path| path == wanted),
            "desktop.yml does not run when {wanted} changes: {paths:?}"
        );
    }
}
