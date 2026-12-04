//! The binary the release workflow runs: assembling a release's documents from its archives, signing them with the
//! configured keys under the embedded key table's invariant, and verifying them as a client would.

use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

use shaman_release_manifest::{
    Manifest, ReleaseNoteEntry, ReleaseNotes, SignatureEnvelope, SigningKey, TARGETS, Version,
    to_document,
};

const TAG: &str = "v0.5.3";
const PRIMARY: &str = "SHAMAN_RELEASE_SIGNING_KEY_PKCS8_B64";
const NEXT: &str = "SHAMAN_RELEASE_SIGNING_KEY_NEXT_PKCS8_B64";

/// The binary, with neither signing key set unless a test sets it.
fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_shaman-release-manifest"));
    command.env_remove(PRIMARY).env_remove(NEXT);
    command
}

fn run(command: &mut Command) -> Output {
    command.output().expect("the binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[track_caller]
fn succeeds(output: Output) -> Output {
    assert!(
        output.status.success(),
        "failed:\nstdout: {}\nstderr: {}",
        stdout(&output),
        stderr(&output)
    );
    output
}

#[track_caller]
fn fails(output: Output) -> String {
    assert!(
        !output.status.success(),
        "succeeded:\nstdout: {}",
        stdout(&output)
    );
    stderr(&output)
}

/// A fresh key as `keygen` prints it: its base64 PKCS#8 v2 document and its public key in hex.
fn keygen() -> (String, String) {
    let output = succeeds(run(binary().args(["keygen", "--role", "backup"])));
    let text = stdout(&output);
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
            .unwrap_or_else(|| panic!("keygen printed no {name}: {text}"))
            .to_owned()
    };
    assert!(text.contains("// backup: key_id "), "{text}");
    assert!(text.contains("TrustedKey::from_hex("), "{text}");
    (field("pkcs8_base64"), field("public_key"))
}

/// A draft release's downloaded assets: every target's two archives with their `.sha256`, and the `.dmg`.
struct Release {
    dir: tempfile::TempDir,
}

impl Release {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let assets = dir.path().join("assets");
        fs::create_dir(&assets).unwrap();
        for target in TARGETS {
            for (name, body) in [
                (target.bare_filename(TAG), format!("bare {}", target.triple)),
                (
                    target.desktop_filename(TAG),
                    format!("desktop {}", target.triple),
                ),
            ] {
                fs::write(assets.join(&name), &body).unwrap();
                let digest = shaman_release_manifest::Sha256::of(body.as_bytes());
                fs::write(
                    assets.join(format!("{name}.sha256")),
                    format!("{digest}  {name}\n"),
                )
                .unwrap();
            }
        }
        fs::write(
            assets.join("shaman-desktop-v0.5.3-aarch64-apple-darwin.dmg"),
            "dmg",
        )
        .unwrap();
        let notes = ReleaseNotes {
            schema_version: 1,
            product: "shaman".to_owned(),
            track: "stable".to_owned(),
            releases: vec![ReleaseNoteEntry {
                version: Version::new(0, 5, 3),
                tag: TAG.to_owned(),
                published_at: "2026-12-04T15:00:00Z".to_owned(),
                markdown: "### Features\n- updates".to_owned(),
            }],
        };
        fs::write(dir.path().join("notes.json"), to_document(&notes)).unwrap();
        Self { dir }
    }

    fn assets(&self) -> PathBuf {
        self.dir.path().join("assets")
    }

    fn out(&self) -> PathBuf {
        self.dir.path().join("out")
    }

    fn manifest(&self) -> PathBuf {
        self.out().join("manifest.json")
    }

    fn sig(&self) -> PathBuf {
        self.out().join("manifest.json.sig")
    }

    fn assemble(&self, extra: &[&str]) -> Output {
        run(binary()
            .args(["assemble", "--tag", TAG, "--assets-dir"])
            .arg(self.assets())
            .arg("--out-dir")
            .arg(self.out())
            .arg("--release-notes")
            .arg(self.dir.path().join("notes.json"))
            .args(extra))
    }

    /// Copies what `assemble` wrote beside the archives, as a draft release carries it.
    fn attach_notes(&self) {
        fs::copy(
            self.out().join("release-notes.json"),
            self.assets().join("release-notes.json"),
        )
        .unwrap();
    }

    fn sign(&self, primary: Option<&str>, next: Option<&str>, extra: &[&str]) -> Output {
        let mut command = binary();
        command
            .args(["sign", "--manifest"])
            .arg(self.manifest())
            .arg("--out")
            .arg(self.sig())
            .args(extra);
        if let Some(primary) = primary {
            command.env(PRIMARY, primary);
        }
        if let Some(next) = next {
            command.env(NEXT, next);
        }
        run(&mut command)
    }

    fn verify(&self, trusted: &[&str], extra: &[&str]) -> Output {
        let mut command = binary();
        command
            .args(["verify", "--manifest"])
            .arg(self.manifest())
            .arg("--sig")
            .arg(self.sig())
            .args(extra);
        for key in trusted {
            command.args(["--trusted-key", key]);
        }
        run(&mut command)
    }

    fn envelope(&self) -> SignatureEnvelope {
        serde_json::from_slice(&fs::read(self.sig()).unwrap()).unwrap()
    }
}

#[test]
fn inspect_key_names_a_generated_key_as_keygen_did() {
    let (document, public_key) = keygen();
    let mut child = binary()
        .args(["inspect-key", "--role", "primary"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{document}\n").as_bytes())
        .unwrap();
    let text = stdout(&succeeds(child.wait_with_output().unwrap()));
    let key = SigningKey::from_pkcs8_base64(&document).unwrap();
    assert!(
        text.contains(&format!("key_id: {}", key.key_id())),
        "{text}"
    );
    assert!(
        text.contains(&format!("public_key: {public_key}")),
        "{text}"
    );
    assert!(
        text.contains(&format!("// primary: key_id {}", key.key_id())),
        "{text}"
    );
    assert!(
        !text.contains(&document),
        "inspect-key printed the private key"
    );
}

#[test]
fn inspect_key_refuses_what_is_not_a_signing_key() {
    let mut child = binary()
        .arg("inspect-key")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"bm90IGEga2V5\n")
        .unwrap();
    let error = fails(child.wait_with_output().unwrap());
    assert!(
        error.contains("not an Ed25519 PKCS#8 v2 document"),
        "{error}"
    );
}

#[test]
fn an_assembled_and_signed_release_verifies_with_its_files() {
    let release = Release::new();
    let (primary, public_key) = keygen();
    succeeds(release.assemble(&[]));
    release.attach_notes();
    let manifest: Manifest =
        serde_json::from_slice(&fs::read(release.manifest()).unwrap()).unwrap();
    assert_eq!(manifest.artifacts.bare.len(), 5);
    assert_eq!(manifest.artifacts.desktop.len(), 5);

    succeeds(release.sign(Some(&primary), None, &["--allow-test-keys"]));
    assert_eq!(release.envelope().signatures.len(), 1);

    let assets = release.assets();
    let assets = assets.to_str().unwrap();
    let output = succeeds(release.verify(&[&public_key], &["--assets-dir", assets]));
    assert!(
        stdout(&output).contains("all 10 archives match"),
        "{}",
        stdout(&output)
    );

    // An archive changed after the manifest was signed is caught.
    fs::write(
        release.assets().join(TARGETS[0].bare_filename(TAG)),
        "tampered",
    )
    .unwrap();
    let error = fails(release.verify(&[&public_key], &["--assets-dir", assets]));
    assert!(error.contains(&TARGETS[0].bare_filename(TAG)), "{error}");
}

#[test]
fn verify_holds_the_manifest_to_the_tag_and_running_version_asked_for() {
    let release = Release::new();
    let (primary, public_key) = keygen();
    succeeds(release.assemble(&[]));
    succeeds(release.sign(Some(&primary), None, &["--allow-test-keys"]));

    succeeds(release.verify(
        &[&public_key],
        &["--tag", TAG, "--running-version", "0.5.2"],
    ));
    let error = fails(release.verify(&[&public_key], &["--tag", "v0.5.4"]));
    assert!(error.contains("not v0.5.4"), "{error}");
    let error = fails(release.verify(&[&public_key], &["--running-version", "0.5.3"]));
    assert!(error.contains("not newer"), "{error}");

    // A key the manifest was not signed by is not enough.
    let (_, stranger) = keygen();
    let error = fails(release.verify(&[&stranger], &[]));
    assert!(
        error.contains("no valid signature by a trusted key"),
        "{error}"
    );
}

#[test]
fn verify_trusts_only_the_embedded_keys_by_default() {
    let release = Release::new();
    let (primary, _) = keygen();
    succeeds(release.assemble(&[]));
    succeeds(release.sign(Some(&primary), None, &["--allow-test-keys"]));
    fails(release.verify(&[], &[]));
}

#[test]
fn assemble_requires_all_ten_archives_unless_partial_desktop() {
    let release = Release::new();
    let missing = TARGETS[4].desktop_filename(TAG);
    fs::remove_file(release.assets().join(&missing)).unwrap();
    let error = fails(release.assemble(&[]));
    assert!(error.contains(&missing), "{error}");
    assert!(!release.manifest().exists());

    let output = succeeds(release.assemble(&["--allow-partial-desktop"]));
    assert!(
        stderr(&output).contains(TARGETS[4].triple),
        "{}",
        stderr(&output)
    );
    let manifest: Manifest =
        serde_json::from_slice(&fs::read(release.manifest()).unwrap()).unwrap();
    assert_eq!(manifest.artifacts.desktop.len(), 4);

    fs::remove_file(release.assets().join(TARGETS[4].bare_filename(TAG))).unwrap();
    let error = fails(release.assemble(&["--allow-partial-desktop"]));
    assert!(error.contains(&TARGETS[4].bare_filename(TAG)), "{error}");
}

#[test]
fn sign_refuses_a_key_the_embedded_table_does_not_hold() {
    let release = Release::new();
    let (primary, _) = keygen();
    succeeds(release.assemble(&[]));
    let error = fails(release.sign(Some(&primary), None, &[]));
    assert!(error.contains("not in EMBEDDED_PUBLIC_KEYS"), "{error}");
    assert!(!release.sig().exists(), "a signature was written");
}

#[test]
fn sign_requires_the_primary_key() {
    let release = Release::new();
    succeeds(release.assemble(&[]));
    let error = fails(release.sign(None, None, &["--allow-test-keys"]));
    assert!(error.contains(PRIMARY), "{error}");
    let error = fails(release.sign(Some("  "), None, &["--allow-test-keys"]));
    assert!(error.contains(PRIMARY), "{error}");
    let error = fails(release.sign(Some("bm90IGEga2V5"), None, &["--allow-test-keys"]));
    assert!(error.contains(PRIMARY), "{error}");
}

#[test]
fn sign_dual_signs_with_the_next_key_and_refuses_it_being_the_primary() {
    let release = Release::new();
    let (primary, primary_public) = keygen();
    let (next, next_public) = keygen();
    succeeds(release.assemble(&[]));

    let error = fails(release.sign(Some(&primary), Some(&primary), &["--allow-test-keys"]));
    assert!(error.contains("configured twice"), "{error}");
    assert!(!release.sig().exists(), "a signature was written");

    succeeds(release.sign(Some(&primary), Some(&next), &["--allow-test-keys"]));
    assert_eq!(release.envelope().signatures.len(), 2);
    succeeds(release.verify(&[&primary_public], &[]));
    succeeds(release.verify(&[&next_public], &[]));
}

#[test]
fn sign_takes_an_empty_next_key_as_unset() {
    let release = Release::new();
    let (primary, _) = keygen();
    succeeds(release.assemble(&[]));
    succeeds(release.sign(Some(&primary), Some(""), &["--allow-test-keys"]));
    assert_eq!(release.envelope().signatures.len(), 1);
}

#[test]
fn assemble_without_notes_reads_them_from_the_checkouts_stable_tags() {
    // The notes are rendered from the checkout's tags, so a tag the checkout lacks is refused before git-cliff,
    // which CI installs and a test cannot count on, is ever run.
    let release = Release::new();
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "--quiet"]);
    git(&["commit", "--quiet", "--allow-empty", "-m", "feat: first"]);
    git(&["tag", "-a", "v0.5.2", "-m", "v0.5.2"]);
    let error = fails(run(binary()
        .args(["assemble", "--tag", TAG, "--assets-dir"])
        .arg(release.assets())
        .arg("--out-dir")
        .arg(release.out())
        .arg("--repo")
        .arg(repo.path())));
    assert!(
        error.contains("v0.5.3 is not a stable release tag of this checkout"),
        "{error}"
    );
}
