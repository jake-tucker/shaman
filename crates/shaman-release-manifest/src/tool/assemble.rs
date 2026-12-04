//! Assembling a release's `manifest.json` from the archives attached to its draft.

use std::{fmt, fs, path::Path};

use anyhow::{Context, Result, bail};
use shaman_release_manifest::{
    ArchiveKind, Artifact, Artifacts, FileRef, Manifest, PRODUCT, RELEASE_NOTES_FILE,
    RelativeFilename, ReleaseNotes, ReleaseTrack, SCHEMA_VERSION, Sha256, TARGETS, Version,
    release_url, to_document,
};

/// A release's assembled documents, as the bytes to write and sign.
#[derive(Debug)]
pub struct Assembled {
    pub manifest: Vec<u8>,
    pub release_notes: Vec<u8>,
    /// The targets whose desktop archive was missing and left out, which only a partial assembly allows.
    pub missing_desktop: Vec<&'static str>,
}

/// The archives a release's assets lack, which assembling it requires.
#[derive(Debug)]
pub struct MissingArchives {
    pub filenames: Vec<String>,
    /// Whether any of them is a desktop archive, which a partial assembly would have left out.
    pub any_desktop: bool,
}

impl fmt::Display for MissingArchives {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the release's assets lack {}", self.filenames.join(", "))
    }
}

impl std::error::Error for MissingArchives {}

/// Assembles the manifest of the release `tag` from the archives in `assets_dir` and its `notes`.
///
/// Every target's bare `shaman` archive and desktop updater archive must be there, ten in all, or the error is
/// [`MissingArchives`]; with `allow_partial_desktop`, a missing desktop archive is left out instead, while every bare
/// archive is still required. An archive's `.sha256` beside it, where there is one, must agree with the archive. The
/// notes must lead with `tag`'s own, whose date the manifest takes as its `published_at`.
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

    let mut missing = MissingArchives {
        filenames: Vec::new(),
        any_desktop: false,
    };
    let mut missing_desktop = Vec::new();
    let mut artifacts = Artifacts::default();
    for target in TARGETS {
        let bare = target.bare_filename(tag);
        match digest_archive(assets_dir, &bare, target.bare)? {
            Some(artifact) => {
                artifacts.bare.insert(target.triple.to_owned(), artifact);
            }
            None => missing.filenames.push(bare),
        }
        let desktop = target.desktop_filename(tag);
        match digest_archive(assets_dir, &desktop, target.desktop)? {
            Some(artifact) => {
                artifacts.desktop.insert(target.triple.to_owned(), artifact);
            }
            None if allow_partial_desktop => missing_desktop.push(target.triple),
            None => {
                missing.filenames.push(desktop);
                missing.any_desktop = true;
            }
        }
    }
    if !missing.filenames.is_empty() {
        return Err(missing.into());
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
            filename: RelativeFilename::new(RELEASE_NOTES_FILE)?,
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

/// Digests the archive `filename` in `dir`, or `None` where there is none. Where a `.sha256` stands beside it, as
/// every attached archive has, the archive must be what it names.
fn digest_archive(dir: &Path, filename: &str, archive: ArchiveKind) -> Result<Option<Artifact>> {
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
        file: FileRef {
            filename: RelativeFilename::new(filename)?,
            sha256,
            size,
        },
        archive,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::{TAG, archive_body, release_notes, write_release_assets};

    #[test]
    fn assembles_all_ten_archives_and_pins_the_notes() {
        let dir = tempfile::tempdir().unwrap();
        write_release_assets(dir.path(), true);
        let assembled = assemble(TAG, dir.path(), &release_notes(), false).unwrap();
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
        let filename = "shaman-desktop-v0.5.3-aarch64-apple-darwin.zip";
        assert_eq!(mac.file.filename.as_str(), filename);
        assert_eq!(
            mac.file.sha256,
            Sha256::of(archive_body(filename).as_bytes())
        );
        assert!(
            !String::from_utf8_lossy(&assembled.manifest).contains(".dmg"),
            "the manifest names the .dmg"
        );
        manifest
            .release_notes
            .check_bytes(&assembled.release_notes)
            .unwrap();
        assert!(assembled.missing_desktop.is_empty());
    }

    #[test]
    fn refuses_a_missing_desktop_archive_unless_partial() {
        let dir = tempfile::tempdir().unwrap();
        write_release_assets(dir.path(), true);
        let missing = TARGETS[3].desktop_filename(TAG);
        fs::remove_file(dir.path().join(&missing)).unwrap();
        let error = assemble(TAG, dir.path(), &release_notes(), false).unwrap_err();
        let error = error.downcast_ref::<MissingArchives>().unwrap();
        assert_eq!(error.filenames, [missing]);
        assert!(error.any_desktop);

        let assembled = assemble(TAG, dir.path(), &release_notes(), true).unwrap();
        assert_eq!(assembled.missing_desktop, [TARGETS[3].triple]);
        let manifest: Manifest = serde_json::from_slice(&assembled.manifest).unwrap();
        assert_eq!(manifest.artifacts.desktop.len(), 4);
        assert!(!manifest.artifacts.desktop.contains_key(TARGETS[3].triple));
    }

    #[test]
    fn requires_every_bare_archive_even_when_partial() {
        let dir = tempfile::tempdir().unwrap();
        write_release_assets(dir.path(), false);
        let missing = TARGETS[0].bare_filename(TAG);
        fs::remove_file(dir.path().join(&missing)).unwrap();
        let error = assemble(TAG, dir.path(), &release_notes(), true).unwrap_err();
        let error = error.downcast_ref::<MissingArchives>().unwrap();
        assert_eq!(error.filenames, [missing]);
        assert!(!error.any_desktop);
    }

    #[test]
    fn refuses_an_archive_its_sha256_file_disagrees_with() {
        let dir = tempfile::tempdir().unwrap();
        write_release_assets(dir.path(), true);
        let bare = TARGETS[0].bare_filename(TAG);
        let sidecar = dir.path().join(format!("{bare}.sha256"));
        fs::write(
            &sidecar,
            format!("{}  {bare}\n", Sha256::of(b"something else")),
        )
        .unwrap();
        let error = assemble(TAG, dir.path(), &release_notes(), false).unwrap_err();
        assert!(error.to_string().contains(".sha256"), "{error}");

        // As Windows' certutil may spell it.
        let digest = Sha256::of(archive_body(&bare).as_bytes())
            .to_string()
            .to_uppercase();
        fs::write(&sidecar, format!("{digest}  {bare}\n")).unwrap();
        assemble(TAG, dir.path(), &release_notes(), false).unwrap();
    }

    #[test]
    fn refuses_notes_that_do_not_lead_with_the_tag() {
        let dir = tempfile::tempdir().unwrap();
        write_release_assets(dir.path(), true);
        let error = assemble("v0.5.4", dir.path(), &release_notes(), true).unwrap_err();
        assert!(error.to_string().contains("v0.5.4"), "{error}");
    }
}
