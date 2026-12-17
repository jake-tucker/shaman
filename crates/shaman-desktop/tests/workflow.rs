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

/// What the root package is built from beside the workspace's manifest and lock: its source, the migrations
/// `embed_migrations!` compiles into it, and the build script that seals its updater, with what it decides by.
const ROOT_PACKAGE_SOURCES: [&str; 4] = ["src/**", "migrations/**", "build.rs", "build/**"];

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
        // The packaging and development bundle scripts.
        "scripts/package-desktop.sh",
        "scripts/desktop-dev.sh",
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

/// Reads the workspace's version from `[workspace.package]` in the root `Cargo.toml`.
#[cfg(unix)]
fn workspace_version() -> String {
    let manifest = std::fs::read_to_string(root().join("Cargo.toml")).unwrap();
    let mut in_section = false;
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed == "[workspace.package]";
        } else if in_section && let Some(rest) = trimmed.strip_prefix("version") {
            let Some((_, value)) = rest.split_once('=') else {
                continue;
            };
            return value.trim().trim_matches('"').to_owned();
        }
    }
    panic!("root Cargo.toml has no [workspace.package] version");
}

/// Returns the non-comment lines belonging to a top-level job under `jobs:` in a workflow YAML.
fn workflow_job(workflow: &str, job_name: &str) -> String {
    let header = format!("  {job_name}:");
    let mut collecting = false;
    let mut lines = Vec::new();
    for line in workflow.lines() {
        if line == header {
            collecting = true;
            lines.push(line);
        } else if collecting {
            let is_next_job = line.starts_with("  ")
                && !line.starts_with("   ")
                && !line.trim_start().starts_with('#')
                && line.trim_end().ends_with(':');
            if is_next_job {
                break;
            }
            if !line.trim_start().starts_with('#') {
                lines.push(line);
            }
        }
    }
    assert!(
        !lines.is_empty(),
        "workflow does not declare job `{job_name}`"
    );
    lines.join("\n")
}

/// Returns the lines of the step named `name` in a job as [`workflow_job`] returns it.
fn workflow_step(job: &str, name: &str) -> String {
    let header = format!("- name: {name}");
    let mut collecting = None;
    let mut lines = Vec::new();
    for line in job.lines() {
        let indent = line.len() - line.trim_start().len();
        match collecting {
            None if line.trim_start() == header => {
                collecting = Some(indent);
                lines.push(line);
            }
            Some(step_indent) => {
                let next_step = indent == step_indent && line.trim_start().starts_with("- ");
                let out_of_steps = !line.trim().is_empty() && indent < step_indent;
                if next_step || out_of_steps {
                    break;
                }
                lines.push(line);
            }
            None => {}
        }
    }
    assert!(!lines.is_empty(), "job has no step named `{name}`");
    lines.join("\n")
}

#[test]
fn release_packaging_workflow_contract() {
    let root = root();
    let desktop_yml = std::fs::read_to_string(root.join(".github/workflows/desktop.yml")).unwrap();
    let release_yml = std::fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();

    // `desktop.yml` is callable by `release.yml` with `tag` and the six Apple signing/notarization secrets.
    for required in [
        "workflow_call:",
        "APPLE_DEVELOPER_ID_P12_BASE64:",
        "APPLE_DEVELOPER_ID_P12_PASSWORD:",
        "APPLE_TEAM_ID:",
        "APPLE_API_KEY:",
        "APPLE_API_KEY_ID:",
        "APPLE_API_ISSUER_ID:",
    ] {
        assert!(
            desktop_yml.contains(required),
            "desktop.yml is missing `{required}`"
        );
    }

    // PR jobs never run on a release tag; `package` runs only for a tag.
    let rune_pins = workflow_job(&desktop_yml, "rune-pins");
    let desktop_job = workflow_job(&desktop_yml, "desktop");
    let package_job = workflow_job(&desktop_yml, "package");

    assert!(
        rune_pins.contains("if: ${{ !inputs.tag }}"),
        "rune-pins must skip release tag runs"
    );
    assert!(
        desktop_job.contains("if: ${{ !inputs.tag }}"),
        "desktop PR job must skip release tag runs"
    );
    assert!(
        desktop_job.contains("desktop-file-validate"),
        "desktop PR job must validate the Linux desktop entry on Linux runners"
    );
    assert!(
        package_job.contains("if: ${{ inputs.tag != '' }}"),
        "package job must run only for a release tag"
    );
    assert!(
        package_job.contains("fail-fast: false"),
        "package job must use fail-fast: false so one target fault never cancels others"
    );

    // Every release target is packaged in its own matrix entry.
    for target in [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc",
        "aarch64-pc-windows-msvc",
    ] {
        assert!(
            package_job.contains(target),
            "package job is missing target {target}"
        );
    }

    // Each target's desktop archives: the updater's on every target, and on macOS the `.dmg` a person drags into
    // Applications beside the `.zip` the updater and `install.sh` take (ADR-0098).
    for (target, archives) in [
        ("x86_64-unknown-linux-gnu", "desktop_archives: tar.gz,"),
        ("aarch64-unknown-linux-gnu", "desktop_archives: tar.gz,"),
        ("aarch64-apple-darwin", "desktop_archives: \"dmg zip\","),
        ("x86_64-pc-windows-msvc", "desktop_archives: zip,"),
        ("aarch64-pc-windows-msvc", "desktop_archives: zip,"),
    ] {
        let entry = package_job
            .lines()
            .find(|line| line.contains(&format!("target: {target},")))
            .unwrap_or_else(|| panic!("package job has no matrix entry for {target}"));
        assert!(
            entry.contains(archives),
            "{target}'s matrix entry does not carry `{archives}`: {entry}"
        );
    }

    // Re-run idempotence, bare archive checksum verification, unified packaging script, attestation before upload.
    for required in [
        "skip=true",
        "gh release download",
        "checksum mismatch",
        "scripts/package-desktop.sh",
        "--copy-executable",
        "actions/attest@",
        "gh release upload \"$RELEASE_TAG\" \"${files[@]}\"",
    ] {
        assert!(
            package_job.contains(required),
            "package job is missing `{required}`"
        );
    }

    // A target counts as attached only once every one of its files is: on macOS all four of the `.dmg`, the `.zip`
    // and their checksums. Each archive is attached beside its checksum, and every archive is attested together with
    // the packaged executable.
    let naming = workflow_step(&package_job, "Name the assets");
    for required in [
        "files+=(\"$desktop_stem.$archive\" \"$desktop_stem.$archive.sha256\")",
        "subjects+=(\"dist/$desktop_stem.$archive\")",
        "subjects+=(\"dist/attest/shaman-desktop$EXE\")",
    ] {
        assert!(
            naming.contains(required),
            "naming the desktop assets is missing `{required}`"
        );
    }
    let existing = workflow_step(&package_job, "Check the release for these desktop assets");
    assert!(
        existing.contains("if [ \"$uploaded\" = \"${#files[@]}\" ]; then"),
        "a target must count as attached only once every one of its desktop files is uploaded"
    );
    let attest = workflow_step(&package_job, "Attest the build provenance");
    assert!(
        attest.contains("subject-path: ${{ steps.asset.outputs.subjects }}"),
        "every desktop archive and the packaged executable must be attested"
    );
    let attest_pos = package_job.find("actions/attest@").unwrap();
    let upload_pos = package_job.find("gh release upload").unwrap();
    assert!(
        attest_pos < upload_pos,
        "desktop assets must be attested before being uploaded to the release"
    );

    // `release.yml` calls `desktop.yml` after `build`, and `build` never depends on `desktop` (fault isolation).
    let build_caller = workflow_job(&release_yml, "build");
    let desktop_caller = workflow_job(&release_yml, "desktop");
    assert!(
        !build_caller.contains("desktop"),
        "bare shaman build job must never depend on desktop packaging"
    );
    assert!(
        desktop_caller.contains("uses: ./.github/workflows/desktop.yml"),
        "release.yml must call ./.github/workflows/desktop.yml"
    );
    assert!(
        desktop_caller.contains("needs: [prepare, build]"),
        "release.yml's desktop job must run after prepare and build"
    );
    for permission in ["contents: write", "id-token: write", "attestations: write"] {
        assert!(
            desktop_caller.contains(permission),
            "release.yml's desktop job is missing permission `{permission}`"
        );
    }
}

/// A macOS release build of the app compiles in the Team ID an update's Developer ID signature is verified against
/// (ADR-0098), from the repository's own `APPLE_TEAM_ID` secret; no other build gets it. Whether a build follows a
/// Release Track yet is held in one place, beside the key table: `shaman-release-manifest`'s `tests/workflows.rs`.
#[test]
fn a_macos_release_build_compiles_in_the_team_id() {
    let desktop_yml =
        std::fs::read_to_string(root().join(".github/workflows/desktop.yml")).unwrap();
    let package_job = workflow_job(&desktop_yml, "package");
    let build = workflow_step(&package_job, "Build shaman-desktop");
    for required in [
        "SHAMAN_APPLE_TEAM_ID: ${{ runner.os == 'macOS' && secrets.APPLE_TEAM_ID || '' }}",
        "cargo build --profile dist --locked --target \"$TARGET\" --package shaman-desktop",
        "unset SHAMAN_APPLE_TEAM_ID",
    ] {
        assert!(
            build.contains(required),
            "building shaman-desktop for a release is missing `{required}`"
        );
    }
    for job in ["rune-pins", "desktop"] {
        assert!(
            !workflow_job(&desktop_yml, job).contains("SHAMAN_APPLE_TEAM_ID"),
            "only a release build compiles in the Team ID, not the `{job}` job"
        );
    }
}

/// On macOS the updater's `.zip` is made of the stapled bundle as soon as stapling is validated, so it carries the
/// notarization ticket with no second trip to Apple, and is checked unpacked before the `.dmg` is made.
#[test]
fn the_macos_zip_is_made_from_the_stapled_bundle_and_checked_unpacked() {
    let package_sh = std::fs::read_to_string(root().join("scripts/package-desktop.sh")).unwrap();
    let position = |needle: &str| {
        package_sh
            .find(needle)
            .unwrap_or_else(|| panic!("scripts/package-desktop.sh is missing `{needle}`"))
    };
    let staple = position("xcrun stapler staple \"$app\"");
    let zip = position("ditto -c -k --keepParent \"$app\" \"$staged_zip\"");
    let check = position("verify_macos_zip \"$staged_zip\"");
    let dmg = position("hdiutil create");
    assert!(
        staple < zip && zip < check && check < dmg,
        "the .zip must be made after stapling, checked, and only then the .dmg made"
    );
    for required in [
        "ditto -x -k \"$zip\" \"$dest\"",
        "codesign --verify --deep --strict --verbose=2 \"$unpacked\"",
        "xcrun stapler validate \"$unpacked\"",
        "verify_nested_shaman_untouched \"$original_shaman\" \"$unpacked/Contents/Helpers/shaman\"",
        "verify_macos_zip \"$staged_zip\" \"$shaman_path\" \"$work/zip-check\" \"$packaged_as\"",
        "write_sha256 \"$zip_file\"",
    ] {
        position(required);
    }
}

#[test]
fn one_id_with_guarding_comments_and_workspace_version_everywhere() {
    let root = root();

    // 1. `launch.rs` sets `ai.shaman.desktop` with a guarding comment, `lib.rs` hands it to Rune before
    //    `app.run()`, and `os.rs` passes it to `rune::set_app_id` so Linux desktops match `ai.shaman.desktop.desktop`.
    let launch_rs =
        std::fs::read_to_string(root.join("crates/shaman-desktop/src/launch.rs")).unwrap();
    assert!(launch_rs.contains("const APP_ID: &str = \"ai.shaman.desktop\";"));
    assert!(launch_rs.contains("Do not change this lightly"));
    let lib_rs = std::fs::read_to_string(root.join("crates/shaman-desktop/src/lib.rs")).unwrap();
    let hand_pos = lib_rs
        .find("launch::hand_app_id(&channel, &mut os::RuneAppId);")
        .expect("lib.rs must hand the app id to Rune before running the window");
    let run_pos = lib_rs
        .find("app.run();")
        .expect("lib.rs must run the Rune app");
    assert!(
        hand_pos < run_pos,
        "launch::hand_app_id must run before app.run()"
    );
    let os_rs = std::fs::read_to_string(root.join("crates/shaman-desktop/src/os.rs")).unwrap();
    assert!(
        os_rs.contains("rune::set_app_id("),
        "os.rs must pass the app id to rune::set_app_id"
    );

    // 2. Linux desktop entry sets `ai.shaman.desktop` with a guarding comment and user-visible "Shaman".
    let desktop_entry =
        std::fs::read_to_string(root.join("crates/shaman-desktop/linux/ai.shaman.desktop.desktop"))
            .unwrap();
    assert!(desktop_entry.contains("Never change it"));
    for required in [
        "[Desktop Entry]",
        "Type=Application",
        "Name=Shaman",
        "Exec=shaman-desktop",
        "Icon=ai.shaman.desktop",
        "StartupWMClass=ai.shaman.desktop",
        "Categories=Development;",
    ] {
        assert!(
            desktop_entry.contains(required),
            "ai.shaman.desktop.desktop is missing `{required}`"
        );
    }

    // 3. `scripts/package-desktop.sh` sets `ai.shaman.desktop` with a guarding comment, reads workspace version,
    //    never signs with `--deep`, and verifies byte-for-byte `shaman`.
    let package_sh = std::fs::read_to_string(root.join("scripts/package-desktop.sh")).unwrap();
    assert!(package_sh.contains("APP_ID=\"ai.shaman.desktop\""));
    assert!(package_sh.contains("Never change it lightly"));
    assert!(package_sh.contains("[workspace.package]"));
    assert!(package_sh.contains("<key>CFBundleShortVersionString</key>"));
    assert!(package_sh.contains("<key>CFBundleVersion</key>"));
    assert!(package_sh.contains("--options runtime --timestamp"));
    assert!(package_sh.contains("cmp -s"));
    for (idx, line) in package_sh.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if trimmed.contains("codesign") && trimmed.contains("--deep") {
            assert!(
                trimmed.starts_with("codesign --verify"),
                "scripts/package-desktop.sh line {} uses `--deep` outside `codesign --verify`: {trimmed}",
                idx + 1
            );
        }
    }

    // 4. `shaman-desktop` inherits workspace version and `build.rs` uses `winresource::WindowsResource::new()`.
    let desktop_toml =
        std::fs::read_to_string(root.join("crates/shaman-desktop/Cargo.toml")).unwrap();
    assert!(
        desktop_toml.contains("version.workspace = true"),
        "shaman-desktop must inherit workspace version"
    );
    let build_rs = std::fs::read_to_string(root.join("crates/shaman-desktop/build.rs")).unwrap();
    assert!(build_rs.contains("winresource::WindowsResource::new()"));
    assert!(build_rs.contains(".set(\"ProductName\", \"Shaman\")"));
    assert!(build_rs.contains(".set(\"FileDescription\", \"Shaman\")"));
}

#[test]
fn desktop_walks_doc_covers_both_walks_and_provider_pin_list() {
    let walks = std::fs::read_to_string(root().join("docs/desktop-walks.md")).unwrap();
    for required in [
        "## The long walk",
        "## The short walk",
        "## Read again when a provider's pin moves",
        // The `.dmg` is the browser's path; `install.sh` mounts it today and moves to the updater's `.zip` in #1005.
        "macOS, from a browser: open the `.dmg`",
        "macOS, from `install.sh`: today it mounts the `.dmg`",
        "jake-tucker/shaman#1005 switches it to the `.zip`",
        "VoiceOver",
        "Narrator",
        "gh release download",
        "imageGeneration",
        "fileId",
        "0.167.0",
        "visualize",
    ] {
        assert!(
            walks.contains(required),
            "docs/desktop-walks.md is missing `{required}`"
        );
    }
}

#[cfg(unix)]
fn verify_sha256_file(dir: &Path, sha_file: &str) {
    let (program, args): (&str, &[&str]) = if Command::new("sha256sum")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        ("sha256sum", &["-c", sha_file])
    } else {
        ("shasum", &["-a", "256", "-c", sha_file])
    };
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .expect("checksum tool runs");
    assert!(
        output.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn packaging_script_produces_valid_linux_and_windows_archives() {
    use std::os::unix::fs::PermissionsExt;

    let root = root();
    let version = workspace_version();
    let tag = format!("v{version}");
    let tmp = tempfile::tempdir().unwrap();

    let app_bytes = b"fixture-shaman-desktop-executable-bytes";
    let shaman_bytes = b"fixture-released-shaman-binary-bytes-unchanged";
    let app_in = tmp.path().join("shaman-desktop");
    let shaman_in = tmp.path().join("shaman");
    std::fs::write(&app_in, app_bytes).unwrap();
    std::fs::write(&shaman_in, shaman_bytes).unwrap();
    std::fs::set_permissions(&app_in, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&shaman_in, std::fs::Permissions::from_mode(0o755)).unwrap();

    let out_dir = tmp.path().join("out");
    let attest_linux = tmp.path().join("attest/linux-app");
    let attest_win = tmp.path().join("attest/win-app.exe");

    // Linux tar.gz
    let linux_target = "x86_64-unknown-linux-gnu";
    let linux_out = Command::new("bash")
        .arg(root.join("scripts/package-desktop.sh"))
        .args(["--target", linux_target, "--tag", &tag])
        .arg("--app")
        .arg(&app_in)
        .arg("--shaman")
        .arg(&shaman_in)
        .arg("--out")
        .arg(&out_dir)
        .arg("--copy-executable")
        .arg(&attest_linux)
        .output()
        .expect("package-desktop.sh runs for Linux");
    assert!(
        linux_out.status.success(),
        "Linux packaging failed: {}",
        String::from_utf8_lossy(&linux_out.stderr)
    );

    let linux_stem = format!("shaman-desktop-{tag}-{linux_target}");
    let linux_archive = format!("{linux_stem}.tar.gz");
    verify_sha256_file(&out_dir, &format!("{linux_archive}.sha256"));
    assert_eq!(std::fs::read(&attest_linux).unwrap(), app_bytes);

    let linux_unpack = tmp.path().join("linux-unpack");
    std::fs::create_dir_all(&linux_unpack).unwrap();
    let tar_status = Command::new("tar")
        .args(["-xzf"])
        .arg(out_dir.join(&linux_archive))
        .arg("-C")
        .arg(&linux_unpack)
        .status()
        .unwrap();
    assert!(tar_status.success());

    let linux_root = linux_unpack.join(&linux_stem);
    assert_eq!(
        std::fs::read(linux_root.join("shaman")).unwrap(),
        shaman_bytes,
        "Linux nested shaman must be byte-for-byte identical"
    );
    assert_eq!(
        std::fs::read(linux_root.join("shaman-desktop")).unwrap(),
        app_bytes
    );
    assert_eq!(
        std::fs::read(linux_root.join("share/applications/ai.shaman.desktop.desktop")).unwrap(),
        std::fs::read(root.join("crates/shaman-desktop/linux/ai.shaman.desktop.desktop")).unwrap()
    );
    assert_eq!(
        std::fs::read(linux_root.join("share/icons/hicolor/scalable/apps/ai.shaman.desktop.svg"))
            .unwrap(),
        std::fs::read(root.join("assets/icon/app-icon.svg")).unwrap()
    );
    assert_eq!(
        std::fs::read(linux_root.join("share/icons/hicolor/48x48/apps/ai.shaman.desktop.png"))
            .unwrap(),
        std::fs::read(root.join("assets/icon/app-icon-48.png")).unwrap()
    );
    assert_eq!(
        std::fs::read(linux_root.join("share/icons/hicolor/256x256/apps/ai.shaman.desktop.png"))
            .unwrap(),
        std::fs::read(root.join("assets/icon/app-icon-256.png")).unwrap()
    );

    // Windows zip
    let win_target = "x86_64-pc-windows-msvc";
    let win_out = Command::new("bash")
        .arg(root.join("scripts/package-desktop.sh"))
        .args(["--target", win_target, "--tag", &tag])
        .arg("--app")
        .arg(&app_in)
        .arg("--shaman")
        .arg(&shaman_in)
        .arg("--out")
        .arg(&out_dir)
        .arg("--copy-executable")
        .arg(&attest_win)
        .output()
        .expect("package-desktop.sh runs for Windows");
    assert!(
        win_out.status.success(),
        "Windows packaging failed: {}",
        String::from_utf8_lossy(&win_out.stderr)
    );

    let win_stem = format!("shaman-desktop-{tag}-{win_target}");
    let win_archive = format!("{win_stem}.zip");
    verify_sha256_file(&out_dir, &format!("{win_archive}.sha256"));
    assert_eq!(std::fs::read(&attest_win).unwrap(), app_bytes);

    let win_unpack = tmp.path().join("win-unpack");
    std::fs::create_dir_all(&win_unpack).unwrap();
    let unzip_status = Command::new("python3")
        .args(["-m", "zipfile", "-e"])
        .arg(out_dir.join(&win_archive))
        .arg(&win_unpack)
        .status()
        .unwrap();
    assert!(unzip_status.success());

    let win_root = win_unpack.join(&win_stem);
    let mut entries: Vec<String> = std::fs::read_dir(&win_root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        vec!["app-icon-256.png", "shaman-desktop.exe", "shaman.exe"],
        "Windows zip must contain only both executables and the toast PNG, with no installer"
    );
    assert_eq!(
        std::fs::read(win_root.join("shaman.exe")).unwrap(),
        shaman_bytes,
        "Windows nested shaman.exe must be byte-for-byte identical"
    );
    assert_eq!(
        std::fs::read(win_root.join("shaman-desktop.exe")).unwrap(),
        app_bytes
    );
    assert_eq!(
        std::fs::read(win_root.join("app-icon-256.png")).unwrap(),
        std::fs::read(root.join("assets/icon/app-icon-256.png")).unwrap()
    );
}

#[cfg(unix)]
#[test]
fn packaging_script_reads_workspace_version_from_crlf_cargo_toml() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let root = root();
    let version = workspace_version();
    let tmp = tempfile::tempdir().unwrap();

    // Mirror a checkout whose root Cargo.toml has CRLF line endings (as on Windows).
    let checkout = tmp.path().join("checkout");
    std::fs::create_dir_all(checkout.join("scripts")).unwrap();
    let crlf_manifest = std::fs::read_to_string(root.join("Cargo.toml"))
        .unwrap()
        .replace("\r\n", "\n")
        .replace('\n', "\r\n");
    std::fs::write(checkout.join("Cargo.toml"), crlf_manifest).unwrap();
    std::fs::copy(
        root.join("scripts/package-desktop.sh"),
        checkout.join("scripts/package-desktop.sh"),
    )
    .unwrap();
    symlink(root.join("assets"), checkout.join("assets")).unwrap();
    symlink(root.join("crates"), checkout.join("crates")).unwrap();

    let app_in = tmp.path().join("shaman-desktop.exe");
    let shaman_in = tmp.path().join("shaman.exe");
    std::fs::write(&app_in, b"crlf-app").unwrap();
    std::fs::write(&shaman_in, b"crlf-shaman").unwrap();
    std::fs::set_permissions(&app_in, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&shaman_in, std::fs::Permissions::from_mode(0o755)).unwrap();

    let out_dir = tmp.path().join("out");
    let target = "x86_64-pc-windows-msvc";
    // Omit `--tag` so the script derives `v<version>` directly from the CRLF Cargo.toml.
    let output = Command::new("bash")
        .arg(checkout.join("scripts/package-desktop.sh"))
        .args(["--target", target])
        .arg("--app")
        .arg(&app_in)
        .arg("--shaman")
        .arg(&shaman_in)
        .arg("--out")
        .arg(&out_dir)
        .output()
        .expect("package-desktop.sh runs against CRLF Cargo.toml");
    assert!(
        output.status.success(),
        "packaging failed on CRLF Cargo.toml: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let archive = format!("shaman-desktop-v{version}-{target}.zip");
    assert!(
        out_dir.join(&archive).is_file(),
        "expected {archive} derived from CRLF Cargo.toml"
    );
    verify_sha256_file(&out_dir, &format!("{archive}.sha256"));
}

#[cfg(target_os = "macos")]
#[test]
fn packaging_script_produces_valid_macos_dmg_with_workspace_version() {
    use std::os::unix::fs::PermissionsExt;

    struct MountedDmg(PathBuf);
    impl Drop for MountedDmg {
        fn drop(&mut self) {
            let _ = Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&self.0)
                .output();
        }
    }

    let root = root();
    let version = workspace_version();
    let tag = format!("v{version}");
    let tmp = tempfile::tempdir().unwrap();

    let app_bytes = b"fixture-macos-shaman-desktop-bytes";
    let shaman_bytes = b"fixture-macos-released-shaman-bytes";
    let app_in = tmp.path().join("shaman-desktop");
    let shaman_in = tmp.path().join("shaman");
    std::fs::write(&app_in, app_bytes).unwrap();
    std::fs::write(&shaman_in, shaman_bytes).unwrap();
    std::fs::set_permissions(&app_in, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&shaman_in, std::fs::Permissions::from_mode(0o755)).unwrap();

    let out_dir = tmp.path().join("out");
    let attest_mac = tmp.path().join("attest/shaman-desktop");
    let target = "aarch64-apple-darwin";

    let output = Command::new("bash")
        .arg(root.join("scripts/package-desktop.sh"))
        .args(["--target", target, "--tag", &tag])
        .arg("--app")
        .arg(&app_in)
        .arg("--shaman")
        .arg(&shaman_in)
        .arg("--out")
        .arg(&out_dir)
        .arg("--copy-executable")
        .arg(&attest_mac)
        .output()
        .expect("package-desktop.sh runs for macOS");
    assert!(
        output.status.success(),
        "macOS packaging failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let dmg_name = format!("shaman-desktop-{tag}-{target}.dmg");
    verify_sha256_file(&out_dir, &format!("{dmg_name}.sha256"));
    assert_eq!(std::fs::read(&attest_mac).unwrap(), app_bytes);

    // Beside the `.dmg`, the `.zip` the updater and `install.sh` take: `Shaman.app` alone at its root, unpacked by
    // `ditto` as an updater unpacks it, carrying the released `shaman` byte for byte.
    let zip_name = format!("shaman-desktop-{tag}-{target}.zip");
    verify_sha256_file(&out_dir, &format!("{zip_name}.sha256"));
    let zip_unpack = tmp.path().join("zip-unpack");
    let unzip = Command::new("ditto")
        .args(["-x", "-k"])
        .arg(out_dir.join(&zip_name))
        .arg(&zip_unpack)
        .output()
        .expect("ditto runs");
    assert!(
        unzip.status.success(),
        "ditto could not unpack the .zip: {}",
        String::from_utf8_lossy(&unzip.stderr)
    );
    let zip_entries: Vec<String> = std::fs::read_dir(&zip_unpack)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        zip_entries,
        vec!["Shaman.app"],
        "the .zip must hold Shaman.app alone"
    );
    let zipped = zip_unpack.join("Shaman.app");
    assert_eq!(
        std::fs::read(zipped.join("Contents/Helpers/shaman")).unwrap(),
        shaman_bytes,
        "the .zip's nested shaman must be byte-for-byte identical"
    );
    assert_eq!(
        std::fs::read(zipped.join("Contents/MacOS/shaman-desktop")).unwrap(),
        app_bytes
    );
    assert!(
        zipped.join("Contents/Info.plist").is_file(),
        "the .zip's bundle must carry its Info.plist"
    );

    let mount_point = tmp.path().join("mnt");
    std::fs::create_dir_all(&mount_point).unwrap();
    let attach = Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount_point)
        .arg(out_dir.join(&dmg_name))
        .output()
        .expect("hdiutil attach runs");
    assert!(
        attach.status.success(),
        "hdiutil attach failed: {}",
        String::from_utf8_lossy(&attach.stderr)
    );
    let _mounted = MountedDmg(mount_point.clone());

    assert_eq!(
        std::fs::read_link(mount_point.join("Applications")).unwrap(),
        Path::new("/Applications")
    );
    let bundle = mount_point.join("Shaman.app");
    assert_eq!(
        std::fs::read(bundle.join("Contents/MacOS/shaman-desktop")).unwrap(),
        app_bytes
    );
    assert_eq!(
        std::fs::read(bundle.join("Contents/Helpers/shaman")).unwrap(),
        shaman_bytes,
        "macOS nested shaman must be byte-for-byte identical"
    );
    assert_eq!(
        std::fs::read(bundle.join("Contents/Resources/Assets.car")).unwrap(),
        std::fs::read(root.join("assets/icon/Assets.car")).unwrap()
    );
    assert_eq!(
        std::fs::read(bundle.join("Contents/Resources/AppIcon.icns")).unwrap(),
        std::fs::read(root.join("assets/icon/AppIcon.icns")).unwrap()
    );

    let plist = bundle.join("Contents/Info.plist");
    let lint = Command::new("plutil")
        .arg("-lint")
        .arg(&plist)
        .output()
        .unwrap();
    assert!(
        lint.status.success(),
        "Info.plist failed plutil -lint: {}",
        String::from_utf8_lossy(&lint.stderr)
    );
    let minimum = String::from_utf8(
        Command::new("bash")
            .arg(root.join("crates/shaman-desktop/macos/minimum-version.sh"))
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    for (key, expected) in [
        ("CFBundleIdentifier", "ai.shaman.desktop"),
        ("CFBundleName", "Shaman"),
        ("CFBundleDisplayName", "Shaman"),
        ("CFBundleExecutable", "shaman-desktop"),
        ("CFBundleIconName", "AppIcon"),
        ("CFBundleIconFile", "AppIcon"),
        ("CFBundleShortVersionString", version.as_str()),
        ("CFBundleVersion", version.as_str()),
        ("LSMinimumSystemVersion", minimum.as_str()),
        (
            "NSLocalNetworkUsageDescription",
            "Shaman reaches the machines you pair with on your local network.",
        ),
    ] {
        let extracted = Command::new("plutil")
            .args(["-extract", key, "raw"])
            .arg(&plist)
            .output()
            .unwrap();
        assert!(extracted.status.success(), "Info.plist missing {key}");
        assert_eq!(
            String::from_utf8_lossy(&extracted.stdout).trim(),
            expected,
            "Info.plist {key} mismatch"
        );
    }
}

#[test]
fn desktop_workflow_runs_macos_wkwebview_isolation_verification() {
    let workflow = std::fs::read_to_string(root().join(".github/workflows/desktop.yml")).unwrap();
    let desktop = workflow_job(&workflow, "desktop");
    let step = workflow_step(&desktop, "Verify macOS WKWebView visual isolation");
    assert!(
        step.contains("contains(matrix.target, 'apple-darwin')"),
        "macOS WKWebView verification step must run on apple-darwin: {step}"
    );
    assert!(
        step.contains("binary(macos_visual_webview)"),
        "macOS WKWebView verification step must run binary(macos_visual_webview): {step}"
    );
}

#[test]
fn desktop_workflow_runs_windows_webview2_isolation_verification() {
    let workflow = std::fs::read_to_string(root().join(".github/workflows/desktop.yml")).unwrap();
    let desktop = workflow_job(&workflow, "desktop");
    let step = workflow_step(&desktop, "Verify Windows WebView2 visual isolation");
    assert!(
        step.contains("contains(matrix.target, 'windows-msvc')"),
        "Windows WebView2 verification step must run on windows-msvc: {step}"
    );
    assert!(
        step.contains("binary(windows_visual_webview)"),
        "Windows WebView2 verification step must run binary(windows_visual_webview): {step}"
    );
}

#[test]
fn desktop_workflow_runs_linux_visual_host_verification() {
    let workflow = std::fs::read_to_string(root().join(".github/workflows/desktop.yml")).unwrap();
    let desktop = workflow_job(&workflow, "desktop");
    let step = workflow_step(
        &desktop,
        "Verify Linux visual host capabilities, fallback, clipping, and isolation",
    );
    assert!(
        step.contains("contains(matrix.target, 'linux')"),
        "Linux visual host verification step must run on linux: {step}"
    );
    assert!(
        step.contains("binary(linux_visual_webview)"),
        "Linux visual host verification step must run binary(linux_visual_webview): {step}"
    );
}
