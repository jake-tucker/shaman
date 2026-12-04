//! Unpacking a verified archive and holding what it holds to being the release it says (ADR-0098): the app or
//! binary found where a release puts it, signed by the release's Team on macOS, and the `shaman` in it running and
//! naming the release's version before an update is called ready.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use shaman_release_manifest::{ArchiveKind, Version};

use super::install::Platform;
use crate::protocol::update::InstallKind;

/// How long the unpacked `shaman --version` may take.
const SMOKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Unpacks `archive`, of `kind`, into the directory `into`, which it makes. A `.zip` on macOS is unpacked by `ditto`,
/// as it was made, so an app bundle's signature, links and attributes come through whole and no quarantine is set on
/// it; anywhere else, and a `.tar.gz` everywhere, it is unpacked here, refusing any entry that would land outside
/// `into`.
pub(crate) fn extract(archive: &Path, kind: ArchiveKind, into: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(into)?;
    match kind {
        ArchiveKind::TarGz => {
            let file = std::fs::File::open(archive)?;
            let mut unpacking = tar::Archive::new(flate2::read::GzDecoder::new(file));
            unpacking.set_preserve_permissions(true);
            unpacking.set_overwrite(false);
            unpacking.unpack(into)
        }
        ArchiveKind::Zip if cfg!(target_os = "macos") => {
            let output = std::process::Command::new("/usr/bin/ditto")
                .args(["-x", "-k", "--noqtn"])
                .arg(archive)
                .arg(into)
                .stdin(std::process::Stdio::null())
                .output()?;
            if output.status.success() {
                Ok(())
            } else {
                Err(std::io::Error::other(format!(
                    "ditto could not unpack it: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )))
            }
        }
        ArchiveKind::Zip => {
            let file = std::fs::File::open(archive)?;
            let mut unpacking = zip::ZipArchive::new(file).map_err(std::io::Error::other)?;
            unpacking.extract(into).map_err(std::io::Error::other)
        }
    }
}

/// What an unpacked release holds: the directory or app bundle at its root, and the `shaman` in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Payload {
    pub(crate) root: PathBuf,
    pub(crate) shaman: PathBuf,
}

/// Finds what was unpacked into `unpacked` for an install of `kind` on `platform`: the one directory an archive holds
/// — a macOS desktop archive's `Shaman.app`, every other's folder named for its release — and the `shaman` in it,
/// beside the desktop app's executable where it is one.
pub(crate) fn locate(
    unpacked: &Path,
    kind: InstallKind,
    platform: Platform,
) -> Result<Payload, String> {
    let mut roots = std::fs::read_dir(unpacked)
        .map_err(|error| format!("could not read what was unpacked: {error}"))?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| path.file_name().is_none_or(|name| name != "__MACOSX"));
    let root = match (roots.next(), roots.next()) {
        (Some(root), None) => root,
        _ => return Err("the archive does not hold one folder".to_owned()),
    };
    let exe = |name: &str| match platform {
        Platform::Windows => format!("{name}.exe"),
        Platform::MacOs | Platform::Linux => name.to_owned(),
    };
    let (shaman, desktop) = match (kind, platform) {
        (InstallKind::Desktop, Platform::MacOs) => {
            if root.extension().is_none_or(|extension| extension != "app") {
                return Err("the archive holds no app bundle".to_owned());
            }
            (
                root.join("Contents").join("Helpers").join("shaman"),
                Some(root.join("Contents").join("MacOS").join("shaman-desktop")),
            )
        }
        (InstallKind::Desktop, _) => (
            root.join(exe("shaman")),
            Some(root.join(exe("shaman-desktop"))),
        ),
        (InstallKind::Bare, _) => (root.join(exe("shaman")), None),
    };
    if !shaman.is_file() {
        return Err("the archive holds no shaman".to_owned());
    }
    if let Some(desktop) = desktop
        && !desktop.is_file()
    {
        return Err("the archive holds no desktop app".to_owned());
    }
    Ok(Payload { root, shaman })
}

/// Runs the unpacked `shaman --version`, which must exit cleanly naming `expected`.
pub async fn smoke_check(shaman: &Path, expected: Version) -> Result<(), String> {
    let mut command = tokio::process::Command::new(shaman);
    command
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // No console flashes up for a Server running without one.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tokio::time::timeout(SMOKE_TIMEOUT, command.output())
        .await
        .map_err(|_| "the new shaman did not answer --version in time".to_owned())?
        .map_err(|error| format!("the new shaman could not be run: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "the new shaman --version failed: {}",
            output.status
        ));
    }
    let said = String::from_utf8_lossy(&output.stdout);
    let said = said.trim();
    if said != format!("shaman {expected}") {
        return Err(format!(
            "the new shaman names itself {said:?}, not shaman {expected}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn tar_gz(files: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
        let archive = tempfile::NamedTempFile::new().unwrap();
        let encoder =
            flate2::write::GzEncoder::new(archive.reopen().unwrap(), flate2::Compression::none());
        let mut builder = tar::Builder::new(encoder);
        for (name, contents) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, name, *contents).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
        archive
    }

    fn zip(files: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
        let archive = tempfile::NamedTempFile::new().unwrap();
        let mut writer = zip::ZipWriter::new(archive.reopen().unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .unix_permissions(0o755);
        for (name, contents) in files {
            writer.start_file(*name, options).unwrap();
            writer.write_all(contents).unwrap();
        }
        writer.finish().unwrap();
        archive
    }

    #[test]
    fn a_bare_archive_unpacks_to_the_shaman_in_its_folder() {
        for (archive, kind) in [
            (
                tar_gz(&[
                    ("shaman-v1.0.0-x/shaman", b"x"),
                    ("shaman-v1.0.0-x/README.md", b"r"),
                ]),
                ArchiveKind::TarGz,
            ),
            (
                zip(&[
                    ("shaman-v1.0.0-x/shaman", b"x"),
                    ("shaman-v1.0.0-x/README.md", b"r"),
                ]),
                ArchiveKind::Zip,
            ),
        ] {
            let into = tempfile::tempdir().unwrap();
            let unpacked = into.path().join("unpacked");
            extract(archive.path(), kind, &unpacked).unwrap();
            let payload = locate(&unpacked, InstallKind::Bare, Platform::Linux).unwrap();
            assert_eq!(payload.root, unpacked.join("shaman-v1.0.0-x"));
            assert_eq!(std::fs::read(&payload.shaman).unwrap(), b"x");
        }
    }

    #[test]
    fn a_desktop_archive_must_hold_the_desktop_app_beside_shaman() {
        let into = tempfile::tempdir().unwrap();
        let unpacked = into.path().join("unpacked");
        extract(
            tar_gz(&[("stem/shaman", b"x")]).path(),
            ArchiveKind::TarGz,
            &unpacked,
        )
        .unwrap();
        assert_eq!(
            locate(&unpacked, InstallKind::Desktop, Platform::Linux),
            Err("the archive holds no desktop app".to_owned())
        );
        let unpacked = into.path().join("whole");
        extract(
            tar_gz(&[("stem/shaman", b"x"), ("stem/shaman-desktop", b"d")]).path(),
            ArchiveKind::TarGz,
            &unpacked,
        )
        .unwrap();
        assert!(locate(&unpacked, InstallKind::Desktop, Platform::Linux).is_ok());
        let unpacked = into.path().join("mac");
        extract(
            tar_gz(&[
                ("Shaman.app/Contents/Helpers/shaman", b"x"),
                ("Shaman.app/Contents/MacOS/shaman-desktop", b"d"),
            ])
            .path(),
            ArchiveKind::TarGz,
            &unpacked,
        )
        .unwrap();
        let payload = locate(&unpacked, InstallKind::Desktop, Platform::MacOs).unwrap();
        assert_eq!(payload.root, unpacked.join("Shaman.app"));
        assert_eq!(
            payload.shaman,
            unpacked.join("Shaman.app/Contents/Helpers/shaman")
        );
    }

    #[test]
    fn an_archive_holding_anything_but_one_folder_is_refused() {
        let into = tempfile::tempdir().unwrap();
        let unpacked = into.path().join("unpacked");
        extract(
            tar_gz(&[("a/shaman", b"x"), ("b/shaman", b"x")]).path(),
            ArchiveKind::TarGz,
            &unpacked,
        )
        .unwrap();
        assert!(locate(&unpacked, InstallKind::Bare, Platform::Linux).is_err());
    }

    #[test]
    fn an_entry_reaching_outside_the_folder_unpacked_into_is_refused() {
        let into = tempfile::tempdir().unwrap();
        let unpacked = into.path().join("unpacked");
        let mut header = tar::Header::new_gnu();
        let archive = tempfile::NamedTempFile::new().unwrap();
        {
            let encoder = flate2::write::GzEncoder::new(
                archive.reopen().unwrap(),
                flate2::Compression::none(),
            );
            let mut builder = tar::Builder::new(encoder);
            header.set_size(1);
            header.set_mode(0o644);
            // Written past the builder's own check, as a hostile archive would be.
            let name = b"../escaped";
            header.as_old_mut().name[..name.len()].copy_from_slice(name);
            header.set_cksum();
            builder.append(&header, &b"x"[..]).unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        let _ = extract(archive.path(), ArchiveKind::TarGz, &unpacked);
        assert!(!into.path().join("escaped").exists());
    }
}
