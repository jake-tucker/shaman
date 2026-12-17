//! Integration tests for the managed preview browser installation, recovery,
//! diagnostics, and CLI using controlled loopback archives (no real browser
//! downloads).

use std::{
    fs,
    io::Write as _,
    net::SocketAddr,
    path::Path,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use axum::{Router, body::Body, http::StatusCode, response::IntoResponse, routing::get};
use shaman::{
    cli::{FAILED, PreviewBrowserCommand, SUCCESS, preview_browser_with_io},
    preview_browser::{
        BrowserManifest, BrowserPlatform, BrowserProbe, CheckStatus, DependencyCheck,
        DiagnosticKind, DownloadError, FALLBACK_NOTE, HostSpec, InstallError, InstallOptions,
        InstallProgress, InstalledState, LaunchFailure, PINNED_VERSION, PermissionsFailure,
        PinnedArchive, PreviewBrowserHttp, PreviewBrowserManager, SmokeCheckSuccess, UnpackError,
        VERIFIED_RECEIPT_FILE, sha256_bytes,
    },
};
use tokio::{net::TcpListener, sync::Notify};

/// Builds a zip archive in memory containing `(path, contents)` pairs.
fn build_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .unix_permissions(0o755);
        for (name, content) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap();
    }
    cursor.into_inner()
}

fn controlled_archive_for_current_host() -> (BrowserPlatform, String, Vec<u8>) {
    let host = HostSpec::current();
    let platform = host
        .resolve_platform()
        .expect("tests run on a supported platform");
    let exe_rel = platform.default_executable_relative_path().to_owned();
    let bytes = build_zip_bytes(&[
        (&exe_rel, b"controlled-chrome-headless-shell-binary"),
        ("chrome-headless-shell/icudtl.dat", b"controlled-icu-data"),
    ]);
    (platform, exe_rel, bytes)
}

fn manifest_for_archive(
    platform: BrowserPlatform,
    url: String,
    exe_rel: String,
    length: u64,
    sha256: String,
) -> BrowserManifest {
    BrowserManifest::single(PinnedArchive {
        version: "999.0.0.1".to_owned(),
        platform,
        url,
        length,
        sha256,
        executable_relative_path: exe_rel,
    })
}

async fn serve_router(app: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

/// Scripted [`BrowserProbe`] allowing tests to exercise every diagnostic outcome
/// deterministically across Windows, macOS, and Linux.
#[derive(Clone)]
struct FakeProbe {
    permissions: Result<(), PermissionsFailure>,
    dependencies: Result<DependencyCheck, Vec<String>>,
    launch: Result<SmokeCheckSuccess, LaunchFailure>,
}

impl FakeProbe {
    fn healthy() -> Self {
        Self {
            permissions: Ok(()),
            dependencies: Ok(DependencyCheck::Present),
            launch: Ok(SmokeCheckSuccess {
                elapsed: Duration::from_millis(42),
            }),
        }
    }
}

#[async_trait]
impl BrowserProbe for FakeProbe {
    async fn check_permissions(
        &self,
        _data_dir: &Path,
        _executable: Option<&Path>,
    ) -> Result<(), PermissionsFailure> {
        self.permissions.clone()
    }

    async fn check_system_dependencies(
        &self,
        _executable: &Path,
        _host: &HostSpec,
    ) -> Result<DependencyCheck, Vec<String>> {
        self.dependencies.clone()
    }

    async fn smoke_check_sandboxed(
        &self,
        _executable: &Path,
        _host: &HostSpec,
        _timeout: Duration,
    ) -> Result<SmokeCheckSuccess, LaunchFailure> {
        self.launch.clone()
    }
}

#[tokio::test]
async fn installs_from_controlled_archive_verifies_and_shares_across_callers() {
    let (platform, exe_rel, zip_bytes) = controlled_archive_for_current_host();
    let sha = sha256_bytes(&zip_bytes);
    let len = zip_bytes.len() as u64;
    let hits = Arc::new(AtomicUsize::new(0));

    let payload = Arc::new(zip_bytes);
    let hits_handler = Arc::clone(&hits);
    let app = Router::new().route(
        "/browser.zip",
        get(move || {
            let payload = Arc::clone(&payload);
            let hits = Arc::clone(&hits_handler);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, (*payload).clone())
            }
        }),
    );
    let (addr, server_task) = serve_router(app).await;

    let data_dir = tempfile::tempdir().unwrap();
    let manifest = manifest_for_archive(
        platform,
        format!("http://{addr}/browser.zip"),
        exe_rel,
        len,
        sha.clone(),
    );

    let manager_a = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest.clone())
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(FakeProbe::healthy()));

    let mut events = Vec::new();
    let first = manager_a
        .install(InstallOptions::default(), |progress| events.push(progress))
        .await
        .expect("first install must succeed");

    assert!(!first.was_reused());
    assert!(first.browser().executable_path.is_file());
    assert!(
        first
            .browser()
            .install_dir
            .join(VERIFIED_RECEIPT_FILE)
            .is_file()
    );
    assert_eq!(first.browser().archive_sha256, sha);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, InstallProgress::Downloading { .. }))
    );
    assert!(events.contains(&InstallProgress::Verifying));
    assert!(events.contains(&InstallProgress::Extracting));
    assert!(events.contains(&InstallProgress::Complete));

    // A separate manager pointing at the same data directory (another session or CLI run)
    // reuses the verified install without hitting the network again.
    let manager_b = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest)
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(FakeProbe::healthy()));

    let second = manager_b
        .install(InstallOptions::default(), |_| {})
        .await
        .expect("second install must reuse verified install");
    assert!(second.was_reused());
    assert_eq!(second.browser(), first.browser());
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let report = manager_b.diagnose().await;
    assert!(report.ready, "{report:?}");
    assert!(report.problem.is_none());

    server_task.abort();
}

#[tokio::test]
async fn concurrent_callers_coalesce_onto_one_download_and_share_result() {
    let (platform, exe_rel, zip_bytes) = controlled_archive_for_current_host();
    let sha = sha256_bytes(&zip_bytes);
    let len = zip_bytes.len() as u64;
    let hits = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let split = zip_bytes.len() / 2;
    let part1 = zip_bytes[..split].to_vec();
    let part2 = zip_bytes[split..].to_vec();

    let hits_h = Arc::clone(&hits);
    let started_h = Arc::clone(&started);
    let release_h = Arc::clone(&release);
    let app = Router::new().route(
        "/browser.zip",
        get(move || {
            let hits = Arc::clone(&hits_h);
            let started = Arc::clone(&started_h);
            let release = Arc::clone(&release_h);
            let part1 = part1.clone();
            let part2 = part2.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let stream = async_stream_two_chunks(part1, part2, started, release);
                Body::from_stream(stream)
            }
        }),
    );
    let (addr, server_task) = serve_router(app).await;

    let data_dir = tempfile::tempdir().unwrap();
    let manifest = manifest_for_archive(
        platform,
        format!("http://{addr}/browser.zip"),
        exe_rel,
        len,
        sha,
    );
    let manager = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest)
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(FakeProbe::healthy()));

    let m1 = manager.clone();
    let leader_saw_progress = Arc::new(Notify::new());
    let leader_saw_progress_cb = Arc::clone(&leader_saw_progress);
    let task1 = tokio::spawn(async move {
        let mut progress = Vec::new();
        let res = m1
            .install(InstallOptions::default(), |p| {
                if matches!(p, InstallProgress::Downloading { received_bytes, .. } if received_bytes > 0) {
                    leader_saw_progress_cb.notify_one();
                }
                progress.push(p);
            })
            .await;
        (res, progress)
    });

    // Wait deterministically until the leader has received the first chunk and published progress.
    started.notified().await;
    leader_saw_progress.notified().await;

    let m2 = manager.clone();
    let follower_joined = Arc::new(Notify::new());
    let follower_joined_cb = Arc::clone(&follower_joined);
    let task2 = tokio::spawn(async move {
        let mut progress = Vec::new();
        let res = m2
            .install(InstallOptions::default(), |p| {
                follower_joined_cb.notify_one();
                progress.push(p);
            })
            .await;
        (res, progress)
    });

    // Wait deterministically until the follower has joined the in-flight install and observed progress.
    follower_joined.notified().await;
    release.notify_waiters();

    let (res1, _p1) = task1.await.unwrap();
    let (res2, p2) = task2.await.unwrap();
    let b1 = res1.expect("leader install must succeed");
    let b2 = res2.expect("follower install must succeed");
    assert_eq!(b1.browser(), b2.browser());
    assert_eq!(hits.load(Ordering::SeqCst), 1, "only one download may run");
    assert!(
        !p2.is_empty(),
        "follower should receive shared install progress"
    );

    server_task.abort();
}

#[tokio::test]
async fn cancelled_sole_leader_does_not_poison_subsequent_install() {
    let (platform, exe_rel, zip_bytes) = controlled_archive_for_current_host();
    let sha = sha256_bytes(&zip_bytes);
    let len = zip_bytes.len() as u64;
    let hits = Arc::new(AtomicUsize::new(0));
    let first_started = Arc::new(Notify::new());

    let split = zip_bytes.len() / 2;
    let part1 = zip_bytes[..split].to_vec();
    let full = Arc::new(zip_bytes);

    let hits_h = Arc::clone(&hits);
    let first_started_h = Arc::clone(&first_started);
    let app = Router::new().route(
        "/browser.zip",
        get(move || {
            let hits = Arc::clone(&hits_h);
            let first_started = Arc::clone(&first_started_h);
            let part1 = part1.clone();
            let full = Arc::clone(&full);
            async move {
                let attempt = hits.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    // First attempt stalls forever after sending the first chunk.
                    let release = Arc::new(Notify::new());
                    let stream = async_stream_two_chunks(part1, Vec::new(), first_started, release);
                    Body::from_stream(stream)
                } else {
                    Body::from((*full).clone())
                }
            }
        }),
    );
    let (addr, server_task) = serve_router(app).await;

    let data_dir = tempfile::tempdir().unwrap();
    let manifest = manifest_for_archive(
        platform,
        format!("http://{addr}/browser.zip"),
        exe_rel,
        len,
        sha,
    );
    let manager = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest)
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(FakeProbe::healthy()));

    let leader_saw_chunk = Arc::new(Notify::new());
    let leader_saw_chunk_cb = Arc::clone(&leader_saw_chunk);
    let m1 = manager.clone();
    let leader = tokio::spawn(async move {
        m1.install(InstallOptions::default(), |p| {
            if matches!(p, InstallProgress::Downloading { received_bytes, .. } if received_bytes > 0) {
                leader_saw_chunk_cb.notify_one();
            }
        })
        .await
    });

    first_started.notified().await;
    leader_saw_chunk.notified().await;

    // Cancel the sole leader mid-download and wait for its task handle to settle.
    leader.abort();
    let _ = leader.await;

    // A subsequent install on the same manager must start cleanly and succeed (not poisoned).
    let recovered = manager
        .install(InstallOptions::default(), |_| {})
        .await
        .expect("subsequent install after cancelled leader must succeed");
    assert!(!recovered.was_reused());
    assert!(recovered.browser().executable_path.is_file());
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    server_task.abort();
}

#[tokio::test]
async fn cancelled_leader_with_active_follower_lets_follower_complete() {
    let (platform, exe_rel, zip_bytes) = controlled_archive_for_current_host();
    let sha = sha256_bytes(&zip_bytes);
    let len = zip_bytes.len() as u64;
    let hits = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let split = zip_bytes.len() / 2;
    let part1 = zip_bytes[..split].to_vec();
    let part2 = zip_bytes[split..].to_vec();

    let hits_h = Arc::clone(&hits);
    let started_h = Arc::clone(&started);
    let release_h = Arc::clone(&release);
    let app = Router::new().route(
        "/browser.zip",
        get(move || {
            let hits = Arc::clone(&hits_h);
            let started = Arc::clone(&started_h);
            let release = Arc::clone(&release_h);
            let part1 = part1.clone();
            let part2 = part2.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let stream = async_stream_two_chunks(part1, part2, started, release);
                Body::from_stream(stream)
            }
        }),
    );
    let (addr, server_task) = serve_router(app).await;

    let data_dir = tempfile::tempdir().unwrap();
    let manifest = manifest_for_archive(
        platform,
        format!("http://{addr}/browser.zip"),
        exe_rel,
        len,
        sha,
    );
    let manager = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest)
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(FakeProbe::healthy()));

    let leader_saw_chunk = Arc::new(Notify::new());
    let leader_saw_chunk_cb = Arc::clone(&leader_saw_chunk);
    let m1 = manager.clone();
    let leader = tokio::spawn(async move {
        m1.install(InstallOptions::default(), |p| {
            if matches!(p, InstallProgress::Downloading { received_bytes, .. } if received_bytes > 0) {
                leader_saw_chunk_cb.notify_one();
            }
        })
        .await
    });

    started.notified().await;
    leader_saw_chunk.notified().await;

    let follower_joined = Arc::new(Notify::new());
    let follower_joined_cb = Arc::clone(&follower_joined);
    let m2 = manager.clone();
    let follower = tokio::spawn(async move {
        m2.install(InstallOptions::default(), |_| {
            follower_joined_cb.notify_one();
        })
        .await
    });

    follower_joined.notified().await;

    // Cancel the leader while the follower is actively waiting, then release the rest of the download.
    leader.abort();
    let _ = leader.await;
    release.notify_waiters();

    let outcome = follower
        .await
        .unwrap()
        .expect("follower must still complete after leader cancels");
    assert!(outcome.browser().executable_path.is_file());
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let reused = manager
        .install(InstallOptions::default(), |_| {})
        .await
        .expect("subsequent install must reuse verified install");
    assert!(reused.was_reused());

    server_task.abort();
}

fn async_stream_two_chunks(
    first: Vec<u8>,
    second: Vec<u8>,
    started: Arc<Notify>,
    release: Arc<Notify>,
) -> impl futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> {
    futures_util::stream::unfold(
        (Some(first), Some(second), started, release),
        |(first, second, started, release)| async move {
            if let Some(chunk) = first {
                started.notify_one();
                return Some((
                    Ok(bytes::Bytes::from(chunk)),
                    (None, second, started, release),
                ));
            }
            if let Some(chunk) = second {
                release.notified().await;
                return Some((
                    Ok(bytes::Bytes::from(chunk)),
                    (None, None, started, release),
                ));
            }
            None
        },
    )
}

#[tokio::test]
async fn rejects_corrupt_incomplete_oversized_http_error_and_stalled_downloads() {
    let (platform, exe_rel, zip_bytes) = controlled_archive_for_current_host();
    let real_sha = sha256_bytes(&zip_bytes);
    let real_len = zip_bytes.len() as u64;

    let mut tampered = zip_bytes.clone();
    tampered[0] ^= 0xff;
    let truncated = zip_bytes[..zip_bytes.len() / 2].to_vec();
    let mut oversized = zip_bytes.clone();
    oversized.extend_from_slice(b"extra-trailing-bytes");

    let tampered_arc = Arc::new(tampered);
    let truncated_arc = Arc::new(truncated);
    let oversized_arc = Arc::new(oversized);

    let app = Router::new()
        .route(
            "/tampered.zip",
            get({
                let data = Arc::clone(&tampered_arc);
                move || {
                    let data = Arc::clone(&data);
                    async move { (StatusCode::OK, (*data).clone()) }
                }
            }),
        )
        .route(
            "/truncated.zip",
            get({
                let data = Arc::clone(&truncated_arc);
                move || {
                    let data = Arc::clone(&data);
                    async move { (StatusCode::OK, (*data).clone()) }
                }
            }),
        )
        .route(
            "/oversized.zip",
            get({
                let data = Arc::clone(&oversized_arc);
                move || {
                    let data = Arc::clone(&data);
                    async move { (StatusCode::OK, (*data).clone()) }
                }
            }),
        )
        .route(
            "/missing.zip",
            get(|| async { StatusCode::NOT_FOUND.into_response() }),
        )
        .route(
            "/stalled.zip",
            get(|| async {
                let stream =
                    futures_util::stream::pending::<Result<bytes::Bytes, std::io::Error>>();
                Body::from_stream(stream)
            }),
        );
    let (addr, server_task) = serve_router(app).await;

    let make_manager = |dir: &Path, path: &str| {
        PreviewBrowserManager::new(dir)
            .with_manifest(manifest_for_archive(
                platform,
                format!("http://{addr}{path}"),
                exe_rel.clone(),
                real_len,
                real_sha.clone(),
            ))
            .with_http(PreviewBrowserHttp::for_loopback_fixtures())
            .with_download_idle_timeout(Duration::from_millis(80))
    };

    // 1. Wrong SHA-256 (same length).
    let d1 = tempfile::tempdir().unwrap();
    let m1 = make_manager(d1.path(), "/tampered.zip");
    let err = m1
        .install(InstallOptions::default(), |_| {})
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstallError::Download(DownloadError::ChecksumMismatch { .. })
        ),
        "{err:?}"
    );
    assert_eq!(m1.installed().unwrap(), InstalledState::NotInstalled);

    // 2. Truncated / incomplete download.
    let d2 = tempfile::tempdir().unwrap();
    let m2 = make_manager(d2.path(), "/truncated.zip");
    let err = m2
        .install(InstallOptions::default(), |_| {})
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstallError::Download(DownloadError::LengthMismatch { .. })
        ),
        "{err:?}"
    );
    assert_eq!(m2.installed().unwrap(), InstalledState::NotInstalled);

    // 3. Oversized download.
    let d3 = tempfile::tempdir().unwrap();
    let m3 = make_manager(d3.path(), "/oversized.zip");
    let err = m3
        .install(InstallOptions::default(), |_| {})
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstallError::Download(DownloadError::LengthMismatch { .. })
        ),
        "{err:?}"
    );
    assert_eq!(m3.installed().unwrap(), InstalledState::NotInstalled);

    // 4. HTTP 404.
    let d4 = tempfile::tempdir().unwrap();
    let m4 = make_manager(d4.path(), "/missing.zip");
    let err = m4
        .install(InstallOptions::default(), |_| {})
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstallError::Download(DownloadError::HttpStatus { status: 404, .. })
        ),
        "{err:?}"
    );
    assert_eq!(m4.installed().unwrap(), InstalledState::NotInstalled);

    // 5. Stalled stream past idle timeout.
    let d5 = tempfile::tempdir().unwrap();
    let m5 = make_manager(d5.path(), "/stalled.zip");
    let err = m5
        .install(InstallOptions::default(), |_| {})
        .await
        .unwrap_err();
    assert!(
        matches!(err, InstallError::Download(DownloadError::Stalled(_))),
        "{err:?}"
    );
    assert_eq!(m5.installed().unwrap(), InstalledState::NotInstalled);

    server_task.abort();
}

#[tokio::test]
async fn rejects_hostile_archive_and_preserves_existing_install_when_force_fails() {
    let (platform, exe_rel, valid_zip) = controlled_archive_for_current_host();
    let hostile_zip =
        build_zip_bytes(&[("../escaped.txt", b"should-not-write"), (&exe_rel, b"bin")]);

    let valid_arc = Arc::new(valid_zip.clone());
    let hostile_arc = Arc::new(hostile_zip.clone());
    let mut bad_bytes = valid_zip.clone();
    bad_bytes[0] ^= 0xaa;
    let bad_arc = Arc::new(bad_bytes);

    let app = Router::new()
        .route(
            "/valid.zip",
            get({
                let data = Arc::clone(&valid_arc);
                move || {
                    let data = Arc::clone(&data);
                    async move { (StatusCode::OK, (*data).clone()) }
                }
            }),
        )
        .route(
            "/hostile.zip",
            get({
                let data = Arc::clone(&hostile_arc);
                move || {
                    let data = Arc::clone(&data);
                    async move { (StatusCode::OK, (*data).clone()) }
                }
            }),
        )
        .route(
            "/bad.zip",
            get({
                let data = Arc::clone(&bad_arc);
                move || {
                    let data = Arc::clone(&data);
                    async move { (StatusCode::OK, (*data).clone()) }
                }
            }),
        );
    let (addr, server_task) = serve_router(app).await;

    // Hostile zip is rejected during unpack even when hash matches.
    let d_hostile = tempfile::tempdir().unwrap();
    let m_hostile = PreviewBrowserManager::new(d_hostile.path())
        .with_manifest(manifest_for_archive(
            platform,
            format!("http://{addr}/hostile.zip"),
            exe_rel.clone(),
            hostile_zip.len() as u64,
            sha256_bytes(&hostile_zip),
        ))
        .with_http(PreviewBrowserHttp::for_loopback_fixtures());
    let err = m_hostile
        .install(InstallOptions::default(), |_| {})
        .await
        .unwrap_err();
    assert!(
        matches!(err, InstallError::Unpack(UnpackError::Escapes(_))),
        "{err:?}"
    );
    assert_eq!(m_hostile.installed().unwrap(), InstalledState::NotInstalled);

    // Failed `--force` reinstall must not destroy an existing valid install.
    let d_keep = tempfile::tempdir().unwrap();
    let m_valid = PreviewBrowserManager::new(d_keep.path())
        .with_manifest(manifest_for_archive(
            platform,
            format!("http://{addr}/valid.zip"),
            exe_rel.clone(),
            valid_zip.len() as u64,
            sha256_bytes(&valid_zip),
        ))
        .with_http(PreviewBrowserHttp::for_loopback_fixtures());
    let installed = m_valid
        .install(InstallOptions::default(), |_| {})
        .await
        .expect("initial install succeeds");

    let m_broken_force = PreviewBrowserManager::new(d_keep.path())
        .with_manifest(manifest_for_archive(
            platform,
            format!("http://{addr}/bad.zip"),
            exe_rel,
            valid_zip.len() as u64,
            sha256_bytes(&valid_zip),
        ))
        .with_http(PreviewBrowserHttp::for_loopback_fixtures());
    let err = m_broken_force
        .install(InstallOptions { force: true }, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        InstallError::Download(DownloadError::ChecksumMismatch { .. })
    ));
    assert_eq!(
        m_valid.installed().unwrap(),
        InstalledState::Ready(installed.browser().clone())
    );

    server_task.abort();
}

#[tokio::test]
async fn detects_and_recovers_from_corrupt_receipt_or_tampered_binary() {
    let (platform, exe_rel, zip_bytes) = controlled_archive_for_current_host();
    let payload = Arc::new(zip_bytes.clone());
    let app = Router::new().route(
        "/browser.zip",
        get(move || {
            let payload = Arc::clone(&payload);
            async move { (StatusCode::OK, (*payload).clone()) }
        }),
    );
    let (addr, server_task) = serve_router(app).await;

    let data_dir = tempfile::tempdir().unwrap();
    let manager = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest_for_archive(
            platform,
            format!("http://{addr}/browser.zip"),
            exe_rel,
            zip_bytes.len() as u64,
            sha256_bytes(&zip_bytes),
        ))
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(FakeProbe::healthy()));

    let outcome = manager
        .install(InstallOptions::default(), |_| {})
        .await
        .unwrap();
    let exe_path = outcome.browser().executable_path.clone();
    let receipt_path = outcome.browser().install_dir.join(VERIFIED_RECEIPT_FILE);

    // Tamper with the binary on disk -> diagnose flags CorruptInstallation, install recovers.
    fs::write(&exe_path, b"corrupted-bytes").unwrap();
    let diag = manager.diagnose().await;
    assert!(!diag.ready);
    assert_eq!(
        diag.problem.as_ref().unwrap().kind,
        DiagnosticKind::CorruptInstallation
    );
    let recovered = manager
        .install(InstallOptions::default(), |_| {})
        .await
        .expect("install must recover from tampered binary");
    assert!(!recovered.was_reused());
    assert!(manager.diagnose().await.ready);

    // Corrupt the receipt -> diagnose flags CorruptInstallation, install recovers.
    fs::write(&receipt_path, b"{not json").unwrap();
    let diag = manager.diagnose().await;
    assert!(!diag.ready);
    assert_eq!(
        diag.problem.as_ref().unwrap().kind,
        DiagnosticKind::CorruptInstallation
    );
    let recovered2 = manager
        .install(InstallOptions::default(), |_| {})
        .await
        .expect("install must recover from corrupt receipt");
    assert!(!recovered2.was_reused());
    assert!(manager.diagnose().await.ready);

    server_task.abort();
}

#[tokio::test]
async fn diagnostics_report_actionable_results_for_all_failure_categories() {
    let (platform, exe_rel, zip_bytes) = controlled_archive_for_current_host();
    let payload = Arc::new(zip_bytes.clone());
    let app = Router::new().route(
        "/browser.zip",
        get(move || {
            let payload = Arc::clone(&payload);
            async move { (StatusCode::OK, (*payload).clone()) }
        }),
    );
    let (addr, server_task) = serve_router(app).await;

    let data_dir = tempfile::tempdir().unwrap();
    let manifest = manifest_for_archive(
        platform,
        format!("http://{addr}/browser.zip"),
        exe_rel,
        zip_bytes.len() as u64,
        sha256_bytes(&zip_bytes),
    );

    // 1. Unsupported host.
    let unsupported_mgr = PreviewBrowserManager::new(data_dir.path())
        .with_host(HostSpec::new("freebsd", "x86_64"))
        .with_probe(Arc::new(FakeProbe::healthy()));
    let report = unsupported_mgr.diagnose().await;
    assert!(!report.ready);
    let problem = report.problem.as_ref().unwrap();
    assert_eq!(problem.kind, DiagnosticKind::UnsupportedHost);
    assert!(problem.summary.contains("freebsd/x86_64"));
    assert_eq!(problem.fallback_note, FALLBACK_NOTE);

    // 2. Not installed.
    let base_mgr = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest.clone())
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(FakeProbe::healthy()));
    let report = base_mgr.diagnose().await;
    assert!(!report.ready);
    let problem = report.problem.as_ref().unwrap();
    assert_eq!(problem.kind, DiagnosticKind::NotInstalled);
    assert!(
        problem
            .remedies
            .iter()
            .any(|remedy| remedy.contains("shaman server preview-browser install"))
    );

    // Install once for subsequent post-install diagnostic tests.
    base_mgr
        .install(InstallOptions::default(), |_| {})
        .await
        .unwrap();

    // 3. Permissions (`noexec`).
    let mut noexec_probe = FakeProbe::healthy();
    noexec_probe.permissions = Err(PermissionsFailure {
        path: data_dir.path().to_path_buf(),
        reason: "mounted with noexec".to_owned(),
        noexec: true,
    });
    let report = base_mgr
        .clone()
        .with_probe(Arc::new(noexec_probe))
        .diagnose()
        .await;
    assert!(!report.ready);
    let problem = report.problem.as_ref().unwrap();
    assert_eq!(problem.kind, DiagnosticKind::PermissionsError);
    assert!(
        problem
            .remedies
            .iter()
            .any(|remedy| remedy.contains("noexec"))
    );

    // 4. Missing system dependencies (verify Linux distro remedies too).
    let mut deps_probe = FakeProbe::healthy();
    deps_probe.dependencies = Err(vec!["libnss3.so".to_owned(), "libgbm.so.1".to_owned()]);
    let report = base_mgr
        .clone()
        .with_probe(Arc::new(deps_probe.clone()))
        .diagnose()
        .await;
    assert!(!report.ready);
    let problem = report.problem.as_ref().unwrap();
    assert_eq!(problem.kind, DiagnosticKind::MissingSystemDependencies);
    assert_eq!(
        problem.missing_dependencies,
        vec!["libnss3.so".to_owned(), "libgbm.so.1".to_owned()]
    );

    // Explicitly check Linux missing-library guidance even when running on Windows/macOS.
    let linux_dir = tempfile::tempdir().unwrap();
    let linux_exe = BrowserPlatform::Linux64
        .default_executable_relative_path()
        .to_owned();
    let linux_zip = build_zip_bytes(&[(&linux_exe, b"linux-bin")]);
    let linux_payload = Arc::new(linux_zip.clone());
    let linux_app = Router::new().route(
        "/linux.zip",
        get(move || {
            let linux_payload = Arc::clone(&linux_payload);
            async move { (StatusCode::OK, (*linux_payload).clone()) }
        }),
    );
    let (linux_addr, linux_task) = serve_router(linux_app).await;
    let linux_mgr = PreviewBrowserManager::new(linux_dir.path())
        .with_host(HostSpec::new("linux", "x86_64"))
        .with_manifest(manifest_for_archive(
            BrowserPlatform::Linux64,
            format!("http://{linux_addr}/linux.zip"),
            linux_exe,
            linux_zip.len() as u64,
            sha256_bytes(&linux_zip),
        ))
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(deps_probe));
    linux_mgr
        .install(InstallOptions::default(), |_| {})
        .await
        .unwrap();
    let linux_report = linux_mgr.diagnose().await;
    let linux_problem = linux_report.problem.as_ref().unwrap();
    assert_eq!(
        linux_problem.kind,
        DiagnosticKind::MissingSystemDependencies
    );
    assert!(
        linux_problem
            .remedies
            .iter()
            .any(|remedy| remedy.contains("apt-get") && remedy.contains("libnss3"))
    );
    assert!(
        linux_problem
            .remedies
            .iter()
            .any(|remedy| remedy.contains("dnf"))
    );
    linux_task.abort();

    // 5. Sandbox unavailable (never disables sandboxing).
    let mut sandbox_probe = FakeProbe::healthy();
    sandbox_probe.launch = Err(LaunchFailure::SandboxUnavailable {
        reason: "unprivileged user namespaces are disabled".to_owned(),
        details: "No usable sandbox!".to_owned(),
    });
    let report = base_mgr
        .clone()
        .with_probe(Arc::new(sandbox_probe))
        .diagnose()
        .await;
    assert!(!report.ready);
    let problem = report.problem.as_ref().unwrap();
    assert_eq!(problem.kind, DiagnosticKind::SandboxUnavailable);
    assert!(
        problem
            .remedies
            .iter()
            .any(|remedy| remedy.contains("never disables Chromium's sandbox"))
    );
    assert_eq!(problem.fallback_note, FALLBACK_NOTE);

    // 6. Launch timed out.
    let mut timeout_probe = FakeProbe::healthy();
    timeout_probe.launch = Err(LaunchFailure::TimedOut(Duration::from_secs(20)));
    let report = base_mgr
        .clone()
        .with_probe(Arc::new(timeout_probe))
        .diagnose()
        .await;
    assert!(!report.ready);
    assert_eq!(
        report.problem.as_ref().unwrap().kind,
        DiagnosticKind::LaunchTimedOut
    );

    // 7. Healthy sandboxed launch with skipped pre-launch dependency check (non-Linux / no ldd).
    let mut skipped_deps = FakeProbe::healthy();
    skipped_deps.dependencies = Ok(DependencyCheck::Skipped(
        "shared library pre-check skipped".to_owned(),
    ));
    let report = base_mgr
        .clone()
        .with_probe(Arc::new(skipped_deps))
        .diagnose()
        .await;
    assert!(report.ready);
    assert!(report.problem.is_none());
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.name == "dependencies" && check.status == CheckStatus::Skipped)
    );

    // 8. Healthy sandboxed launch with all checks passing.
    let report = base_mgr.diagnose().await;
    assert!(report.ready);
    assert!(report.problem.is_none());
    assert!(
        report
            .checks
            .iter()
            .all(|check| check.status == CheckStatus::Pass)
    );

    server_task.abort();
}

#[tokio::test]
async fn cli_install_and_diagnose_round_trip_human_and_json() {
    let (platform, exe_rel, zip_bytes) = controlled_archive_for_current_host();
    let payload = Arc::new(zip_bytes.clone());
    let app = Router::new().route(
        "/browser.zip",
        get(move || {
            let payload = Arc::clone(&payload);
            async move { (StatusCode::OK, (*payload).clone()) }
        }),
    );
    let (addr, server_task) = serve_router(app).await;

    let data_dir = tempfile::tempdir().unwrap();
    let manifest = manifest_for_archive(
        platform,
        format!("http://{addr}/browser.zip"),
        exe_rel,
        zip_bytes.len() as u64,
        sha256_bytes(&zip_bytes),
    );

    // Sandbox fails at first -> install keeps verified files on disk but exits FAILED with actionable JSON.
    let mut sandbox_fail = FakeProbe::healthy();
    sandbox_fail.launch = Err(LaunchFailure::SandboxUnavailable {
        reason: "sandbox blocked".to_owned(),
        details: "No usable sandbox!".to_owned(),
    });
    let mgr_blocked = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest.clone())
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(sandbox_fail));

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = preview_browser_with_io(
        &mgr_blocked,
        Some(PreviewBrowserCommand::Install {
            force: false,
            json: true,
        }),
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(code, FAILED);
    let stdout = String::from_utf8(out).unwrap();
    assert_eq!(stdout.lines().count(), 1, "JSON must be one line: {stdout}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["installed"], true);
    assert_eq!(parsed["reused"], false);
    assert_eq!(parsed["diagnostics"]["ready"], false);
    assert_eq!(
        parsed["diagnostics"]["problem"]["kind"],
        "sandbox_unavailable"
    );
    let stderr = String::from_utf8(err).unwrap();
    assert!(stderr.contains("Downloading Chrome Headless Shell"));

    // Once host sandbox is fixed, diagnose succeeds and install reuses without re-downloading.
    let mgr_healthy = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest)
        .with_http(PreviewBrowserHttp::for_loopback_fixtures())
        .with_probe(Arc::new(FakeProbe::healthy()));

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = preview_browser_with_io(&mgr_healthy, None, &mut out, &mut err).await;
    assert_eq!(code, SUCCESS);
    let human = String::from_utf8(out).unwrap();
    assert!(human.contains("Preview browser: ready"), "{human}");
    assert!(err.is_empty(), "diagnose prints nothing to stderr");

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = preview_browser_with_io(
        &mgr_healthy,
        Some(PreviewBrowserCommand::Install {
            force: false,
            json: true,
        }),
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(code, SUCCESS);
    let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(parsed["installed"], true);
    assert_eq!(parsed["reused"], true);
    assert_eq!(parsed["diagnostics"]["ready"], true);

    // Install failure in --json mode includes structured remedies and fallback_note on stdout.
    let mgr_unsupported = PreviewBrowserManager::new(data_dir.path())
        .with_host(HostSpec::new("freebsd", "x86_64"))
        .with_probe(Arc::new(FakeProbe::healthy()));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = preview_browser_with_io(
        &mgr_unsupported,
        Some(PreviewBrowserCommand::Install {
            force: false,
            json: true,
        }),
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(code, FAILED);
    let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(parsed["installed"], false);
    assert!(parsed["error"].as_str().unwrap().contains("freebsd/x86_64"));
    let remedies = parsed["remedies"].as_array().unwrap();
    assert!(!remedies.is_empty());
    assert!(
        remedies[0]
            .as_str()
            .unwrap()
            .contains("Run Shaman's server on")
    );
    assert_eq!(parsed["fallback_note"], FALLBACK_NOTE);

    server_task.abort();
}

#[tokio::test]
async fn cli_binary_diagnose_reports_not_installed_without_starting_a_server() {
    let state_dir = tempfile::tempdir().unwrap();
    let data_dir = tempfile::tempdir().unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_shaman"))
        .args(["server", "preview-browser", "diagnose", "--json"])
        .env("SHAMAN_STATE_DIR", state_dir.path())
        .env("SHAMAN_DATA_DIR", data_dir.path())
        .env("SHAMAN_CHANNEL", "preview-browser-cli-test")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .expect("run shaman binary");

    assert_eq!(
        output.status.code(),
        Some(i32::from(FAILED)),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.lines().count(), 1, "one JSON line: {stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["ready"], false);
    assert_eq!(report["pinned_version"], PINNED_VERSION);
    assert_eq!(report["problem"]["kind"], "not_installed");

    // Must not start a Shaman server or write runtime state.
    assert!(
        !state_dir
            .path()
            .join("preview-browser-cli-test")
            .join("runtime.json")
            .exists(),
        "diagnose must not start a Shaman server"
    );
}

#[tokio::test]
async fn coalesced_install_delivers_all_phase_and_terminal_progress_milestones() {
    let (platform, exe_rel, archive_bytes) = controlled_archive_for_current_host();
    let sha = sha256_bytes(&archive_bytes);
    let len = archive_bytes.len() as u64;

    let half = archive_bytes.len() / 2;
    let first_chunk = archive_bytes[..half].to_vec();
    let second_chunk = archive_bytes[half..].to_vec();
    let release = Arc::new(Notify::new());
    let first_sent = Arc::new(Notify::new());
    let requests = Arc::new(AtomicUsize::new(0));

    let app = Router::new().route(
        "/browser.zip",
        get({
            let first_chunk = first_chunk.clone();
            let second_chunk = second_chunk.clone();
            let release = Arc::clone(&release);
            let first_sent = Arc::clone(&first_sent);
            let requests = Arc::clone(&requests);
            move || {
                let first_chunk = first_chunk.clone();
                let second_chunk = second_chunk.clone();
                let release = Arc::clone(&release);
                let first_sent = Arc::clone(&first_sent);
                let requests = Arc::clone(&requests);
                async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    let stream =
                        async_stream_two_chunks(first_chunk, second_chunk, first_sent, release);
                    (
                        StatusCode::OK,
                        [(axum::http::header::CONTENT_LENGTH, len.to_string())],
                        Body::from_stream(stream),
                    )
                }
            }
        }),
    );

    let (addr, server_task) = serve_router(app).await;
    let data_dir = tempfile::tempdir().unwrap();
    let manager = PreviewBrowserManager::new(data_dir.path())
        .with_manifest(manifest_for_archive(
            platform,
            format!("http://{addr}/browser.zip"),
            exe_rel,
            len,
            sha,
        ))
        .with_http(PreviewBrowserHttp::for_loopback_fixtures());

    let m1 = manager.clone();
    let t1 = tokio::spawn(async move {
        let mut seen = Vec::new();
        let outcome = m1
            .install(InstallOptions { force: false }, |p| seen.push(p))
            .await
            .expect("first caller succeeds");
        (outcome, seen)
    });

    first_sent.notified().await;

    let m2 = manager.clone();
    let second_joined = Arc::new(Notify::new());
    let second_joined_cb = Arc::clone(&second_joined);
    let t2 = tokio::spawn(async move {
        let mut seen = Vec::new();
        let outcome = m2
            .install(InstallOptions { force: false }, |p| {
                if matches!(p, InstallProgress::Downloading { .. }) {
                    second_joined_cb.notify_one();
                }
                seen.push(p);
            })
            .await
            .expect("second caller succeeds");
        (outcome, seen)
    });

    // Wait deterministically until the second caller has subscribed to the
    // in-flight installation and received the initial Downloading milestone.
    second_joined.notified().await;
    release.notify_waiters();

    let (r1, r2) = tokio::join!(t1, t2);
    let (_, seen1) = r1.expect("first caller task joins");
    let (_, seen2) = r2.expect("second caller task joins");
    assert_eq!(requests.load(Ordering::SeqCst), 1, "one shared download");

    for (label, seen) in [("first", &seen1), ("second", &seen2)] {
        assert!(
            seen.iter()
                .any(|p| matches!(p, InstallProgress::Downloading { .. })),
            "{label} caller must observe Downloading: {seen:?}"
        );
        assert!(
            seen.contains(&InstallProgress::Verifying),
            "{label} caller must observe Verifying without dropping: {seen:?}"
        );
        assert!(
            seen.contains(&InstallProgress::Extracting),
            "{label} caller must observe Extracting without dropping: {seen:?}"
        );
        assert_eq!(
            seen.last(),
            Some(&InstallProgress::Complete),
            "{label} caller must observe terminal Complete milestone: {seen:?}"
        );
    }

    server_task.abort();
}
