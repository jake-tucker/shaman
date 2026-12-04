//! Assembling a release's `manifest.json` from the archives attached to its draft, and checking a release's files
//! against a manifest.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};

use crate::{
    Artifact, Artifacts, FileRef, Manifest, PRODUCT, RelativeFilename, ReleaseNotes, ReleaseTrack,
    SCHEMA_VERSION, Sha256, TARGETS, Version, release_url, to_document,
};

/// A release's assembled documents, as the bytes to write and sign.
#[derive(Debug)]
pub struct Assembled {
    pub manifest: Vec<u8>,
    pub release_notes: Vec<u8>,
    /// The targets whose desktop archive was missing and left out, which only a partial assembly allows.
    pub missing_desktop: Vec<&'static str>,
}

/// Assembles the manifest of the release `tag` from the archives in `assets_dir` and its `notes`.
///
/// Every target's bare `shaman` archive and desktop updater archive must be there, ten in all; with
/// `allow_partial_desktop`, a missing desktop archive is left out instead, while every bare archive is still
/// required. An archive's `.sha256` beside it, where there is one, must agree with the archive. The notes must
/// lead with `tag`'s own, whose date the manifest takes as its `published_at`.
pub fn assemble(
    tag: &str,
    assets_dir: &Path,
    notes: &ReleaseNotes,
    allow_partial_desktop: bool,
) -> Result<Assembled> {
    let Some(version) = Version::from_tag(tag) else {
        bail!("{tag:?} is not a release tag like v1.2.3");
    };
    notes.validate().context("release-notes.json")?;
    let Some(latest) = notes.releases.first().filter(|entry| entry.tag == tag) else {
        bail!("release-notes.json does not lead with the notes of {tag}");
    };

    let mut missing = Vec::new();
    let mut missing_desktop = Vec::new();
    let mut artifacts = Artifacts::default();
    for target in TARGETS {
        let bare = target.bare_filename(tag);
        match artifact(assets_dir, &bare, target.bare)? {
            Some(artifact) => {
                artifacts.bare.insert(target.triple.to_owned(), artifact);
            }
            None => missing.push(bare),
        }
        let desktop = target.desktop_filename(tag);
        match artifact(assets_dir, &desktop, target.desktop)? {
            Some(artifact) => {
                artifacts.desktop.insert(target.triple.to_owned(), artifact);
            }
            None if allow_partial_desktop => missing_desktop.push(target.triple),
            None => missing.push(desktop),
        }
    }
    if !missing.is_empty() {
        bail!(
            "{} lacks {}{}",
            assets_dir.display(),
            missing.join(", "),
            if allow_partial_desktop {
                ""
            } else {
                " (--allow-partial-desktop leaves out a missing desktop archive, never a bare one)"
            }
        );
    }

    let release_notes = to_document(notes);
    let manifest = Manifest {
        schema_version: SCHEMA_VERSION,
        product: PRODUCT.to_owned(),
        track: ReleaseTrack::Stable.as_str().to_owned(),
        version,
        tag: tag.to_owned(),
        published_at: latest.published_at.clone(),
        minimum_updater_version: None,
        release_url: release_url(tag),
        release_notes: FileRef {
            filename: RelativeFilename::new(crate::RELEASE_NOTES_FILE)?,
            sha256: Sha256::of(&release_notes),
            size: release_notes.len() as u64,
        },
        artifacts,
    };
    manifest.validate()?;
    Ok(Assembled {
        manifest: to_document(&manifest),
        release_notes,
        missing_desktop,
    })
}

/// The archive `filename` in `dir`, digested, or `None` where there is none. Where a `.sha256` stands beside it, as
/// every attached archive has, the archive must be what it names.
fn artifact(dir: &Path, filename: &str, archive: crate::ArchiveKind) -> Result<Option<Artifact>> {
    let path = dir.join(filename);
    if !path.is_file() {
        return Ok(None);
    }
    let (sha256, size) =
        Sha256::of_file(&path).with_context(|| format!("could not read {}", path.display()))?;
    let sidecar = dir.join(format!("{filename}.sha256"));
    if sidecar.is_file() {
        let text = fs::read_to_string(&sidecar)
            .with_context(|| format!("could not read {}", sidecar.display()))?;
        let named = text.split_whitespace().next().unwrap_or_default();
        if Sha256::parse(&named.to_ascii_lowercase()) != Some(sha256) {
            bail!("{filename} has SHA-256 {sha256}, but {filename}.sha256 names {named:?}");
        }
    }
    Ok(Some(Artifact {
        filename: RelativeFilename::new(filename)?,
        sha256,
        size,
        archive,
    }))
}

/// Holds every file `manifest` pins, its release notes and each archive, to the copy in `dir`, and reads the
/// release notes as well: reporting every file missing or different at once.
pub fn check_release_files(manifest: &Manifest, dir: &Path) -> Result<()> {
    let mut problems = Vec::new();
    let files = std::iter::once(manifest.release_notes.clone()).chain(
        manifest
            .artifacts
            .bare
            .values()
            .chain(manifest.artifacts.desktop.values())
            .map(Artifact::file),
    );
    for file in files {
        let path: PathBuf = dir.join(file.filename.as_str());
        match Sha256::of_file(&path) {
            Ok((sha256, size)) => {
                if let Err(mismatch) = file.check(sha256, size) {
                    problems.push(format!("{} {mismatch}", file.filename));
                }
            }
            Err(error) => problems.push(format!("{}: {error}", file.filename)),
        }
    }
    if problems.is_empty() {
        let path = dir.join(manifest.release_notes.filename.as_str());
        let notes: ReleaseNotes = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("{} is not release notes", path.display()))?;
        notes.validate().context("release-notes.json")?;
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
    wanted.extend(
        [
            crate::MANIFEST_FILE,
            crate::SIGNATURES_FILE,
            crate::RELEASE_NOTES_FILE,
        ]
        .map(str::to_owned),
    );
    wanted.retain(|name| !names.contains(&name.as_str()));
    wanted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReleaseNoteEntry;

    const TAG: &str = "v0.5.3";

    fn notes() -> ReleaseNotes {
        ReleaseNotes {
            schema_version: 1,
            product: "shaman".to_owned(),
            track: "stable".to_owned(),
            releases: vec![ReleaseNoteEntry {
                version: Version::new(0, 5, 3),
                tag: TAG.to_owned(),
                published_at: "2026-12-04T15:00:00Z".to_owned(),
                markdown: "### Features\n- updates".to_owned(),
            }],
        }
    }

    fn write_assets(dir: &Path, desktop: bool) {
        for target in TARGETS {
            fs::write(dir.join(target.bare_filename(TAG)), target.triple).unwrap();
            if desktop {
                fs::write(
                    dir.join(target.desktop_filename(TAG)),
                    format!("desktop {}", target.triple),
                )
                .unwrap();
            }
        }
        // The human-facing disk image, which a manifest never names.
        fs::write(
            dir.join("shaman-desktop-v0.5.3-aarch64-apple-darwin.dmg"),
            "dmg",
        )
        .unwrap();
    }

    #[test]
    fn assembles_all_ten_archives_and_pins_the_notes() {
        let dir = tempfile::tempdir().unwrap();
        write_assets(dir.path(), true);
        let assembled = assemble(TAG, dir.path(), &notes(), false).unwrap();
        let manifest: Manifest = serde_json::from_slice(&assembled.manifest).unwrap();
        assert_eq!(manifest.version, Version::new(0, 5, 3));
        assert_eq!(manifest.published_at, "2026-12-04T15:00:00Z");
        assert_eq!(
            manifest.release_url,
            "https://github.com/jake-tucker/shaman/releases/tag/v0.5.3"
        );
        assert_eq!(manifest.artifacts.bare.len(), 5);
        assert_eq!(manifest.artifacts.desktop.len(), 5);
        let mac = &manifest.artifacts.desktop["aarch64-apple-darwin"];
        assert_eq!(
            mac.filename.as_str(),
            "shaman-desktop-v0.5.3-aarch64-apple-darwin.zip"
        );
        assert_eq!(mac.sha256, Sha256::of(b"desktop aarch64-apple-darwin"));
        assert!(
            !String::from_utf8_lossy(&assembled.manifest).contains(".dmg"),
            "the manifest names the .dmg"
        );
        manifest
            .release_notes
            .check_bytes(&assembled.release_notes)
            .unwrap();
        assert!(assembled.missing_desktop.is_empty());

        fs::write(
            dir.path().join("release-notes.json"),
            &assembled.release_notes,
        )
        .unwrap();
        check_release_files(&manifest, dir.path()).unwrap();
    }

    #[test]
    fn refuses_a_missing_desktop_archive_unless_partial() {
        let dir = tempfile::tempdir().unwrap();
        write_assets(dir.path(), true);
        fs::remove_file(dir.path().join(TARGETS[3].desktop_filename(TAG))).unwrap();
        let error = assemble(TAG, dir.path(), &notes(), false).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&TARGETS[3].desktop_filename(TAG)),
            "{error}"
        );

        let assembled = assemble(TAG, dir.path(), &notes(), true).unwrap();
        assert_eq!(assembled.missing_desktop, [TARGETS[3].triple]);
        let manifest: Manifest = serde_json::from_slice(&assembled.manifest).unwrap();
        assert_eq!(manifest.artifacts.desktop.len(), 4);
        assert!(!manifest.artifacts.desktop.contains_key(TARGETS[3].triple));
    }

    #[test]
    fn requires_every_bare_archive_even_when_partial() {
        let dir = tempfile::tempdir().unwrap();
        write_assets(dir.path(), false);
        fs::remove_file(dir.path().join(TARGETS[0].bare_filename(TAG))).unwrap();
        let error = assemble(TAG, dir.path(), &notes(), true).unwrap_err();
        assert!(
            error.to_string().contains(&TARGETS[0].bare_filename(TAG)),
            "{error}"
        );
    }

    #[test]
    fn refuses_an_archive_its_sha256_file_disagrees_with() {
        let dir = tempfile::tempdir().unwrap();
        write_assets(dir.path(), true);
        let bare = TARGETS[0].bare_filename(TAG);
        fs::write(
            dir.path().join(format!("{bare}.sha256")),
            format!("{}  {bare}\n", Sha256::of(b"something else")),
        )
        .unwrap();
        let error = assemble(TAG, dir.path(), &notes(), false).unwrap_err();
        assert!(error.to_string().contains(".sha256"), "{error}");

        fs::write(
            dir.path().join(format!("{bare}.sha256")),
            format!("{}  {bare}\n", Sha256::of(TARGETS[0].triple.as_bytes())),
        )
        .unwrap();
        assemble(TAG, dir.path(), &notes(), false).unwrap();
    }

    #[test]
    fn refuses_notes_that_do_not_lead_with_the_tag() {
        let dir = tempfile::tempdir().unwrap();
        write_assets(dir.path(), true);
        let error = assemble("v0.5.4", dir.path(), &notes(), true).unwrap_err();
        assert!(error.to_string().contains("v0.5.4"), "{error}");
    }

    #[test]
    fn reports_every_file_that_differs_from_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        write_assets(dir.path(), true);
        let assembled = assemble(TAG, dir.path(), &notes(), false).unwrap();
        let manifest: Manifest = serde_json::from_slice(&assembled.manifest).unwrap();
        fs::write(
            dir.path().join("release-notes.json"),
            &assembled.release_notes,
        )
        .unwrap();
        fs::write(dir.path().join(TARGETS[1].bare_filename(TAG)), "tampered").unwrap();
        fs::remove_file(dir.path().join(TARGETS[2].desktop_filename(TAG))).unwrap();
        let error = check_release_files(&manifest, dir.path())
            .unwrap_err()
            .to_string();
        assert!(error.contains(&TARGETS[1].bare_filename(TAG)), "{error}");
        assert!(error.contains(&TARGETS[2].desktop_filename(TAG)), "{error}");
    }

    #[test]
    fn a_draft_must_carry_ten_archives_and_three_documents() {
        let mut names: Vec<String> = TARGETS
            .iter()
            .flat_map(|target| [target.bare_filename(TAG), target.desktop_filename(TAG)])
            .collect();
        names.extend(
            ["manifest.json", "manifest.json.sig", "release-notes.json"].map(str::to_owned),
        );
        names.push("shaman-desktop-v0.5.3-aarch64-apple-darwin.dmg".to_owned());
        assert!(missing_draft_assets(TAG, names.iter().map(String::as_str)).is_empty());
        names.retain(|name| {
            name != "manifest.json.sig" && !name.contains("aarch64-pc-windows-msvc")
        });
        assert_eq!(
            missing_draft_assets(TAG, names.iter().map(String::as_str)),
            [
                "shaman-v0.5.3-aarch64-pc-windows-msvc.zip",
                "shaman-desktop-v0.5.3-aarch64-pc-windows-msvc.zip",
                "manifest.json.sig",
            ]
        );
    }
}
