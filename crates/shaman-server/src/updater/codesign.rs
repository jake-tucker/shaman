//! Holding an unpacked macOS payload to the code-signing requirements of a release (ADR-0098), in-process through
//! Security's static code checks, strictly and through every nested piece of code: an app bundle to the desktop app's
//! requirement and the `shaman` it carries to the bare one's.

use std::path::Path;

use core_foundation::url::CFURL;
use security_framework::os::macos::code_signing::{Flags, SecRequirement, SecStaticCode};

use super::{access::CodeRequirements, unpack::Payload};
use crate::protocol::update::InstallKind;

/// Holds `payload`, of an install of `kind`, to `requirements`: the bare `shaman` to its own, or the app bundle and
/// the `shaman` nested in it each to theirs.
pub(crate) fn verify(
    payload: &Payload,
    kind: InstallKind,
    requirements: &CodeRequirements,
) -> Result<(), String> {
    match kind {
        InstallKind::Bare => satisfies(&payload.shaman, &requirements.bare),
        InstallKind::Desktop => {
            satisfies(&payload.root, &requirements.desktop)?;
            satisfies(&payload.shaman, &requirements.nested)
        }
    }
}

/// Whether the code at `path` is validly signed, strictly and with all it nests, and satisfies `requirement`.
pub(crate) fn satisfies(path: &Path, requirement: &str) -> Result<(), String> {
    let requirement: SecRequirement = requirement
        .parse()
        .map_err(|error| format!("the code requirement could not be read: {error}"))?;
    let url = CFURL::from_path(path, path.is_dir())
        .ok_or_else(|| format!("{} cannot be named to Security", path.display()))?;
    let code = SecStaticCode::from_path(&url, Flags::NONE)
        .map_err(|error| format!("{} is not signed code: {error}", path.display()))?;
    code.check_validity(
        Flags::STRICT_VALIDATE | Flags::CHECK_NESTED_CODE,
        &requirement,
    )
    .map_err(|error| {
        format!(
            "{} is not signed as a Shaman release is: {error}",
            path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, process::Command};

    use super::*;

    /// Signs `path` ad hoc under `identifier`, as `codesign` does with no identity.
    fn sign(path: &Path, identifier: &str) {
        let status = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--identifier", identifier])
            .arg(path)
            .status()
            .expect("run codesign");
        assert!(status.success(), "codesign {}", path.display());
    }

    /// A `Shaman.app` of its own, signed ad hoc as a release is by its Team: the carried `shaman` under
    /// `ai.shaman.cli`, then the bundle under `ai.shaman.desktop`, never deeply.
    fn fake_app(directory: &Path) -> Payload {
        let root = directory.join("Shaman.app");
        let contents = root.join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::create_dir_all(contents.join("Helpers")).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>shaman-desktop</string>
<key>CFBundleIdentifier</key><string>ai.shaman.desktop</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
"#,
        )
        .unwrap();
        let shaman = contents.join("Helpers/shaman");
        std::fs::copy("/usr/bin/true", &shaman).unwrap();
        std::fs::copy("/usr/bin/true", contents.join("MacOS/shaman-desktop")).unwrap();
        sign(&shaman, "ai.shaman.cli");
        sign(&root, "ai.shaman.desktop");
        Payload { root, shaman }
    }

    fn ad_hoc() -> CodeRequirements {
        CodeRequirements {
            bare: "identifier \"ai.shaman.cli\"".to_owned(),
            desktop: "identifier \"ai.shaman.desktop\"".to_owned(),
            nested: "identifier \"ai.shaman.cli\"".to_owned(),
        }
    }

    #[test]
    fn an_app_signed_as_a_release_is_satisfies_its_requirements() {
        let directory = tempfile::tempdir().unwrap();
        let payload = fake_app(directory.path());
        verify(&payload, InstallKind::Desktop, &ad_hoc()).unwrap();
        verify(
            &Payload {
                root: payload.shaman.parent().unwrap().to_path_buf(),
                shaman: payload.shaman.clone(),
            },
            InstallKind::Bare,
            &ad_hoc(),
        )
        .unwrap();
    }

    #[test]
    fn an_app_whose_carried_shaman_was_changed_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let payload = fake_app(directory.path());
        let mut bytes = std::fs::read(&payload.shaman).unwrap();
        // A byte of its code, which the signature's hashes cover, rather than of the signature appended after it.
        let inside = bytes.len() / 3;
        bytes[inside] ^= 0xff;
        std::fs::write(&payload.shaman, bytes).unwrap();
        assert!(verify(&payload, InstallKind::Desktop, &ad_hoc()).is_err());
    }

    #[test]
    fn an_app_signed_under_another_identifier_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let payload = fake_app(directory.path());
        let mut wrong = ad_hoc();
        wrong.desktop = "identifier \"ai.shaman.other\"".to_owned();
        assert!(verify(&payload, InstallKind::Desktop, &wrong).is_err());
        let mut wrong = ad_hoc();
        wrong.nested = "identifier \"ai.shaman.desktop\"".to_owned();
        assert!(verify(&payload, InstallKind::Desktop, &wrong).is_err());
    }

    #[test]
    fn the_release_requirement_reads_and_refuses_what_its_team_did_not_sign() {
        let requirements = CodeRequirements::developer_id("ABCDE12345");
        for requirement in [
            &requirements.bare,
            &requirements.desktop,
            &requirements.nested,
        ] {
            requirement
                .parse::<SecRequirement>()
                .unwrap_or_else(|error| panic!("{requirement} does not read: {error}"));
        }
        let directory = tempfile::tempdir().unwrap();
        let payload = fake_app(directory.path());
        assert!(verify(&payload, InstallKind::Desktop, &requirements).is_err());
        let unsigned = directory.path().join("unsigned");
        std::fs::copy("/usr/bin/true", &unsigned).unwrap();
        // `/usr/bin/true` as copied keeps Apple's own signature, which no Developer ID Team made.
        assert!(satisfies(&unsigned, &requirements.bare).is_err());
        assert!(satisfies(&PathBuf::from("/nonexistent/shaman"), &requirements.bare).is_err());
    }
}
