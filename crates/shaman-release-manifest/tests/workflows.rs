//! The workflows that build, sign and attach what a release's manifest names (ADR-0098), held to what the updater
//! trusts: one workflow alone, `manifest.yml`, holds the signing keys, in one job alone; a macOS release compiles in
//! the Team ID updates are verified against; and nothing builds for a Release Track or signs while the embedded key
//! table is empty, so `main` stays releasable until the keys are provisioned.

use std::path::{Path, PathBuf};

use shaman_release_manifest::EMBEDDED_PUBLIC_KEYS;

/// The secrets of the `release` environment that hold the signing keys.
const SIGNING_KEY_SECRETS: [&str; 2] = [
    "SHAMAN_RELEASE_SIGNING_KEY_PKCS8_B64",
    "SHAMAN_RELEASE_SIGNING_KEY_NEXT_PKCS8_B64",
];

fn workflows_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows")
}

fn workflow(name: &str) -> String {
    let path = workflows_dir().join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Every top-level job of a workflow by name, each as its lines without comments.
fn jobs(workflow: &str) -> Vec<(String, String)> {
    let mut jobs: Vec<(String, Vec<&str>)> = Vec::new();
    let mut in_jobs = false;
    for line in workflow.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') && !line.trim().is_empty() {
            in_jobs = line == "jobs:";
            continue;
        }
        if !in_jobs {
            continue;
        }
        let is_job = line.starts_with("  ") && !line.starts_with("   ") && line.ends_with(':');
        if is_job {
            jobs.push((line.trim().trim_end_matches(':').to_owned(), vec![line]));
        } else if let Some((_, lines)) = jobs.last_mut() {
            lines.push(line);
        }
    }
    jobs.into_iter()
        .map(|(name, lines)| (name, lines.join("\n")))
        .collect()
}

fn job(workflow: &str, name: &str) -> String {
    jobs(workflow)
        .into_iter()
        .find(|(job, _)| job == name)
        .unwrap_or_else(|| panic!("the workflow has no job `{name}`"))
        .1
}

/// An environment secret omitted by the caller resolves to an empty string, even when the called job
/// deploys to that environment. A direct dispatch of the signing test cannot catch that omission.
#[test]
fn release_callers_forward_the_windows_signing_secrets() {
    for (caller, job_name, callee) in [
        ("release.yml", "build", "build.yml"),
        ("release.yml", "desktop", "desktop.yml"),
        ("relay-release.yml", "build", "relay-build.yml"),
    ] {
        let call = job(&workflow(caller), job_name);
        let interface = trigger(&workflow(callee), "workflow_call");
        for secret in [
            "ES_USERNAME",
            "ES_PASSWORD",
            "ES_CREDENTIAL_ID",
            "ES_TOTP_SECRET",
        ] {
            assert!(
                call.contains(&format!("{secret}: ${{{{ secrets.{secret} }}}}")),
                "{caller}'s {job_name} job must forward {secret} to {callee}"
            );
            assert!(
                interface.contains(&format!("{secret}:")),
                "{callee} must declare {secret} in workflow_call"
            );
        }
    }
}

/// The lines of the step named `name` in a job as [`job`] returns it.
fn step(job: &str, name: &str) -> String {
    let header = format!("- name: {name}");
    let mut indent_of_step = None;
    let mut lines = Vec::new();
    for line in job.lines() {
        let indent = line.len() - line.trim_start().len();
        match indent_of_step {
            None if line.trim_start() == header => {
                indent_of_step = Some(indent);
                lines.push(line);
            }
            Some(step_indent) => {
                let next_step = indent == step_indent && line.trim_start().starts_with("- ");
                if next_step || (!line.trim().is_empty() && indent < step_indent) {
                    break;
                }
                lines.push(line);
            }
            None => {}
        }
    }
    assert!(!lines.is_empty(), "the job has no step named `{name}`");
    lines.join("\n")
}

/// The block of `on:` a trigger declares, up to the next trigger.
fn trigger(workflow: &str, name: &str) -> String {
    let header = format!("  {name}:");
    let mut lines = Vec::new();
    let mut collecting = false;
    for line in workflow.lines() {
        if line == header {
            collecting = true;
        } else if collecting && !line.starts_with("   ") && !line.trim().is_empty() {
            break;
        }
        if collecting {
            lines.push(line);
        }
    }
    assert!(!lines.is_empty(), "the workflow has no `{name}` trigger");
    lines.join("\n")
}

#[test]
fn manifest_yml_is_callable_and_dispatchable_for_a_tag_strict_by_default() {
    let manifest_yml = workflow("manifest.yml");
    for name in ["workflow_call", "workflow_dispatch"] {
        let trigger = trigger(&manifest_yml, name);
        for required in [
            "tag:",
            "allow_partial_desktop:",
            "type: boolean",
            "default: false",
        ] {
            assert!(
                trigger.contains(required),
                "manifest.yml's {name} trigger is missing `{required}`"
            );
        }
    }
    assert!(
        !manifest_yml
            .lines()
            .any(|line| line.trim() == "pull_request:" || line.trim() == "push:"),
        "manifest.yml runs for a release alone"
    );
}

#[test]
fn only_manifest_yml_signs_and_only_in_its_signing_job() {
    let manifest_yml = workflow("manifest.yml");
    let signing: Vec<String> = jobs(&manifest_yml)
        .into_iter()
        .filter(|(_, lines)| lines.contains("environment: release"))
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        signing,
        vec!["sign"],
        "only manifest.yml's `sign` job may declare `environment: release`"
    );
    for (name, lines) in jobs(&manifest_yml) {
        for secret in SIGNING_KEY_SECRETS {
            assert_eq!(
                lines.contains(secret),
                name == "sign",
                "the signing key secret {secret} belongs to the `sign` job alone, not `{name}`"
            );
        }
    }
    let sign = job(&manifest_yml, "sign");
    assert!(
        sign.contains("contents: read") && !sign.contains("write"),
        "the job holding the signing keys must not be able to change the release"
    );
    assert!(
        !sign.contains("rust-cache"),
        "the job holding the signing keys must not restore a cache another job could have written"
    );
    assert!(
        sign.contains("cargo run --locked -p shaman-release-manifest -- sign --manifest"),
        "the `sign` job must sign with the crate's own tool, which verifies what it signs"
    );

    // The environment admits a run from `main` whatever tag it was given, so the job refuses a tag off `main`'s
    // history before it builds that tag's code, let alone runs it beside the keys.
    let position = |needle: &str| {
        sign.find(needle)
            .unwrap_or_else(|| panic!("the `sign` job is missing `{needle}`"))
    };
    let refuse = position("git merge-base --is-ancestor \"$commit\" refs/remotes/origin/main");
    assert!(
        position("ref: refs/tags/${{ inputs.tag }}") < refuse
            && position("fetch-depth: 0") < refuse,
        "the `sign` job must check out the tag itself, with main's history to judge it by"
    );
    assert!(
        refuse < position("cargo build --locked -p shaman-release-manifest")
            && refuse < position("SHAMAN_RELEASE_SIGNING_KEY_PKCS8_B64"),
        "the `sign` job must refuse a tag off main before building it or reading a key"
    );

    for entry in std::fs::read_dir(workflows_dir()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "manifest.yml" {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("environment: release"),
            "{name} must not deploy to the `release` environment, which holds the signing keys"
        );
        for secret in SIGNING_KEY_SECRETS {
            assert!(!text.contains(secret), "{name} must never see {secret}");
        }
    }
}

#[test]
fn manifest_yml_assembles_signs_attests_and_attaches_to_a_draft_alone() {
    let manifest_yml = workflow("manifest.yml");
    assert!(
        manifest_yml.contains("docs/release-signing.md"),
        "manifest.yml must point at the procedure it is part of"
    );

    let assemble = job(&manifest_yml, "assemble");
    for required in [
        // A published release is immutable, so a run for one fails before anything else.
        "is published, and a published release is immutable",
        // A re-run replaces what an earlier run attached.
        "gh api -X DELETE \"repos/$GH_REPO/releases/assets/$asset_id\"",
        "manifest.json.sig",
        "release-notes.json",
        "gh release download",
        "cargo run --locked -p shaman-release-manifest -- assemble --tag",
        "--allow-partial-desktop",
        "fetch-depth: 0",
        "git-cliff",
    ] {
        assert!(
            assemble.contains(required),
            "manifest.yml's `assemble` job is missing `{required}`"
        );
    }

    let attach = job(&manifest_yml, "attach");
    for required in [
        "needs: [assemble, sign]",
        "actions/attest@",
        "manifest.json.sig",
        "release-notes.json",
        "is published, and a published release is immutable",
        "gh release upload",
        "id-token: write",
        "attestations: write",
    ] {
        assert!(
            attach.contains(required),
            "manifest.yml's `attach` job is missing `{required}`"
        );
    }
    let attest = attach.find("actions/attest@").unwrap();
    let upload = attach.find("gh release upload").unwrap();
    assert!(
        attest < upload,
        "the manifest's documents must be attested before they are attached"
    );
    assert!(
        job(&manifest_yml, "sign").contains("needs: assemble"),
        "manifest.yml signs what `assemble` wrote"
    );
}

/// The repository's write token reaches only the steps that run `gh`: never a job's whole environment, where a build
/// script or a third-party action would see it.
#[test]
fn manifest_yml_hands_its_write_token_to_gh_alone() {
    let manifest_yml = workflow("manifest.yml");
    for (name, lines) in jobs(&manifest_yml) {
        let mut step = String::new();
        let mut steps: Vec<String> = Vec::new();
        let mut in_steps = false;
        for line in lines.lines() {
            if line == "    steps:" {
                in_steps = true;
                continue;
            }
            if !in_steps {
                assert!(
                    !line.contains("GH_TOKEN"),
                    "manifest.yml's `{name}` job hands GH_TOKEN to every step: {line}"
                );
            } else if line.starts_with("      - ") {
                steps.push(std::mem::take(&mut step));
                step = format!("{line}\n");
            } else {
                step.push_str(line);
                step.push('\n');
            }
        }
        steps.push(step);
        for step in steps.iter().filter(|step| step.contains("GH_TOKEN")) {
            assert!(
                step.contains("gh api") || step.contains("gh release"),
                "manifest.yml's `{name}` job hands GH_TOKEN to a step that runs no gh: {step}"
            );
            assert!(
                !step.contains("cargo ") && !step.contains("uses:"),
                "manifest.yml's `{name}` job hands GH_TOKEN to a build or an action: {step}"
            );
        }
    }
}

#[test]
fn a_macos_release_build_of_shaman_compiles_in_the_team_id() {
    let build_yml = workflow("build.yml");
    let build = step(&job(&build_yml, "build"), "Build");
    for required in [
        "SHAMAN_APPLE_TEAM_ID: ${{ env.RELEASE_TAG != '' && runner.os == 'macOS' && secrets.APPLE_TEAM_ID || '' }}",
        "cargo build --profile \"$BUILD_PROFILE\" --locked --target \"$TARGET\" --package shaman",
        "unset SHAMAN_APPLE_TEAM_ID",
    ] {
        assert!(
            build.contains(required),
            "build.yml's Build step is missing `{required}`"
        );
    }
}

/// While the embedded key table is empty no build trusts any signature, so `sign` refuses every key: a release that
/// ran `manifest.yml` would fail, and a build following a Release Track would look for updates no one can sign. Once
/// the release keys are committed, release builds alone stamp the stable Release Track and `release.yml` calls
/// `manifest.yml` after `build` and `desktop` (docs/release-signing.md, "First setup").
#[test]
fn release_track_and_manifest_signing_follow_the_embedded_keys() {
    if EMBEDDED_PUBLIC_KEYS.is_empty() {
        for name in ["build.yml", "desktop.yml", "release.yml"] {
            assert!(
                !workflow(name).contains("SHAMAN_RELEASE_TRACK"),
                "{name} must not build for a Release Track while EMBEDDED_PUBLIC_KEYS is empty"
            );
        }
        assert!(
            !workflow("release.yml").contains("manifest.yml"),
            "release.yml must not call manifest.yml while EMBEDDED_PUBLIC_KEYS is empty, or every release fails to sign"
        );
        return;
    }

    let build_yml = workflow("build.yml");
    let build = step(&job(&build_yml, "build"), "Build");
    for required in [
        "SHAMAN_RELEASE_TRACK: ${{ env.RELEASE_TAG != '' && 'stable' || '' }}",
        "unset SHAMAN_RELEASE_TRACK",
    ] {
        assert!(
            build.contains(required),
            "build.yml's Build step is missing `{required}`"
        );
    }

    let desktop_yml = workflow("desktop.yml");
    let desktop_build = step(&job(&desktop_yml, "package"), "Build shaman-desktop");
    assert!(
        desktop_build.contains("SHAMAN_RELEASE_TRACK: stable"),
        "desktop.yml's Build shaman-desktop step must stamp SHAMAN_RELEASE_TRACK: stable"
    );
    for non_release in ["rune-pins", "desktop"] {
        assert!(
            !job(&desktop_yml, non_release).contains("SHAMAN_RELEASE_TRACK"),
            "desktop.yml's non-release `{non_release}` job must not set SHAMAN_RELEASE_TRACK"
        );
    }

    let release_yml = workflow("release.yml");
    let manifest = job(&release_yml, "manifest");
    for required in [
        "needs: [prepare, build, desktop]",
        "uses: ./.github/workflows/manifest.yml",
        "tag: ${{ needs.prepare.outputs.tag }}",
        "secrets: inherit",
        "contents: write",
        "id-token: write",
        "attestations: write",
    ] {
        assert!(
            manifest.contains(required),
            "release.yml's manifest job is missing `{required}`"
        );
    }
}

/// The action, at its pinned commit, that installs `tool` in `job`, as the `uses:` line before `tool: <tool>` names it.
fn installer_of(job: &str, tool: &str) -> Option<String> {
    let lines: Vec<&str> = job.lines().collect();
    let at = lines
        .iter()
        .position(|line| line.trim() == format!("tool: {tool}"))?;
    lines[..at].iter().rev().find_map(|line| {
        let (_, uses) = line.split_once("uses: ")?;
        Some(uses.split_whitespace().next()?.to_owned())
    })
}

/// The release notes a release carries are rendered by git-cliff, which `release.yml` installs; the test of that
/// rendering skips where git-cliff is missing, so the check job installs it too, by the same pinned action, before its
/// tests run, or that test would pass having checked nothing.
#[test]
fn the_check_job_installs_git_cliff_as_release_yml_does_before_it_tests() {
    let release = installer_of(&workflow("release.yml"), "git-cliff")
        .expect("release.yml installs git-cliff");
    let check = job(&workflow("build.yml"), "check");
    assert_eq!(
        installer_of(&check, "git-cliff").as_deref(),
        Some(release.as_str()),
        "build.yml's check job must install git-cliff by release.yml's pinned action"
    );
    let line_of = |wanted: &str| {
        check
            .lines()
            .position(|line| line.trim() == wanted)
            .unwrap_or_else(|| panic!("build.yml's check job has no `{wanted}`"))
    };
    assert!(
        line_of("tool: git-cliff") < line_of("- name: Test"),
        "git-cliff is installed before the tests run"
    );
}
