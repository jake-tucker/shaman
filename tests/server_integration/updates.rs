//! A Server's updater against a release server of the tests' own on loopback (ADR-0098, ADR-0099): what it asks of
//! where releases are published, what it verifies before it reads or stages anything, what it keeps, how it follows
//! `updates.mode`, and every route its Clients ask it through.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::{Path as AxumPath, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use futures_util::StreamExt;
use serde_json::json;
use shaman::{
    protocol::{
        RuntimeDescriptor, SettingMutation, UpdateMode,
        update::{
            ApplyUpdateResponse, ExternalManager, InstallKind, ManualReason, ReleaseNotesResponse,
            UPDATE_STATUS_EVENT, UpdateEligibility, UpdateFailurePhase, UpdateRefusal,
            UpdateRefusalCode, UpdateSnapshot, UpdateState,
        },
    },
    updater::{
        ApplyLauncher, InstallTarget, PayloadChecks, ReleaseSource, SmokeCheck, TARGET_TRIPLE,
        UpdaterAccess, UpdaterTimings,
    },
};
use shaman_client::sse::Eventsource;
use shaman_release_manifest::{
    ArchiveKind, Artifact, Artifacts, FileRef, Manifest, RelativeFilename, ReleaseNoteEntry,
    ReleaseNotes, Sha256, SignatureEnvelope, SigningKey, Version, to_document,
};
use tokio::time::{Instant, sleep, timeout};

use super::{ServerConfig, ServerTimings, server};
use crate::support::{PROGRESS_DEADLINE, loopback_client};

/// The version every test's Server runs as.
const RUNNING: &str = "0.1.0";

// ── The release server ──────────────────────────────────────────────────────

#[derive(Default)]
struct Served {
    /// The tag `HEAD /releases/latest` redirects to, if any.
    latest: Option<String>,
    /// What `HEAD /releases/latest` answers with instead of a redirect, where set.
    latest_status: Option<StatusCode>,
    /// Each asset, by `<tag>/<filename>`.
    assets: HashMap<String, Vec<u8>>,
    /// An asset sent half and then never finished, by `<tag>/<filename>`.
    stalled: Option<String>,
    /// What an asset is answered with instead, by `<tag>/<filename>`.
    asset_status: HashMap<String, StatusCode>,
    /// Where set, `HEAD /releases/latest` waits for a permit before it answers.
    hold_latest: Option<Arc<tokio::sync::Semaphore>>,
    /// Every request, as `METHOD /path`.
    asked: Vec<String>,
}

struct ReleaseServer {
    base_url: String,
    served: Arc<Mutex<Served>>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

impl ReleaseServer {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the release server");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::new(Mutex::new(Served::default()));
        let router = Router::new()
            .route("/releases/latest", any(latest))
            .route("/releases/download/{tag}/{file}", get(asset))
            .with_state((served.clone(), base_url.clone()));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .ok();
        });
        Self {
            base_url,
            served,
            _stop: stop,
        }
    }

    fn source(&self, trusted: &[&SigningKey]) -> ReleaseSource {
        ReleaseSource::served_at(
            &self.base_url,
            trusted.iter().map(|key| key.trusted_key()).collect(),
        )
    }

    fn asked(&self) -> Vec<String> {
        self.served.lock().unwrap().asked.clone()
    }

    fn downloads_of(&self, filename: &str) -> usize {
        self.asked()
            .iter()
            .filter(|asked| asked.starts_with("GET ") && asked.ends_with(&format!("/{filename}")))
            .count()
    }

    /// Holds every `HEAD /releases/latest` until [`Self::release_latest`].
    fn hold_latest(&self) -> Arc<tokio::sync::Semaphore> {
        let hold = Arc::new(tokio::sync::Semaphore::new(0));
        self.set(|served| served.hold_latest = Some(hold.clone()));
        hold
    }

    fn heads(&self) -> usize {
        self.asked()
            .iter()
            .filter(|asked| asked.starts_with("HEAD "))
            .count()
    }

    /// What was asked, without the release server's notes of what it answered.
    fn requests(&self) -> Vec<String> {
        self.asked()
            .into_iter()
            .filter(|asked| !asked.starts_with("answered ") && !asked.starts_with("abandoned "))
            .collect()
    }

    /// Waits for the release server to have been asked `holds`.
    async fn until_asked(&self, what: &str, holds: impl Fn(&ReleaseServer) -> bool) {
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        while !holds(self) {
            assert!(
                Instant::now() < deadline,
                "never asked {what}: {:?}",
                self.asked()
            );
            sleep(Duration::from_millis(5)).await;
        }
    }

    fn set(&self, change: impl FnOnce(&mut Served)) {
        change(&mut self.served.lock().unwrap());
    }

    /// Publishes `release` and makes it the latest.
    fn publish(&self, release: &Release) {
        self.set(|served| {
            served.latest = Some(release.tag.clone());
            for (name, bytes) in &release.files {
                served
                    .assets
                    .insert(format!("{}/{name}", release.tag), bytes.clone());
            }
        });
    }
}

type ServedState = (Arc<Mutex<Served>>, String);

async fn latest(State((served, base)): State<ServedState>, method: Method) -> Response {
    let hold = {
        let mut served = served.lock().unwrap();
        served.asked.push(format!("{method} /releases/latest"));
        served.hold_latest.clone()
    };
    // Notes whether the request was abandoned, its handler dropped as its client went, before it was answered.
    struct Abandoned(Option<Arc<Mutex<Served>>>);
    impl Drop for Abandoned {
        fn drop(&mut self) {
            if let Some(served) = self.0.take() {
                served
                    .lock()
                    .unwrap()
                    .asked
                    .push("abandoned /releases/latest".to_owned());
            }
        }
    }
    let mut abandoned = Abandoned(Some(served.clone()));
    if let Some(hold) = hold {
        hold.acquire().await.expect("the hold stays open").forget();
    }
    abandoned.0 = None;
    let mut served = served.lock().unwrap();
    served.asked.push("answered /releases/latest".to_owned());
    if let Some(status) = served.latest_status {
        return status.into_response();
    }
    match &served.latest {
        Some(tag) => (
            StatusCode::FOUND,
            [(header::LOCATION, format!("{base}/releases/tag/{tag}"))],
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn asset(
    State((served, _)): State<ServedState>,
    AxumPath((tag, file)): AxumPath<(String, String)>,
) -> Response {
    let mut served = served.lock().unwrap();
    let key = format!("{tag}/{file}");
    served
        .asked
        .push(format!("GET /releases/download/{tag}/{file}"));
    if let Some(status) = served.asset_status.get(&key) {
        return status.into_response();
    }
    let Some(bytes) = served.assets.get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if served.stalled.as_deref() == Some(key.as_str()) {
        let half = bytes[..bytes.len() / 2].to_vec();
        let body =
            futures_util::stream::once(
                async move { Ok::<_, std::io::Error>(bytes::Bytes::from(half)) },
            )
            .chain(futures_util::stream::pending());
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_LENGTH, bytes.len().into());
        return (headers, Body::from_stream(body)).into_response();
    }
    bytes.into_response()
}

// ── Releases ────────────────────────────────────────────────────────────────

/// A release as published: its tag, and every asset by filename.
struct Release {
    tag: String,
    archive: String,
    files: HashMap<String, Vec<u8>>,
}

/// What a release is made of, before it is signed.
struct ReleaseShape {
    version: Version,
    archive_bytes: Vec<u8>,
    notes: Vec<Version>,
    minimum_updater_version: Option<Version>,
    /// Whether the manifest names an archive for this target.
    for_this_target: bool,
    /// How many bytes more or fewer than the archive holds its manifest pins, its digest pinned true.
    misstated_size: i64,
}

impl ReleaseShape {
    fn new(version: &str) -> Self {
        Self {
            version: version.parse().unwrap(),
            archive_bytes: bare_archive(b"a stand-in shaman"),
            notes: vec![version.parse().unwrap()],
            minimum_updater_version: None,
            for_this_target: true,
            misstated_size: 0,
        }
    }

    /// Its manifest pinning the archive's true SHA-256 but a size `by` bytes off.
    fn misstating_size(mut self, by: i64) -> Self {
        self.misstated_size = by;
        self
    }

    fn with_notes(mut self, versions: &[&str]) -> Self {
        self.notes = versions.iter().map(|v| v.parse().unwrap()).collect();
        self
    }

    /// Signed by every key in `keys`.
    fn signed_by(self, keys: &[&SigningKey]) -> Release {
        let tag = self.version.tag();
        let archive = format!("shaman-{tag}-{TARGET_TRIPLE}.tar.gz");
        let notes = to_document(&ReleaseNotes {
            schema_version: 1,
            product: "shaman".to_owned(),
            track: "stable".to_owned(),
            releases: self
                .notes
                .iter()
                .map(|version| ReleaseNoteEntry {
                    version: *version,
                    tag: version.tag(),
                    published_at: "2026-12-04T15:00:00Z".to_owned(),
                    markdown: format!("### Features\n- what {version} brought"),
                })
                .collect(),
        });
        let pin = |filename: &str, bytes: &[u8]| FileRef {
            filename: RelativeFilename::new(filename).unwrap(),
            sha256: Sha256::of(bytes),
            size: bytes.len() as u64,
        };
        let mut artifacts = Artifacts::default();
        let triple = if self.for_this_target {
            TARGET_TRIPLE.to_owned()
        } else {
            "riscv64-unknown-none".to_owned()
        };
        artifacts.bare.insert(
            triple,
            Artifact {
                file: FileRef {
                    size: pin(&archive, &self.archive_bytes)
                        .size
                        .checked_add_signed(self.misstated_size)
                        .unwrap(),
                    ..pin(&archive, &self.archive_bytes)
                },
                archive: ArchiveKind::TarGz,
            },
        );
        let manifest = to_document(&Manifest {
            schema_version: 1,
            product: "shaman".to_owned(),
            track: "stable".to_owned(),
            version: self.version,
            tag: tag.clone(),
            published_at: "2026-12-04T15:00:00Z".to_owned(),
            minimum_updater_version: self.minimum_updater_version,
            release_url: shaman_release_manifest::release_url(&tag),
            release_notes: pin("release-notes.json", &notes),
            artifacts,
        });
        let signatures = to_document(&SignatureEnvelope {
            schema_version: 1,
            signatures: keys.iter().map(|key| key.sign(&manifest)).collect(),
        });
        let mut files = HashMap::new();
        files.insert("manifest.json".to_owned(), manifest);
        files.insert("manifest.json.sig".to_owned(), signatures);
        files.insert("release-notes.json".to_owned(), notes);
        files.insert(archive.clone(), self.archive_bytes);
        Release {
            tag,
            archive,
            files,
        }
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

/// A fresh signing key.
fn signing_key() -> SigningKey {
    SigningKey::generate().unwrap().0
}

// ── The Server ──────────────────────────────────────────────────────────────

/// Timings at a test's scale, checking first only after `initial`.
fn timings(initial: Duration) -> UpdaterTimings {
    UpdaterTimings {
        initial_check: initial,
        poll_interval: Duration::from_secs(60 * 60),
        network_recheck: Duration::from_millis(20),
        download_network_recheck: Duration::from_millis(20),
        backoff_initial: Duration::from_millis(100),
        backoff_max: Duration::from_millis(400),
        progress_interval: Duration::from_millis(5),
        apply_watchdog: Duration::from_secs(60 * 60),
        request_timeout: Duration::from_secs(10),
        download_idle_timeout: Duration::from_secs(60 * 60),
        ..UpdaterTimings::default()
    }
}

/// What a test's Server is handed: `releases`' source trusted by `trusted`, an eligible bare install in `install`,
/// and a smoke check that passes, checking first only after an hour unless the test says otherwise.
fn access(releases: &ReleaseServer, trusted: &[&SigningKey], install: &Path) -> UpdaterAccess {
    UpdaterAccess::following(releases.source(trusted))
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
        .with_timings(timings(Duration::from_secs(60 * 60)))
}

struct Running {
    server: shaman::server::RunningServer,
    descriptor: RuntimeDescriptor,
    /// The Server's own data directory, its Channel's beneath the tests'.
    data: PathBuf,
}

struct Dirs {
    state: tempfile::TempDir,
    data: tempfile::TempDir,
    config: tempfile::TempDir,
    install: tempfile::TempDir,
}

impl Dirs {
    fn new() -> Self {
        Self {
            state: tempfile::tempdir().unwrap(),
            data: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
            install: tempfile::tempdir().unwrap(),
        }
    }

    fn config(&self, channel: &str) -> ServerConfig {
        ServerConfig::new(self.state.path(), channel)
            .expect("configure server")
            .with_data_dir(self.data.path())
            .with_config_dir(self.config.path())
    }
}

async fn spawn_in(dirs: &Dirs, channel: &str, access: UpdaterAccess) -> Running {
    let config = dirs.config(channel);
    let data = config.data_dir().to_owned();
    let timings = ServerTimings {
        updates: access,
        ..ServerTimings::default()
    };
    let server = server::spawn_with_timings(config, timings)
        .await
        .expect("spawn server");
    let descriptor = server.descriptor().clone();
    Running {
        server,
        descriptor,
        data,
    }
}

impl Running {
    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        let response = self.request(Method::GET, path, None).await;
        assert!(
            response.status().is_success(),
            "GET {path}: {}",
            response.status()
        );
        response.json().await.expect("decode the answer")
    }

    async fn post<T: serde::de::DeserializeOwned>(&self, path: &str, body: serde_json::Value) -> T {
        let response = self.request(Method::POST, path, Some(body)).await;
        assert!(
            response.status().is_success(),
            "POST {path}: {}",
            response.status()
        );
        response.json().await.expect("decode the answer")
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> reqwest::Response {
        let request = loopback_client()
            .request(method, format!("{}{path}", self.descriptor.base_url))
            .bearer_auth(&self.descriptor.token);
        let request = match body {
            Some(body) => request.json(&body),
            None => request,
        };
        request.send().await.expect("send the request")
    }

    async fn update(&self) -> UpdateSnapshot {
        self.get("/v1/update").await
    }

    async fn check(&self) -> UpdateSnapshot {
        self.post("/v1/update/check", json!(null)).await
    }

    async fn set_mode(&self, mode: UpdateMode) {
        let _: serde_json::Value = self
            .post(
                "/v1/settings",
                serde_json::to_value(SettingMutation::UpdatesMode { value: Some(mode) }).unwrap(),
            )
            .await;
    }

    /// The updater's standing, once `holds` says it has come to it.
    async fn until(&self, what: &str, holds: impl Fn(&UpdateSnapshot) -> bool) -> UpdateSnapshot {
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        loop {
            let snapshot = self.update().await;
            if holds(&snapshot) {
                return snapshot;
            }
            assert!(
                Instant::now() < deadline,
                "the updater never came to {what}: {snapshot:#?}"
            );
            sleep(Duration::from_millis(10)).await;
        }
    }

    /// `state.json` once `holds` says it has come to it: it is written after the change Clients are told of.
    async fn until_stored(
        &self,
        what: &str,
        holds: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        loop {
            let stored = std::fs::read(self.data.join("updates/state.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or(serde_json::Value::Null);
            if holds(&stored) {
                return stored;
            }
            assert!(Instant::now() < deadline, "never stored {what}: {stored:#}");
            sleep(Duration::from_millis(10)).await;
        }
    }

    async fn stop(self) {
        self.server.shutdown().await.expect("stop the server");
    }
}

fn is_ready(snapshot: &UpdateSnapshot) -> bool {
    matches!(snapshot.state, UpdateState::Ready { .. })
}

fn is_available(snapshot: &UpdateSnapshot) -> bool {
    matches!(snapshot.state, UpdateState::Available { .. })
}

// ── Discovery and verification ──────────────────────────────────────────────

#[tokio::test]
async fn a_build_that_follows_no_release_asks_nothing_and_stages_nothing() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    for eligibility in [
        UpdateEligibility::DevBuild,
        UpdateEligibility::NonLastingPath,
    ] {
        let posed = access(&releases, &[&key], dirs.install.path()).with_install(InstallTarget {
            kind: InstallKind::Bare,
            path: dirs.install.path().join("shaman"),
            eligibility: eligibility.clone(),
        });
        let running = spawn_in(
            &dirs,
            "updates-follows-none",
            posed.with_timings(timings(Duration::ZERO)),
        )
        .await;
        let checked = running.check().await;
        assert_eq!(checked.eligibility, eligibility);
        assert!(
            matches!(checked.state, UpdateState::Idle { .. }),
            "{checked:?}"
        );
        let staged = running
            .request(Method::POST, "/v1/update/stage", None)
            .await;
        assert_eq!(staged.status(), StatusCode::CONFLICT);
        running.stop().await;
    }
    let dev = spawn_in(&dirs, "updates-dev-build", UpdaterAccess::dev_build()).await;
    assert_eq!(dev.check().await.eligibility, UpdateEligibility::DevBuild);
    let data = dev.data.clone();
    dev.stop().await;
    assert_eq!(
        releases.requests(),
        Vec::<String>::new(),
        "nothing was asked of the network"
    );
    for channel in ["updates-follows-none", "updates-dev-build"] {
        assert!(
            !data.with_file_name(channel).join("updates").exists(),
            "a build that checks nothing keeps nothing"
        );
    }
}

#[tokio::test]
async fn an_up_to_date_check_downloads_nothing() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new(RUNNING).signed_by(&[&key]));
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-up-to-date",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    let checked = running.check().await;
    assert!(
        matches!(checked.state, UpdateState::UpToDate { .. }),
        "{checked:?}"
    );
    assert_eq!(releases.requests(), ["HEAD /releases/latest"]);
    running.stop().await;
}

#[tokio::test]
async fn a_newer_release_is_found_verified_and_staged_in_the_background_under_auto() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    let dirs = Dirs::new();
    let posed = access(&releases, &[&key], dirs.install.path())
        .with_timings(timings(Duration::from_millis(10)));
    let running = spawn_in(&dirs, "updates-auto-stages", posed).await;
    let ready = running.until("a staged update", is_ready).await;
    let UpdateState::Ready {
        release: summary,
        checks,
        ..
    } = &ready.state
    else {
        unreachable!()
    };
    assert_eq!(summary.version, "0.2.0");
    assert_eq!(summary.tag, "v0.2.0");
    assert!(checks.manifest_signature && checks.archive_digest && checks.smoke_check);
    assert_eq!(checks.code_signature, None);
    assert_eq!(releases.downloads_of(&release.archive), 1);
    assert_eq!(
        releases.downloads_of("release-notes.json"),
        0,
        "notes wait until asked for"
    );
    let staged = running.data.join("updates/staged/0.2.0");
    assert!(staged.join("manifest.json").is_file());
    assert!(staged.join("manifest.json.sig").is_file());
    assert!(staged.join(&release.archive).is_file());
    assert!(
        staged
            .join("unpacked/shaman-stem")
            .join(format!("shaman{}", std::env::consts::EXE_SUFFIX))
            .is_file()
    );
    running
        .until_stored("the staged update", |state| {
            state["staged"]["version"] == "0.2.0"
        })
        .await;
    running.stop().await;

    // A restart finds the staged update ready again, verified anew from what was kept.
    let posed = access(&releases, &[&key], dirs.install.path());
    let restarted = spawn_in(&dirs, "updates-auto-stages", posed).await;
    assert!(is_ready(&restarted.update().await));
    restarted.stop().await;
}

#[tokio::test]
async fn a_manifest_no_trusted_key_signed_is_refused_before_anything_is_downloaded() {
    let releases = ReleaseServer::start().await;
    let (signer, trusted) = (signing_key(), signing_key());
    let release = ReleaseShape::new("0.2.0").signed_by(&[&signer]);
    releases.publish(&release);
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-untrusted",
        access(&releases, &[&trusted], dirs.install.path()),
    )
    .await;
    let checked = running.check().await;
    let UpdateState::Failed {
        phase,
        user_initiated,
        retry_at,
        ..
    } = &checked.state
    else {
        panic!("expected a failure: {checked:?}");
    };
    assert_eq!(*phase, UpdateFailurePhase::Verify);
    assert!(*user_initiated);
    assert!(retry_at.is_some());
    assert_eq!(releases.downloads_of(&release.archive), 0);
    running.stop().await;
}

#[tokio::test]
async fn a_release_dual_signed_across_a_rotation_verifies_by_either_trusted_key() {
    let releases = ReleaseServer::start().await;
    let (retired, current) = (signing_key(), signing_key());
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&retired, &current]));
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-rotation",
        access(&releases, &[&current], dirs.install.path()),
    )
    .await;
    running.set_mode(UpdateMode::CheckOnly).await;
    assert!(is_available(&running.check().await));
    running.stop().await;
}

#[tokio::test]
async fn a_tampered_archive_fails_verification_and_is_never_tried_again_unasked() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    releases.set(|served| {
        let archive = served
            .assets
            .get_mut(&format!("v0.2.0/{}", release.archive))
            .unwrap();
        let last = archive.len() - 1;
        archive[last] ^= 0xff;
    });
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-tampered",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    running.check().await;
    let failed = running
        .until("a failure", |snapshot| {
            matches!(snapshot.state, UpdateState::Failed { .. })
        })
        .await;
    let UpdateState::Failed {
        phase,
        retry_at,
        user_initiated,
        ..
    } = &failed.state
    else {
        unreachable!()
    };
    assert_eq!(*phase, UpdateFailurePhase::Verify);
    assert_eq!(
        *retry_at, None,
        "a refused release is never retried of the Server's own accord"
    );
    assert!(
        !user_initiated,
        "the stage was the Server's own, chained from the check"
    );
    assert!(
        !running
            .data
            .join("updates/staged/0.2.0")
            .join(&release.archive)
            .exists()
            && !running.data.join("updates/staged/0.2.0/unpacked").exists(),
        "nothing of it is kept"
    );
    running
        .until_stored("the refused release", |state| {
            state["failed_version"] == "0.2.0"
        })
        .await;
    // Checked again, it is found, and left: it failed as no release should. A stage begun says so as it begins, so
    // the check's own answer says none was.
    let checked = running.check().await;
    assert!(is_available(&checked), "{checked:?}");
    assert_eq!(releases.downloads_of(&release.archive), 1);
    // A newer release lets it go.
    releases.publish(&ReleaseShape::new("0.2.1").signed_by(&[&key]));
    running.check().await;
    running.until("the newer release staged", is_ready).await;
    running
        .until_stored("the refusal let go", |state| {
            state["failed_version"].is_null()
        })
        .await;
    running.stop().await;
}

#[tokio::test]
async fn an_archive_matching_its_digest_but_not_its_pinned_size_is_refused() {
    // Pinned a byte longer than served, the download ends short; a byte shorter, it runs over.
    for (by, channel) in [(1, "updates-size-short"), (-1, "updates-size-long")] {
        let releases = ReleaseServer::start().await;
        let key = signing_key();
        let release = ReleaseShape::new("0.2.0")
            .misstating_size(by)
            .signed_by(&[&key]);
        releases.publish(&release);
        let dirs = Dirs::new();
        let running = spawn_in(
            &dirs,
            channel,
            access(&releases, &[&key], dirs.install.path()),
        )
        .await;
        running.check().await;
        let failed = running
            .until("a failure", |snapshot| {
                matches!(snapshot.state, UpdateState::Failed { .. })
            })
            .await;
        let UpdateState::Failed { phase, message, .. } = &failed.state else {
            unreachable!()
        };
        assert_eq!(*phase, UpdateFailurePhase::Verify, "{by}: {message}");
        assert!(
            !running
                .data
                .join("updates/staged/0.2.0")
                .join(&release.archive)
                .exists()
                && !running.data.join("updates/staged/0.2.0/unpacked").exists(),
            "{by}: nothing of it is kept"
        );
        running.stop().await;
    }
}

#[tokio::test]
async fn a_smoke_check_that_fails_keeps_nothing_staged() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let posed = access(&releases, &[&key], dirs.install.path()).with_checks(PayloadChecks {
        code_signature: None,
        smoke: SmokeCheck::Posed(Err("it would not run".to_owned())),
    });
    let running = spawn_in(&dirs, "updates-smoke-fails", posed).await;
    running.set_mode(UpdateMode::CheckOnly).await;
    running.check().await;
    let staged = running
        .post::<UpdateSnapshot>("/v1/update/stage", json!(null))
        .await;
    let UpdateState::Failed {
        phase,
        message,
        user_initiated,
        ..
    } = &staged.state
    else {
        panic!("expected a failure: {staged:?}");
    };
    assert_eq!(*phase, UpdateFailurePhase::SmokeCheck);
    assert_eq!(message, "it would not run");
    assert!(*user_initiated);
    assert!(
        !running.data.join("updates/staged/0.2.0/unpacked").exists(),
        "nothing it unpacked is kept"
    );
    running.stop().await;
}

#[tokio::test]
async fn the_real_smoke_check_runs_the_new_shaman_and_holds_it_to_the_release() {
    let shaman = Path::new(env!("CARGO_BIN_EXE_shaman"));
    let ours: Version = env!("CARGO_PKG_VERSION").parse().unwrap();
    shaman::updater::smoke_check(shaman, ours)
        .await
        .expect("the built shaman names its own version");
    let other = Version::new(ours.major, ours.minor, ours.patch + 1);
    let refused = shaman::updater::smoke_check(shaman, other).await;
    assert!(
        refused
            .as_ref()
            .is_err_and(|message| message.contains(&ours.to_string())),
        "a binary naming another version than its release is refused: {refused:?}"
    );
    let missing = shaman::updater::smoke_check(Path::new("/nonexistent/shaman"), ours).await;
    assert!(missing.is_err());
}

#[tokio::test]
async fn an_install_it_cannot_update_is_told_how_to_and_never_downloads() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    let dirs = Dirs::new();
    let posed = access(&releases, &[&key], dirs.install.path()).with_install(InstallTarget {
        kind: InstallKind::Bare,
        path: PathBuf::from("/opt/homebrew/Cellar/shaman/0.1.0/bin/shaman"),
        eligibility: UpdateEligibility::ExternallyManaged {
            manager: ExternalManager::Homebrew,
        },
    });
    let running = spawn_in(
        &dirs,
        "updates-managed",
        posed.with_timings(timings(Duration::from_millis(10))),
    )
    .await;
    let available = running.until("the release found", is_available).await;
    let UpdateState::Available {
        manual_only: Some(guidance),
        ..
    } = &available.state
    else {
        panic!("expected manual guidance: {available:?}");
    };
    assert_eq!(guidance.reason, ManualReason::ExternallyManaged);
    assert!(guidance.message.contains("Homebrew"));
    let staged = running
        .request(Method::POST, "/v1/update/stage", None)
        .await;
    assert_eq!(staged.status(), StatusCode::CONFLICT);
    let notes: ReleaseNotesResponse = running.get("/v1/update/release-notes").await;
    assert_eq!(
        notes.entries.len(),
        1,
        "its reader still reads what the release brings"
    );
    assert_eq!(releases.downloads_of(&release.archive), 0);
    running.stop().await;
}

#[tokio::test]
async fn a_release_needing_a_newer_updater_or_missing_this_target_is_installed_by_hand() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let mut too_new = ReleaseShape::new("0.2.0");
    too_new.minimum_updater_version = Some("0.1.5".parse().unwrap());
    releases.publish(&too_new.signed_by(&[&key]));
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-manual",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    let checked = running.check().await;
    let UpdateState::Available {
        manual_only: Some(guidance),
        ..
    } = &checked.state
    else {
        panic!("expected manual guidance: {checked:?}");
    };
    assert_eq!(guidance.reason, ManualReason::UpdaterTooOld);
    assert!(guidance.suggested_command.is_some());

    let mut elsewhere = ReleaseShape::new("0.2.1");
    elsewhere.for_this_target = false;
    releases.publish(&elsewhere.signed_by(&[&key]));
    let checked = running.check().await;
    let UpdateState::Available {
        manual_only: Some(guidance),
        ..
    } = &checked.state
    else {
        panic!("expected manual guidance: {checked:?}");
    };
    assert_eq!(guidance.reason, ManualReason::TargetMissing);
    running.stop().await;
}

// ── Release notes ───────────────────────────────────────────────────────────

#[tokio::test]
async fn release_notes_cover_the_releases_between_and_a_tampered_copy_fails_alone() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.1")
        .with_notes(&["0.2.1", "0.2.0", "0.1.1", "0.1.0", "0.0.9"])
        .signed_by(&[&key]);
    releases.publish(&release);
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-notes",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    running.set_mode(UpdateMode::CheckOnly).await;
    let missing = running
        .request(Method::GET, "/v1/update/release-notes", None)
        .await;
    assert_eq!(
        missing.status(),
        StatusCode::CONFLICT,
        "nothing found has no notes"
    );
    running.check().await;
    let notes: ReleaseNotesResponse = running.get("/v1/update/release-notes").await;
    let versions: Vec<_> = notes
        .entries
        .iter()
        .map(|entry| entry.version.as_str())
        .collect();
    assert_eq!(versions, ["0.2.1", "0.2.0", "0.1.1"]);
    assert!(!notes.truncated);
    assert_eq!(
        notes.compare_url,
        "https://github.com/jake-tucker/shaman/compare/v0.1.0...v0.2.1"
    );
    assert_eq!(
        notes.release_url,
        "https://github.com/jake-tucker/shaman/releases/tag/v0.2.1"
    );
    let again: ReleaseNotesResponse = running.get("/v1/update/release-notes").await;
    assert_eq!(again, notes);
    assert_eq!(
        releases.downloads_of("release-notes.json"),
        1,
        "notes read once are kept, though nothing is staged"
    );

    releases.set(|served| {
        served.assets.insert(
            "v0.2.1/release-notes.json".to_owned(),
            b"{\"tampered\":true}".to_vec(),
        );
    });
    let restarted = {
        running.stop().await;
        spawn_in(
            &dirs,
            "updates-notes",
            access(&releases, &[&key], dirs.install.path()),
        )
        .await
    };
    restarted.set_mode(UpdateMode::CheckOnly).await;
    restarted.check().await;
    let tampered = restarted
        .request(Method::GET, "/v1/update/release-notes", None)
        .await;
    assert_eq!(tampered.status(), StatusCode::BAD_GATEWAY);
    assert!(
        is_available(&restarted.update().await),
        "notes that fail their digest fail alone"
    );
    restarted.stop().await;
}

// ── Cadence, backoff and `updates.mode` ─────────────────────────────────────

#[tokio::test]
async fn failed_checks_back_off_quietly_and_a_check_asked_for_starts_over() {
    let releases = ReleaseServer::start().await;
    releases.set(|served| served.latest_status = Some(StatusCode::SERVICE_UNAVAILABLE));
    let key = signing_key();
    let dirs = Dirs::new();
    let posed = access(&releases, &[&key], dirs.install.path())
        .with_timings(timings(Duration::from_millis(10)));
    let running = spawn_in(&dirs, "updates-backoff", posed).await;
    let failed = running
        .until("a failed check", |snapshot| {
            matches!(snapshot.state, UpdateState::Failed { .. })
        })
        .await;
    let UpdateState::Failed {
        phase,
        user_initiated,
        retry_at,
        ..
    } = &failed.state
    else {
        unreachable!()
    };
    assert_eq!(*phase, UpdateFailurePhase::Check);
    assert!(!user_initiated, "a background failure is kept quiet");
    assert!(retry_at.is_some());
    // The backoff doubles, 100 ms then 200 ms then capped at 400 ms: three more checks take at least 700 ms.
    let started = Instant::now();
    while releases.heads() < 4 {
        assert!(started.elapsed() < PROGRESS_DEADLINE, "the checks went on");
        sleep(Duration::from_millis(5)).await;
    }
    assert!(
        started.elapsed() >= Duration::from_millis(250),
        "checks backed off, came after {:?}",
        started.elapsed()
    );
    let asked = running.check().await;
    let UpdateState::Failed { user_initiated, .. } = &asked.state else {
        panic!("expected a failure: {asked:?}");
    };
    assert!(*user_initiated, "a check asked for fails out loud");
    releases.set(|served| {
        served.latest_status = None;
        served.latest = Some(format!("v{RUNNING}"));
    });
    assert!(matches!(
        running.check().await.state,
        UpdateState::UpToDate { .. }
    ));
    running.stop().await;
}

/// Every Client waiting on the one check is answered as that check came out,
/// each alike, however many joined it.
#[tokio::test]
async fn every_client_joined_to_one_check_is_answered_with_what_it_found() {
    let releases = ReleaseServer::start().await;
    releases.set(|served| served.latest_status = Some(StatusCode::SERVICE_UNAVAILABLE));
    let key = signing_key();
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-joined-check",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    let hold = releases.hold_latest();
    let heads = releases.heads();
    let asking = || {
        let request = loopback_client()
            .post(format!("{}/v1/update/check", running.descriptor.base_url))
            .bearer_auth(&running.descriptor.token);
        tokio::spawn(async move { request.send().await })
    };
    let first = asking();
    releases
        .until_asked("the check's HEAD", |releases| releases.heads() > heads)
        .await;
    let second = asking();
    // The second is asked before the first is let answer.
    sleep(Duration::from_millis(50)).await;
    hold.add_permits(1);
    for asked in [first, second] {
        let answered: UpdateSnapshot = asked
            .await
            .unwrap()
            .expect("the check answers")
            .json()
            .await
            .unwrap();
        let UpdateState::Failed { user_initiated, .. } = answered.state else {
            panic!("expected a failure: {answered:?}");
        };
        assert!(user_initiated, "each is answered as one asked for");
    }
    running.stop().await;
}

/// Where a check finds a release and auto mode stages it, whoever asked is
/// answered as the staging has begun, never as though it were only found.
#[tokio::test]
async fn a_check_whose_release_is_staged_at_once_is_answered_as_staging() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-check-stages",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    let answered = running.check().await;
    assert!(
        matches!(
            answered.state,
            UpdateState::Downloading { .. }
                | UpdateState::Verifying { .. }
                | UpdateState::Ready { .. }
        ),
        "{answered:?}"
    );
    running.until("a staged update", is_ready).await;
    running.stop().await;
}

#[tokio::test]
async fn low_data_allows_checks_and_explicit_downloads_only() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    let dirs = Dirs::new();
    let posed = access(&releases, &[&key], dirs.install.path())
        .with_network_restricted(Arc::new(AtomicBool::new(true)));
    let running = spawn_in(&dirs, "updates-low-data", posed).await;

    let found = running.check().await;
    assert!(is_available(&found), "{found:?}");
    assert_eq!(releases.downloads_of(&release.archive), 0);

    let staged: UpdateSnapshot = running.post("/v1/update/stage", json!(null)).await;
    assert!(is_ready(&staged), "{staged:?}");
    assert_eq!(releases.downloads_of(&release.archive), 1);
    running.stop().await;
}

#[tokio::test]
async fn leaving_low_data_stages_the_available_release_without_another_check() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    let dirs = Dirs::new();
    let restricted = Arc::new(AtomicBool::new(true));
    let posed =
        access(&releases, &[&key], dirs.install.path()).with_network_restricted(restricted.clone());
    let running = spawn_in(&dirs, "updates-resume", posed).await;
    running.set_mode(UpdateMode::CheckOnly).await;
    assert!(is_available(&running.check().await));
    running.set_mode(UpdateMode::Auto).await;
    // Allow several network rechecks while the preference still applies.
    sleep(Duration::from_millis(100)).await;
    assert_eq!(releases.downloads_of(&release.archive), 0);

    restricted.store(false, Ordering::Relaxed);
    running.until("the deferred download", is_ready).await;
    assert_eq!(releases.heads(), 1);
    assert_eq!(releases.downloads_of(&release.archive), 1);
    running.stop().await;
}

#[tokio::test]
async fn entering_low_data_stops_a_background_download_and_allows_a_manual_restart() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    releases.set(|served| served.stalled = Some(format!("v0.2.0/{}", release.archive)));
    let dirs = Dirs::new();
    let restricted = Arc::new(AtomicBool::new(false));
    let posed = access(&releases, &[&key], dirs.install.path())
        .with_network_restricted(restricted.clone())
        .with_timings(timings(Duration::from_millis(10)));
    let running = spawn_in(&dirs, "updates-enter-low-data", posed).await;
    running
        .until("the download under way", |snapshot| {
            matches!(snapshot.state, UpdateState::Downloading { bytes_downloaded, .. } if bytes_downloaded > 0)
        })
        .await;

    restricted.store(true, Ordering::Relaxed);
    running.until("the download stopped", is_available).await;
    releases.set(|served| served.stalled = None);
    let staged: UpdateSnapshot = running.post("/v1/update/stage", json!(null)).await;
    assert!(is_ready(&staged), "{staged:?}");
    assert_eq!(releases.downloads_of(&release.archive), 2);
    running.stop().await;
}

#[tokio::test]
async fn changing_updates_mode_forgets_a_backoff_and_checks_again_at_once() {
    let releases = ReleaseServer::start().await;
    releases.set(|served| served.latest_status = Some(StatusCode::SERVICE_UNAVAILABLE));
    let key = signing_key();
    let dirs = Dirs::new();
    // A backoff far longer than the test: only the change of mode brings the next check.
    let posed = access(&releases, &[&key], dirs.install.path()).with_timings(UpdaterTimings {
        backoff_initial: Duration::from_secs(60 * 60),
        backoff_max: Duration::from_secs(60 * 60),
        ..timings(Duration::from_millis(10))
    });
    let running = spawn_in(&dirs, "updates-mode-backoff", posed).await;
    running
        .until("a failed check", |snapshot| {
            matches!(snapshot.state, UpdateState::Failed { .. })
        })
        .await;
    assert_eq!(releases.heads(), 1);
    releases.set(|served| {
        served.latest_status = None;
        served.latest = Some(format!("v{RUNNING}"));
    });
    running.set_mode(UpdateMode::CheckOnly).await;
    running
        .until("checked again", |snapshot| {
            matches!(snapshot.state, UpdateState::UpToDate { .. })
        })
        .await;
    assert_eq!(releases.heads(), 2, "the change of mode checked once");
    running.stop().await;
}

#[tokio::test]
async fn turning_updates_off_and_back_on_is_followed_at_once() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    let dirs = Dirs::new();
    // Off before the Server starts: pinned in its Config Document.
    let config = dirs.config("updates-mode");
    let data = config.data_dir().to_owned();
    std::fs::write(
        dirs.config.path().join("shaman.jsonc"),
        r#"{ "updates": { "mode": "off" } }"#,
    )
    .unwrap();
    // The first background check falls due at once: before the Server serves anything, its updater has passed it.
    let posed =
        access(&releases, &[&key], dirs.install.path()).with_timings(timings(Duration::ZERO));
    let server = server::spawn_with_timings(
        config,
        ServerTimings {
            updates: posed,
            ..ServerTimings::default()
        },
    )
    .await
    .expect("spawn server");
    let running = Running {
        descriptor: server.descriptor().clone(),
        server,
        data,
    };

    running.set_mode(UpdateMode::CheckOnly).await;
    running.until("the release found", is_available).await;
    assert_eq!(
        releases.heads(),
        1,
        "turned on, it checked once; off, it had checked nothing in the background"
    );
    assert_eq!(releases.downloads_of(&release.archive), 0);

    running.set_mode(UpdateMode::Auto).await;
    running.until("the release staged", is_ready).await;

    running.set_mode(UpdateMode::Off).await;
    assert!(
        is_ready(&running.update().await),
        "an update already staged stands"
    );
    running.stop().await;
}

#[tokio::test]
async fn turning_auto_to_check_only_stops_a_download_under_way() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    releases.set(|served| served.stalled = Some(format!("v0.2.0/{}", release.archive)));
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-cancel",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    running.check().await;
    running
        .until("the download under way", |snapshot| {
            matches!(snapshot.state, UpdateState::Downloading { bytes_downloaded, .. } if bytes_downloaded > 0)
        })
        .await;
    running.set_mode(UpdateMode::CheckOnly).await;
    running.until("the download stopped", is_available).await;
    running.stop().await;
}

// ── The routes ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_snooze_is_kept_until_a_newer_release_lets_it_go() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-snooze",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    running.set_mode(UpdateMode::CheckOnly).await;
    running.check().await;
    let snoozed: UpdateSnapshot = running
        .post("/v1/update/snooze", json!({ "version": "0.2.0" }))
        .await;
    assert_eq!(snoozed.snoozed_version.as_deref(), Some("0.2.0"));
    let refused = running
        .request(
            Method::POST,
            "/v1/update/snooze",
            Some(json!({ "version": "nonsense" })),
        )
        .await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    running.stop().await;

    let restarted = spawn_in(
        &dirs,
        "updates-snooze",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    assert_eq!(
        restarted.update().await.snoozed_version.as_deref(),
        Some("0.2.0")
    );
    restarted.set_mode(UpdateMode::CheckOnly).await;
    releases.publish(&ReleaseShape::new("0.2.1").signed_by(&[&key]));
    assert_eq!(restarted.check().await.snoozed_version, None);
    restarted.stop().await;
}

/// What was stored before and cannot be read as a Server starts is written over by nothing it stores, and is taken up
/// with that once it can be.
#[tokio::test]
async fn a_state_that_cannot_be_read_is_written_over_by_nothing_until_it_is() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let start = || {
        spawn_in(
            &dirs,
            "updates-unread",
            access(&releases, &[&key], dirs.install.path()),
        )
    };
    let running = start().await;
    running.set_mode(UpdateMode::CheckOnly).await;
    running.check().await;
    running
        .post::<UpdateSnapshot>("/v1/update/snooze", json!({ "version": "0.2.0" }))
        .await;
    running
        .until_stored("the snooze", |stored| stored["snoozed_version"] == "0.2.0")
        .await;
    let updates = running.data.join("updates");
    running.stop().await;
    let (state, aside) = (updates.join("state.json"), updates.join("aside.json"));
    let staged = updates.join("staged/0.2.0/unpacked");
    std::fs::create_dir_all(&staged).unwrap();
    // Read as a file, a folder fails on every platform.
    std::fs::rename(&state, &aside).unwrap();
    std::fs::create_dir(&state).unwrap();

    let restarted = start().await;
    restarted.set_mode(UpdateMode::CheckOnly).await;
    assert_eq!(restarted.check().await.snoozed_version, None);
    assert!(state.is_dir(), "nothing is written over it");
    assert!(staged.is_dir(), "nor is what it may tell of swept");

    std::fs::remove_dir(&state).unwrap();
    std::fs::rename(&aside, &state).unwrap();
    restarted.check().await;
    let stored = restarted
        .until_stored("what was checked since", |stored| {
            stored["last_checked_at"].is_number()
        })
        .await;
    assert_eq!(stored["snoozed_version"], "0.2.0", "{stored:#}");
    restarted
        .until("the snooze is taken up", |snapshot| {
            snapshot.snoozed_version.as_deref() == Some("0.2.0")
        })
        .await;
    restarted.stop().await;
}

/// A launcher standing in for the apply helper: it records each launch, and the helper it stands in for runs until
/// the test lets it exit.
#[derive(Clone, Default)]
struct PosedHelper {
    launched: Arc<Mutex<Vec<(PathBuf, PathBuf)>>>,
    exits: Arc<Mutex<Vec<tokio::sync::oneshot::Sender<()>>>>,
}

impl PosedHelper {
    fn launcher(&self) -> ApplyLauncher {
        let helper = self.clone();
        ApplyLauncher::Posed(Arc::new(move |exe: &Path, handoff: &Path| {
            helper
                .launched
                .lock()
                .unwrap()
                .push((exe.to_owned(), handoff.to_owned()));
            let (exit, exited) = tokio::sync::oneshot::channel::<()>();
            helper.exits.lock().unwrap().push(exit);
            Ok(Box::pin(async move {
                let _ = exited.await;
            }))
        }))
    }

    fn launches(&self) -> Vec<(PathBuf, PathBuf)> {
        self.launched.lock().unwrap().clone()
    }

    /// Lets every helper launched exit, never having stopped the Server.
    fn exit(&self) {
        self.exits.lock().unwrap().clear();
    }
}

async fn refusal(response: reqwest::Response) -> (StatusCode, UpdateRefusal) {
    let status = response.status();
    (status, response.json().await.expect("an update refusal"))
}

#[tokio::test]
async fn applying_hands_the_staged_update_over_once_and_fails_only_once_its_helper_exits() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let helper = PosedHelper::default();
    let mut posed =
        access(&releases, &[&key], dirs.install.path()).with_launcher(helper.launcher());
    // A helper the Server spawns is never held to the watchdog of one a Client spawns, however long it takes.
    posed.timings.apply_watchdog = Duration::from_millis(1);
    let running = spawn_in(&dirs, "updates-apply", posed).await;
    let (status, refused) = refusal(
        running
            .request(Method::POST, "/v1/update/apply", Some(json!({})))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing is staged");
    assert_eq!(refused.code, UpdateRefusalCode::NotApplicable);
    running.check().await;
    running.until("a staged update", is_ready).await;

    let mut events = running.open_events().await;
    let applied: ApplyUpdateResponse = running
        .post("/v1/update/apply", json!({ "caller_spawn": false }))
        .await;
    assert_eq!(applied.target_version, "0.2.0");
    assert_eq!(applied.handoff_path, None);
    assert_eq!(applied.helper_exe, None);
    let applying = next_update_status(&mut events).await;
    assert_eq!(
        applying.state,
        UpdateState::Applying {
            target_version: "0.2.0".to_owned()
        }
    );
    let (status, refused) = refusal(
        running
            .request(Method::POST, "/v1/update/apply", Some(json!({})))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "one apply at a time");
    assert_eq!(refused.code, UpdateRefusalCode::ApplyInProgress);
    let launches = helper.launches();
    assert_eq!(launches.len(), 1);
    let handoff: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&launches[0].1).unwrap()).unwrap();
    assert_eq!(handoff["target_version"], "0.2.0");
    assert_eq!(handoff["from_version"], RUNNING);
    assert_eq!(handoff["channel"], "updates-apply");

    // The helper exits never having stopped the Server: the apply failed, and the update stands staged.
    helper.exit();
    let failed = next_update_status(&mut events).await;
    let UpdateState::Failed {
        phase,
        message,
        user_initiated,
        ..
    } = &failed.state
    else {
        panic!("expected the apply to fail: {failed:?}");
    };
    assert_eq!(*phase, UpdateFailurePhase::Apply);
    assert!(*user_initiated);
    assert!(
        message.contains("exited"),
        "failed by its helper exiting, not by a watchdog: {message}"
    );
    let staged: UpdateSnapshot = running.post("/v1/update/stage", json!(null)).await;
    assert!(
        is_ready(&staged),
        "what was staged stands ready again: {staged:?}"
    );
    assert_eq!(
        releases.downloads_of(&format!("shaman-v0.2.0-{TARGET_TRIPLE}.tar.gz")),
        1,
        "and is not downloaded again"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_helper_that_failed_before_stopping_the_server_says_why_and_is_handed_the_servers_environment()
 {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let helper = PosedHelper::default();
    let posed = access(&releases, &[&key], dirs.install.path()).with_launcher(helper.launcher());
    let running = spawn_in(&dirs, "updates-helper-failed", posed).await;
    running.check().await;
    running.until("a staged update", is_ready).await;
    let _: ApplyUpdateResponse = running
        .post("/v1/update/apply", json!({ "caller_spawn": false }))
        .await;
    let (_, handoff_path) = helper.launches().remove(0);
    let handoff: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&handoff_path).unwrap()).unwrap();
    assert_eq!(handoff["server_instance"].as_str().map(str::len), Some(36));
    let environment = handoff["server_env"].as_array().unwrap();
    assert!(
        environment.iter().any(|pair| pair[0]
            .as_str()
            .is_some_and(|name| std::env::var_os(name).is_some())),
        "the Server's own environment is handed over: {environment:?}"
    );
    // The helper failed before it stopped the Server, leaving why beside its handoff.
    std::fs::write(
        handoff_path.parent().unwrap().join("apply-failure.json"),
        serde_json::to_vec(&json!({
            "apply_id": handoff["apply_id"],
            "from_version": RUNNING,
            "target_version": "0.2.0",
            "message": "the update needs 300 MB free beside the install",
            "payload_lost": false,
        }))
        .unwrap(),
    )
    .unwrap();
    helper.exit();
    let failed = running
        .until("the apply failed", |snapshot| {
            matches!(snapshot.state, UpdateState::Failed { .. })
        })
        .await;
    let UpdateState::Failed { message, .. } = &failed.state else {
        unreachable!()
    };
    assert_eq!(message, "the update needs 300 MB free beside the install");
    assert!(
        !handoff_path
            .parent()
            .unwrap()
            .join("apply-failure.json")
            .exists(),
        "what the helper left is told once"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_server_started_again_after_an_apply_that_replaced_nothing_says_why_it_failed() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let dirs = Dirs::new();
    let config = dirs.config("updates-restarted-after-failure");
    let updates = config.data_dir().join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::write(
        updates.join("apply-failure.json"),
        serde_json::to_vec(&json!({
            "apply_id": "6f1c1b2e-6a87-4d55-9a3e-2f61b8c0a001",
            "from_version": RUNNING,
            "target_version": "0.2.0",
            "message": "could not copy the session database: disk full",
            "payload_lost": false,
        }))
        .unwrap(),
    )
    .unwrap();
    let running = spawn_in(
        &dirs,
        "updates-restarted-after-failure",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    let snapshot: UpdateSnapshot = running.get("/v1/update").await;
    let UpdateState::Failed {
        phase,
        message,
        user_initiated,
        ..
    } = &snapshot.state
    else {
        panic!("expected the apply's failure: {snapshot:?}");
    };
    assert_eq!(*phase, UpdateFailurePhase::Apply);
    assert!(*user_initiated);
    assert_eq!(message, "could not copy the session database: disk full");
    assert!(!updates.join("apply-failure.json").exists());
    running.stop().await;
}

#[tokio::test]
async fn an_apply_macos_app_management_refused_is_told_with_how_to_install_it_by_hand() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let dirs = Dirs::new();
    let config = dirs.config("updates-app-management");
    let updates = config.data_dir().join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::write(
        updates.join("apply-failure.json"),
        serde_json::to_vec(&json!({
            "apply_id": "6f1c1b2e-6a87-4d55-9a3e-2f61b8c0a002",
            "from_version": RUNNING,
            "target_version": "0.2.0",
            "message": "macOS blocked modifying Shaman.app from this terminal.",
            "manual": "app_management_denied",
            "payload_lost": false,
        }))
        .unwrap(),
    )
    .unwrap();
    let running = spawn_in(
        &dirs,
        "updates-app-management",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    let snapshot: UpdateSnapshot = running.get("/v1/update").await;
    let UpdateState::Failed {
        phase,
        manual: Some(guidance),
        ..
    } = &snapshot.state
    else {
        panic!("expected the apply's failure, with guidance: {snapshot:?}");
    };
    assert_eq!(*phase, UpdateFailurePhase::Apply);
    assert_eq!(guidance.reason, ManualReason::AppManagementDenied);
    assert!(
        guidance
            .message
            .starts_with("macOS blocked modifying Shaman.app"),
        "{guidance:?}"
    );
    assert!(
        guidance
            .suggested_command
            .as_deref()
            .is_some_and(|command| command.contains("install.sh")),
        "{guidance:?}"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_failure_left_by_an_apply_over_another_version_is_stale_and_let_go() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let dirs = Dirs::new();
    let config = dirs.config("updates-stale-failure");
    let updates = config.data_dir().join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::write(
        updates.join("apply-failure.json"),
        serde_json::to_vec(&json!({
            "apply_id": "6f1c1b2e-6a87-4d55-9a3e-2f61b8c0a002",
            "from_version": "0.0.9",
            "target_version": "0.1.0",
            "message": "an old failure",
            "payload_lost": false,
        }))
        .unwrap(),
    )
    .unwrap();
    let running = spawn_in(
        &dirs,
        "updates-stale-failure",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    let snapshot: UpdateSnapshot = running.get("/v1/update").await;
    assert!(
        !matches!(snapshot.state, UpdateState::Failed { .. }),
        "{snapshot:?}"
    );
    assert!(!updates.join("apply-failure.json").exists());
    running.stop().await;
}

#[tokio::test]
async fn the_handoff_holding_the_servers_environment_is_removed_once_the_apply_is_given_up() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let helper = PosedHelper::default();
    let mut posed =
        access(&releases, &[&key], dirs.install.path()).with_launcher(helper.launcher());
    posed.timings.apply_watchdog = Duration::from_millis(20);
    let running = spawn_in(&dirs, "updates-handoff-removed", posed).await;
    running.check().await;
    running.until("a staged update", is_ready).await;
    let applied: ApplyUpdateResponse = running
        .post("/v1/update/apply", json!({ "caller_spawn": true }))
        .await;
    let handoff = applied.handoff_path.unwrap();
    running
        .until("the apply given up", |snapshot| {
            matches!(snapshot.state, UpdateState::Failed { .. })
        })
        .await;
    assert!(!handoff.exists(), "no helper is left to read it");
    running.stop().await;
}

#[tokio::test]
async fn a_client_spawning_the_helper_itself_is_told_where_it_is_and_held_to_the_watchdog() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let helper = PosedHelper::default();
    let mut posed =
        access(&releases, &[&key], dirs.install.path()).with_launcher(helper.launcher());
    posed.timings.apply_watchdog = Duration::from_millis(50);
    let running = spawn_in(&dirs, "updates-caller-spawn", posed).await;
    running.check().await;
    running.until("a staged update", is_ready).await;
    let applied: ApplyUpdateResponse = running
        .post(
            "/v1/update/apply",
            json!({ "caller_spawn": true, "gui_env": { "DISPLAY": ":0" } }),
        )
        .await;
    let handoff = applied
        .handoff_path
        .expect("a handoff to spawn the helper with");
    assert!(applied.helper_exe.is_some());
    let handoff: serde_json::Value =
        serde_json::from_slice(&std::fs::read(handoff).unwrap()).unwrap();
    assert_eq!(handoff["gui_env"]["DISPLAY"], ":0");
    assert_eq!(handoff["caller_spawn"], true);
    assert!(
        helper.launches().is_empty(),
        "the Client spawns the helper, not the Server"
    );
    let failed = running
        .until("the apply given up", |snapshot| {
            matches!(
                snapshot.state,
                UpdateState::Failed {
                    phase: UpdateFailurePhase::Apply,
                    ..
                }
            )
        })
        .await;
    let UpdateState::Failed { message, .. } = &failed.state else {
        unreachable!()
    };
    assert!(message.contains("never stopped"), "{message}");
    running.stop().await;
}

#[tokio::test]
async fn a_check_finishing_after_an_apply_began_disturbs_neither_it_nor_its_payload() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-check-during-apply",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    running.check().await;
    let ready = running.until("a staged update", is_ready).await;
    // A newer release, found by a check under way as the apply begins.
    releases.publish(&ReleaseShape::new("0.2.1").signed_by(&[&key]));
    let hold = releases.hold_latest();
    let heads = releases.heads();
    let checking = {
        let request = loopback_client()
            .post(format!("{}/v1/update/check", running.descriptor.base_url))
            .bearer_auth(&running.descriptor.token);
        tokio::spawn(async move { request.send().await })
    };
    releases
        .until_asked("the check's HEAD", |releases| releases.heads() > heads)
        .await;
    let applied: ApplyUpdateResponse = running
        .post("/v1/update/apply", json!({ "caller_spawn": true }))
        .await;
    hold.add_permits(1);
    let checked: UpdateSnapshot = checking
        .await
        .unwrap()
        .expect("the check answers")
        .json()
        .await
        .unwrap();
    let applying = UpdateState::Applying {
        target_version: applied.target_version,
    };
    assert_eq!(checked.state, applying, "the check left the apply standing");
    assert_eq!(running.update().await.state, applying);
    assert_eq!(
        releases.downloads_of(&format!("shaman-v0.2.1-{TARGET_TRIPLE}.tar.gz")),
        0,
        "nothing was staged under the apply"
    );
    let UpdateState::Ready { .. } = ready.state else {
        unreachable!()
    };
    assert!(
        running
            .data
            .join("updates/staged/0.2.0/unpacked/shaman-stem")
            .is_dir(),
        "the payload handed to the helper stands"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_newer_release_failing_its_verification_leaves_the_staged_update() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-keep-staged",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    running.check().await;
    running.until("0.2.0 staged", is_ready).await;
    let newer = ReleaseShape::new("0.2.1").signed_by(&[&key]);
    releases.publish(&newer);
    releases.set(|served| {
        let archive = served
            .assets
            .get_mut(&format!("v0.2.1/{}", newer.archive))
            .unwrap();
        archive[0] ^= 0xff;
    });
    running.check().await;
    running
        .until_stored("0.2.1 refused", |state| state["failed_version"] == "0.2.1")
        .await;
    let snapshot = running.update().await;
    let UpdateState::Ready { release, .. } = &snapshot.state else {
        panic!("the update staged before stands ready: {snapshot:?}");
    };
    assert_eq!(release.version, "0.2.0");
    assert!(
        running
            .data
            .join("updates/staged/0.2.0/unpacked/shaman-stem")
            .is_dir()
    );
    running.stop().await;
}

#[tokio::test]
async fn a_background_stage_failing_on_the_network_is_tried_again_after_its_backoff() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    let archive = format!("v0.2.0/{}", release.archive);
    releases.set(|served| {
        served
            .asset_status
            .insert(archive.clone(), StatusCode::SERVICE_UNAVAILABLE);
    });
    let dirs = Dirs::new();
    let posed = access(&releases, &[&key], dirs.install.path())
        .with_timings(timings(Duration::from_millis(10)));
    let running = spawn_in(&dirs, "updates-stage-backoff", posed).await;
    let failed = running
        .until("a failed download", |snapshot| {
            matches!(
                snapshot.state,
                UpdateState::Failed {
                    phase: UpdateFailurePhase::Download,
                    ..
                }
            )
        })
        .await;
    let UpdateState::Failed {
        retry_at,
        user_initiated,
        ..
    } = &failed.state
    else {
        unreachable!()
    };
    assert!(retry_at.is_some());
    assert!(!user_initiated);
    // Backing off 100 ms, then 200 ms, it tries again of its own accord, long before the hour it polls at.
    releases
        .until_asked("the download tried twice more", |releases| {
            releases.downloads_of(&release.archive) >= 3
        })
        .await;
    releases.set(|served| {
        served.asset_status.remove(&archive);
    });
    running.until("the release staged at last", is_ready).await;
    running.stop().await;
}

#[tokio::test]
async fn a_check_asked_for_while_a_stage_runs_leaves_no_mark_on_a_later_failure() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    releases.set(|served| served.stalled = Some(format!("v0.2.0/{}", release.archive)));
    let dirs = Dirs::new();
    let mut posed = access(&releases, &[&key], dirs.install.path());
    posed.timings.download_idle_timeout = Duration::from_millis(100);
    let running = spawn_in(&dirs, "updates-asked-leak", posed).await;
    running.check().await;
    running
        .until("the download under way", |snapshot| {
            matches!(snapshot.state, UpdateState::Downloading { bytes_downloaded, .. } if bytes_downloaded > 0)
        })
        .await;
    // Asked while the stage runs, there is nothing to check.
    let heads = releases.heads();
    let asked = running.check().await;
    assert!(
        matches!(asked.state, UpdateState::Downloading { .. }),
        "{asked:?}"
    );
    assert_eq!(releases.heads(), heads);
    // The stalled download fails, and the check its backoff brings fails too, both unasked.
    releases.set(|served| served.latest_status = Some(StatusCode::SERVICE_UNAVAILABLE));
    let failed = running
        .until("a failed background check", |snapshot| {
            matches!(
                snapshot.state,
                UpdateState::Failed {
                    phase: UpdateFailurePhase::Check,
                    ..
                }
            )
        })
        .await;
    assert!(
        matches!(
            failed.state,
            UpdateState::Failed {
                user_initiated: false,
                ..
            }
        ),
        "the check asked for earlier is no mark on it: {failed:?}"
    );
    running.stop().await;
}

#[tokio::test]
async fn turning_updates_off_stops_a_background_check_under_way() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.publish(&ReleaseShape::new("0.2.0").signed_by(&[&key]));
    let hold = releases.hold_latest();
    let dirs = Dirs::new();
    let posed =
        access(&releases, &[&key], dirs.install.path()).with_timings(timings(Duration::ZERO));
    let running = spawn_in(&dirs, "updates-off-stops-check", posed).await;
    releases
        .until_asked("the background check's HEAD", |releases| {
            releases.heads() == 1
        })
        .await;
    running
        .until("checking", |snapshot| {
            matches!(snapshot.state, UpdateState::Checking)
        })
        .await;
    running.set_mode(UpdateMode::Off).await;
    running
        .until("idle", |snapshot| {
            matches!(snapshot.state, UpdateState::Idle { .. })
        })
        .await;
    hold.add_permits(1);
    // Either the stopped check's request was abandoned, which only a stopped check does, or it was answered, and a
    // check that still ran would have recorded it was made.
    releases
        .until_asked("the held HEAD abandoned or answered", |releases| {
            releases.asked().iter().any(|asked| {
                asked == "abandoned /releases/latest" || asked == "answered /releases/latest"
            })
        })
        .await;
    let snapshot = running.update().await;
    assert!(
        matches!(
            snapshot.state,
            UpdateState::Idle {
                last_checked_at: None
            }
        ),
        "{snapshot:?}"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_stalled_download_fails_once_nothing_arrives_for_its_idle_timeout() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let release = ReleaseShape::new("0.2.0").signed_by(&[&key]);
    releases.publish(&release);
    releases.set(|served| served.stalled = Some(format!("v0.2.0/{}", release.archive)));
    let dirs = Dirs::new();
    let mut posed = access(&releases, &[&key], dirs.install.path());
    posed.timings.download_idle_timeout = Duration::from_millis(50);
    let running = spawn_in(&dirs, "updates-stalled", posed).await;
    running.set_mode(UpdateMode::CheckOnly).await;
    running.check().await;
    let staged: UpdateSnapshot = running.post("/v1/update/stage", json!(null)).await;
    let UpdateState::Failed { phase, message, .. } = &staged.state else {
        panic!("expected the stalled download to fail: {staged:?}");
    };
    assert_eq!(*phase, UpdateFailurePhase::Download);
    assert!(message.contains("stalled"), "{message}");
    running.stop().await;
}

#[tokio::test]
async fn a_pre_release_named_latest_is_no_update() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    releases.set(|served| served.latest = Some("v0.2.0-rc.1".to_owned()));
    let dirs = Dirs::new();
    let running = spawn_in(
        &dirs,
        "updates-pre-release",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    let checked = running.check().await;
    assert!(
        matches!(checked.state, UpdateState::UpToDate { .. }),
        "{checked:?}"
    );
    assert_eq!(releases.requests(), ["HEAD /releases/latest"]);
    running.stop().await;
}

#[tokio::test]
async fn a_rollback_notice_is_given_to_one_client_run_once() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let dirs = Dirs::new();
    let notice = uuid::Uuid::new_v4();
    let updates = dirs.config("updates-rollback").data_dir().join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::write(
        updates.join("state.json"),
        serde_json::to_vec(&json!({
            "failed_version": "0.2.0",
            "failed_reason": "the new server never answered",
            "pending_rollback_notice": {
                "id": notice,
                "attempted_version": "0.2.0",
                "restored_version": RUNNING,
                "reason": "the new server never answered",
                "log_path": "/state/update.log"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let running = spawn_in(
        &dirs,
        "updates-rollback",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    let pending = running.update().await;
    assert_eq!(
        pending.rollback_notice.as_ref().map(|notice| notice.id),
        Some(notice)
    );
    let (first, second) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let claim = |claimant: uuid::Uuid| {
        let running = &running;
        async move {
            let claimed: serde_json::Value = running
                .post(
                    "/v1/update/rollback-notice/claim",
                    json!({ "notice": notice, "claimant": claimant }),
                )
                .await;
            claimed["claimed"].as_bool().unwrap()
        }
    };
    assert!(claim(first).await);
    assert!(!claim(second).await, "another Client run is not given it");
    assert!(
        claim(first).await,
        "the run given it, claiming again, is told it was"
    );
    assert_eq!(running.update().await.rollback_notice, None);
    running.stop().await;
    let restarted = spawn_in(
        &dirs,
        "updates-rollback",
        access(&releases, &[&key], dirs.install.path()),
    )
    .await;
    assert_eq!(
        restarted.update().await.rollback_notice,
        None,
        "claimed once and for all"
    );
    restarted.stop().await;
}

// ── The event stream ────────────────────────────────────────────────────────

type Events = std::pin::Pin<
    Box<
        dyn futures_util::Stream<
                Item = Result<
                    shaman_client::sse::Event,
                    shaman_client::sse::EventStreamError<reqwest::Error>,
                >,
            > + Send,
    >,
>;

impl Running {
    async fn open_events(&self) -> Events {
        let response = self.request(Method::GET, "/v1/events", None).await;
        assert!(response.status().is_success());
        Box::pin(response.bytes_stream().eventsource())
    }
}

async fn next_update_status(events: &mut Events) -> UpdateSnapshot {
    loop {
        let event = timeout(PROGRESS_DEADLINE, events.next())
            .await
            .expect("an update_status event arrives")
            .expect("the stream stays open")
            .expect("the stream reads");
        if event.event == UPDATE_STATUS_EVENT {
            return serde_json::from_str(&event.data).expect("decode update_status");
        }
    }
}

#[tokio::test]
async fn clients_hear_each_change_and_a_download_is_told_in_steps() {
    let releases = ReleaseServer::start().await;
    let key = signing_key();
    let mut large = ReleaseShape::new("0.2.0");
    // Megabytes of incompressible-enough bytes, which arrive in many chunks.
    let filler: Vec<u8> = (0..4 * 1024 * 1024u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    large.archive_bytes = bare_archive(&filler);
    let release = large.signed_by(&[&key]);
    releases.publish(&release);
    let dirs = Dirs::new();
    let mut posed = access(&releases, &[&key], dirs.install.path());
    posed.timings.progress_interval = Duration::from_secs(60 * 60);
    let running = spawn_in(&dirs, "updates-events", posed).await;
    let mut events = running.open_events().await;
    running.check().await;
    let mut downloading = 0;
    loop {
        let snapshot = next_update_status(&mut events).await;
        match snapshot.state {
            UpdateState::Downloading { .. } => downloading += 1,
            UpdateState::Ready { .. } => break,
            UpdateState::Failed { .. } => panic!("the stage failed: {snapshot:?}"),
            _ => {}
        }
    }
    assert!(downloading >= 1, "the download was told as it went");
    assert!(
        downloading <= 22,
        "the download was told in twentieths, not chunk by chunk: {downloading} times"
    );
    running.stop().await;
}
