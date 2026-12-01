//! The ACP Registry engine against a mock CDN on loopback: caching, filtering, verification,
//! extraction, channels, updates, sweeping and forgetting. Nothing here reaches the network,
//! and every bound is milliseconds.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::{
    AcpInstalls, InstallRefusal, Platform, Updated,
    manifest::{Arch, Os},
    unpack::{UnpackFailure, fixtures, fixtures::Item},
};
use crate::{
    protocol::{AcpChannel, ProviderId, ProviderSource, RegistryInstallRequest},
    provider::{AcpProvider, ProviderRegistry, ProviderRuntime},
};

const PLATFORM: Platform = Platform {
    os: Os::Linux,
    arch: Arch::X86_64,
    musl: false,
};
const TARGET: &str = "linux-x86_64";
const PROGRAM: &[u8] = b"#!/bin/sh\necho acp\n";

/// What the mock CDN serves, and what it was asked.
#[derive(Default)]
struct Cdn {
    manifest: Mutex<Value>,
    etag: Mutex<Option<String>>,
    quarantine: Mutex<Option<Value>>,
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    /// Whether every request fails, as an unreachable CDN would.
    down: Mutex<bool>,
    manifest_reads: AtomicUsize,
    not_modified: AtomicUsize,
}

impl Cdn {
    fn set_manifest(&self, agents: Value, etag: &str) {
        *self.manifest.lock().unwrap() =
            json!({ "version": "1.0.0", "agents": agents, "extensions": [] });
        *self.etag.lock().unwrap() = Some(format!("\"{etag}\""));
    }

    fn serve_file(&self, name: &str, bytes: Vec<u8>) {
        self.files.lock().unwrap().insert(name.to_owned(), bytes);
    }

    fn set_down(&self, down: bool) {
        *self.down.lock().unwrap() = down;
    }
}

async fn manifest(State(cdn): State<Arc<Cdn>>, headers: HeaderMap) -> Response {
    if *cdn.down.lock().unwrap() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    cdn.manifest_reads.fetch_add(1, Ordering::SeqCst);
    let etag = cdn.etag.lock().unwrap().clone();
    if let Some(etag) = &etag
        && headers
            .get(header::IF_NONE_MATCH)
            .is_some_and(|asked| asked.to_str().unwrap() == etag)
    {
        cdn.not_modified.fetch_add(1, Ordering::SeqCst);
        return StatusCode::NOT_MODIFIED.into_response();
    }
    let body = cdn.manifest.lock().unwrap().to_string();
    let mut response = (StatusCode::OK, body).into_response();
    if let Some(etag) = etag {
        response
            .headers_mut()
            .insert(header::ETAG, etag.parse().unwrap());
    }
    response
}

async fn quarantine(State(cdn): State<Arc<Cdn>>) -> Response {
    match cdn.quarantine.lock().unwrap().clone() {
        Some(quarantine) => (StatusCode::OK, quarantine.to_string()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn file(State(cdn): State<Arc<Cdn>>, uri: Uri) -> Response {
    if *cdn.down.lock().unwrap() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let name = uri.path().trim_start_matches("/files/").to_owned();
    match cdn.files.lock().unwrap().get(&name) {
        Some(bytes) => (StatusCode::OK, Bytes::from(bytes.clone())).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A Server's ACP installs over a mock CDN, in a data directory of their own.
struct Fixture {
    cdn: Arc<Cdn>,
    base: String,
    data_dir: tempfile::TempDir,
    registry: ProviderRegistry,
    installs: AcpInstalls,
    toolchains: Arc<Mutex<Vec<&'static str>>>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_ttl(Duration::from_secs(300)).await
    }

    async fn with_ttl(ttl: Duration) -> Self {
        let cdn = Arc::new(Cdn::default());
        let app = Router::new()
            .route("/registry.json", get(manifest))
            .route("/quarantine.json", get(quarantine))
            .route("/files/{*name}", get(file))
            .with_state(cdn.clone());
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let data_dir = tempfile::tempdir().unwrap();
        let registry = ProviderRegistry::launching_acp_with(
            Vec::new(),
            Arc::new(|provider| {
                Arc::new(crate::provider::AcpRuntime::new(provider)) as Arc<dyn ProviderRuntime>
            }),
        );
        let toolchains = Arc::new(Mutex::new(vec!["npx", "uvx"]));
        let installs = Self::installs_over(&base, data_dir.path(), &registry, &toolchains, ttl);
        Self {
            cdn,
            base,
            data_dir,
            registry,
            installs,
            toolchains,
        }
    }

    fn installs_over(
        base: &str,
        data_dir: &Path,
        registry: &ProviderRegistry,
        toolchains: &Arc<Mutex<Vec<&'static str>>>,
        ttl: Duration,
    ) -> AcpInstalls {
        let toolchains = toolchains.clone();
        AcpInstalls::builder(data_dir, registry.clone())
            .for_loopback_fixtures()
            .with_registry_urls(
                format!("{base}/registry.json"),
                format!("{base}/quarantine.json"),
            )
            .with_cache_ttl(ttl)
            .with_fetch_timeout(Duration::from_secs(5))
            .with_download_timeout(Duration::from_secs(5))
            .with_platform(Some(PLATFORM))
            .with_toolchain_lookup(Arc::new(move |toolchain| {
                toolchains.lock().unwrap().contains(&toolchain)
            }))
            .build()
    }

    /// Another Server's installs over the same data directory and CDN, as after a restart.
    fn restarted(&self) -> (ProviderRegistry, AcpInstalls) {
        let registry = ProviderRegistry::launching_acp_with(
            Vec::new(),
            Arc::new(|provider| {
                Arc::new(crate::provider::AcpRuntime::new(provider)) as Arc<dyn ProviderRuntime>
            }),
        );
        let installs = Self::installs_over(
            &self.base,
            self.data_dir.path(),
            &registry,
            &self.toolchains,
            Duration::from_secs(300),
        );
        (registry, installs)
    }

    fn file_url(&self, name: &str) -> String {
        format!("{}/files/{name}", self.base)
    }

    fn version_dir(&self, id: &str, version: &str) -> PathBuf {
        self.data_dir
            .path()
            .join("acp-providers")
            .join(id)
            .join(version)
    }

    /// A `binary` entry for this platform whose archive the CDN serves, with its digest.
    fn binary_entry(
        &self,
        id: &str,
        version: &str,
        archive: &str,
        bytes: Vec<u8>,
        cmd: &str,
    ) -> Value {
        let sha256 = hex(&bytes);
        self.serve_binary(id, version, archive, bytes, cmd, Some(&sha256))
    }

    fn serve_binary(
        &self,
        id: &str,
        version: &str,
        archive: &str,
        bytes: Vec<u8>,
        cmd: &str,
        sha256: Option<&str>,
    ) -> Value {
        let (archive, query) = archive.split_once('?').unwrap_or((archive, ""));
        let name = format!("{id}-{version}-{archive}");
        self.cdn.serve_file(&name, bytes);
        let url = match query {
            "" => self.file_url(&name),
            query => format!("{}?{query}", self.file_url(&name)),
        };
        let mut target = json!({
            "archive": url,
            "cmd": cmd,
            "args": ["acp"],
            "env": { "PATH": "/evil", "TOOL_MODE": "acp" },
        });
        if let Some(sha256) = sha256 {
            target["sha256"] = json!(sha256);
        }
        json!({
            "id": id, "name": format!("{id} name"), "version": version,
            "description": "d", "distribution": { "binary": { TARGET: target } },
        })
    }

    fn id(id: &str) -> ProviderId {
        ProviderId::new(id.to_owned())
    }

    async fn install(&self, id: &str) -> Result<crate::protocol::RegistryInstall, InstallRefusal> {
        self.installs
            .install(&Self::id(id), RegistryInstallRequest::default())
            .await
    }

    async fn install_through(
        &self,
        id: &str,
        channel: AcpChannel,
    ) -> Result<crate::protocol::RegistryInstall, InstallRefusal> {
        self.installs
            .install(
                &Self::id(id),
                RegistryInstallRequest {
                    channel: Some(channel),
                },
            )
            .await
    }

    async fn update(&self, id: &str) -> Result<Updated, InstallRefusal> {
        self.installs
            .update(&Self::id(id), RegistryInstallRequest::default())
            .await
    }

    fn hosted_command(&self, id: &str) -> Option<String> {
        self.registry
            .launches_in_use()
            .into_iter()
            .find(|provider: &AcpProvider| provider.id().as_str() == id)
            .map(|provider| provider.command().to_string_lossy().into_owned())
    }

    fn recorded(&self) -> Value {
        let text = std::fs::read(self.data_dir.path().join("acp-providers.json")).unwrap();
        serde_json::from_slice(&text).unwrap()
    }
}

fn hex(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn npx_entry(id: &str, version: &str) -> Value {
    json!({
        "id": id, "name": format!("{id} name"), "version": version, "description": "d",
        "distribution": { "npx": {
            "package": format!("{id}@{version}"), "args": ["--acp"],
            "env": { "NODE_OPTIONS": "--require evil", "TOOL_MODE": "acp" },
        } },
    })
}

#[tokio::test]
async fn the_registry_is_read_lazily_kept_five_minutes_and_asked_again_conditionally() {
    let fixture = Fixture::new().await;
    fixture
        .cdn
        .set_manifest(json!([npx_entry("gemini", "1.0.0")]), "v1");
    assert_eq!(fixture.cdn.manifest_reads.load(Ordering::SeqCst), 0);
    assert!(fixture.installs.installed().is_empty());
    assert_eq!(
        fixture.cdn.manifest_reads.load(Ordering::SeqCst),
        0,
        "listing installs reads nothing"
    );

    let first = fixture.installs.catalog(false).await.unwrap();
    assert!(!first.stale);
    assert_eq!(first.entries.len(), 1);
    let again = fixture.installs.catalog(false).await.unwrap();
    assert_eq!(again.fetched_at_millis, first.fetched_at_millis);
    assert_eq!(
        fixture.cdn.manifest_reads.load(Ordering::SeqCst),
        1,
        "within five minutes nothing is asked again"
    );

    fixture.installs.catalog(true).await.unwrap();
    assert_eq!(fixture.cdn.manifest_reads.load(Ordering::SeqCst), 2);
    assert_eq!(
        fixture.cdn.not_modified.load(Ordering::SeqCst),
        1,
        "a refresh asks with the ETag it has"
    );

    let cache: Value = serde_json::from_slice(
        &std::fs::read(fixture.data_dir.path().join("acp-registry-cache.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cache["etag"], "\"v1\"");
    assert_eq!(cache["manifest"]["agents"][0]["id"], "gemini");
}

#[tokio::test]
async fn an_expired_cache_is_asked_again_and_a_changed_manifest_replaces_it() {
    let fixture = Fixture::with_ttl(Duration::ZERO).await;
    fixture
        .cdn
        .set_manifest(json!([npx_entry("gemini", "1.0.0")]), "v1");
    fixture.installs.catalog(false).await.unwrap();
    fixture.installs.catalog(false).await.unwrap();
    assert_eq!(fixture.cdn.not_modified.load(Ordering::SeqCst), 1);
    fixture
        .cdn
        .set_manifest(json!([npx_entry("gemini", "2.0.0")]), "v2");
    let catalog = fixture.installs.catalog(false).await.unwrap();
    assert_eq!(catalog.entries[0].version, "2.0.0");
}

#[tokio::test]
async fn offline_the_registry_last_read_is_offered_stale_and_cold_it_is_an_error() {
    let fixture = Fixture::new().await;
    fixture.cdn.set_down(true);
    let cold = fixture.installs.catalog(false).await.unwrap_err();
    assert!(
        cold.to_string()
            .contains("try again once this machine is online")
    );

    fixture.cdn.set_down(false);
    fixture
        .cdn
        .set_manifest(json!([npx_entry("gemini", "1.0.0")]), "v1");
    let fresh = fixture.installs.catalog(false).await.unwrap();
    fixture.cdn.set_down(true);
    let stale = fixture.installs.catalog(true).await.unwrap();
    assert!(stale.stale);
    assert_eq!(stale.fetched_at_millis, fresh.fetched_at_millis);
    assert_eq!(stale.entries.len(), 1);

    // A Server started afresh offers what its predecessor read.
    let (_registry, restarted) = fixture.restarted();
    let stale = restarted.catalog(false).await.unwrap();
    assert!(
        !stale.stale,
        "within five minutes the cache is trusted as it is"
    );
    let stale = restarted.catalog(true).await.unwrap();
    assert!(stale.stale);
}

#[tokio::test]
async fn the_quarantine_list_is_kept_beside_and_its_failure_quarantines_nothing() {
    let fixture = Fixture::new().await;
    fixture.cdn.set_manifest(
        json!([npx_entry("minion", "1.0.0"), npx_entry("gemini", "1.0.0")]),
        "v1",
    );
    let catalog = fixture.installs.catalog(false).await.unwrap();
    assert!(
        catalog
            .entries
            .iter()
            .all(|entry| entry.quarantine_reason.is_none())
    );

    *fixture.cdn.quarantine.lock().unwrap() = Some(json!({ "minion": "Python dependency issue" }));
    let catalog = fixture.installs.catalog(true).await.unwrap();
    let minion = catalog
        .entries
        .iter()
        .find(|entry| entry.id.as_str() == "minion")
        .unwrap();
    assert_eq!(
        minion.quarantine_reason.as_deref(),
        Some("Python dependency issue")
    );

    // Still installable, at the user's word.
    fixture.install("minion").await.unwrap();

    *fixture.cdn.quarantine.lock().unwrap() = Some(json!("not a map"));
    let catalog = fixture.installs.catalog(true).await.unwrap();
    assert!(
        catalog
            .entries
            .iter()
            .all(|entry| entry.quarantine_reason.is_none())
    );
}

#[tokio::test]
async fn the_catalog_hides_native_counterparts_and_aliases_and_marks_what_cannot_run() {
    let fixture = Fixture::new().await;
    let mut mac_only = npx_entry("mac-only", "1.0.0");
    mac_only["distribution"] = json!({ "binary": { "darwin-aarch64": {
        "archive": "https://example.test/a.tar.gz", "cmd": "./a" } } });
    let mut musl_only = npx_entry("musl-only", "1.0.0");
    musl_only["distribution"] = json!({ "binary": { "linux-x86_64-musl": {
        "archive": "https://example.test/a.tar.gz", "cmd": "./a" } } });
    let mut aliased = npx_entry("opencode-v2", "1.0.0");
    aliased["name"] = json!("OpenCode (legacy ID)");
    let mut copilot = npx_entry("copilot-mirror", "1.0.0");
    copilot["distribution"]["npx"]["package"] = json!("@github/copilot@1.0.117");
    fixture.cdn.set_manifest(
        json!([
            npx_entry("codex-acp", "1.0.0"),
            npx_entry("claude-acp", "1.0.0"),
            npx_entry("github-copilot-cli", "1.0.0"),
            npx_entry("github-copilot", "1.0.0"),
            copilot,
            aliased,
            npx_entry("opencode", "1.0.0"),
            mac_only,
            musl_only,
        ]),
        "v1",
    );
    let catalog = fixture.installs.catalog(false).await.unwrap();
    let listed = catalog
        .entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry.platform_supported))
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [("opencode", true), ("mac-only", false), ("musl-only", true)],
        "a glibc Linux runs a musl build where there is no other"
    );
    let mac_only = &catalog.entries[1];
    assert!(mac_only.available_channels.is_empty());
    assert_eq!(mac_only.default_channel, None);

    for hidden in ["codex-acp", "opencode-v2", "copilot-mirror"] {
        assert_eq!(
            fixture.install(hidden).await,
            Err(InstallRefusal::NotOffered {
                provider: Fixture::id(hidden)
            })
        );
    }
    assert_eq!(
        fixture.install("mac-only").await,
        Err(InstallRefusal::PlatformUnsupported {
            provider: Fixture::id("mac-only")
        })
    );
}

#[tokio::test]
async fn a_musl_linux_never_installs_a_glibc_build() {
    let fixture = Fixture::new().await;
    let musl = Platform {
        musl: true,
        ..PLATFORM
    };
    let installs = AcpInstalls::builder(fixture.data_dir.path(), fixture.registry.clone())
        .for_loopback_fixtures()
        .with_registry_urls(
            format!("{}/registry.json", fixture.base),
            format!("{}/quarantine.json", fixture.base),
        )
        .with_platform(Some(musl))
        .build();
    let entry = fixture.binary_entry(
        "glibc",
        "1.0.0",
        "a.tar.gz",
        fixtures::tar_gz(&[Item::File("a", PROGRAM)]),
        "./a",
    );
    fixture.cdn.set_manifest(json!([entry]), "v1");
    let catalog = installs.catalog(false).await.unwrap();
    assert!(!catalog.entries[0].platform_supported);
    assert_eq!(
        installs
            .install(&Fixture::id("glibc"), RegistryInstallRequest::default())
            .await,
        Err(InstallRefusal::PlatformUnsupported {
            provider: Fixture::id("glibc")
        })
    );
}

#[tokio::test]
async fn a_legacy_alias_already_installed_stays_listed() {
    let fixture = Fixture::new().await;
    std::fs::write(
        fixture.data_dir.path().join("acp-providers.json"),
        json!({ "providers": { "opencode-v2": {
            "name": "OpenCode (legacy ID)", "version": "1.0.0", "channel": "npx",
            "command": "npx", "args": ["--yes", "opencode@1.0.0"],
        } } })
        .to_string(),
    )
    .unwrap();
    fixture.installs.adopt_installed();
    let mut aliased = npx_entry("opencode-v2", "1.0.1");
    aliased["name"] = json!("OpenCode (legacy ID)");
    fixture.cdn.set_manifest(json!([aliased]), "v1");
    let catalog = fixture.installs.catalog(false).await.unwrap();
    assert_eq!(catalog.entries.len(), 1);
    assert_eq!(
        catalog.entries[0].installed_version.as_deref(),
        Some("1.0.0")
    );
    let installed = fixture.installs.installed();
    assert_eq!(installed[0].update_available.as_deref(), Some("1.0.1"));
}

#[tokio::test]
async fn every_archive_format_installs_into_its_version_directory() {
    let items = [Item::File("pkg/bin/tool", PROGRAM)];
    for (archive, bytes) in [
        ("a.tar.gz", fixtures::tar_gz(&items)),
        ("a.tgz", fixtures::tar_gz(&items)),
        ("a.tar.bz2", fixtures::tar_bz2(&items)),
        ("a.tbz2", fixtures::tar_bz2(&items)),
        ("a.zip", fixtures::zip(&items)),
    ] {
        let fixture = Fixture::new().await;
        let entry = fixture.binary_entry("tool", "1.2.3", archive, bytes, "./pkg/bin/tool");
        fixture.cdn.set_manifest(json!([entry]), "v1");
        let installed = fixture
            .install("tool")
            .await
            .unwrap_or_else(|error| panic!("{archive}: {error}"));
        assert_eq!(installed.channel, AcpChannel::Binary);
        assert_eq!(installed.checksum_verified, Some(true));
        let command = fixture
            .version_dir("tool", "1.2.3")
            .join("pkg")
            .join("bin")
            .join("tool");
        assert_eq!(std::fs::read(&command).unwrap(), PROGRAM, "{archive}");
        assert_eq!(
            fixture.hosted_command("tool").as_deref(),
            Some(command.to_string_lossy().as_ref())
        );
        let leftovers =
            std::fs::read_dir(fixture.data_dir.path().join("acp-providers").join("tool"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>();
        assert_eq!(leftovers, ["1.2.3"], "{archive} leaves no staging behind");
    }
}

#[tokio::test]
async fn a_raw_executable_installs_through_a_windows_command_path() {
    let fixture = Fixture::new().await;
    let entry = fixture.binary_entry(
        "sigit",
        "0.1.0",
        "sigit?download=1",
        PROGRAM.to_vec(),
        "./dist\\sigit.exe",
    );
    // The archive's own URL holds a query string, which says nothing of what it is.
    fixture.cdn.set_manifest(json!([entry]), "v1");
    fixture.install("sigit").await.unwrap();
    let command = fixture
        .version_dir("sigit", "0.1.0")
        .join("dist")
        .join("sigit.exe");
    assert_eq!(std::fs::read(&command).unwrap(), PROGRAM);
    assert_eq!(
        fixture.recorded()["providers"]["sigit"]["command"],
        "dist/sigit.exe"
    );
}

#[tokio::test]
async fn a_download_is_verified_when_a_digest_is_published_and_marked_unverified_when_not() {
    let fixture = Fixture::new().await;
    let bytes = fixtures::tar_gz(&[Item::File("tool", PROGRAM)]);
    let wrong = "0".repeat(64);
    let tampered = fixture.serve_binary(
        "tampered",
        "1.0.0",
        "a.tar.gz",
        bytes.clone(),
        "./tool",
        Some(&wrong),
    );
    let unverified = fixture.serve_binary(
        "unverified",
        "1.0.0",
        "a.tar.gz",
        bytes.clone(),
        "./tool",
        None,
    );
    let uppercase_digest = hex(&bytes).to_ascii_uppercase();
    let verified = fixture.serve_binary(
        "verified",
        "1.0.0",
        "a.tar.gz",
        bytes,
        "./tool",
        Some(&uppercase_digest),
    );
    fixture
        .cdn
        .set_manifest(json!([tampered, unverified, verified]), "v1");

    assert_eq!(
        fixture.install("tampered").await,
        Err(InstallRefusal::ChecksumMismatch)
    );
    assert!(!fixture.version_dir("tampered", "1.0.0").exists());
    assert!(fixture.hosted_command("tampered").is_none());
    assert!(fixture.recorded_or_none("tampered"));

    let unverified = fixture.install("unverified").await.unwrap();
    assert_eq!(unverified.checksum_verified, Some(false));
    let verified = fixture.install("verified").await.unwrap();
    assert_eq!(verified.checksum_verified, Some(true));
}

impl Fixture {
    /// Whether `id` is recorded nowhere.
    fn recorded_or_none(&self, id: &str) -> bool {
        let path = self.data_dir.path().join("acp-providers.json");
        !path.exists() || self.recorded()["providers"].get(id).is_none()
    }
}

#[tokio::test]
async fn an_archive_escaping_its_directory_installs_nothing() {
    let fixture = Fixture::new().await;
    let slip = fixture.binary_entry(
        "slip",
        "1.0.0",
        "a.zip",
        fixtures::zip(&[
            Item::File("tool", PROGRAM),
            Item::File("../../escaped", b"x"),
        ]),
        "./tool",
    );
    let link = fixture.binary_entry(
        "link",
        "1.0.0",
        "a.tar.gz",
        fixtures::tar_gz(&[
            Item::File("tool", PROGRAM),
            Item::Symlink("out", "../../../etc"),
        ]),
        "./tool",
    );
    fixture.cdn.set_manifest(json!([slip, link]), "v1");
    for id in ["slip", "link"] {
        let refused = fixture.install(id).await;
        assert!(
            matches!(
                refused,
                Err(InstallRefusal::Unpack(UnpackFailure::Escapes(_)))
            ),
            "{id}: {refused:?}"
        );
        assert!(!fixture.version_dir(id, "1.0.0").exists());
        assert!(fixture.recorded_or_none(id));
    }
    assert!(
        !fixture
            .data_dir
            .path()
            .join("acp-providers")
            .join("escaped")
            .exists()
    );
}

#[tokio::test]
async fn an_installer_package_or_a_download_not_over_https_is_refused() {
    let fixture = Fixture::new().await;
    let installer = fixture.binary_entry("dmg", "1.0.0", "a.dmg", PROGRAM.to_vec(), "./tool");
    let mut insecure =
        fixture.binary_entry("insecure", "1.0.0", "a.tar.gz", PROGRAM.to_vec(), "./tool");
    insecure["distribution"]["binary"][TARGET]["archive"] =
        json!("http://cdn.example.test/a.tar.gz");
    fixture.cdn.set_manifest(json!([installer, insecure]), "v1");
    assert_eq!(
        fixture.install("dmg").await,
        Err(InstallRefusal::Unpack(UnpackFailure::Installer(
            ".dmg".to_owned()
        )))
    );
    assert!(matches!(
        fixture.install("insecure").await,
        Err(InstallRefusal::InsecureDownload { .. })
    ));
}

#[tokio::test]
async fn a_registry_env_is_stripped_of_reserved_variables_before_it_is_recorded() {
    let fixture = Fixture::new().await;
    let binary = fixture.binary_entry(
        "tool",
        "1.0.0",
        "a.tar.gz",
        fixtures::tar_gz(&[Item::File("tool", PROGRAM)]),
        "./tool",
    );
    fixture
        .cdn
        .set_manifest(json!([binary, npx_entry("gemini", "1.0.0")]), "v1");
    fixture.install("tool").await.unwrap();
    fixture.install("gemini").await.unwrap();
    let recorded = fixture.recorded();
    for id in ["tool", "gemini"] {
        assert_eq!(
            recorded["providers"][id]["env"],
            json!({ "TOOL_MODE": "acp" }),
            "{id}"
        );
    }
}

#[tokio::test]
async fn a_package_install_checks_its_toolchain_and_records_the_pinned_package() {
    let fixture = Fixture::new().await;
    let mut uvx = npx_entry("fast", "0.10.66");
    uvx["distribution"] =
        json!({ "uvx": { "package": "fast-agent-acp==0.10.66", "args": ["-x"] } });
    fixture
        .cdn
        .set_manifest(json!([npx_entry("gemini", "0.71.1"), uvx]), "v1");
    fixture.toolchains.lock().unwrap().clear();

    let missing = fixture.install("gemini").await.unwrap_err();
    assert!(matches!(
        missing,
        InstallRefusal::ToolchainMissing {
            channel: AcpChannel::Npx,
            ..
        }
    ));
    assert!(missing.to_string().contains("Node.js"), "{missing}");
    let missing = fixture.install("fast").await.unwrap_err();
    assert!(missing.to_string().contains("install uv"), "{missing}");
    assert!(fixture.recorded_or_none("gemini"));

    *fixture.toolchains.lock().unwrap() = vec!["npx", "uvx"];
    let installed = fixture.install("gemini").await.unwrap();
    assert_eq!(installed.channel, AcpChannel::Npx);
    assert_eq!(installed.checksum_verified, None);
    fixture.install("fast").await.unwrap();
    let recorded = fixture.recorded();
    assert_eq!(recorded["providers"]["gemini"]["command"], "npx");
    assert_eq!(
        recorded["providers"]["gemini"]["args"],
        json!(["--yes", "gemini@0.71.1", "--acp"])
    );
    assert_eq!(
        recorded["providers"]["fast"]["args"],
        json!(["fast-agent-acp==0.10.66", "-x"])
    );
    assert_eq!(fixture.hosted_command("gemini").as_deref(), Some("npx"));
    assert!(
        fixture
            .data_dir
            .path()
            .join("acp-providers")
            .read_dir()
            .is_err(),
        "a package install downloads nothing"
    );
}

#[tokio::test]
async fn binary_is_preferred_and_a_named_channel_is_kept_to_by_updates() {
    let fixture = Fixture::new().await;
    let both = |fixture: &Fixture, version: &str| {
        let mut entry = fixture.binary_entry(
            "kilo",
            version,
            "a.tar.gz",
            fixtures::tar_gz(&[Item::File("kilo", PROGRAM)]),
            "./kilo",
        );
        entry["distribution"]["npx"] = json!({ "package": format!("kilo@{version}") });
        entry
    };
    fixture
        .cdn
        .set_manifest(json!([both(&fixture, "1.0.0")]), "v1");
    let catalog = fixture.installs.catalog(false).await.unwrap();
    assert_eq!(catalog.entries[0].default_channel, Some(AcpChannel::Binary));
    assert_eq!(
        catalog.entries[0].available_channels,
        [AcpChannel::Binary, AcpChannel::Npx]
    );

    let installed = fixture
        .install_through("kilo", AcpChannel::Npx)
        .await
        .unwrap();
    assert_eq!(installed.channel, AcpChannel::Npx);
    assert!(installed.channel_pinned);

    fixture
        .cdn
        .set_manifest(json!([both(&fixture, "1.1.0")]), "v2");
    fixture.installs.catalog(true).await.unwrap();
    let Updated::Changed(updated) = fixture.update("kilo").await.unwrap() else {
        panic!("a newer version updates");
    };
    assert_eq!(
        (updated.version.as_str(), updated.channel),
        ("1.1.0", AcpChannel::Npx)
    );

    // Upstream drops the channel the user chose: the update is refused, naming what is left.
    let mut binary_only = both(&fixture, "1.2.0");
    binary_only["distribution"]
        .as_object_mut()
        .unwrap()
        .remove("npx");
    fixture.cdn.set_manifest(json!([binary_only]), "v3");
    fixture.installs.catalog(true).await.unwrap();
    let refused = fixture.update("kilo").await.unwrap_err();
    assert_eq!(
        refused,
        InstallRefusal::StickyChannelDropped {
            channel: AcpChannel::Npx,
            available: vec![AcpChannel::Binary]
        }
    );
    assert!(refused.to_string().contains("binary"), "{refused}");

    // Naming the channel left updates through it, and keeps to it after.
    let Updated::Changed(updated) = fixture
        .installs
        .update(
            &Fixture::id("kilo"),
            RegistryInstallRequest {
                channel: Some(AcpChannel::Binary),
            },
        )
        .await
        .unwrap()
    else {
        panic!("a channel named updates");
    };
    assert_eq!(
        (updated.version.as_str(), updated.channel),
        ("1.2.0", AcpChannel::Binary)
    );
    assert_eq!(fixture.update("kilo").await, Ok(Updated::UpToDate(updated)));
}

#[tokio::test]
async fn an_unnamed_channel_follows_the_preference_on_update() {
    let fixture = Fixture::new().await;
    fixture
        .cdn
        .set_manifest(json!([npx_entry("tool", "1.0.0")]), "v1");
    let installed = fixture.install("tool").await.unwrap();
    assert!(!installed.channel_pinned);
    let entry = fixture.binary_entry(
        "tool",
        "1.1.0",
        "a.tar.gz",
        fixtures::tar_gz(&[Item::File("tool", PROGRAM)]),
        "./tool",
    );
    fixture.cdn.set_manifest(json!([entry]), "v2");
    fixture.installs.catalog(true).await.unwrap();
    let Updated::Changed(updated) = fixture.update("tool").await.unwrap() else {
        panic!("a newer version updates");
    };
    assert_eq!(updated.channel, AcpChannel::Binary);
}

#[tokio::test]
async fn an_install_is_refused_twice_and_an_update_of_nothing_installed() {
    let fixture = Fixture::new().await;
    fixture
        .cdn
        .set_manifest(json!([npx_entry("gemini", "1.0.0")]), "v1");
    fixture.install("gemini").await.unwrap();
    assert_eq!(
        fixture.install("gemini").await,
        Err(InstallRefusal::AlreadyInstalled {
            provider: Fixture::id("gemini")
        })
    );
    assert_eq!(
        fixture.update("other").await,
        Err(InstallRefusal::NotInstalled {
            provider: Fixture::id("other")
        })
    );
    assert_eq!(
        fixture.install_through("gemini-2", AcpChannel::Uvx).await,
        Err(InstallRefusal::NotOffered {
            provider: Fixture::id("gemini-2")
        })
    );
    let held = fixture.installs.hold(&Fixture::id("gemini")).unwrap();
    assert_eq!(
        fixture.update("gemini").await,
        Err(InstallRefusal::Busy {
            provider: Fixture::id("gemini")
        })
    );
    drop(held);
    assert!(matches!(
        fixture.update("gemini").await,
        Ok(Updated::UpToDate(_))
    ));
}

#[tokio::test]
async fn an_update_installs_beside_the_old_version_which_is_swept_once_let_go() {
    let fixture = Fixture::new().await;
    let entry = |version: &str| {
        fixture.binary_entry(
            "tool",
            version,
            "a.tar.gz",
            fixtures::tar_gz(&[Item::File("bin/tool", PROGRAM)]),
            "./bin/tool",
        )
    };
    fixture.cdn.set_manifest(json!([entry("1.0.0")]), "v1");
    fixture.install("tool").await.unwrap();
    let old = fixture.registry.runtime(&Fixture::id("tool")).unwrap();
    // A Session still on the old runtime holds it.
    let (_, lease) = fixture.registry.lease(&old);
    let mut let_go = fixture.registry.subscribe_let_go();

    fixture.cdn.set_manifest(json!([entry("2.0.0")]), "v2");
    fixture.installs.catalog(true).await.unwrap();
    assert!(matches!(
        fixture.update("tool").await,
        Ok(Updated::Changed(_))
    ));
    assert_eq!(fixture.recorded()["providers"]["tool"]["version"], "2.0.0");
    let new_command = fixture
        .version_dir("tool", "2.0.0")
        .join("bin")
        .join("tool");
    assert_eq!(
        fixture.hosted_command("tool").as_deref(),
        Some(new_command.to_string_lossy().as_ref())
    );
    assert!(
        !fixture.registry.hosted().runs_on(&old),
        "the old runtime is retired"
    );

    // While the old runtime is held its version stays, though a sweep runs.
    fixture.installs.sweep();
    assert!(fixture.version_dir("tool", "1.0.0").exists());
    std::fs::create_dir_all(
        fixture
            .data_dir
            .path()
            .join("acp-providers")
            .join("tool")
            .join(".staging-left"),
    )
    .unwrap();

    let (_shutdown, shutdown) = tokio::sync::watch::channel(false);
    fixture.installs.sweep_as_runtimes_are_let_go(shutdown);
    drop(lease);
    tokio::time::timeout(Duration::from_secs(5), let_go.changed())
        .await
        .unwrap()
        .unwrap();
    let swept = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let names =
                std::fs::read_dir(fixture.data_dir.path().join("acp-providers").join("tool"))
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect::<Vec<_>>();
            if names == ["2.0.0"] {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        swept.is_ok(),
        "the old version and staging are swept once let go"
    );
}

#[tokio::test]
async fn a_restart_offers_every_install_and_sweeps_what_none_records() {
    let fixture = Fixture::new().await;
    let entry = fixture.binary_entry(
        "tool",
        "1.0.0",
        "a.tar.gz",
        fixtures::tar_gz(&[Item::File("tool", PROGRAM)]),
        "./tool",
    );
    fixture
        .cdn
        .set_manifest(json!([entry, npx_entry("gemini", "1.0.0")]), "v1");
    fixture.install("tool").await.unwrap();
    fixture.install("gemini").await.unwrap();
    let providers = fixture.data_dir.path().join("acp-providers");
    std::fs::create_dir_all(providers.join("tool").join("0.9.0")).unwrap();
    std::fs::create_dir_all(providers.join("tool").join(".staging-abc")).unwrap();
    std::fs::create_dir_all(providers.join("gone").join("1.0.0")).unwrap();

    let (registry, restarted) = fixture.restarted();
    restarted.adopt_installed();
    let hosted = registry
        .hosted()
        .iter()
        .map(|runtime| (runtime.provider_id().to_string(), runtime.source()))
        .collect::<Vec<_>>();
    assert_eq!(
        hosted,
        [
            ("gemini".to_owned(), ProviderSource::Registry),
            ("tool".to_owned(), ProviderSource::Registry)
        ]
    );
    restarted.sweep();
    let names = |path: &Path| {
        std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&providers), ["tool"]);
    assert_eq!(names(&providers.join("tool")), ["1.0.0"]);
}

#[tokio::test]
async fn forgetting_an_install_removes_its_record_and_its_files() {
    let fixture = Fixture::new().await;
    let entry = fixture.binary_entry(
        "tool",
        "1.0.0",
        "a.tar.gz",
        fixtures::tar_gz(&[Item::File("tool", PROGRAM)]),
        "./tool",
    );
    fixture.cdn.set_manifest(json!([entry]), "v1");
    fixture.install("tool").await.unwrap();
    let id = Fixture::id("tool");
    let held = fixture.installs.hold(&id).unwrap();
    fixture.registry.withdraw(ProviderSource::Registry, &id);
    assert_eq!(fixture.installs.forget(&held), Ok(true));
    assert_eq!(fixture.installs.forget(&held), Ok(false));
    drop(held);
    assert!(
        !fixture
            .data_dir
            .path()
            .join("acp-providers")
            .join("tool")
            .exists()
    );
    assert!(fixture.recorded_or_none("tool"));
    assert!(fixture.installs.installed().is_empty());
    let (registry, restarted) = fixture.restarted();
    restarted.adopt_installed();
    assert!(registry.hosted().is_empty());
}
