//! Applying an update through the real binary, end to end (ADR-0100): a Server installed as build v1 stages v2 from a
//! release server of the test's own, and its apply helper — the installed v1 — stops it, holds the Channel's election,
//! copies the Session database aside, swaps the install, and either commits at v2's `/health` or rolls all of it back.
//!
//! v1 is the tested `shaman` and v2 a copy of it patched to another build identity, as is the desktop app's stand-in;
//! `SHAMAN_TEST_UPDATE_CONFIG` tells each the version it reports, the part it plays and how it fails. Installs live
//! beneath Cargo's own temporary directory, which lasts as an install's place must, and everything launched against a
//! test's state directory is taken down with it.

use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    extract::{Path as AxumPath, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use bytes::Bytes;
use serde_json::json;
use shaman::{
    build_identity,
    managed_client::{ManagedClientConfig, ServerStatus, server_status, start_server},
    protocol::{
        Health, RuntimeDescriptor,
        update::{
            APPLY_JOURNAL_FILE, ApplyJournal, ApplyPhase, ApplyUpdateRequest, InstallKind,
            JournalReplacement, RollbackNoticeClaim, UpdateSnapshot, UpdateState,
        },
    },
    updater::{ApplyHandoff, TARGET_TRIPLE},
};
use shaman_release_manifest::{
    ArchiveKind, Artifact, Artifacts, FileRef, Manifest, RelativeFilename, ReleaseNoteEntry,
    ReleaseNotes, Sha256, SignatureEnvelope, SigningKey, Version, to_document,
};
use tokio::time::{Instant, sleep, timeout};

use crate::support::{
    PROGRESS_DEADLINE,
    detached_servers::{DetachedServers, isolated_command},
    loopback_client,
};

#[path = "apply_update/tui_handoff.rs"]
mod tui_handoff;

const CHANNEL: &str = "e2e";
const V1: &str = "0.1.0";
const V2: &str = "0.2.0";
/// How long an apply, from asking for it to the new Server being ready, is waited on.
const APPLY_DEADLINE: Duration = Duration::from_secs(120);
/// A variable of the v1 Server's environment that its successor must be launched with.
const SHELL_MARK: (&str, &str) = ("SHAMAN_E2E_SHELL_MARK", "carried-from-the-old-server");

#[path = "update_command.rs"]
mod update_command;

// ── Binaries ────────────────────────────────────────────────────────────────

/// The 16 bytes of the build marker the executable at `path` carries.
fn marker(path: &Path) -> [u8; 16] {
    let identity = build_identity::for_executable(path).unwrap();
    let hex = identity
        .strip_prefix("shaman-build-v1:")
        .expect("the tested shaman carries a build marker");
    *uuid::Uuid::parse_str(hex).unwrap().as_bytes()
}

/// The hex of the build marker the executable at `path` carries, as the test override names binaries by.
fn identity_hex(path: &Path) -> String {
    let identity = build_identity::for_executable(path).unwrap();
    identity
        .strip_prefix("shaman-build-v1:")
        .unwrap_or(&identity)
        .to_owned()
}

/// The tested `shaman`, as build v1.
fn original() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_shaman"))
}

/// The build-scoped cache directory under Cargo's temporary directory holding patched binaries
/// and pre-built release archives for the current `shaman` build.
fn build_cache_dir() -> (PathBuf, [u8; 16]) {
    let original = original();
    let id = marker(&original);
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("apply-update")
        .join(uuid::Uuid::from_bytes(id).simple().to_string());
    (directory, id)
}

/// Runs `work` under an exclusive lock file inside `directory` so parallel test processes
/// populate each cached binary or archive once instead of racing to write hundreds of megabytes.
fn with_cache_lock<T>(directory: &Path, work: impl FnOnce() -> T) -> T {
    forget_other_builds(directory.parent().unwrap(), directory);
    std::fs::create_dir_all(directory).unwrap();
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(".cache.lock"))
        .unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    let result = work();
    let _ = fs2::FileExt::unlock(&lock);
    result
}

/// Finds the byte offset of `needle` (`b"SHAMAN_BUILD_ID1" + id`) inside `bytes`.
/// Checks 8-byte aligned positions first (static `[u8; 32]` markers are linker-aligned in
/// practice), avoiding a slow byte-by-byte `.windows()` scan over a multi-hundred-MB debug
/// binary while keeping an unaligned fallback.
fn find_marker(bytes: &[u8], needle: &[u8]) -> usize {
    let prefix = u64::from_ne_bytes(needle[..8].try_into().unwrap());
    let limit = bytes.len().saturating_sub(needle.len());
    let mut offset = 0;
    while offset <= limit {
        let word = u64::from_ne_bytes(bytes[offset..offset + 8].try_into().unwrap());
        if word == prefix && &bytes[offset..offset + needle.len()] == needle {
            return offset;
        }
        offset += 8;
    }
    bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("the build marker is in the binary")
}

/// A copy of the tested `shaman` with another build marker, made once for every test of this build and kept beneath
/// Cargo's temporary directory: `variant` tells the copies apart. Re-signed on macOS, where a patched binary's
/// signature no longer holds.
fn patched(variant: u8) -> PathBuf {
    let (directory, mut id) = build_cache_dir();
    let path = directory.join(format!("{variant}{}", std::env::consts::EXE_SUFFIX));
    if path.is_file() {
        return path;
    }
    with_cache_lock(&directory, || {
        if path.is_file() {
            return path.clone();
        }
        let mut bytes = std::fs::read(original()).unwrap();
        let mut needle = b"SHAMAN_BUILD_ID1".to_vec();
        needle.extend_from_slice(&id);
        let at = find_marker(&bytes, &needle);
        for byte in &mut id {
            *byte ^= variant;
        }
        bytes[at + 16..at + 32].copy_from_slice(&id);
        let partial = directory.join(format!(".{variant}.{}", std::process::id()));
        std::fs::write(&partial, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(target_os = "macos")]
        {
            let signed = std::process::Command::new("codesign")
                .args(["--force", "--sign", "-"])
                .arg(&partial)
                .output()
                .unwrap();
            assert!(signed.status.success(), "{signed:?}");
        }
        if std::fs::rename(&partial, &path).is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        path
    })
}

/// Removes from `cache` the copies made for every build but the one `current` holds.
fn forget_other_builds(cache: &Path, current: &Path) {
    for entry in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        if entry.path() != current {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// How old a test's own directory beneath Cargo's temporary directory must be to be taken for one a killed test run
/// left: far older than any test runs.
const ABANDONED_AFTER: Duration = Duration::from_secs(2 * 60 * 60);

/// Removes the directories tests of this file made that a killed run left behind, which their guards never removed.
fn sweep_abandoned_rigs() {
    let now = std::time::SystemTime::now();
    for entry in std::fs::read_dir(env!("CARGO_TARGET_TMPDIR"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let abandoned = entry
            .file_name()
            .to_string_lossy()
            .starts_with("apply-update-")
            && entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > ABANDONED_AFTER);
        if abandoned {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn v2() -> PathBuf {
    patched(2)
}

fn standin_v1() -> PathBuf {
    patched(3)
}

fn standin_v2() -> PathBuf {
    patched(4)
}

/// Puts the binary at `from` at `to`: linked where the disk allows, which an update's renames never change, and
/// copied otherwise.
fn place(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    if std::fs::hard_link(from, to).is_err() {
        std::fs::copy(from, to).unwrap();
    }
}

/// Copies the binary at `from` to `to`, never linking it: a desktop app is found by the path its process runs, which
/// macOS reports of one file as whichever of its links was looked up last, so a stand-in linked into two tests' installs
/// would be taken by each for its own.
fn copy_in(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::copy(from, to).unwrap();
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

// ── The release server ──────────────────────────────────────────────────────

#[derive(Clone)]
enum ServedAsset {
    Bytes(Bytes),
    File(PathBuf),
}

struct CachedArchive {
    asset: ServedAsset,
    sha256: Sha256,
    size: u64,
}

struct Releases {
    base_url: String,
    latest: Arc<Mutex<Option<String>>>,
    assets: Arc<Mutex<HashMap<String, ServedAsset>>>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

type Served = (
    Arc<Mutex<Option<String>>>,
    Arc<Mutex<HashMap<String, ServedAsset>>>,
    String,
);

impl Releases {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let latest = Arc::new(Mutex::new(None));
        let assets = Arc::new(Mutex::new(HashMap::new()));
        let router = Router::new()
            .route("/releases/latest", any(latest_release))
            .route("/releases/download/{tag}/{file}", get(asset))
            .with_state((latest.clone(), assets.clone(), base_url.clone()));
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
            latest,
            assets,
            _stop: stop,
        }
    }

    /// Publishes `version`, signed by `key`, carrying `archive` for this target as an install of `kind` takes it.
    fn publish(&self, version: &str, key: &SigningKey, kind: InstallKind, archive: CachedArchive) {
        let version: Version = version.parse().unwrap();
        let tag = version.tag();
        let (filename, archive_kind) = archive_name(kind, &tag);
        let notes = to_document(&ReleaseNotes {
            schema_version: 1,
            product: "shaman".to_owned(),
            track: "stable".to_owned(),
            releases: vec![ReleaseNoteEntry {
                version,
                tag: tag.clone(),
                published_at: "2026-12-04T15:00:00Z".to_owned(),
                markdown: "### Features\n- an update".to_owned(),
            }],
        });
        let pin = |filename: &str, bytes: &[u8]| FileRef {
            filename: RelativeFilename::new(filename).unwrap(),
            sha256: Sha256::of(bytes),
            size: bytes.len() as u64,
        };
        let mut artifacts = Artifacts::default();
        let artifact = Artifact {
            file: FileRef {
                filename: RelativeFilename::new(&filename).unwrap(),
                sha256: archive.sha256,
                size: archive.size,
            },
            archive: archive_kind,
        };
        match kind {
            InstallKind::Bare => artifacts.bare.insert(TARGET_TRIPLE.to_owned(), artifact),
            InstallKind::Desktop => artifacts.desktop.insert(TARGET_TRIPLE.to_owned(), artifact),
        };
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
        let mut assets = self.assets.lock().unwrap();
        for (name, asset) in [
            (
                "manifest.json".to_owned(),
                ServedAsset::Bytes(Bytes::from(manifest)),
            ),
            (
                "manifest.json.sig".to_owned(),
                ServedAsset::Bytes(Bytes::from(signatures)),
            ),
            (
                "release-notes.json".to_owned(),
                ServedAsset::Bytes(Bytes::from(notes)),
            ),
            (filename, archive.asset),
        ] {
            assets.insert(format!("{tag}/{name}"), asset);
        }
        *self.latest.lock().unwrap() = Some(tag);
    }
}

async fn latest_release(State((latest, _, base)): State<Served>) -> Response {
    match latest.lock().unwrap().clone() {
        Some(tag) => (
            StatusCode::FOUND,
            [(header::LOCATION, format!("{base}/releases/tag/{tag}"))],
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn asset(
    State((_, assets, _)): State<Served>,
    AxumPath((tag, file)): AxumPath<(String, String)>,
) -> Response {
    let found = assets
        .lock()
        .unwrap()
        .get(&format!("{tag}/{file}"))
        .cloned();
    match found {
        Some(ServedAsset::Bytes(bytes)) => bytes.into_response(),
        Some(ServedAsset::File(path)) => match tokio::fs::File::open(&path).await {
            Ok(file) => {
                let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
                let stream = futures_util::stream::unfold(file, |mut file| async move {
                    use tokio::io::AsyncReadExt;
                    let mut buf = vec![0u8; 256 * 1024];
                    match file.read(&mut buf).await {
                        Ok(0) => None,
                        Ok(n) => {
                            buf.truncate(n);
                            Some((Ok::<_, std::io::Error>(Bytes::from(buf)), file))
                        }
                        Err(err) => Some((Err(err), file)),
                    }
                });
                (
                    [(header::CONTENT_LENGTH, len.to_string())],
                    axum::body::Body::from_stream(stream),
                )
                    .into_response()
            }
            Err(_) => StatusCode::NOT_FOUND.into_response(),
        },
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The archive a release carries for an install of `kind` on this platform, as CI packages it, and its kind.
fn archive_name(kind: InstallKind, tag: &str) -> (String, ArchiveKind) {
    let zip = cfg!(windows) || (cfg!(target_os = "macos") && kind == InstallKind::Desktop);
    let (stem, kind) = match kind {
        InstallKind::Bare => (
            "shaman",
            if zip {
                ArchiveKind::Zip
            } else {
                ArchiveKind::TarGz
            },
        ),
        InstallKind::Desktop => (
            "shaman-desktop",
            if zip {
                ArchiveKind::Zip
            } else {
                ArchiveKind::TarGz
            },
        ),
    };
    let extension = if kind == ArchiveKind::Zip {
        "zip"
    } else {
        "tar.gz"
    };
    (format!("{stem}-{tag}-{TARGET_TRIPLE}.{extension}"), kind)
}

/// An archive of `files` — each a path within it, the file it holds, and whether it is executable — stored rather
/// than compressed, so a test spends no time compressing a binary.
#[cfg_attr(windows, allow(dead_code))]
fn archive(kind: ArchiveKind, files: &[(String, Vec<u8>, bool)]) -> Bytes {
    let mut bytes = Vec::new();
    match kind {
        ArchiveKind::TarGz => {
            let encoder = flate2::write::GzEncoder::new(&mut bytes, flate2::Compression::none());
            let mut builder = tar::Builder::new(encoder);
            for (name, contents, executable) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(contents.len() as u64);
                header.set_mode(if *executable { 0o755 } else { 0o644 });
                header.set_cksum();
                builder
                    .append_data(&mut header, name, contents.as_slice())
                    .unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap();
        }
        ArchiveKind::Zip => {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
            for (name, contents, executable) in files {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored)
                    .unix_permissions(if *executable { 0o755 } else { 0o644 })
                    .large_file(false);
                writer.start_file(name.as_str(), options).unwrap();
                writer.write_all(contents).unwrap();
            }
            writer.finish().unwrap();
        }
    }
    Bytes::from(bytes)
}

// ── The rig ─────────────────────────────────────────────────────────────────

/// How a test's v2 fails, and how its stand-in desktop app behaves.
#[derive(Clone, Copy, Default)]
struct Faults {
    v2: Option<&'static str>,
    standin_refuses_close: bool,
    /// How long an apply waits on the new Server, in milliseconds; 30 s unless set.
    health_timeout_ms: Option<u64>,
    /// How long an apply waits on the desktop app once asked to close, in milliseconds; 30 s unless set.
    desktop_close_wait_ms: Option<u64>,
    /// The faults the apply helper meets on its disk.
    apply_faults: &'static [&'static str],
    /// Whether the Server, and so its helper, knows no graphical session at all.
    headless: bool,
    /// Publishes a tiny valid archive carrying placeholder payloads instead of full debug
    /// binaries, for tests that stage or check a release without ever executing v2. The stager runs
    /// the `shaman` it carries, a script, so Windows publishes the full binaries all the same.
    lightweight_v2: bool,
}

/// An install of v1 of `kind`, a release server publishing v2 for it, and the Channel's state directory.
struct Rig {
    servers: DetachedServers,
    root: tempfile::TempDir,
    kind: InstallKind,
    /// The binary, or the app bundle or directory, an update replaces.
    install: PathBuf,
    config_file: PathBuf,
    home: PathBuf,
    headless: bool,
    _releases: Releases,
}

impl Rig {
    async fn new(kind: InstallKind, faults: Faults) -> Self {
        let lightweight_v2 = faults.lightweight_v2 && cfg!(unix);
        std::fs::create_dir_all(env!("CARGO_TARGET_TMPDIR")).unwrap();
        sweep_abandoned_rigs();
        // Removed as the rig is dropped, after `servers` has taken down everything launched from it.
        let root = tempfile::Builder::new()
            .prefix("apply-update-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        // Each server stages whole executables. Keep them beside the install so parallel updates
        // don't fill the RAM disk used for ordinary test state.
        let servers = DetachedServers::with_state_dir(tempfile::tempdir_in(root.path()).unwrap());
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let install_dir = root.path().join("install");
        let install = match kind {
            InstallKind::Bare => {
                let path = install_dir.join(exe("shaman"));
                place(&original(), &path);
                path
            }
            InstallKind::Desktop => {
                let target = desktop_target(&install_dir);
                let [(shaman, shaman_binary), (desktop, desktop_binary)] =
                    <[_; 2]>::try_from(desktop_layout(&original(), &standin_v1())).unwrap();
                place(&shaman_binary, &target.join(shaman));
                copy_in(&desktop_binary, &target.join(desktop));
                write_desktop_extras(&target);
                target
            }
        };
        let key = SigningKey::generate().unwrap().0;
        let releases = Releases::start().await;
        let config_file = root.path().join("update-config.json");
        let mut binaries = serde_json::Map::new();
        binaries.insert(identity_hex(&original()), json!({ "version": V1 }));
        if !lightweight_v2 {
            binaries.insert(
                identity_hex(&v2()),
                json!({ "version": V2, "fault_mode": faults.v2.unwrap_or("healthy") }),
            );
        }
        if kind == InstallKind::Desktop {
            binaries.insert(
                identity_hex(&standin_v1()),
                json!({
                    "version": V1,
                    "role": "standin_desktop",
                    "fault_mode": if faults.standin_refuses_close { "refuse_close" } else { "healthy" },
                }),
            );
            if !lightweight_v2 {
                binaries.insert(
                    identity_hex(&standin_v2()),
                    json!({ "version": V2, "role": "standin_desktop" }),
                );
            }
        }
        let config = json!({
            "base_url": releases.base_url,
            "trusted_keys_hex": [key.trusted_key().public_key_hex()],
            "allow_non_release_channel": true,
            "timings_ms": {
                "initial_check": 10,
                "poll": 3_600_000,
                "backoff_base": 20,
                "health_timeout": faults.health_timeout_ms.unwrap_or(30_000),
                "stop_timeout": 30_000,
                // The stand-in never closes of itself, and is asked at once; once asked, it is waited on only until
                // it closes.
                "desktop_exit_wait": 0,
                "desktop_close_wait": faults.desktop_close_wait_ms.unwrap_or(30_000),
                "desktop_quit_script_timeout": 10_000,
            },
            "default_version": V1,
            "binaries": binaries,
            "apply_faults": faults.apply_faults,
        });
        std::fs::write(&config_file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
        let published = if lightweight_v2 {
            lightweight_release_archive(kind)
        } else {
            cached_release_archive(kind)
        };
        releases.publish(V2, &key, kind, published);
        Self {
            servers,
            root,
            kind,
            install,
            config_file,
            home,
            headless: faults.headless,
            _releases: releases,
        }
    }

    /// The installed `shaman`, which the Server runs from.
    fn installed_shaman(&self) -> PathBuf {
        installed_shaman(self.kind, &self.install)
    }

    fn installed_desktop(&self) -> PathBuf {
        match self.kind {
            InstallKind::Desktop if cfg!(target_os = "macos") => {
                self.install.join("Contents/MacOS/shaman-desktop")
            }
            _ => self.install.join(exe("shaman-desktop")),
        }
    }

    /// The Channel's client, launching the installed `shaman` with the override, a home of the test's own, and a
    /// variable its successor must carry.
    fn config(&self) -> ManagedClientConfig {
        let config = self
            .servers
            .client_config(CHANNEL)
            .with_server_executable(self.installed_shaman())
            .with_server_env("SHAMAN_TEST_UPDATE_CONFIG", &self.config_file)
            .with_server_env("SHAMAN_IDENTITY_STORE", "file")
            .with_server_env("HOME", &self.home)
            .with_server_env("XDG_DATA_HOME", self.home.join(".local/share"))
            .with_server_env(SHELL_MARK.0, SHELL_MARK.1)
            // Handed on to the helper and to every desktop app it opens, so the test takes them down too.
            .with_server_env("SHAMAN_STATE_DIR", self.servers.state_dir())
            .with_startup_timeout(PROGRESS_DEADLINE);
        if self.headless {
            config
                .with_server_env("DISPLAY", "")
                .with_server_env("WAYLAND_DISPLAY", "")
        } else {
            config
        }
    }

    fn data_dir(&self) -> PathBuf {
        self.config().data_dir().to_path_buf()
    }

    fn updates_dir(&self) -> PathBuf {
        self.data_dir().join("updates")
    }

    fn markers(&self) -> PathBuf {
        self.root.path().join("standin-desktop")
    }

    fn descriptor(&self) -> RuntimeDescriptor {
        crate::support::read_runtime_descriptor(self.config().runtime().descriptor_path())
    }

    async fn update(&self) -> UpdateSnapshot {
        let descriptor = self.descriptor();
        loopback_client()
            .get(format!("{}/v1/update", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// Starts v1, and waits for it to have staged v2.
    async fn start_and_stage(&self) -> Health {
        let health = start_server(&self.config()).await.expect("v1 starts");
        let deadline = Instant::now() + APPLY_DEADLINE;
        loop {
            let snapshot = self.update().await;
            match &snapshot.state {
                UpdateState::Ready { release, .. } => {
                    assert_eq!(release.version, V2);
                    return health;
                }
                UpdateState::Failed { message, .. } if Instant::now() >= deadline => {
                    panic!("v2 never staged: {message}")
                }
                state => assert!(Instant::now() < deadline, "v2 never staged: {state:?}"),
            }
            sleep(Duration::from_millis(25)).await;
        }
    }

    /// Asks the Server to apply the staged update, the graphical session being `gui_env`.
    async fn apply(&self, gui_env: HashMap<String, String>) {
        let descriptor = self.descriptor();
        let response = loopback_client()
            .post(format!("{}/v1/update/apply", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&ApplyUpdateRequest {
                caller_spawn: false,
                gui_env,
            })
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{response:?}");
    }

    /// Waits for a Server other than `replaced` to be ready for the Channel as the build the installed `shaman` is,
    /// once that is `identity`.
    async fn ready_as(&self, identity: &str, replaced: &Health) -> Health {
        let config = self.config();
        let deadline = Instant::now() + APPLY_DEADLINE;
        loop {
            let installed = build_identity::for_executable(self.installed_shaman()).ok();
            if let Ok(ServerStatus::Ready(health)) = server_status(&config).await
                && health.identity.instance_id != replaced.identity.instance_id
                && health.identity.build_identity == identity
                && installed.as_deref() == Some(identity)
            {
                return health;
            }
            assert!(
                Instant::now() < deadline,
                "never ready as {identity}; installed is {installed:?}; update log:\n{}",
                self.update_log()
            );
            sleep(Duration::from_millis(25)).await;
        }
    }

    /// Waits for the apply helper to have finished: its journal gone and its lock let go.
    async fn helper_finished(&self) {
        let deadline = Instant::now() + APPLY_DEADLINE;
        loop {
            let journal = self.updates_dir().join(APPLY_JOURNAL_FILE);
            let locked = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.updates_dir().join("apply.lock"))
                .map(|lock| fs2::FileExt::try_lock_exclusive(&lock).is_err())
                .unwrap_or(false);
            if !journal.exists() && !locked {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the helper never finished:\n{}",
                self.update_log()
            );
            sleep(Duration::from_millis(25)).await;
        }
    }

    /// Every Log in the Channel's state directory, each headed by its name.
    fn logs(&self) -> String {
        std::fs::read_dir(self.config().state_dir().join("log"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| {
                format!(
                    "== {}\n{}",
                    entry.file_name().to_string_lossy(),
                    std::fs::read_to_string(entry.path()).unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// How many Logs whose names hold `role` there are.
    fn logs_of(&self, role: &str) -> usize {
        std::fs::read_dir(self.config().state_dir().join("log"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(role))
            .count()
    }

    /// Waits for a Log whose name holds `role` to say `said`.
    async fn until_logged(&self, what: &str, role: &str, said: &str) {
        let deadline = Instant::now() + APPLY_DEADLINE;
        loop {
            let logged = std::fs::read_dir(self.config().state_dir().join("log"))
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().contains(role))
                .any(|entry| {
                    std::fs::read_to_string(entry.path()).is_ok_and(|text| text.contains(said))
                });
            if logged {
                return;
            }
            assert!(Instant::now() < deadline, "never {what}:\n{}", self.logs());
            sleep(Duration::from_millis(10)).await;
        }
    }

    fn update_log(&self) -> String {
        std::fs::read_to_string(self.config().state_dir().join("update.log")).unwrap_or_default()
    }

    /// Starts the installed desktop app's stand-in, as its user opened it; collected as it exits, as the process that
    /// opened an app collects it.
    fn open_desktop(&self) -> Opened {
        let mut command = isolated_command(self.installed_desktop(), &self.home);
        command
            .env("SHAMAN_TEST_UPDATE_CONFIG", &self.config_file)
            // Named for the state directory, so it is taken down with the test however it ends.
            .arg(self.servers.state_dir())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = command.kill_on_drop(false).spawn().unwrap();
        let pid = child.id().unwrap();
        let (exited, exit) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = exited.send(child.wait().await);
        });
        Opened { pid, exit }
    }

    /// The stand-in desktop apps started so far, by pid, with the build each started as.
    fn desktops_started(&self) -> Vec<(u32, String)> {
        std::fs::read_dir(self.markers())
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let pid = name.strip_suffix(".started")?.parse().ok()?;
                Some((pid, std::fs::read_to_string(entry.path()).ok()?))
            })
            .collect()
    }

    fn desktop_closed(&self, pid: u32) -> bool {
        self.markers().join(format!("{pid}.closed")).exists()
    }

    /// Waits for `holds` of the stand-ins.
    async fn until_desktops(&self, what: &str, holds: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + APPLY_DEADLINE;
        while !holds(self) {
            assert!(
                Instant::now() < deadline,
                "never {what}: {:?}; update log:\n{}",
                self.desktops_started(),
                self.update_log()
            );
            sleep(Duration::from_millis(25)).await;
        }
    }

    /// The hidden files left beside the install.
    fn leftovers(&self) -> Vec<String> {
        let directory = match self.kind {
            InstallKind::Desktop if !cfg!(target_os = "macos") => self.install.clone(),
            _ => self.install.parent().unwrap().to_path_buf(),
        };
        std::fs::read_dir(directory)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.'))
            .collect()
    }
}

/// A stand-in desktop app the test opened, collected by a task of its own as it exits.
struct Opened {
    pid: u32,
    exit: tokio::sync::oneshot::Receiver<std::io::Result<std::process::ExitStatus>>,
}

impl Opened {
    fn has_exited(&mut self) -> bool {
        !matches!(
            self.exit.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        )
    }

    fn kill(&self) {
        let mut system = sysinfo::System::new().unwrap();
        let pid = sysinfo::Pid::from_u32(self.pid);
        system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        if let Some(process) = system.process(pid) {
            process.kill();
        }
    }
}

fn installed_shaman(kind: InstallKind, install: &Path) -> PathBuf {
    match kind {
        InstallKind::Bare => install.to_path_buf(),
        InstallKind::Desktop if cfg!(target_os = "macos") => {
            install.join("Contents/Helpers/shaman")
        }
        InstallKind::Desktop => install.join(exe("shaman")),
    }
}

/// What a desktop install replaces in `directory`: the app bundle on macOS, the directory itself elsewhere.
fn desktop_target(directory: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        directory.join("Shaman.app")
    } else {
        directory.to_path_buf()
    }
}

/// Where a desktop install's `shaman` and app go within what is replaced, and which binary each is.
fn desktop_layout(shaman: &Path, desktop: &Path) -> Vec<(String, PathBuf)> {
    if cfg!(target_os = "macos") {
        vec![
            ("Contents/Helpers/shaman".to_owned(), shaman.to_path_buf()),
            (
                "Contents/MacOS/shaman-desktop".to_owned(),
                desktop.to_path_buf(),
            ),
        ]
    } else {
        vec![
            (exe("shaman"), shaman.to_path_buf()),
            (exe("shaman-desktop"), desktop.to_path_buf()),
        ]
    }
}

/// The macOS app's `Info.plist`, under an identifier of the test's own so nothing addressed to the real app reaches
/// its stand-in, nor anything addressed to the stand-in the real app.
const INFO_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>shaman-desktop</string>
<key>CFBundleIdentifier</key><string>ai.shaman.desktop.apply-update-test</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleName</key><string>Shaman</string>
</dict></plist>
"#;

/// What a desktop install carries besides its binaries: the macOS bundle's `Info.plist`, Windows's icon.
fn write_desktop_extras(target: &Path) {
    if cfg!(target_os = "macos") {
        std::fs::write(target.join("Contents/Info.plist"), INFO_PLIST).unwrap();
    } else if cfg!(windows) {
        std::fs::write(target.join("app-icon-256.png"), b"old icon").unwrap();
    }
}

/// A tiny valid release archive for tests that check or stage v2 without ever executing it beyond
/// the stager's `shaman --version` smoke check, which runs a script here, as Unix alone can.
fn lightweight_release_archive(kind: InstallKind) -> CachedArchive {
    let (_, archive_kind) = archive_name(kind, "v0.2.0");
    let smoke_shaman = format!("#!/bin/sh\nprintf 'shaman {V2}\\n'\n").into_bytes();
    let files = match kind {
        InstallKind::Bare => vec![(
            format!("shaman-v0.2.0/{}", exe("shaman")),
            smoke_shaman,
            true,
        )],
        InstallKind::Desktop => {
            let root = if cfg!(target_os = "macos") {
                "Shaman.app".to_owned()
            } else {
                "shaman-desktop-v0.2.0".to_owned()
            };
            let mut files: Vec<_> = desktop_layout(Path::new("shaman"), Path::new("desktop"))
                .into_iter()
                .map(|(name, source)| {
                    let payload = if source == Path::new("shaman") {
                        smoke_shaman.clone()
                    } else {
                        b"placeholder-v2".to_vec()
                    };
                    (format!("{root}/{name}"), payload, true)
                })
                .collect();
            if cfg!(target_os = "macos") {
                files.push((
                    format!("{root}/Contents/Info.plist"),
                    INFO_PLIST.into(),
                    false,
                ));
            }
            files
        }
    };
    let bytes = archive(archive_kind, &files);
    let sha256 = Sha256::of(&bytes);
    let size = bytes.len() as u64;
    CachedArchive {
        asset: ServedAsset::Bytes(bytes),
        sha256,
        size,
    }
}

/// Writes `entries` (each either a file path on disk or inline bytes) directly into an archive at
/// `destination` without buffering multi-hundred-MB binaries in memory.
enum ArchiveEntry {
    File(PathBuf),
    Inline(Vec<u8>),
}

fn write_archive_to_file(
    destination: &Path,
    kind: ArchiveKind,
    files: &[(String, ArchiveEntry, bool)],
) {
    let out = std::fs::File::create(destination).unwrap();
    match kind {
        ArchiveKind::TarGz => {
            let buffered = std::io::BufWriter::with_capacity(256 * 1024, out);
            let encoder = flate2::write::GzEncoder::new(buffered, flate2::Compression::none());
            let mut builder = tar::Builder::new(encoder);
            for (name, entry, executable) in files {
                let mut header = tar::Header::new_gnu();
                header.set_mode(if *executable { 0o755 } else { 0o644 });
                match entry {
                    ArchiveEntry::File(path) => {
                        let mut file = std::fs::File::open(path).unwrap();
                        header.set_size(file.metadata().unwrap().len());
                        header.set_cksum();
                        builder.append_data(&mut header, name, &mut file).unwrap();
                    }
                    ArchiveEntry::Inline(bytes) => {
                        header.set_size(bytes.len() as u64);
                        header.set_cksum();
                        builder
                            .append_data(&mut header, name, bytes.as_slice())
                            .unwrap();
                    }
                }
            }
            let buffered = builder.into_inner().unwrap().finish().unwrap();
            buffered.into_inner().unwrap().flush().unwrap();
        }
        ArchiveKind::Zip => {
            let mut writer =
                zip::ZipWriter::new(std::io::BufWriter::with_capacity(256 * 1024, out));
            for (name, entry, executable) in files {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored)
                    .unix_permissions(if *executable { 0o755 } else { 0o644 })
                    .large_file(false);
                writer.start_file(name.as_str(), options).unwrap();
                match entry {
                    ArchiveEntry::File(path) => {
                        let mut file = std::fs::File::open(path).unwrap();
                        std::io::copy(&mut file, &mut writer).unwrap();
                    }
                    ArchiveEntry::Inline(bytes) => {
                        writer.write_all(bytes).unwrap();
                    }
                }
            }
            writer
                .finish()
                .unwrap()
                .into_inner()
                .unwrap()
                .flush()
                .unwrap();
        }
    }
}

/// The v2 release's archive for an install of `kind` on this platform, built and hashed once per
/// build under Cargo's temporary directory and shared across tests.
fn cached_release_archive(kind: InstallKind) -> CachedArchive {
    let (directory, _) = build_cache_dir();
    let (filename, archive_kind) = archive_name(kind, "v0.2.0");
    let archive_path = directory.join(&filename);
    let sha_path = directory.join(format!("{filename}.sha256"));
    let try_load = || -> Option<CachedArchive> {
        let hex = std::fs::read_to_string(&sha_path).ok()?;
        let sha256 = Sha256::parse(hex.trim())?;
        let size = std::fs::metadata(&archive_path).ok()?.len();
        Some(CachedArchive {
            asset: ServedAsset::File(archive_path.clone()),
            sha256,
            size,
        })
    };
    if let Some(cached) = try_load() {
        return cached;
    }
    // Prepare the patched binaries outside the archive build lock's critical work (patched()
    // acquires the same cache lock, so invoke it before locking to avoid recursive lock deadlock).
    let v2_path = v2();
    let standin_v2_path = (kind == InstallKind::Desktop).then(standin_v2);
    with_cache_lock(&directory, || {
        if let Some(cached) = try_load() {
            return cached;
        }
        let entries = release_archive_entries(kind, &v2_path, standin_v2_path.as_deref());
        let partial_archive = directory.join(format!(".{filename}.{}", std::process::id()));
        write_archive_to_file(&partial_archive, archive_kind, &entries);
        let (sha256, size) = Sha256::of_file(&partial_archive).unwrap();
        if std::fs::rename(&partial_archive, &archive_path).is_err() {
            let _ = std::fs::remove_file(&partial_archive);
        }
        let partial_sha = directory.join(format!(".{filename}.sha256.{}", std::process::id()));
        std::fs::write(&partial_sha, format!("{sha256}\n")).unwrap();
        if std::fs::rename(&partial_sha, &sha_path).is_err() {
            let _ = std::fs::remove_file(&partial_sha);
        }
        CachedArchive {
            asset: ServedAsset::File(archive_path.clone()),
            sha256,
            size,
        }
    })
}

/// The entries of the v2 release's archive for an install of `kind` on this platform, as CI packages it.
fn release_archive_entries(
    kind: InstallKind,
    v2_path: &Path,
    standin_v2_path: Option<&Path>,
) -> Vec<(String, ArchiveEntry, bool)> {
    match kind {
        InstallKind::Bare => vec![(
            format!("shaman-v0.2.0/{}", exe("shaman")),
            ArchiveEntry::File(v2_path.to_path_buf()),
            true,
        )],
        InstallKind::Desktop => {
            let root = if cfg!(target_os = "macos") {
                "Shaman.app".to_owned()
            } else {
                "shaman-desktop-v0.2.0".to_owned()
            };
            let mut files: Vec<_> = desktop_layout(v2_path, standin_v2_path.unwrap())
                .into_iter()
                .map(|(name, binary)| (format!("{root}/{name}"), ArchiveEntry::File(binary), true))
                .collect();
            if cfg!(target_os = "macos") {
                files.push((
                    format!("{root}/Contents/Info.plist"),
                    ArchiveEntry::Inline(INFO_PLIST.into()),
                    false,
                ));
            } else if cfg!(windows) {
                files.push((
                    format!("{root}/app-icon-256.png"),
                    ArchiveEntry::Inline(b"new icon".to_vec()),
                    false,
                ));
            } else {
                let share = format!("{root}/share");
                files.push((
                    format!("{share}/applications/ai.shaman.desktop.desktop"),
                    ArchiveEntry::Inline(
                        b"[Desktop Entry]\nType=Application\nName=Shaman\nExec=shaman-desktop\nIcon=ai.shaman.desktop\n"
                            .to_vec(),
                    ),
                    false,
                ));
                for icon in [
                    "scalable/apps/ai.shaman.desktop.svg",
                    "48x48/apps/ai.shaman.desktop.png",
                    "256x256/apps/ai.shaman.desktop.png",
                ] {
                    files.push((
                        format!("{share}/icons/hicolor/{icon}"),
                        ArchiveEntry::Inline(b"icon".to_vec()),
                        false,
                    ));
                }
            }
            files
        }
    }
}

/// The environment of the process `pid`, as `NAME=value`.
fn environment_of(pid: u32) -> Vec<String> {
    let mut system = sysinfo::System::new().unwrap();
    let pid = sysinfo::Pid::from_u32(pid);
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        true,
        sysinfo::ProcessRefreshKind::nothing().with_environ(sysinfo::UpdateKind::Always),
    );
    system
        .process(pid)
        .map(|process| {
            process
                .environ()
                .iter()
                .map(|variable| variable.to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn carries_shell_mark(pid: u32) -> bool {
    environment_of(pid).contains(&format!("{}={}", SHELL_MARK.0, SHELL_MARK.1))
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_bare_install_is_replaced_and_its_new_server_runs_in_the_old_ones_environment() {
    let rig = Rig::new(InstallKind::Bare, Faults::default()).await;
    let old = rig.start_and_stage().await;
    assert!(
        carries_shell_mark(old.identity.pid),
        "the test's own variable reaches v1"
    );
    rig.apply(HashMap::new()).await;
    let new = rig
        .ready_as(&build_identity::for_executable(v2()).unwrap(), &old)
        .await;
    assert_ne!(new.identity.instance_id, old.identity.instance_id);
    assert!(
        carries_shell_mark(new.identity.pid),
        "v2 is launched in v1's environment"
    );
    rig.helper_finished().await;
    assert!(
        !rig.updates_dir().join("backup").exists(),
        "the database's copy is let go"
    );
    let left = rig.leftovers();
    // On Windows the helper runs from the executable it renamed aside, which waits for a later start.
    let expected: &[&str] = &[];
    if !cfg!(windows) {
        assert_eq!(left, expected, "nothing is left beside the install");
    }
    let log = rig.update_log();
    assert!(log.contains("committing the update"), "{log}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(rig.config().state_dir().join("update.log"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let snapshot = rig.update().await;
    assert_eq!(snapshot.current_version, V2);
    assert_eq!(snapshot.rollback_notice, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_desktop_install_is_replaced_and_its_app_closed_and_opened_again_on_the_new_version() {
    let rig = Rig::new(InstallKind::Desktop, Faults::default()).await;
    // On macOS a link to the app's `shaman` the update leaves dangling is repaired.
    #[cfg(target_os = "macos")]
    let link = {
        let link = rig.home.join(".local/bin/shaman");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(rig.install.join("Contents/Helpers/gone"), &link).unwrap();
        link
    };
    let old = rig.start_and_stage().await;
    // The staged bundle carries an old time, so only the update refreshing it gives the installed one a new one.
    #[cfg(target_os = "macos")]
    std::fs::File::open(rig.updates_dir().join("staged/0.2.0/unpacked/Shaman.app"))
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    let mut opened = rig.open_desktop();
    rig.until_desktops("open as v1", |rig| rig.desktops_started().len() == 1)
        .await;
    let (first, _) = rig.desktops_started()[0];
    let before = std::time::SystemTime::now();
    let gui_env: HashMap<String, String> = if cfg!(target_os = "linux") {
        [("DISPLAY".to_owned(), ":e2e".to_owned())].into()
    } else {
        HashMap::new()
    };
    rig.apply(gui_env).await;
    rig.ready_as(&build_identity::for_executable(v2()).unwrap(), &old)
        .await;
    let standin_v2 = build_identity::for_executable(standin_v2()).unwrap();
    rig.until_desktops("opened again as v2", |rig| {
        rig.desktops_started()
            .iter()
            .any(|(_, identity)| *identity == standin_v2)
    })
    .await;
    assert!(
        rig.desktop_closed(first),
        "v1's app was asked to close, and did"
    );
    assert!(opened.has_exited());
    rig.helper_finished().await;
    assert_eq!(
        build_identity::for_executable(rig.installed_desktop()).unwrap(),
        standin_v2
    );
    #[cfg(target_os = "macos")]
    {
        let touched = std::fs::metadata(&rig.install).unwrap().modified().unwrap();
        assert!(
            touched >= before - Duration::from_secs(1),
            "the bundle's times are refreshed: {touched:?}"
        );
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            rig.install.join("Contents/Helpers/shaman")
        );
        assert_eq!(rig.leftovers(), Vec::<String>::new());
    }
    #[cfg(target_os = "linux")]
    {
        let entry = rig
            .home
            .join(".local/share/applications/ai.shaman.desktop.desktop");
        let text = std::fs::read_to_string(&entry).unwrap();
        let exec = format!(
            "Exec={}",
            dunce::canonicalize(&rig.install)
                .unwrap()
                .join("shaman-desktop")
                .display()
        );
        assert!(text.contains(&exec), "{text}");
        if let Ok(output) = std::process::Command::new("desktop-file-validate")
            .arg(&entry)
            .output()
        {
            assert!(output.status.success(), "{output:?}");
        }
        assert_eq!(rig.leftovers(), Vec::<String>::new());
    }
    #[cfg(windows)]
    assert_eq!(
        std::fs::read(rig.install.join("app-icon-256.png")).unwrap(),
        b"new icon"
    );
    let _ = before;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_will_not_close_is_left_open_and_never_killed() {
    let rig = Rig::new(
        InstallKind::Desktop,
        Faults {
            standin_refuses_close: true,
            desktop_close_wait_ms: Some(300),
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    let mut opened = rig.open_desktop();
    rig.until_desktops("open as v1", |rig| rig.desktops_started().len() == 1)
        .await;
    rig.apply(HashMap::new()).await;
    rig.ready_as(&build_identity::for_executable(v2()).unwrap(), &old)
        .await;
    rig.helper_finished().await;
    assert!(
        !opened.has_exited(),
        "the app that would not close still runs"
    );
    assert_eq!(
        rig.desktops_started().len(),
        1,
        "no second app was opened beside it"
    );
    assert!(
        rig.update_log().contains("would not close"),
        "{}",
        rig.update_log()
    );
    opened.kill();
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn with_no_graphical_session_the_app_is_closed_but_not_opened_again() {
    let rig = Rig::new(
        InstallKind::Desktop,
        Faults {
            headless: true,
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    let _opened = rig.open_desktop();
    rig.until_desktops("open as v1", |rig| rig.desktops_started().len() == 1)
        .await;
    let (first, _) = rig.desktops_started()[0];
    rig.apply(HashMap::new()).await;
    rig.ready_as(&build_identity::for_executable(v2()).unwrap(), &old)
        .await;
    rig.helper_finished().await;
    assert!(rig.desktop_closed(first));
    assert_eq!(
        rig.desktops_started().len(),
        1,
        "nothing was opened with no session to open it in"
    );
    assert!(
        rig.update_log().contains("no graphical session"),
        "{}",
        rig.update_log()
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_launcher_directory_that_cannot_be_written_fails_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new(InstallKind::Desktop, Faults::default()).await;
    let applications = rig.home.join(".local/share/applications");
    std::fs::create_dir_all(&applications).unwrap();
    std::fs::set_permissions(&applications, std::fs::Permissions::from_mode(0o555)).unwrap();
    let old = rig.start_and_stage().await;
    rig.apply(HashMap::new()).await;
    rig.ready_as(&build_identity::for_executable(v2()).unwrap(), &old)
        .await;
    rig.helper_finished().await;
    std::fs::set_permissions(&applications, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!applications.join("ai.shaman.desktop.desktop").exists());
    assert!(
        rig.update_log().contains("launcher was left as it was"),
        "{}",
        rig.update_log()
    );
}

/// The migrations recorded in the Session database at `data_dir`.
fn migrations(data_dir: &Path) -> Vec<String> {
    use diesel::{Connection, QueryableByName, RunQueryDsl, sql_types::Text};
    #[derive(QueryableByName)]
    struct Row {
        #[diesel(sql_type = Text)]
        version: String,
    }
    let mut connection =
        diesel::SqliteConnection::establish(data_dir.join("shaman.db").to_str().unwrap()).unwrap();
    // The running Server may be writing to it.
    diesel::sql_query("PRAGMA busy_timeout = 5000")
        .execute(&mut connection)
        .unwrap();
    diesel::sql_query("SELECT version FROM __diesel_schema_migrations")
        .load::<Row>(&mut connection)
        .unwrap()
        .into_iter()
        .map(|row| row.version)
        .collect()
}

async fn claim(rig: &Rig, notice: uuid::Uuid, claimant: uuid::Uuid) -> bool {
    let descriptor = rig.descriptor();
    loopback_client()
        .post(format!(
            "{}/v1/update/rollback-notice/claim",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .json(&json!({ "notice": notice, "claimant": claimant }))
        .send()
        .await
        .unwrap()
        .json::<RollbackNoticeClaim>()
        .await
        .unwrap()
        .claimed
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_that_migrates_and_crashes_is_rolled_back_with_the_session_database() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            v2: Some("migrate_then_crash"),
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    rig.apply(HashMap::new()).await;
    let restored = rig.ready_as(&old.identity.build_identity, &old).await;
    rig.helper_finished().await;
    assert!(
        !migrations(&rig.data_dir()).contains(&"99999999999999".to_owned()),
        "the migration v2 ran is rolled back with the database"
    );
    assert!(carries_shell_mark(restored.identity.pid));
    let snapshot = rig.update().await;
    let notice = snapshot.rollback_notice.expect("the rollback is told");
    assert_eq!(notice.attempted_version, V2);
    assert_eq!(notice.restored_version, V1);
    assert!(notice.log_path.ends_with("update.log"));
    assert!(
        !matches!(snapshot.state, UpdateState::Ready { .. }),
        "the failed release is not offered again: {:?}",
        snapshot.state
    );
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(rig.updates_dir().join("state.json")).unwrap())
            .unwrap();
    assert_eq!(stored["failed_version"], V2, "{stored}");
    assert!(
        stored["failed_reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty())
    );
    let (first, second) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    assert!(claim(&rig, notice.id, first).await);
    assert!(
        !claim(&rig, notice.id, second).await,
        "the notice is given once"
    );
    assert!(
        claim(&rig, notice.id, first).await,
        "the client given it is told so again"
    );
    assert!(
        rig.update_log().contains("rolled back"),
        "{}",
        rig.update_log()
    );
    assert_eq!(rig.leftovers(), Vec::<String>::new());
    assert!(!rig.updates_dir().join("backup").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rolled_back_desktop_update_never_closes_the_app() {
    let rig = Rig::new(
        InstallKind::Desktop,
        Faults {
            v2: Some("migrate_then_crash"),
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    let mut opened = rig.open_desktop();
    rig.until_desktops("open as v1", |rig| rig.desktops_started().len() == 1)
        .await;
    let (first, _) = rig.desktops_started()[0];
    rig.apply(HashMap::new()).await;
    rig.ready_as(&old.identity.build_identity, &old).await;
    rig.helper_finished().await;
    assert!(rig.update().await.rollback_notice.is_some());
    assert!(
        !opened.has_exited(),
        "the app stays open through a rollback"
    );
    assert!(!rig.desktop_closed(first), "and was never asked to close");
    assert_eq!(rig.desktops_started().len(), 1, "nor opened again");
    assert_eq!(
        build_identity::for_executable(rig.installed_desktop()).unwrap(),
        build_identity::for_executable(standin_v1()).unwrap(),
        "the app installed is the old one again"
    );
    opened.kill();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_copy_that_fails_stops_the_update_before_anything_is_replaced() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            apply_faults: &["snapshot_copy"],
            lightweight_v2: true,
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    rig.apply(HashMap::new()).await;
    let restarted = rig.ready_as(&old.identity.build_identity, &old).await;
    rig.helper_finished().await;
    assert!(carries_shell_mark(restarted.identity.pid));
    assert!(
        rig.update_log()
            .contains("could not copy the session database"),
        "{}",
        rig.update_log()
    );
    assert_eq!(
        build_identity::for_executable(rig.installed_shaman()).unwrap(),
        old.identity.build_identity,
        "nothing was replaced"
    );
    // The restarted Server checks as it starts, and says so until it knows.
    let snapshot = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = rig.update().await;
            if !matches!(snapshot.state, UpdateState::Checking) {
                break snapshot;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the check the Server starts with ends");
    assert_eq!(snapshot.rollback_notice, None, "nothing was rolled back");
    assert!(
        matches!(
            &snapshot.state,
            UpdateState::Ready { .. } | UpdateState::Failed { .. }
        ),
        "the staged update stands to be applied again: {snapshot:?}"
    );
    assert_eq!(rig.leftovers(), Vec::<String>::new());
    assert!(!rig.updates_dir().join("backup").exists());
    assert!(!rig.updates_dir().join(APPLY_JOURNAL_FILE).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_that_never_becomes_ready_is_rolled_back() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            v2: Some("hang_before_health"),
            health_timeout_ms: Some(1_000),
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    rig.apply(HashMap::new()).await;
    rig.ready_as(&old.identity.build_identity, &old).await;
    rig.helper_finished().await;
    let notice = rig
        .update()
        .await
        .rollback_notice
        .expect("the rollback is told");
    assert!(notice.reason.contains("not ready"), "{}", notice.reason);
    assert_eq!(
        rig.servers.servers_running(),
        1,
        "the hung server was ended"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_keeper_launches_nothing_while_the_update_holds_the_election() {
    let rig = Rig::new(InstallKind::Bare, Faults::default()).await;
    let old = rig.start_and_stage().await;
    let state_dir = rig.servers.state_dir();
    let mut keeper = isolated_command(rig.installed_shaman(), &rig.home);
    keeper
        .args(["__keep-server", "--executable"])
        .arg(rig.installed_shaman())
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--data-dir")
        .arg(state_dir)
        .args([
            "--channel",
            CHANNEL,
            "--identity-store",
            "file",
            "--look-interval-ms",
            "20",
        ])
        .arg("--env")
        .arg(format!(
            "SHAMAN_TEST_UPDATE_CONFIG={}",
            rig.config_file.display()
        ))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut keeper = keeper.spawn().unwrap();
    rig.until_logged(
        "the Keeper keeping the server",
        "-keeper-",
        "keeping the channel's server",
    )
    .await;
    rig.apply(HashMap::new()).await;
    let new = rig
        .ready_as(&build_identity::for_executable(v2()).unwrap(), &old)
        .await;
    rig.helper_finished().await;
    // A Server the Keeper launched would carry only what it was told to, not the old Server's environment.
    assert!(
        carries_shell_mark(new.identity.pid),
        "the server standing is the one the update launched"
    );
    assert!(
        keeper.try_wait().unwrap().is_none(),
        "the Keeper never took the update for a crash, which with no login start to keep would have ended it:\n{}",
        rig.logs()
    );
    assert_eq!(
        rig.logs_of("-server-"),
        2,
        "no server but v1 and v2 was ever launched:\n{}",
        rig.logs()
    );
    // The Keeper was looking all along: a crash now, which an update never is, ends it as one would have then.
    let mut system = sysinfo::System::new().unwrap();
    let pid = sysinfo::Pid::from_u32(new.identity.pid);
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).unwrap().kill();
    rig.until_logged(
        "the Keeper finding the crash",
        "-keeper-",
        "the channel's login start was removed",
    )
    .await;
    let _ = keeper.wait().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_an_apply_that_never_finished_left_is_swept_as_the_server_starts() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            lightweight_v2: true,
            ..Faults::default()
        },
    )
    .await;
    let directory = rig.install.parent().unwrap();
    let staged = directory.join(".shaman.new.dead");
    let backup = directory.join(".shaman.prev.dead");
    std::fs::write(&staged, b"half staged").unwrap();
    std::fs::write(&backup, b"set aside").unwrap();
    let updates = rig.updates_dir();
    std::fs::create_dir_all(updates.join("backup/0.1.0")).unwrap();
    std::fs::write(updates.join("backup/0.1.0/shaman.db"), b"copy").unwrap();
    let journal = ApplyJournal {
        from_version: V1.to_owned(),
        target_version: V2.to_owned(),
        // It had started the new version, which the server now starting is: what it set aside is let go.
        phase: ApplyPhase::Starting,
        install_kind: InstallKind::Bare,
        started_at: shaman::protocol::SessionTimestamp(1),
        replacements: vec![JournalReplacement {
            installed: rig.install.clone(),
            staged: staged.clone(),
            set_aside: backup.clone(),
        }],
        db_backup_path: Some(updates.join("backup/0.1.0/shaman.db")),
        target_identity: Some(build_identity::for_executable(v2()).unwrap()),
        new_server: shaman::protocol::update::NewServer::Started,
        db_existed: None,
        rollback_notice: None,
    };
    std::fs::write(
        updates.join(APPLY_JOURNAL_FILE),
        serde_json::to_vec(&journal).unwrap(),
    )
    .unwrap();
    start_server(&rig.config()).await.expect("v1 starts");
    assert!(!updates.join(APPLY_JOURNAL_FILE).exists());
    assert!(!staged.exists() && !backup.exists());
    assert!(!updates.join("backup").exists());
    let log = std::fs::read_dir(rig.config().state_dir().join("log"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| std::fs::read_to_string(entry.path()).unwrap_or_default())
        .collect::<String>();
    assert!(
        log.contains("never finished"),
        "the sweep is warned of: {log}"
    );
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn what_an_update_set_aside_on_windows_is_swept_as_the_server_starts() {
    let rig = Rig::new(InstallKind::Bare, Faults::default()).await;
    let directory = rig.install.parent().unwrap();
    std::fs::write(directory.join(".shaman.old.dead"), b"old").unwrap();
    std::fs::write(directory.join(".app-icon-256.old.dead"), b"old").unwrap();
    start_server(&rig.config()).await.expect("v1 starts");
    assert_eq!(rig.leftovers(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn shaman_update_with_no_server_running_swaps_the_install_and_starts_none() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            lightweight_v2: true,
            ..Faults::default()
        },
    )
    .await;
    let config = rig.config();
    let payload = rig
        .updates_dir()
        .join("staged/0.2.0/unpacked/shaman-v0.2.0");
    std::fs::create_dir_all(&payload).unwrap();
    std::fs::copy(v2(), payload.join(exe("shaman"))).unwrap();
    std::fs::create_dir_all(config.state_dir()).unwrap();
    let handoff = ApplyHandoff {
        apply_id: uuid::Uuid::new_v4(),
        from_version: V1.parse().unwrap(),
        target_version: V2.parse().unwrap(),
        install_kind: InstallKind::Bare,
        install_path: rig.install.clone(),
        payload_root: payload.clone(),
        staged_shaman: payload.join(exe("shaman")),
        channel: CHANNEL.to_owned(),
        state_base_dir: rig.servers.state_dir().to_path_buf(),
        data_base_dir: rig.servers.state_dir().to_path_buf(),
        config_dir: None,
        identity_store: Some("file".to_owned()),
        data_dir: rig.data_dir(),
        server_instance: None,
        server_env: Vec::new(),
        gui_env: HashMap::new(),
        caller_spawn: false,
    };
    let handoff_path = rig.updates_dir().join("handoff.json");
    std::fs::write(&handoff_path, serde_json::to_vec(&handoff).unwrap()).unwrap();
    let output = isolated_command(rig.installed_shaman(), &rig.home)
        .args(["__apply-update", "--handoff"])
        .arg(&handoff_path)
        .env("SHAMAN_TEST_UPDATE_CONFIG", &rig.config_file)
        .output()
        .await
        .unwrap();
    assert!(output.status.success(), "{output:?}\n{}", rig.update_log());
    assert_eq!(
        build_identity::for_executable(rig.installed_shaman()).unwrap(),
        build_identity::for_executable(v2()).unwrap()
    );
    assert_eq!(rig.servers.servers_running(), 0, "no server is started");
    assert!(matches!(
        server_status(&config).await.unwrap(),
        ServerStatus::Missing | ServerStatus::Stale(_)
    ));
    assert!(!rig.updates_dir().join(APPLY_JOURNAL_FILE).exists());
    assert!(!handoff_path.exists(), "the handoff is let go");
    if !cfg!(windows) {
        assert_eq!(rig.leftovers(), Vec::<String>::new());
    }
}
