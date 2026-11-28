//! `desktop.yml` runs on a pull request that touches the app's crate or any crate of the workspace it depends on, so
//! each crate the app comes to depend on, directly or through another, must be among the workflow's `paths`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The workspace's root, two directories above this crate's manifest.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// Every directory of the workspace whose package `manifest_dir`'s manifest names by `path`, and theirs in turn.
fn path_dependencies(manifest_dir: &Path, found: &mut BTreeSet<PathBuf>) {
    let manifest = std::fs::read_to_string(manifest_dir.join("Cargo.toml")).unwrap();
    for line in manifest.lines() {
        let Some((_, after)) = line.split_once("path = \"") else {
            continue;
        };
        let Some((path, _)) = after.split_once('"') else {
            continue;
        };
        let dir = manifest_dir.join(path);
        // A `[[bin]]`'s or `[[test]]`'s path names a file, not a package.
        if !dir.join("Cargo.toml").is_file() {
            continue;
        }
        let dir = dir.canonicalize().unwrap();
        if found.insert(dir.clone()) {
            path_dependencies(&dir, found);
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
        } else if in_paths {
            match trimmed.strip_prefix("- ") {
                Some(path) => paths.push(path.to_owned()),
                None => in_paths = false,
            }
        }
    }
    paths
}

#[test]
fn every_crate_the_app_depends_on_starts_its_workflow() {
    let root = root();
    let mut dependencies = BTreeSet::new();
    path_dependencies(Path::new(env!("CARGO_MANIFEST_DIR")), &mut dependencies);
    let paths = workflow_paths();
    assert!(
        paths.iter().any(|p| p == "crates/shaman-desktop/**"),
        "{paths:?}"
    );
    for dir in dependencies {
        // The root package is Shaman's own source, beneath `src`.
        let wanted = if dir == root {
            "src/**".to_owned()
        } else {
            let relative = dir.strip_prefix(&root).unwrap();
            format!("{}/**", relative.to_string_lossy().replace('\\', "/"))
        };
        assert!(
            paths.contains(&wanted),
            "desktop.yml does not run when {wanted} changes, though the app depends on it: {paths:?}"
        );
    }
}
