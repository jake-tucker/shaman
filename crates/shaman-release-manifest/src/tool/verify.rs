//! Checking a release's documents and files as the release tooling does: `verify`, and `verify-draft`, the check of
//! a draft release before it is published.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use shaman_release_manifest::{
    FileRef, KeyId, MANIFEST_FILE, Manifest, RELEASE_NOTES_FILE, ReleaseNotes, ReleaseTrack,
    RequestedRelease, SIGNATURES_FILE, Sha256, TARGETS, TrustedKey, Version,
    ensure_installable_over, ensure_requested_release, verify_signatures,
};

/// A release's manifest, verified, and the keys that signed it.
#[derive(Debug)]
pub struct VerifiedRelease {
    pub manifest: Manifest,
    pub signed_by: Vec<KeyId>,
}

/// Verifies `manifest.json` and `manifest.json.sig` as a client does, against `trusted`: signatures before parsing,
/// then the manifest held to itself and to being the stable release `tag` (by default, the tag it names itself).
///
/// A client also holds the release to being installable over the build it runs. Release tooling runs no such build,
/// so that is held only where `running` names a version to hold it to.
pub fn verify_documents(
    manifest_path: &Path,
    sig_path: &Path,
    trusted: &[TrustedKey],
    tag: Option<&str>,
    running: Option<Version>,
) -> Result<VerifiedRelease> {
    if trusted.is_empty() {
        bail!(
            "no key is trusted: EMBEDDED_PUBLIC_KEYS ({}) is empty, so every manifest is refused",
            crate::KEYS_SOURCE
        );
    }
    let manifest = read(manifest_path)?;
    let signatures = read(sig_path)?;
    let verified = verify_signatures(&manifest, &signatures, trusted)?;
    let parsed = verified.parse()?;
    let requested = RequestedRelease {
        track: ReleaseTrack::Stable,
        tag: tag.unwrap_or(&parsed.tag),
    };
    ensure_requested_release(&parsed, &requested)?;
    if let Some(running) = running {
        ensure_installable_over(&parsed, running)?;
    }
    Ok(VerifiedRelease {
        signed_by: verified.signed_by().to_vec(),
        manifest: parsed,
    })
}

/// Holds every file `manifest` pins, its release notes and each archive, to the copy in `dir`, and reads the
/// release notes as well: reporting every file missing or different at once.
pub fn check_release_files(manifest: &Manifest, dir: &Path) -> Result<()> {
    let mut problems = Vec::new();
    let files = std::iter::once(&manifest.release_notes)
        .chain(manifest.artifacts.iter().map(|artifact| &artifact.file));
    for file in files {
        if let Err(problem) = check_file(file, dir) {
            problems.push(problem);
        }
    }
    if problems.is_empty() {
        let path = dir.join(manifest.release_notes.filename.as_str());
        let notes: ReleaseNotes = serde_json::from_slice(&read(&path)?)
            .with_context(|| format!("{} is not release notes", path.display()))?;
        notes.validate().context(RELEASE_NOTES_FILE)?;
        if notes.releases.first().map(|entry| entry.tag.as_str()) != Some(manifest.tag.as_str()) {
            problems.push(format!(
                "{} does not lead with the notes of {}",
                manifest.release_notes.filename, manifest.tag
            ));
        }
    }
    if !problems.is_empty() {
        bail!(
            "the release's files are not what manifest.json pins:\n  {}",
            problems.join("\n  ")
        );
    }
    Ok(())
}

/// Holds the file `file` names in `dir` to its pinned digest and size, or says how it differs.
fn check_file(file: &FileRef, dir: &Path) -> Result<(), String> {
    let (sha256, size) = Sha256::of_file(&dir.join(file.filename.as_str()))
        .map_err(|error| format!("{}: {error}", file.filename))?;
    file.check(sha256, size)
        .map_err(|mismatch| format!("{} {mismatch}", file.filename))
}

/// Holds `manifest` to naming every target's bare and desktop archive, under the names the release `tag` gives
/// them: ten in all, as a release ready to publish carries. A manifest assembled with `--allow-partial-desktop`
/// names fewer.
pub fn require_every_target(manifest: &Manifest, tag: &str) -> Result<()> {
    let mut problems = Vec::new();
    for target in TARGETS {
        for (kind, archives, wanted) in [
            ("bare", &manifest.artifacts.bare, target.bare_filename(tag)),
            (
                "desktop",
                &manifest.artifacts.desktop,
                target.desktop_filename(tag),
            ),
        ] {
            match archives.get(target.triple) {
                None => problems.push(format!("names no {kind} archive for {}", target.triple)),
                Some(artifact) if artifact.file.filename.as_str() != wanted => {
                    problems.push(format!(
                        "names {} as the {kind} archive for {}, not {wanted}",
                        artifact.file.filename, target.triple
                    ))
                }
                Some(_) => {}
            }
        }
    }
    if !problems.is_empty() {
        bail!(
            "manifest.json is not ready to publish:\n  {}",
            problems.join("\n  ")
        );
    }
    Ok(())
}

/// The files a draft release must carry before it is published: every target's two archives, the manifest, its
/// signatures and the release notes. Returns those `names` lacks.
pub fn missing_draft_assets<'a>(
    tag: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let names: Vec<&str> = names.into_iter().collect();
    let mut wanted: Vec<String> = TARGETS
        .iter()
        .flat_map(|target| [target.bare_filename(tag), target.desktop_filename(tag)])
        .collect();
    wanted.extend([MANIFEST_FILE, SIGNATURES_FILE, RELEASE_NOTES_FILE].map(str::to_owned));
    wanted.retain(|name| !names.contains(&name.as_str()));
    wanted
}

/// What `verify-draft` asks of GitHub.
pub trait GitHub {
    /// Downloads every asset of the (draft) release `tag` on `repo` into `dir`.
    fn download_release(&self, tag: &str, repo: &str, dir: &Path) -> Result<()>;
    /// Verifies that `file`'s build provenance is attested by a workflow run on `repo`.
    fn verify_attestation(&self, file: &Path, repo: &str) -> Result<()>;
}

/// GitHub through the `gh` command line, logged in as someone who can see drafts.
pub struct GhCli;

impl GitHub for GhCli {
    fn download_release(&self, tag: &str, repo: &str, dir: &Path) -> Result<()> {
        run(Command::new("gh")
            .args(["release", "download", tag, "--repo", repo, "--dir"])
            .arg(dir))
    }

    fn verify_attestation(&self, file: &Path, repo: &str) -> Result<()> {
        run(Command::new("gh")
            .args(["attestation", "verify"])
            .arg(file)
            .args(["--repo", repo]))
    }
}

/// Checks the draft release `tag` on `repo` is ready to publish: it carries every archive, the manifest, its
/// signatures and the release notes; the manifest verifies against `trusted` and names all ten archives; every file
/// is what the manifest pins; and the three documents and the macOS desktop archive are attested.
pub fn verify_draft(
    tag: &str,
    repo: &str,
    github: &dyn GitHub,
    trusted: &[TrustedKey],
) -> Result<()> {
    if Version::from_tag(tag).is_none() {
        bail!("{tag:?} is not a release tag like v1.2.3");
    }
    let dir =
        tempfile::tempdir().context("could not make a directory to download the draft into")?;
    github
        .download_release(tag, repo, dir.path())
        .with_context(|| format!("could not download {tag}'s assets from {repo}"))?;

    let mut names = Vec::new();
    for entry in fs::read_dir(dir.path())? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    let missing = missing_draft_assets(tag, names.iter().map(String::as_str));
    if !missing.is_empty() {
        bail!("{tag} lacks {}", missing.join(", "));
    }
    let release = verify_documents(
        &dir.path().join(MANIFEST_FILE),
        &dir.path().join(SIGNATURES_FILE),
        trusted,
        Some(tag),
        None,
    )?;
    require_every_target(&release.manifest, tag)?;
    check_release_files(&release.manifest, dir.path())?;
    println!(
        "{tag}: manifest.json verified, signed by {}; release-notes.json and all 10 archives match",
        key_ids(&release.signed_by)
    );

    let mac = TARGETS
        .iter()
        .find(|target| target.triple == "aarch64-apple-darwin")
        .expect("macOS is a target");
    for file in [
        MANIFEST_FILE.to_owned(),
        SIGNATURES_FILE.to_owned(),
        RELEASE_NOTES_FILE.to_owned(),
        mac.desktop_filename(tag),
    ] {
        let path: PathBuf = dir.path().join(&file);
        github
            .verify_attestation(&path, repo)
            .with_context(|| format!("{file}'s build provenance does not verify"))?;
        println!("attested: {file}");
    }
    println!("{tag} is ready to publish");
    Ok(())
}

/// `key_ids` as a list to print.
pub fn key_ids(key_ids: &[KeyId]) -> String {
    key_ids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Runs `command`, its output going to this one's, failing where it fails.
fn run(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("could not run {:?}", command.get_program()))?;
    if !status.success() {
        bail!("{:?} failed ({status})", command.get_program());
    }
    Ok(())
}

pub fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("could not read {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use shaman_release_manifest::{SigningKey, sign_manifest, to_document};

    use super::*;
    use crate::{
        assemble::assemble,
        support::{TAG, release_notes, write_release_assets},
    };

    /// A draft release as GitHub would hand it over, and the GitHub that hands it over.
    struct FakeGitHub {
        assets: tempfile::TempDir,
        /// The file whose attestation fails, if any.
        unattested: Option<String>,
        attested: RefCell<Vec<String>>,
    }

    impl GitHub for FakeGitHub {
        fn download_release(&self, tag: &str, repo: &str, dir: &Path) -> Result<()> {
            assert_eq!((tag, repo), (TAG, "owner/repo"));
            for entry in fs::read_dir(self.assets.path())? {
                let entry = entry?;
                fs::copy(entry.path(), dir.join(entry.file_name()))?;
            }
            Ok(())
        }

        fn verify_attestation(&self, file: &Path, repo: &str) -> Result<()> {
            assert_eq!(repo, "owner/repo");
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            assert!(file.is_file(), "{name} was not downloaded");
            if self.unattested.as_deref() == Some(name.as_str()) {
                bail!("no attestation found");
            }
            self.attested.borrow_mut().push(name);
            Ok(())
        }
    }

    /// A draft carrying every archive, signed by `key`, whose manifest is assembled from all ten archives, or with
    /// `partial` from all but one desktop archive, and then rewritten by `edit`.
    fn draft(
        key: &SigningKey,
        partial: bool,
        edit: impl FnOnce(&mut serde_json::Value),
    ) -> FakeGitHub {
        let assets = tempfile::tempdir().unwrap();
        write_release_assets(assets.path(), true);
        let left_out = assets.path().join(TARGETS[2].desktop_filename(TAG));
        let kept = fs::read(&left_out).unwrap();
        if partial {
            fs::remove_file(&left_out).unwrap();
        }
        let assembled = assemble(TAG, assets.path(), &release_notes(), partial).unwrap();
        // The archive is on the draft all the same, attached after the manifest was assembled.
        fs::write(&left_out, kept).unwrap();
        let mut manifest: serde_json::Value = serde_json::from_slice(&assembled.manifest).unwrap();
        edit(&mut manifest);
        let manifest = to_document(&manifest);
        let signatures = sign_manifest(&manifest, std::slice::from_ref(key)).unwrap();
        fs::write(assets.path().join(MANIFEST_FILE), &manifest).unwrap();
        fs::write(assets.path().join(SIGNATURES_FILE), signatures).unwrap();
        fs::write(
            assets.path().join(RELEASE_NOTES_FILE),
            assembled.release_notes,
        )
        .unwrap();
        FakeGitHub {
            assets,
            unattested: None,
            attested: RefCell::new(Vec::new()),
        }
    }

    fn key() -> SigningKey {
        SigningKey::generate().unwrap().0
    }

    fn verify(github: &FakeGitHub, key: &SigningKey) -> Result<()> {
        verify_draft(TAG, "owner/repo", github, &[key.trusted_key()])
    }

    #[test]
    fn a_complete_signed_draft_is_ready_and_its_documents_attested() {
        let key = key();
        let github = draft(&key, false, |_| {});
        verify(&github, &key).unwrap();
        assert_eq!(
            *github.attested.borrow(),
            [
                "manifest.json",
                "manifest.json.sig",
                "release-notes.json",
                "shaman-desktop-v0.5.3-aarch64-apple-darwin.zip"
            ]
        );
    }

    #[test]
    fn a_draft_whose_manifest_names_fewer_than_ten_archives_is_not_ready() {
        let key = key();
        let github = draft(&key, true, |_| {});
        let error = format!("{:#}", verify(&github, &key).unwrap_err());
        assert!(
            error.contains(&format!(
                "names no desktop archive for {}",
                TARGETS[2].triple
            )),
            "{error}"
        );
        assert!(github.attested.borrow().is_empty());
    }

    #[test]
    fn a_draft_needing_a_newer_updater_is_still_ready() {
        let key = key();
        let github = draft(&key, false, |manifest| {
            manifest["minimum_updater_version"] = "9.9.9".into();
        });
        verify(&github, &key).unwrap();
    }

    #[test]
    fn a_draft_lacking_an_asset_is_not_ready() {
        let key = key();
        let github = draft(&key, false, |_| {});
        fs::remove_file(github.assets.path().join(SIGNATURES_FILE)).unwrap();
        let error = format!("{:#}", verify(&github, &key).unwrap_err());
        assert!(error.contains("lacks manifest.json.sig"), "{error}");
    }

    #[test]
    fn a_draft_signed_by_an_untrusted_key_is_not_ready() {
        let signer = key();
        let github = draft(&signer, false, |_| {});
        let error = format!("{:#}", verify(&github, &key()).unwrap_err());
        assert!(
            error.contains("no valid signature by a trusted key"),
            "{error}"
        );
    }

    #[test]
    fn a_draft_whose_archive_changed_after_signing_is_not_ready() {
        let key = key();
        let github = draft(&key, false, |_| {});
        let changed = TARGETS[1].bare_filename(TAG);
        fs::write(github.assets.path().join(&changed), "tampered").unwrap();
        let error = format!("{:#}", verify(&github, &key).unwrap_err());
        assert!(error.contains(&changed), "{error}");
    }

    #[test]
    fn a_draft_whose_attestation_fails_is_not_ready() {
        let key = key();
        let mut github = draft(&key, false, |_| {});
        github.unattested = Some(RELEASE_NOTES_FILE.to_owned());
        let error = format!("{:#}", verify(&github, &key).unwrap_err());
        assert!(
            error.contains("release-notes.json's build provenance does not verify"),
            "{error}"
        );
    }

    #[test]
    fn a_draft_must_carry_ten_archives_and_three_documents() {
        let mut names: Vec<String> = TARGETS
            .iter()
            .flat_map(|target| [target.bare_filename(TAG), target.desktop_filename(TAG)])
            .collect();
        names.extend([MANIFEST_FILE, SIGNATURES_FILE, RELEASE_NOTES_FILE].map(str::to_owned));
        names.push("shaman-desktop-v0.5.3-aarch64-apple-darwin.dmg".to_owned());
        assert!(missing_draft_assets(TAG, names.iter().map(String::as_str)).is_empty());
        names.retain(|name| name != SIGNATURES_FILE && !name.contains("aarch64-pc-windows-msvc"));
        assert_eq!(
            missing_draft_assets(TAG, names.iter().map(String::as_str)),
            [
                "shaman-v0.5.3-aarch64-pc-windows-msvc.zip",
                "shaman-desktop-v0.5.3-aarch64-pc-windows-msvc.zip",
                "manifest.json.sig",
            ]
        );
    }

    #[test]
    fn reports_every_file_that_differs_from_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        write_release_assets(dir.path(), true);
        let assembled = assemble(TAG, dir.path(), &release_notes(), false).unwrap();
        let manifest: Manifest = serde_json::from_slice(&assembled.manifest).unwrap();
        fs::write(
            dir.path().join(RELEASE_NOTES_FILE),
            &assembled.release_notes,
        )
        .unwrap();
        check_release_files(&manifest, dir.path()).unwrap();
        fs::write(dir.path().join(TARGETS[1].bare_filename(TAG)), "tampered").unwrap();
        fs::remove_file(dir.path().join(TARGETS[2].desktop_filename(TAG))).unwrap();
        let error = check_release_files(&manifest, dir.path())
            .unwrap_err()
            .to_string();
        assert!(error.contains(&TARGETS[1].bare_filename(TAG)), "{error}");
        assert!(error.contains(&TARGETS[2].desktop_filename(TAG)), "{error}");
    }

    #[test]
    fn checks_the_signed_documents_without_a_running_build_unless_asked() {
        let key = key();
        let dir = tempfile::tempdir().unwrap();
        write_release_assets(dir.path(), true);
        let assembled = assemble(TAG, dir.path(), &release_notes(), false).unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&assembled.manifest).unwrap();
        value["minimum_updater_version"] = "0.5.1".into();
        let manifest = to_document(&value);
        let manifest_path = dir.path().join(MANIFEST_FILE);
        let sig_path = dir.path().join(SIGNATURES_FILE);
        fs::write(&manifest_path, &manifest).unwrap();
        fs::write(
            &sig_path,
            sign_manifest(&manifest, std::slice::from_ref(&key)).unwrap(),
        )
        .unwrap();
        let trusted = [key.trusted_key()];

        verify_documents(&manifest_path, &sig_path, &trusted, None, None).unwrap();
        verify_documents(
            &manifest_path,
            &sig_path,
            &trusted,
            None,
            Some(Version::new(0, 5, 1)),
        )
        .unwrap();
        let error = verify_documents(
            &manifest_path,
            &sig_path,
            &trusted,
            None,
            Some(Version::new(0, 5, 0)),
        )
        .unwrap_err();
        assert!(error.to_string().contains("needs updater 0.5.1"), "{error}");
    }
}
