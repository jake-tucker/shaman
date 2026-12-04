//! Fixtures the crate's tests share, both the binary's unit tests and its integration tests: a git checkout run
//! apart from the host's git configuration, and a draft release's downloaded assets.
#![allow(dead_code)]

use std::{fs, path::Path, process::Command};

use shaman_release_manifest::{
    ReleaseNoteEntry, ReleaseNotes, Sha256, TARGETS, Version, to_document,
};

/// The tag every fixture release is.
pub const TAG: &str = "v0.5.3";

/// Runs git in `repo` as a test user, reading neither the system's nor the host user's configuration, with every
/// commit and tag dated `date` (git's `@<seconds> <offset>`) where one is given.
pub fn git(repo: &Path, args: &[&str], date: Option<&str>) {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // A file that is never written, so git reads no global configuration.
        .env(
            "GIT_CONFIG_GLOBAL",
            repo.with_extension("no-global-gitconfig"),
        )
        .env("GIT_AUTHOR_NAME", "Shaman Test")
        .env("GIT_AUTHOR_EMAIL", "shaman@example.invalid")
        .env("GIT_COMMITTER_NAME", "Shaman Test")
        .env("GIT_COMMITTER_EMAIL", "shaman@example.invalid");
    if let Some(date) = date {
        command
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date);
    }
    let output = command.output().expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The notes of [`TAG`] alone.
pub fn release_notes() -> ReleaseNotes {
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

/// The body of a fixture archive.
pub fn archive_body(filename: &str) -> String {
    format!("archive {filename}")
}

/// Writes [`TAG`]'s archives into `dir` as a draft release carries them, each beside its `.sha256`, with the
/// human-facing `.dmg` a manifest never names; and every target's desktop archive only where `desktop`.
pub fn write_release_assets(dir: &Path, desktop: bool) {
    for target in TARGETS {
        let mut names = vec![target.bare_filename(TAG)];
        if desktop {
            names.push(target.desktop_filename(TAG));
        }
        for name in names {
            let body = archive_body(&name);
            fs::write(dir.join(&name), &body).unwrap();
            fs::write(
                dir.join(format!("{name}.sha256")),
                format!("{}  {name}\n", Sha256::of(body.as_bytes())),
            )
            .unwrap();
        }
    }
    fs::write(
        dir.join("shaman-desktop-v0.5.3-aarch64-apple-darwin.dmg"),
        "dmg",
    )
    .unwrap();
}

/// Writes [`release_notes`] into `path`.
pub fn write_release_notes(path: &Path) {
    fs::write(path, to_document(&release_notes())).unwrap();
}
