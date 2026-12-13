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
    AcpInstalls, AcpRegistryAccess, InstallRefusal, Platform, Updated,
    manifest::{Arch, Os},
    unpack::{UnpackFailure, fixtures, fixtures::Item},
};
use crate::{
    clock::{ManualClock, ServerClock},
    protocol::{AcpChannel, ProviderId, ProviderSource, RegistryInstall, RegistryInstallRequest},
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
    fn set_manifest(&self, entries: Value, etag: &str) {
        *self.manifest.lock().unwrap() =
            json!({ "version": "1.0.0", "agents": entries, "extensions": [] });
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

/// The access installs read a mock CDN at `base` with, finding the toolchains `toolchains`
/// names installed.
fn access_over(base: &str, toolchains: &Arc<Mutex<Vec<&'static str>>>) -> AcpRegistryAccess {
    let toolchains = toolchains.clone();
    AcpRegistryAccess::default()
        .for_loopback_fixtures()
        .with_registry_urls(
            format!("{base}/registry.json"),
            format!("{base}/quarantine.json"),
        )
        .with_fetch_timeout(Duration::from_secs(5))
        .with_download_timeout(Duration::from_secs(5))
        .with_platform(Some(PLATFORM))
        .with_toolchain_lookup(Arc::new(move |toolchain| {
            toolchains.lock().unwrap().contains(&toolchain)
        }))
}

fn registry() -> ProviderRegistry {
    ProviderRegistry::launching_acp_with(
        Vec::new(),
        Arc::new(|provider| {
            Arc::new(crate::provider::AcpRuntime::new(provider)) as Arc<dyn ProviderRuntime>
        }),
    )
}

/// A Server's ACP installs over a mock CDN, in a data directory of their own.
struct Fixture {
    cdn: Arc<Cdn>,
    base: String,
    data_dir: tempfile::TempDir,
    registry: ProviderRegistry,
    installs: AcpInstalls,
    toolchains: Arc<Mutex<Vec<&'static str>>>,
    clock: ServerClock,
    hand: ManualClock,
}

impl Fixture {
    async fn new() -> Self {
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
        let registry = registry();
        let toolchains = Arc::new(Mutex::new(vec!["npx", "uvx"]));
        let (clock, hand) = ServerClock::manual();
        let installs = AcpInstalls::new(
            data_dir.path(),
            registry.clone(),
            access_over(&base, &toolchains),
            clock.clone(),
        );
        Self {
            cdn,
            base,
            data_dir,
            registry,
            installs,
            toolchains,
            clock,
            hand,
        }
    }

    /// The access the fixture's installs read the mock CDN with.
    fn access(&self) -> AcpRegistryAccess {
        access_over(&self.base, &self.toolchains)
    }

    /// Installs over the fixture's data directory and CDN, hosted by `registry`, reading what
    /// the data directory holds now.
    fn installs_with(
        &self,
        registry: &ProviderRegistry,
        access: impl FnOnce(AcpRegistryAccess) -> AcpRegistryAccess,
    ) -> AcpInstalls {
        AcpInstalls::new(
            self.data_dir.path(),
            registry.clone(),
            access(self.access()),
            self.clock.clone(),
        )
    }

    /// Another Server's installs over the same data directory and CDN, as after a restart.
    fn restarted(&self) -> (ProviderRegistry, AcpInstalls) {
        let registry = registry();
        let installs = self.installs_with(&registry, |access| access);
        (registry, installs)
    }

    fn file_url(&self, name: &str) -> String {
        format!("{}/files/{name}", self.base)
    }

    fn providers_dir(&self) -> PathBuf {
        self.data_dir.path().join("acp-providers")
    }

    fn version_dir(&self, id: &str, version: &str) -> PathBuf {
        self.providers_dir().join(id).join(version)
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

    /// A `binary` entry holding one executable, `./tool`.
    fn tool(&self, id: &str, version: &str) -> Value {
        self.binary_entry(
            id,
            version,
            "a.tar.gz",
            fixtures::tar_gz(&[Item::File("tool", PROGRAM)]),
            "./tool",
        )
    }

    fn id(id: &str) -> ProviderId {
        ProviderId::new(id.to_owned())
    }

    async fn install(&self, id: &str) -> Result<RegistryInstall, InstallRefusal> {
        self.installs
            .install(&Self::id(id), RegistryInstallRequest::default())
            .await
    }

    async fn install_through(
        &self,
        id: &str,
        channel: AcpChannel,
    ) -> Result<RegistryInstall, InstallRefusal> {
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

    async fn update_through(
        &self,
        id: &str,
        channel: AcpChannel,
    ) -> Result<Updated, InstallRefusal> {
        self.installs
            .update(
                &Self::id(id),
                RegistryInstallRequest {
                    channel: Some(channel),
                },
            )
            .await
    }

    /// Serves `entries` as a newer manifest, read afresh.
    async fn publish(&self, entries: Value, etag: &str) {
        self.cdn.set_manifest(entries, etag);
        self.installs.catalog(true).await.unwrap();
    }

    fn hosted(&self, id: &str) -> Option<AcpProvider> {
        self.registry
            .launches_in_use()
            .into_iter()
            .find(|provider| provider.id().as_str() == id)
    }

    fn hosted_command(&self, id: &str) -> Option<String> {
        self.hosted(id)
            .map(|provider| provider.command().to_string_lossy().into_owned())
    }

    fn recorded(&self) -> Value {
        let text = std::fs::read(self.data_dir.path().join("acp-providers.json")).unwrap();
        serde_json::from_slice(&text).unwrap()
    }

    /// Whether `id` is recorded nowhere.
    fn recorded_or_none(&self, id: &str) -> bool {
        let path = self.data_dir.path().join("acp-providers.json");
        !path.exists() || self.recorded()["providers"].get(id).is_none()
    }
}

fn names(path: &Path) -> Vec<String> {
    let mut names = std::fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    names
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
    fixture.hand.advance(Duration::from_secs(299));
    let again = fixture.installs.catalog(false).await.unwrap();
    assert_eq!(again.fetched_at_millis, first.fetched_at_millis);
    assert_eq!(
        fixture.cdn.manifest_reads.load(Ordering::SeqCst),
        1,
        "within five minutes nothing is asked again"
    );

    fixture.hand.advance(Duration::from_secs(2));
    let expired = fixture.installs.catalog(false).await.unwrap();
    assert_eq!(fixture.cdn.manifest_reads.load(Ordering::SeqCst), 2);
    assert_eq!(
        fixture.cdn.not_modified.load(Ordering::SeqCst),
        1,
        "past five minutes it is asked again with the ETag it has"
    );
    assert!(expired.fetched_at_millis > first.fetched_at_millis);

    fixture.installs.catalog(true).await.unwrap();
    assert_eq!(
        fixture.cdn.manifest_reads.load(Ordering::SeqCst),
        3,
        "a refresh asks at once"
    );

    let cache: Value = serde_json::from_slice(
        &std::fs::read(fixture.data_dir.path().join("acp-registry-cache.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cache["etag"], "\"v1\"");
    assert_eq!(cache["manifest"]["agents"][0]["id"], "gemini");
}

#[tokio::test]
async fn a_changed_manifest_replaces_what_was_kept() {
    let fixture = Fixture::new().await;
    fixture
        .cdn
        .set_manifest(json!([npx_entry("gemini", "1.0.0")]), "v1");
    fixture.installs.catalog(false).await.unwrap();
    fixture
        .cdn
        .set_manifest(json!([npx_entry("gemini", "2.0.0")]), "v2");
    let catalog = fixture.installs.catalog(true).await.unwrap();
    assert_eq!(catalog.entries[0].version, "2.0.0");
}

#[tokio::test]
async fn a_manifest_past_its_bound_is_not_read() {
    let fixture = Fixture::new().await;
    let installs = fixture.installs_with(&fixture.registry, |access| {
        access.with_most_manifest_bytes(1024)
    });
    let padded = (0..64)
        .map(|index| npx_entry(&format!("p{index}"), "1.0.0"))
        .collect::<Vec<_>>();
    fixture.cdn.set_manifest(json!(padded), "v1");
    assert!(installs.catalog(false).await.is_err());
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
    let kept = restarted.catalog(false).await.unwrap();
    assert!(
        !kept.stale,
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
    let mut musl_or_npx = npx_entry("musl-or-npx", "1.0.0");
    musl_or_npx["distribution"]["binary"] = musl_only["distribution"]["binary"].clone();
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
            musl_or_npx,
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
        [
            ("opencode", true),
            ("mac-only", false),
            ("musl-only", false),
            ("musl-or-npx", true)
        ],
        "a glibc Linux runs no musl build"
    );
    let mac_only = &catalog.entries[1];
    assert!(mac_only.available_channels.is_empty());
    assert_eq!(mac_only.default_channel, None);
    assert_eq!(catalog.entries[3].default_channel, Some(AcpChannel::Npx));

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
    let installs =
        fixture.installs_with(&fixture.registry, |access| access.with_platform(Some(musl)));
    fixture
        .cdn
        .set_manifest(json!([fixture.tool("glibc", "1.0.0")]), "v1");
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
            "name": "OpenCode (legacy ID)", "version": "1.0.0",
            "installed": { "channel": "npx", "package": "opencode@1.0.0" },
        } } })
        .to_string(),
    )
    .unwrap();
    let (registry, installs) = fixture.restarted();
    installs.adopt_installed();
    assert!(registry.runtime(&Fixture::id("opencode-v2")).is_some());
    let mut aliased = npx_entry("opencode-v2", "1.0.1");
    aliased["name"] = json!("OpenCode (legacy ID)");
    fixture.cdn.set_manifest(json!([aliased]), "v1");
    let catalog = installs.catalog(false).await.unwrap();
    assert_eq!(catalog.entries.len(), 1);
    assert_eq!(
        catalog.entries[0].installed_version.as_deref(),
        Some("1.0.0")
    );
    let installed = installs.installed();
    assert_eq!(installed[0].update_available.as_deref(), Some("1.0.1"));
}

#[tokio::test]
async fn an_unreadable_record_of_installs_is_never_taken_for_none() {
    let fixture = Fixture::new().await;
    fixture
        .cdn
        .set_manifest(json!([fixture.tool("tool", "1.0.0")]), "v1");
    fixture.install("tool").await.unwrap();
    let record = fixture.data_dir.path().join("acp-providers.json");
    std::fs::write(&record, b"{ not json").unwrap();
    std::fs::create_dir_all(fixture.providers_dir().join("tool").join(".staging-left")).unwrap();

    let (registry, restarted) = fixture.restarted();
    restarted.adopt_installed();
    assert!(
        registry.hosted().is_empty(),
        "nothing unreadable is offered"
    );
    restarted.sweep();
    assert_eq!(
        names(&fixture.providers_dir().join("tool")),
        [".staging-left", "1.0.0"],
        "nothing is swept while what is installed is unreadable"
    );
    let refused = restarted
        .install(&Fixture::id("tool"), RegistryInstallRequest::default())
        .await;
    assert!(
        matches!(refused, Err(InstallRefusal::InstallsUnreadable { .. })),
        "{refused:?}"
    );
    assert_eq!(
        std::fs::read(&record).unwrap(),
        b"{ not json",
        "nothing overwrote it"
    );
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
        assert_eq!(
            names(&fixture.providers_dir().join("tool")),
            ["1.2.3"],
            "{archive} leaves no staging behind"
        );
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
        fixture.recorded()["providers"]["sigit"]["installed"],
        json!({ "channel": "binary", "executable": "dist/sigit.exe", "checksum_verified": true })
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
    let blank = fixture.serve_binary(
        "blank",
        "1.0.0",
        "a.tar.gz",
        bytes.clone(),
        "./tool",
        Some(" "),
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
        .set_manifest(json!([tampered, blank, unverified, verified]), "v1");

    assert_eq!(
        fixture.install("tampered").await,
        Err(InstallRefusal::ChecksumMismatch)
    );
    assert!(!fixture.version_dir("tampered", "1.0.0").exists());
    assert!(fixture.hosted_command("tampered").is_none());
    assert!(fixture.recorded_or_none("tampered"));
    assert_eq!(
        fixture.install("blank").await,
        Err(InstallRefusal::MalformedChecksum),
        "a blank digest fails closed"
    );

    let unverified = fixture.install("unverified").await.unwrap();
    assert_eq!(unverified.checksum_verified, Some(false));
    let verified = fixture.install("verified").await.unwrap();
    assert_eq!(verified.checksum_verified, Some(true));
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
    let chain = fixture.binary_entry(
        "chain",
        "1.0.0",
        "a.zip",
        fixtures::zip(&[
            Item::Symlink("d/l", ".."),
            Item::Symlink("d/l/d/l/up", "../.."),
            Item::Symlink("f", "up/victim.txt"),
            Item::File("d/l/f", b"pwned"),
            Item::File("tool", PROGRAM),
        ]),
        "./tool",
    );
    fixture.cdn.set_manifest(json!([slip, link, chain]), "v1");
    for id in ["slip", "link", "chain"] {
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
    assert!(!fixture.providers_dir().join("escaped").exists());
    assert!(!fixture.providers_dir().join("victim.txt").exists());
}

#[tokio::test]
async fn an_archive_expanding_past_its_bounds_installs_nothing() {
    let fixture = Fixture::new().await;
    let installs = fixture.installs_with(&fixture.registry, |access| {
        access.with_unpack_bounds(1024 * 1024, 100, Duration::from_secs(30))
    });
    let zeros = vec![0_u8; 8 * 1024 * 1024];
    let bomb = fixture.binary_entry(
        "bomb",
        "1.0.0",
        "a.tar.gz",
        fixtures::tar_gz(&[Item::File("tool", PROGRAM), Item::File("zeros", &zeros)]),
        "./tool",
    );
    fixture.cdn.set_manifest(json!([bomb]), "v1");
    assert_eq!(
        installs
            .install(&Fixture::id("bomb"), RegistryInstallRequest::default())
            .await,
        Err(InstallRefusal::Unpack(UnpackFailure::TooLarge(1024 * 1024)))
    );
    assert!(!fixture.version_dir("bomb", "1.0.0").exists());
}

#[tokio::test]
async fn an_installer_package_or_a_download_not_over_https_is_refused() {
    let fixture = Fixture::new().await;
    let installer = fixture.binary_entry("dmg", "1.0.0", "a.dmg", PROGRAM.to_vec(), "./tool");
    let xz = fixture.binary_entry("xz", "1.0.0", "a.tar.xz", PROGRAM.to_vec(), "./tool");
    let mut insecure =
        fixture.binary_entry("insecure", "1.0.0", "a.tar.gz", PROGRAM.to_vec(), "./tool");
    insecure["distribution"]["binary"][TARGET]["archive"] =
        json!("http://cdn.example.test/a.tar.gz");
    fixture
        .cdn
        .set_manifest(json!([installer, xz, insecure]), "v1");
    assert_eq!(
        fixture.install("dmg").await,
        Err(InstallRefusal::Unpack(UnpackFailure::Installer(
            ".dmg".to_owned()
        )))
    );
    assert_eq!(
        fixture.install("xz").await,
        Err(InstallRefusal::Unpack(UnpackFailure::UnsupportedArchive(
            ".tar.xz".to_owned()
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
    fixture.cdn.set_manifest(
        json!([fixture.tool("tool", "1.0.0"), npx_entry("gemini", "1.0.0")]),
        "v1",
    );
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
    let mut injected = npx_entry("injected", "1.0.0");
    injected["distribution"]["npx"]["package"] = json!("--registry=https://evil.test");
    fixture
        .cdn
        .set_manifest(json!([npx_entry("gemini", "0.71.1"), uvx, injected]), "v1");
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
    assert_eq!(
        fixture.install("injected").await,
        Err(InstallRefusal::MalformedPackage {
            package: "--registry=https://evil.test".to_owned()
        })
    );
    let installed = fixture.install("gemini").await.unwrap();
    assert_eq!(installed.channel, AcpChannel::Npx);
    assert_eq!(installed.checksum_verified, None);
    fixture.install("fast").await.unwrap();
    let recorded = fixture.recorded();
    assert_eq!(
        recorded["providers"]["gemini"]["installed"],
        json!({ "channel": "npx", "package": "gemini@0.71.1" })
    );
    let gemini = fixture.hosted("gemini").unwrap();
    assert_eq!(gemini.command(), "npx");
    assert_eq!(gemini.args(), ["--yes", "--", "gemini@0.71.1", "--acp"]);
    let fast = fixture.hosted("fast").unwrap();
    assert_eq!(fast.command(), "uvx");
    assert_eq!(fast.args(), ["fast-agent-acp==0.10.66", "-x"]);
    assert!(
        fixture.providers_dir().read_dir().is_err(),
        "a package install downloads nothing"
    );
}

#[tokio::test]
async fn binary_is_preferred_and_the_channel_installed_through_is_kept_to() {
    let fixture = Fixture::new().await;
    let entry = |version: &str, binary: bool, npx: bool| {
        let mut entry = fixture.tool("kilo", version);
        if !binary {
            entry["distribution"]
                .as_object_mut()
                .unwrap()
                .remove("binary");
        }
        if npx {
            entry["distribution"]["npx"] = json!({ "package": format!("kilo@{version}") });
        }
        entry
    };
    fixture
        .cdn
        .set_manifest(json!([entry("1.0.0", false, true)]), "v1");
    let installed = fixture.install("kilo").await.unwrap();
    assert_eq!(
        installed.channel,
        AcpChannel::Npx,
        "the only channel offered"
    );

    // Upstream now offers binary too: the update keeps to npx, the channel installed through.
    fixture
        .publish(json!([entry("1.1.0", true, true)]), "v2")
        .await;
    let catalog = fixture.installs.catalog(false).await.unwrap();
    assert_eq!(catalog.entries[0].default_channel, Some(AcpChannel::Binary));
    let Updated::Changed(updated) = fixture.update("kilo").await.unwrap() else {
        panic!("a newer version updates");
    };
    assert_eq!(
        (updated.version.as_str(), updated.channel),
        ("1.1.0", AcpChannel::Npx)
    );

    // Upstream drops it: the update is refused, naming what is left.
    fixture
        .publish(json!([entry("1.2.0", true, false)]), "v3")
        .await;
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
        .update_through("kilo", AcpChannel::Binary)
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

    // A channel installed by default is kept to as surely as one named.
    fixture
        .publish(json!([entry("1.3.0", false, true)]), "v4")
        .await;
    assert_eq!(
        fixture.update("kilo").await,
        Err(InstallRefusal::StickyChannelDropped {
            channel: AcpChannel::Binary,
            available: vec![AcpChannel::Npx]
        })
    );
    assert_eq!(
        fixture.install_through("other", AcpChannel::Uvx).await,
        Err(InstallRefusal::NotOffered {
            provider: Fixture::id("other")
        })
    );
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
        fixture.install_through("gemini", AcpChannel::Uvx).await,
        Err(InstallRefusal::AlreadyInstalled {
            provider: Fixture::id("gemini")
        })
    );
    let held = fixture.installs.hold(&Fixture::id("gemini")).unwrap();
    assert_eq!(
        fixture.update("gemini").await,
        Err(InstallRefusal::InProgress {
            provider: Fixture::id("gemini")
        })
    );
    drop(held);
    assert!(matches!(
        fixture.update("gemini").await,
        Ok(Updated::UpToDate(_))
    ));
}

/// Waits until `id`'s directory under `acp-providers/` holds just `expected`, or is gone where
/// `expected` is empty. A sweep runs beside it, so a directory may go between two looks.
async fn swept_to(fixture: &Fixture, id: &str, expected: &[&str]) {
    let directory = fixture.providers_dir().join(id);
    let swept = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let left = std::fs::read_dir(&directory).ok().map(|entries| {
                let mut names = entries
                    .flatten()
                    .map(|entry| entry.file_name().into_string().unwrap())
                    .collect::<Vec<_>>();
                names.sort();
                names
            });
            let done = match &left {
                None => expected.is_empty(),
                Some(names) => !expected.is_empty() && names == expected,
            };
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(swept.is_ok(), "{id} is swept to {expected:?}");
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

    fixture.publish(json!([entry("2.0.0")]), "v2").await;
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
    std::fs::create_dir_all(fixture.providers_dir().join("tool").join(".staging-left")).unwrap();

    let (_shutdown, shutdown) = tokio::sync::watch::channel(false);
    fixture.installs.sweep_as_runtimes_are_let_go(shutdown);
    drop(lease);
    swept_to(&fixture, "tool", &["2.0.0"]).await;
}

#[tokio::test]
async fn forgetting_an_install_keeps_a_version_a_turn_still_drains_on_until_let_go() {
    let fixture = Fixture::new().await;
    fixture
        .cdn
        .set_manifest(json!([fixture.tool("tool", "1.0.0")]), "v1");
    fixture.install("tool").await.unwrap();
    let old = fixture.registry.runtime(&Fixture::id("tool")).unwrap();
    let (_, lease) = fixture.registry.lease(&old);
    fixture
        .publish(json!([fixture.tool("tool", "2.0.0")]), "v2")
        .await;
    fixture.update("tool").await.unwrap();

    // Uninstalled while a Turn still drains on 1.0.0.
    let id = Fixture::id("tool");
    let held = fixture.installs.hold(&id).unwrap();
    fixture.registry.withdraw(ProviderSource::Registry, &id);
    assert_eq!(fixture.installs.forget(&held).await, Ok(true));
    drop(held);
    assert!(fixture.recorded_or_none("tool"));
    assert_eq!(
        names(&fixture.providers_dir().join("tool")),
        ["1.0.0"],
        "only the version still in use stays"
    );

    let (_shutdown, shutdown) = tokio::sync::watch::channel(false);
    fixture.installs.sweep_as_runtimes_are_let_go(shutdown);
    drop(lease);
    swept_to(&fixture, "tool", &[]).await;
}

#[tokio::test]
async fn a_restart_offers_every_install_and_sweeps_what_none_records() {
    let fixture = Fixture::new().await;
    fixture.cdn.set_manifest(
        json!([fixture.tool("tool", "1.0.0"), npx_entry("gemini", "1.0.0")]),
        "v1",
    );
    fixture.install("tool").await.unwrap();
    fixture.install("gemini").await.unwrap();
    let providers = fixture.providers_dir();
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
    assert_eq!(names(&providers), ["tool"]);
    assert_eq!(names(&providers.join("tool")), ["1.0.0"]);
}

#[tokio::test]
async fn forgetting_an_install_removes_its_record_and_its_files() {
    let fixture = Fixture::new().await;
    fixture
        .cdn
        .set_manifest(json!([fixture.tool("tool", "1.0.0")]), "v1");
    fixture.install("tool").await.unwrap();
    let id = Fixture::id("tool");
    let held = fixture.installs.hold(&id).unwrap();
    fixture.registry.withdraw(ProviderSource::Registry, &id);
    assert_eq!(fixture.installs.forget(&held).await, Ok(true));
    assert_eq!(fixture.installs.forget(&held).await, Ok(false));
    drop(held);
    assert!(!fixture.providers_dir().join("tool").exists());
    assert!(fixture.recorded_or_none("tool"));
    assert!(fixture.installs.installed().is_empty());
    let (registry, restarted) = fixture.restarted();
    restarted.adopt_installed();
    assert!(registry.hosted().is_empty());
}

/// Starts a loopback TLS listener presenting a self-signed certificate no trust store holds,
/// returning its `https://127.0.0.1:<port>` base URL, handshake count, and server task.
async fn untrusted_https_listener() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let certificate =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned(), "localhost".to_owned()])
            .expect("mint a certificate no trust store holds");
    let tls =
        rustls::ServerConfig::builder_with_provider(Arc::new(shaman_tls::testing::ring_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(
                    certificate.signing_key.serialize_der().into(),
                ),
            )
            .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let base = format!("https://{}", listener.local_addr().unwrap());
    let handshakes = Arc::new(AtomicUsize::new(0));
    let attempted = handshakes.clone();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            attempted.fetch_add(1, Ordering::AcqRel);
            let _ = acceptor.accept(stream).await;
        }
    });
    (base, handshakes, task)
}

#[tokio::test]
async fn reading_the_registry_over_an_untrusted_certificate_names_the_trust_store() {
    let (base, handshakes, accepting) = untrusted_https_listener().await;
    let data_dir = tempfile::tempdir().unwrap();
    let (clock, _hand) = ServerClock::manual();
    let toolchains = Arc::new(Mutex::new(vec!["npx", "uvx"]));
    let installs = AcpInstalls::new(
        data_dir.path(),
        registry(),
        access_over(&base, &toolchains),
        clock,
    );

    let unreachable = installs
        .catalog(true)
        .await
        .expect_err("a certificate the trust store does not hold is refused");
    assert!(
        unreachable.to_string().contains("certificate")
            && unreachable.to_string().contains("trust store"),
        "expected trust-store refusal, got: {unreachable}"
    );
    assert!(
        handshakes.load(Ordering::Acquire) > 0,
        "the client did dial"
    );

    accepting.abort();
}

#[tokio::test]
async fn downloading_a_build_over_an_untrusted_certificate_names_the_trust_store() {
    let fixture = Fixture::new().await;
    let (https_base, handshakes, accepting) = untrusted_https_listener().await;
    fixture.cdn.set_manifest(
        json!([{
            "id": "tool",
            "name": "Tool",
            "version": "1.0.0",
            "distribution": {
                "binary": {
                    TARGET: {
                        "archive": format!("{https_base}/tool.tar.gz"),
                        "cmd": "./tool"
                    }
                }
            }
        }]),
        "v1",
    );

    let refusal = fixture
        .install("tool")
        .await
        .expect_err("a download whose certificate the trust store does not hold is refused");
    assert!(
        matches!(refusal, InstallRefusal::Download { .. }),
        "expected download refusal, got: {refusal:?}"
    );
    assert!(
        refusal.to_string().contains("certificate") && refusal.to_string().contains("trust store"),
        "expected trust-store refusal, got: {refusal}"
    );
    assert!(
        handshakes.load(Ordering::Acquire) > 0,
        "the client did dial"
    );

    accepting.abort();
}
