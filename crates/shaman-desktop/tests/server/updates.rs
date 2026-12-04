//! The app following this machine's Server's updater (ADR-0099, ADR-0100): an apply it asks for, handed to the
//! helper as its platform spawns it — the app itself on macOS, the Server elsewhere; a rollback's Notice the Server
//! leaves, which one app claims and raises once; and the new build the Server answers as once an apply is through,
//! which the app hands over to.
//!
//! The release the Server finds is published by a release server of the test's own on loopback, signed by a key made
//! for it, so the Server checks, downloads, verifies and stages it as it would an official one.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shaman::managed_client::{ManagedClientConfig, ask_replacement_stop};
use shaman::protocol::update::{
    APPLY_JOURNAL_FILE, APPLY_LOCK_FILE, ApplyJournal, ApplyPhase, InstallKind, UpdateEligibility,
    UpdateState,
};
use shaman::server::{self, ServerTimings};
use shaman::updater::{
    ApplyLauncher, InstallTarget, PayloadChecks, ReleaseSource, SmokeCheck, TARGET_TRIPLE,
    UpdaterAccess, UpdaterTimings,
};
use shaman_desktop::start::StartConfig;
use shaman_release_manifest::{
    ArchiveKind, Artifact, Artifacts, FileRef, Manifest, RelativeFilename, ReleaseNoteEntry,
    ReleaseNotes, Sha256, SignatureEnvelope, SigningKey, Version, to_document,
};

use super::{Channel, DrivenModel, Inert, Launched, PROGRESS_DEADLINE, runtime};

/// The version the tests' Servers run as.
const RUNNING: &str = "0.1.0";

/// The version the tests' release moves to.
const TARGET: &str = "0.2.0";

/// What the stand-in apply helper writes beside the handoff it was handed: that the app spawned it.
const SPAWNED: &str = "spawned-by-the-app";

/// The apply helper as this executable stands in for it, given `--handoff <path>`: notes beside the handoff that it
/// was spawned, and with what, and leaves the apply to the test.
pub(super) fn stand_in_helper(arguments: &[String]) -> ExitCode {
    let [flag, handoff] = arguments else {
        eprintln!("the helper takes --handoff <path>, not {arguments:?}");
        return ExitCode::from(2);
    };
    assert_eq!(flag, "--handoff");
    std::fs::write(spawned_marker(Path::new(handoff)), handoff).expect("note the spawn");
    ExitCode::SUCCESS
}

/// Where the stand-in helper notes that it was spawned for `handoff`.
fn spawned_marker(handoff: &Path) -> PathBuf {
    handoff.with_extension(SPAWNED)
}

// ── The release ─────────────────────────────────────────────────────────────

/// A release published, signed by a key made for it: its tag, and every asset by filename.
struct Release {
    key: SigningKey,
    tag: String,
    files: HashMap<String, Vec<u8>>,
}

impl Release {
    /// [`TARGET`], a stand-in `shaman` in a `.tar.gz` for this target, signed.
    fn new() -> Release {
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
    fn serve(&self) -> String {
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
fn access(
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

/// The Server's timings, its updater handed `updates`.
fn timings(updates: UpdaterAccess) -> ServerTimings {
    let mut timings = ServerTimings::default().without_scheduled_worktree_reclaim();
    timings.updates = updates;
    timings
}

/// Waits for `holds`, failing as `what` past the deadline.
fn until(what: &str, holds: impl Fn() -> bool) {
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    while !holds() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ── The tests ───────────────────────────────────────────────────────────────

/// The app checks, the Server stages the release, and the app asks for it applied: on macOS it is handed the helper
/// and its handoff and spawns the helper itself, which so carries the app's signature for App Management; elsewhere
/// the Server spawns it. Either way the handoff says which, and the app watches the apply.
pub(super) fn an_apply_the_app_asks_for_is_handed_to_its_helper_as_the_platform_spawns_it() {
    let runtime = runtime();
    let channel = Channel::new("desktop-test-update-apply");
    let release = Release::new();
    let base = release.serve();
    let install = tempfile::tempdir().expect("an install directory");
    let launched = Arc::new(Mutex::new(Vec::new()));
    let source = ReleaseSource::served_at(&base, vec![release.key.trusted_key()]);
    let server = runtime
        .block_on(server::spawn_with_provider_and_timings(
            channel.server_config(),
            Arc::new(Inert),
            timings(access(source, install.path(), launched.clone())),
        ))
        .expect("a Server in this process");
    let home = tempfile::tempdir().expect("a home");
    let mut driven = DrivenModel::on(channel.client_config(), home.path().to_owned());
    driven.until("the Server answers with how its updater stands", |d| {
        d.model.settings_received() && d.model.update().snapshot().is_some()
    });

    assert!(
        driven.model.update_mut().ask_check(),
        "a check may be asked"
    );
    driven.reply(Vec::new());
    driven.until("the release is staged and ready", |d| {
        d.model.update().can_apply()
    });

    assert!(driven.model.update_mut().ask_apply());
    driven.reply(Vec::new());
    driven.until("the Server says the apply is under way", |d| {
        matches!(
            d.model.update().snapshot().map(|snapshot| &snapshot.state),
            Some(UpdateState::Applying { target_version }) if target_version == TARGET
        )
    });
    let apply = driven
        .model
        .update()
        .apply()
        .expect("the app watches the apply");
    assert!(apply.initiated());
    assert_eq!(apply.from_version, RUNNING);

    let handoff = if cfg!(target_os = "macos") {
        let handoff = channel
            .server_config()
            .data_dir()
            .join("updates")
            .join("handoff.json");
        let marker = spawned_marker(&handoff);
        until("the app spawns the helper", || marker.is_file());
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            handoff.display().to_string(),
            "the helper was handed the handoff the Server wrote"
        );
        assert!(
            launched.lock().unwrap().is_empty(),
            "the Server leaves the helper to the app"
        );
        handoff
    } else {
        until("the Server launches the helper", || {
            !launched.lock().unwrap().is_empty()
        });
        launched.lock().unwrap()[0].clone()
    };
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&handoff).expect("the handoff stands"))
            .expect("the handoff is JSON");
    assert_eq!(
        written["caller_spawn"],
        serde_json::Value::Bool(cfg!(target_os = "macos")),
        "the app asks to spawn the helper itself on macOS alone"
    );
    assert!(written["gui_env"].is_object());

    runtime
        .block_on(server.shutdown())
        .expect("the Server stops");
}

/// A rollback's Notice the Server left from an apply that failed is claimed by the first app to hear it, which raises
/// it once; a second app, attaching after, is told of nothing.
pub(super) fn a_rollback_left_for_the_app_is_claimed_once_and_raised_as_its_notice() {
    let runtime = runtime();
    let channel = Channel::new("desktop-test-update-rollback");
    let updates = channel.server_config().data_dir().join("updates");
    std::fs::create_dir_all(&updates).expect("the updates directory");
    let log = channel.state.path().join("update.log");
    std::fs::write(
        updates.join("state.json"),
        serde_json::to_vec(&serde_json::json!({
            "pending_rollback_notice": {
                "id": uuid::Uuid::new_v4(),
                "attempted_version": TARGET,
                "restored_version": RUNNING,
                "reason": "v0.2.0 did not answer /health in time",
                "log_path": log,
            }
        }))
        .unwrap(),
    )
    .expect("the updater's state");
    let install = tempfile::tempdir().expect("an install directory");
    // Nothing is published: the Server never checks within the test.
    let source = ReleaseSource::served_at("http://127.0.0.1:1", Vec::new());
    let server = runtime
        .block_on(server::spawn_with_provider_and_timings(
            channel.server_config(),
            Arc::new(Inert),
            timings(access(source, install.path(), Arc::default())),
        ))
        .expect("a Server in this process");
    let home = tempfile::tempdir().expect("a home");

    let mut first = DrivenModel::on(channel.client_config(), home.path().to_owned());
    first.until("the app claims and raises the rollback's Notice", |d| {
        d.model
            .notices()
            .showing()
            .map(|notice| notice.text.as_str())
            == Some("Update to v0.2.0 failed and was rolled back to v0.1.0.")
    });
    first.until("the Server says the Notice is claimed", |d| {
        d.model
            .update()
            .snapshot()
            .is_some_and(|snapshot| snapshot.rollback_notice.is_none())
    });

    let mut second = DrivenModel::on(channel.client_config(), home.path().to_owned());
    second.until("the second app reads how the updater stands", |d| {
        d.model.update().snapshot().is_some()
    });
    assert!(
        second
            .model
            .update()
            .snapshot()
            .is_some_and(|snapshot| snapshot.rollback_notice.is_none())
    );
    assert_eq!(second.model.notices().showing(), None, "claimed once");

    runtime
        .block_on(server.shutdown())
        .expect("the Server stops");
}

/// The test stands in for an apply's helper: with its journal written and its lock held, it swaps the `shaman` the
/// app carries for another build, stops the Server as a replacement and starts the new build's. The app watches the
/// apply from the journal as its Server goes, and once the Server answers as the new build it hands over to it — the
/// window quits there — never taking the new build for a Server to replace.
pub(super) fn the_app_hands_over_once_the_server_answers_as_the_build_an_apply_moved_to() {
    let channel = Channel::new("desktop-test-update-handover");
    let config = channel
        .client_config()
        .with_recovery_backoff(Duration::from_millis(5), Duration::from_millis(50));
    let carrying = tempfile::tempdir().expect("a directory the app's shaman stands in");
    let carried = carrying
        .path()
        .join(format!("shaman{}", std::env::consts::EXE_SUFFIX));
    let this = std::env::current_exe().expect("this executable");
    if std::fs::hard_link(&this, &carried).is_err() {
        std::fs::copy(&this, &carried).expect("carry this executable");
    }
    let mut driven = DrivenModel::with_start_config(
        StartConfig::new(config.clone(), &carried).with_journal_poll(Duration::from_millis(10)),
        carrying.path().to_owned(),
    );
    let _launched = Launched(config.clone());
    driven.until("the carried shaman is launched and answers", |d| {
        !d.connected_healths.is_empty() && d.model.settings_received()
    });
    let old = driven.connected_healths[0].identity.clone();

    // The helper's journal and its lock, held for as long as it runs.
    let updates = config.data_dir().join("updates");
    std::fs::create_dir_all(&updates).expect("the updates directory");
    let lock = std::fs::File::create(updates.join(APPLY_LOCK_FILE)).expect("the apply lock");
    lock.lock().expect("hold the apply lock");
    std::fs::write(
        updates.join(APPLY_JOURNAL_FILE),
        serde_json::to_vec(&ApplyJournal {
            from_version: RUNNING.to_owned(),
            target_version: TARGET.to_owned(),
            phase: ApplyPhase::Stopping,
            install_kind: InstallKind::Bare,
            started_at: shaman::protocol::SessionTimestamp(0),
            replacements: Vec::new(),
            db_backup_path: None,
            target_identity: None,
            new_server: Default::default(),
        })
        .unwrap(),
    )
    .expect("the journal");

    // The swap: the running executable set aside, another build put in its place.
    let new_build = another_build(&this, carrying.path());
    std::fs::rename(&carried, carrying.path().join("shaman.old")).expect("set the old build aside");
    std::fs::rename(&new_build, &carried).expect("put the new build in place");

    let stopped = runtime().block_on(ask_replacement_stop(&config, old.instance_id));
    assert!(stopped.is_ok(), "the old Server stops: {stopped:?}");
    driven.until("the app watches the apply its journal tells of", |d| {
        d.model.update().apply().is_some()
    });
    launch(&carried, &channel, &config);

    driven.until("the Server answers as the new build", |d| {
        !d.update_handoffs.is_empty()
    });
    let new = driven
        .connected_healths
        .last()
        .expect("the new build answered")
        .identity
        .clone();
    assert_ne!(new.build_identity, old.build_identity);
    assert_eq!(
        new.build_identity,
        shaman::build_identity::for_executable(&carried).unwrap(),
        "the app attached to the new build, and replaced it not"
    );
    assert!(
        !driven.update_handoffs[0].initiated(),
        "another apply heard of"
    );

    drop(lock);
    let _ = std::fs::remove_file(updates.join(APPLY_JOURNAL_FILE));
}

/// Launches `exe` as the Channel's Server, as an apply's helper starts the new build's, and waits for it to answer.
/// It is reaped on a thread of its own once the test's guard stops it.
fn launch(exe: &Path, channel: &Channel, config: &ManagedClientConfig) {
    let mut child = Command::new(exe)
        .arg("__server")
        .arg("--state-dir")
        .arg(channel.state.path())
        .arg("--data-dir")
        .arg(channel.state.path())
        .arg("--channel")
        .arg(channel.name)
        .arg("--config-dir")
        .arg(channel.config_root.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("launch the new build's Server");
    let runtime = runtime();
    until("the new build's Server is ready", || {
        matches!(
            runtime.block_on(shaman::managed_client::server_status(config)),
            Ok(shaman::managed_client::ServerStatus::Ready(_))
        )
    });
    std::thread::spawn(move || child.wait());
}

/// A copy of the executable at `original` in `directory` carrying another build marker: re-signed on macOS, where a
/// patched executable's signature no longer holds.
fn another_build(original: &Path, directory: &Path) -> PathBuf {
    let mut bytes = Vec::new();
    std::fs::File::open(original)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .expect("read this executable");
    let identity = shaman::build_identity::for_executable(original).expect("a build identity");
    let id = uuid::Uuid::parse_str(
        identity
            .strip_prefix("shaman-build-v1:")
            .expect("this executable carries a build marker"),
    )
    .unwrap();
    let mut needle = b"SHAMAN_BUILD_ID1".to_vec();
    needle.extend_from_slice(id.as_bytes());
    let at = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("the build marker is in the executable");
    for byte in &mut bytes[at + 16..at + 32] {
        *byte ^= 0x5a;
    }
    let path = directory.join(format!("new{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&path, bytes).expect("write the new build");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(target_os = "macos")]
    {
        let signed = Command::new("codesign")
            .args(["--force", "--sign", "-"])
            .arg(&path)
            .output()
            .expect("codesign");
        assert!(signed.status.success(), "{signed:?}");
    }
    path
}
