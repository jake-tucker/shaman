//! A release of Shaman's own, published on loopback as GitHub Releases publishes one and signed by a key made for it,
//! and what a test's Server's updater is handed to follow it: shared by the Server-backed tests (`tests/server.rs`)
//! and the window's (`src/served.rs`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shaman::protocol::update::{InstallKind, UpdateEligibility};
use shaman::updater::{
    ApplyLauncher, InstallTarget, PayloadChecks, ReleaseSource, SmokeCheck, TARGET_TRIPLE,
    UpdaterAccess, UpdaterTimings,
};
use shaman_release_manifest::{
    ArchiveKind, Artifact, Artifacts, FileRef, Manifest, RelativeFilename, ReleaseNoteEntry,
    ReleaseNotes, Sha256, SignatureEnvelope, SigningKey, Version, to_document,
};

/// The version a test's Server runs as.
pub(crate) const RUNNING: &str = "0.1.0";

/// The version a test's release moves to.
pub(crate) const TARGET: &str = "0.2.0";

/// A release published, signed by a key made for it: its tag, and every asset by filename.
pub(crate) struct Release {
    pub(crate) key: SigningKey,
    tag: String,
    files: HashMap<String, Vec<u8>>,
}

impl Release {
    /// [`TARGET`], a stand-in `shaman` in a `.tar.gz` for this target, signed.
    pub(crate) fn new() -> Release {
        let key = SigningKey::generate().expect("a signing key").0;
        let version: Version = TARGET.parse().unwrap();
        let tag = version.tag();
        let archive_name = format!("shaman-{tag}-{TARGET_TRIPLE}.tar.gz");
        let archive = bare_archive(b"a stand-in shaman");
        let notes = to_document(&ReleaseNotes {
            schema_version: 1,
            product: "shaman".to_owned(),
            track: "stable".to_owned(),
            releases: vec![ReleaseNoteEntry {
                version,
                tag: tag.clone(),
                published_at: "2026-12-04T15:00:00Z".to_owned(),
                markdown: "### Features\n- Automated updates".to_owned(),
            }],
        });
        let pin = |filename: &str, bytes: &[u8]| FileRef {
            filename: RelativeFilename::new(filename).unwrap(),
            sha256: Sha256::of(bytes),
            size: bytes.len() as u64,
        };
        let mut artifacts = Artifacts::default();
        artifacts.bare.insert(
            TARGET_TRIPLE.to_owned(),
            Artifact {
                file: pin(&archive_name, &archive),
                archive: ArchiveKind::TarGz,
            },
        );
        let manifest = to_document(&Manifest {
            schema_version: 1,
            product: "shaman".to_owned(),
            track: "stable".to_owned(),
            version,
            tag: tag.clone(),
            published_at: "2026-12-04T15:00:00Z".to_owned(),
            minimum_updater_version: None,
            release_url: shaman_release_manifest::release_url(&tag),
            release_notes: pin("release-notes.json", &notes),
            artifacts,
        });
        let signatures = to_document(&SignatureEnvelope {
            schema_version: 1,
            signatures: vec![key.sign(&manifest)],
        });
        let files = HashMap::from([
            ("manifest.json".to_owned(), manifest),
            ("manifest.json.sig".to_owned(), signatures),
            ("release-notes.json".to_owned(), notes),
            (archive_name, archive),
        ]);
        Release { key, tag, files }
    }

    /// Serves the release on loopback as GitHub Releases does, the latest: answers where it is served from.
    pub(crate) fn serve(&self) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind the release server");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tag, files, answered_base) = (self.tag.clone(), self.files.clone(), base.clone());
        // It serves for as long as the test executable runs, as only this test reaches it.
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                if reader.read_line(&mut request).is_err() {
                    continue;
                }
                loop {
                    let mut header = String::new();
                    match reader.read_line(&mut header) {
                        Ok(0) | Err(_) => break,
                        Ok(_) if header == "\r\n" => break,
                        Ok(_) => {}
                    }
                }
                let path = request.split_whitespace().nth(1).unwrap_or_default();
                let download = format!("/releases/download/{tag}/");
                let (head, body) = if path == "/releases/latest" {
                    (
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: {answered_base}/releases/tag/{tag}\r\n\
                             Content-Length: 0\r\n"
                        ),
                        Vec::new(),
                    )
                } else if let Some(bytes) = path
                    .strip_prefix(&download)
                    .and_then(|name| files.get(name))
                {
                    (
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n", bytes.len()),
                        bytes.clone(),
                    )
                } else {
                    (
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n".to_owned(),
                        Vec::new(),
                    )
                };
                let mut stream = reader.into_inner();
                let _ = stream.write_all(format!("{head}Connection: close\r\n\r\n").as_bytes());
                if !request.starts_with("HEAD ") {
                    let _ = stream.write_all(&body);
                }
            }
        });
        base
    }
}

/// A `.tar.gz` holding `shaman` in a folder named for a release, as `build.yml` packages one.
fn bare_archive(shaman: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let encoder = flate2::write::GzEncoder::new(&mut bytes, flate2::Compression::none());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(shaman.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        let name = format!("shaman-stem/shaman{}", std::env::consts::EXE_SUFFIX);
        builder.append_data(&mut header, name, shaman).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
    }
    bytes
}

/// What a test's Server's updater is handed: releases from `source`, an eligible bare install in `install`, a smoke
/// check that passes, no background check for an hour, and its helper's launch, where the Server launches it,
/// recorded in `launched` and never ending.
pub(crate) fn access(
    source: ReleaseSource,
    install: &Path,
    launched: Arc<Mutex<Vec<PathBuf>>>,
) -> UpdaterAccess {
    UpdaterAccess::following(source)
        .with_running_version(RUNNING.parse().unwrap())
        .with_install(InstallTarget {
            kind: InstallKind::Bare,
            path: install.join(format!("shaman{}", std::env::consts::EXE_SUFFIX)),
            eligibility: UpdateEligibility::Eligible,
        })
        .with_checks(PayloadChecks {
            code_signature: None,
            smoke: SmokeCheck::Posed(Ok(())),
        })
        .with_timings(UpdaterTimings {
            initial_check: Duration::from_secs(60 * 60),
            poll_interval: Duration::from_secs(60 * 60),
            backoff_initial: Duration::from_millis(100),
            backoff_max: Duration::from_millis(400),
            progress_interval: Duration::from_millis(5),
            apply_watchdog: Duration::from_secs(60 * 60),
            request_timeout: Duration::from_secs(10),
            download_idle_timeout: Duration::from_secs(60 * 60),
            ..UpdaterTimings::default()
        })
        .with_launcher(ApplyLauncher::Posed(Arc::new(move |_helper, handoff| {
            launched.lock().unwrap().push(handoff.to_owned());
            Ok(Box::pin(std::future::pending()))
        })))
}
