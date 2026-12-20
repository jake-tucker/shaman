//! The Provider routes over HTTP, against a Server whose ACP Providers run on
//! runtimes that start nothing, reading an ACP Registry a fixture serves on
//! loopback. Nothing here reaches the network or runs a program.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::{
    sync::Semaphore,
    time::{Duration, timeout},
};

use crate::{
    protocol::{
        AcpChannel, AgentSelection, CreateSessionRequest, ExecutionDirectory, InitialPrompt,
        ManualAcpProviderSaved, ModelId, PromptId, ProviderCatalogStatus, ProviderId,
        ProviderInventory, ProviderInventoryEntry, ProviderKind, ProviderSource, RegistryCatalog,
        RegistryInstall, RegistryUpdate,
    },
    provider::{
        AcpProvider, AcpRegistryAccess, AcpRuntimeFactory, ErrandFuture, ProviderErrand,
        ProviderError, ProviderFuture, ProviderModelDiscovery, ProviderRegistry, ProviderRuntime,
        ProviderSessionConnection, ProviderSessionRequest,
        detection::{Machine, Platform},
    },
    server::{RunningServer, ServerConfig, ServerTimings},
};

const DEADLINE: Duration = Duration::from_secs(20);

/// An absolute command no machine has, as each platform spells one.
const MANUAL_COMMAND: &str = if cfg!(windows) {
    "C:\\manual\\bin\\acp.exe"
} else {
    "/opt/manual/bin/acp"
};

/// What a fixture's `binary` build holds: no program at all, so nothing could run it.
const BUILD: &[u8] = b"not a program";

/// A runtime standing in for a Provider, which starts nothing and offers no Models.
struct Stub {
    id: ProviderId,
    display_name: String,
    kind: ProviderKind,
    source: ProviderSource,
}

impl Stub {
    fn native(id: &str) -> Arc<dyn ProviderRuntime> {
        Arc::new(Self {
            id: ProviderId::new(id),
            display_name: id.to_owned(),
            kind: ProviderKind::Native,
            source: ProviderSource::Native,
        })
    }

    fn launching() -> AcpRuntimeFactory {
        Arc::new(|provider: AcpProvider| {
            Arc::new(Self {
                id: provider.id().clone(),
                display_name: provider.display_name().to_owned(),
                kind: ProviderKind::Acp,
                source: provider.source(),
            }) as Arc<dyn ProviderRuntime>
        })
    }
}

impl ProviderRuntime for Stub {
    fn provider_id(&self) -> ProviderId {
        self.id.clone()
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn kind(&self) -> ProviderKind {
        self.kind
    }

    fn source(&self) -> ProviderSource {
        self.source
    }

    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        Box::pin(async { Ok(ProviderModelDiscovery::new(Vec::new())) })
    }

    fn start_session(
        &self,
        _request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection> {
        Box::pin(async { Err(ProviderError::new("starts no Session")) })
    }

    fn run_errand(&self, _errand: ProviderErrand) -> ErrandFuture<'_> {
        Box::pin(async { Err(ProviderError::new("runs no Errand").into()) })
    }

    fn errand_selection(&self) -> Option<AgentSelection> {
        None
    }

    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// The ACP Registry a fixture serves: its manifest, and one `binary` build whose download is
/// held until the test lets it through.
struct Cdn {
    manifest: Mutex<Value>,
    down: AtomicBool,
    /// A download waits here for a permit; none is given until the test gives one.
    gate: Semaphore,
    asked: tokio::sync::Notify,
}

impl Cdn {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            manifest: Mutex::new(Value::Null),
            down: AtomicBool::new(false),
            gate: Semaphore::new(0),
            asked: tokio::sync::Notify::new(),
        })
    }
}

async fn manifest(State(cdn): State<Arc<Cdn>>) -> Response {
    if cdn.down.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    (StatusCode::OK, cdn.manifest.lock().unwrap().to_string()).into_response()
}

async fn build(State(cdn): State<Arc<Cdn>>) -> Response {
    cdn.asked.notify_one();
    let _permit = cdn.gate.acquire().await.unwrap();
    (StatusCode::OK, Bytes::from_static(BUILD)).into_response()
}

/// Serves `cdn` on loopback, answering its base URL.
async fn serve(cdn: Arc<Cdn>) -> String {
    let app = Router::new()
        .route("/registry.json", get(manifest))
        .route("/files/tool", get(build))
        .with_state(cdn);
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn hex(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The ACP Registry offering `tool` at `version` as a `binary` build for this platform, and
/// `gemini` through `npx`.
fn manifest_at(base: &str, version: &str) -> Value {
    let target = crate::provider::AcpRegistryPlatform::current()
        .expect("the ACP Registry keys builds for this platform")
        .target_key();
    json!({ "version": "1.0.0", "agents": [
        {
            "id": "tool", "name": "Tool", "version": version, "description": "d",
            "distribution": { "binary": { target.clone(): {
                "archive": format!("{base}/files/tool"), "cmd": "./tool", "sha256": hex(BUILD),
            } } },
        },
        {
            "id": "unchecked", "name": "Unchecked", "version": "1.0.0", "description": "d",
            "distribution": { "binary": { target: {
                "archive": format!("{base}/files/tool"), "cmd": "./tool",
            } } },
        },
        {
            "id": "gemini", "name": "Gemini CLI", "version": "0.71.1", "description": "d",
            "distribution": { "npx": { "package": "@google/gemini-cli@0.71.1", "args": ["--acp"] } },
        },
    ] })
}

/// A Server's own directories and the home its machine is looked at under.
struct Home {
    state: tempfile::TempDir,
    config: tempfile::TempDir,
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
}

impl Home {
    /// A Server's directories, with `installs` recorded installed from the ACP Registry and
    /// `document` as its `shaman.jsonc`.
    fn new(installs: Value, document: Value) -> (Self, ServerConfig) {
        let home = Self {
            state: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            workspace: tempfile::tempdir().unwrap(),
        };
        let config = ServerConfig::new(home.state.path(), "provider-routes")
            .unwrap()
            .with_config_dir(home.config.path())
            .with_home_dir(home.home.path());
        std::fs::create_dir_all(config.data_dir()).unwrap();
        std::fs::write(
            config.data_dir().join("acp-providers.json"),
            json!({ "providers": installs }).to_string(),
        )
        .unwrap();
        std::fs::write(home.document_path(), document.to_string()).unwrap();
        (home, config)
    }

    fn document_path(&self) -> std::path::PathBuf {
        self.config
            .path()
            .join(crate::settings::PRIMARY_CONFIG_FILE)
    }

    fn document(&self) -> Value {
        let text = std::fs::read_to_string(self.document_path()).unwrap();
        jsonc_parser::parse_to_serde_value::<Value>(&text, &Default::default()).unwrap()
    }

    /// Installs OpenCode where its installer puts it beneath this home, as a program that
    /// is never run.
    fn install_opencode(&self) {
        let bin = self.home.path().join(".opencode").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        #[cfg(windows)]
        std::fs::write(bin.join("opencode.cmd"), "@echo off\r\n").unwrap();
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let opencode = bin.join("opencode");
            std::fs::write(&opencode, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

/// Starts a Server hosting `codex`, whose ACP Providers run on stubs, looking at a machine
/// with nothing on it but what the test installs beneath `home`.
async fn start(home: &Home, config: ServerConfig, timings: ServerTimings) -> RunningServer {
    let registry =
        ProviderRegistry::launching_acp_with(vec![Stub::native("codex")], Stub::launching());
    let machine = Machine::bare(Platform::CURRENT).with_home(home.home.path());
    timeout(
        DEADLINE,
        super::super::start(
            config,
            registry,
            timings,
            Arc::new(crate::source_control::GitSourceControl::default()),
            Some(machine),
        ),
    )
    .await
    .expect("the Server starts in time")
    .expect("the Server starts")
}

async fn stop(server: RunningServer) {
    timeout(DEADLINE, server.shutdown())
        .await
        .expect("the Server stops in time")
        .expect("the Server stops");
}

/// The Server's loopback API, as one of its own Clients asks it.
struct Api {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl Api {
    fn of(server: &RunningServer) -> Self {
        Self {
            http: crate::runtime::loopback_http_client(),
            base: server.descriptor().base_url.clone(),
            token: server.descriptor().token.clone(),
        }
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = timeout(DEADLINE, request.send())
            .await
            .expect("the Server answers in time")
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.bytes().await.unwrap();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, body)
    }

    async fn inventory(&self) -> ProviderInventory {
        let (status, body) = self.send(Method::GET, "/v1/providers", None).await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_value(body).unwrap()
    }
}

fn id(id: &str) -> ProviderId {
    ProviderId::new(id)
}

fn entry<'a>(inventory: &'a ProviderInventory, provider: &str) -> &'a ProviderInventoryEntry {
    inventory
        .entry(&id(provider))
        .unwrap_or_else(|| panic!("{provider} is listed: {inventory:?}"))
}

fn ids(inventory: &ProviderInventory) -> Vec<&str> {
    inventory
        .providers
        .iter()
        .map(|entry| entry.id.as_str())
        .collect()
}

/// Stands in a Session on `provider` whose first Prompt is waiting, so it is Working.
fn working_session(server: &RunningServer, home: &Home, provider: &str) {
    server
        .operations()
        .session_store()
        .create(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(AgentSelection {
                provider: id(provider),
                model: ModelId::new("default"),
                options: Vec::new(),
            }),
            execution_directory: ExecutionDirectory {
                path: home.workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Work on this".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .unwrap();
    assert!(
        server
            .operations()
            .session_store()
            .works_on_provider(&id(provider))
    );
}

#[tokio::test]
async fn the_inventory_tells_each_provider_where_it_runs_from_and_finds_what_was_installed_since() {
    let (home, config) = Home::new(
        json!({ "gemini": {
            "name": "Gemini CLI", "version": "1.0.0",
            "installed": { "channel": "npx", "package": "@google/gemini-cli@1.0.0" },
        } }),
        json!({ "provider": {
            "gemini": { "acp": { "command": MANUAL_COMMAND } },
            "my-acp": {
                "displayName": "Mine",
                "acp": { "command": MANUAL_COMMAND, "args": ["--acp"], "env": { "TOKEN": "a-secret-value" } },
            },
        } }),
    );
    let server = start(&home, config, ServerTimings::default()).await;
    let api = Api::of(&server);

    let unauthenticated = api
        .http
        .get(format!("{}/v1/providers", api.base))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated.status().as_u16(), 401);

    let inventory = api.inventory().await;
    assert_eq!(ids(&inventory), ["codex", "gemini", "my-acp"]);

    let codex = entry(&inventory, "codex");
    assert_eq!(codex.kind, ProviderKind::Native);
    assert_eq!(codex.source, ProviderSource::Native);
    assert!(codex.shadowed.is_empty());
    assert!(codex.launch.is_none() && codex.registry.is_none() && codex.manual.is_none());

    let gemini = entry(&inventory, "gemini");
    assert_eq!(gemini.kind, ProviderKind::Acp);
    assert_eq!(gemini.source, ProviderSource::Manual);
    assert_eq!(gemini.shadowed, [ProviderSource::Registry]);
    assert_eq!(
        gemini.display_name, "Gemini CLI",
        "a definition by hand keeps the name its install gives it"
    );
    let install = gemini.registry.as_ref().expect("what is installed is told");
    assert_eq!(
        (install.version.as_str(), install.channel),
        ("1.0.0", AcpChannel::Npx)
    );
    assert_eq!(
        gemini.launch.as_ref().unwrap().command,
        MANUAL_COMMAND,
        "what runs is the definition by hand"
    );

    let mine = entry(&inventory, "my-acp");
    assert_eq!(mine.display_name, "Mine");
    assert!(mine.enabled);
    let launch = mine.launch.as_ref().unwrap();
    assert_eq!(launch.args, ["--acp"]);
    assert_eq!(launch.env, ["TOKEN"], "what runs is told by its env names");
    let manual = mine
        .manual
        .as_ref()
        .expect("its definition by hand is told");
    assert_eq!(manual.display_name.as_deref(), Some("Mine"));
    assert_eq!(
        manual.acp.env.variables().collect::<Vec<_>>(),
        [("TOKEN", "a-secret-value")],
        "a trusted local Client edits the values too"
    );

    // Installed once the Server was running, and found by the next read.
    home.install_opencode();
    let inventory = api.inventory().await;
    assert_eq!(ids(&inventory), ["codex", "gemini", "my-acp", "opencode"]);
    let opencode = entry(&inventory, "opencode");
    assert_eq!(opencode.source, ProviderSource::AutoDetected);
    assert_eq!(opencode.display_name, "OpenCode");
    assert!(!opencode.enabled, "one merely found is off until turned on");
    assert_eq!(opencode.availability, ProviderCatalogStatus::Disabled);
    assert_eq!(opencode.launch.as_ref().unwrap().args, ["acp"]);
    stop(server).await;
}

#[tokio::test]
async fn a_provider_is_defined_by_hand_edited_and_removed_live_leaving_what_it_shadowed() {
    let (home, config) = Home::new(
        json!({}),
        json!({ "provider": { "busy": { "acp": { "command": MANUAL_COMMAND } } } }),
    );
    home.install_opencode();
    let server = start(&home, config, ServerTimings::default()).await;
    let api = Api::of(&server);
    assert_eq!(
        entry(&api.inventory().await, "opencode").source,
        ProviderSource::AutoDetected
    );

    let (status, body) = api
        .send(
            Method::PUT,
            "/v1/providers/manual/opencode",
            Some(json!({
                "display_name": "My OpenCode",
                "acp": { "command": MANUAL_COMMAND, "env": { "KEY": "value" } },
            })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let saved: ManualAcpProviderSaved = serde_json::from_value(body).unwrap();
    assert_eq!(saved.draining_sessions, 0);
    let defined = saved.provider;
    assert_eq!(defined.source, ProviderSource::Manual);
    assert_eq!(defined.shadowed, [ProviderSource::AutoDetected]);
    assert_eq!(defined.display_name, "My OpenCode");
    assert!(
        defined.enabled,
        "a definition by hand is on unless pinned off"
    );
    assert_eq!(
        home.document()["provider"]["opencode"],
        json!({
            "displayName": "My OpenCode",
            "acp": { "command": MANUAL_COMMAND, "env": { "KEY": "value" } },
        })
    );

    // An edit naming no display name takes its pin out.
    let (status, body) = api
        .send(
            Method::PUT,
            "/v1/providers/manual/opencode",
            Some(json!({ "acp": { "command": MANUAL_COMMAND, "args": ["acp"] } })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["provider"]["display_name"], "OpenCode");
    assert_eq!(body["draining_sessions"], 0, "no Session was at work on it");
    assert_eq!(
        home.document()["provider"]["opencode"],
        json!({ "acp": { "command": MANUAL_COMMAND, "args": ["acp"] } })
    );

    // What a definition may not hold is refused whole, the document as it was.
    let before = home.document();
    for (path, definition) in [
        (
            "/v1/providers/manual/opencode",
            json!({ "display_name": "Mine", "acp": { "command": "./relative" } }),
        ),
        (
            "/v1/providers/manual/opencode",
            json!({ "display_name": "", "acp": { "command": MANUAL_COMMAND } }),
        ),
        (
            "/v1/providers/manual/codex",
            json!({ "acp": { "command": MANUAL_COMMAND } }),
        ),
        (
            "/v1/providers/manual/My.Acp",
            json!({ "acp": { "command": MANUAL_COMMAND } }),
        ),
        ("/v1/providers/manual/opencode", json!({ "acp": {} })),
    ] {
        let (status, body) = api.send(Method::PUT, path, Some(definition)).await;
        assert_eq!(status, 400, "{path}: {body}");
        assert_eq!(body["code"], "invalid_command", "{body}");
    }
    assert_eq!(home.document(), before);

    // Edited while a Session on it is Working, that Session finishes its Turn
    // on what ran before; taken away, it stays.
    working_session(&server, &home, "busy");
    let (status, body) = api
        .send(
            Method::PUT,
            "/v1/providers/manual/busy",
            Some(json!({ "acp": { "command": MANUAL_COMMAND, "args": ["--edited"] } })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["draining_sessions"], 1);
    let (status, body) = api
        .send(Method::DELETE, "/v1/providers/manual/busy", None)
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "working_session");
    assert!(home.document()["provider"]["busy"]["acp"].is_object());

    // Renamed alone, it runs on as it was, so nothing drains.
    let (status, body) = api
        .send(
            Method::PUT,
            "/v1/providers/manual/opencode",
            Some(json!({
                "display_name": "My OpenCode",
                "acp": { "command": MANUAL_COMMAND, "args": ["acp"] },
            })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["draining_sessions"], 0);

    // Taken away, what it shadowed runs in its place, under the name the user
    // gave it.
    let (status, body) = api
        .send(Method::DELETE, "/v1/providers/manual/opencode", None)
        .await;
    assert_eq!(status, 204, "{body}");
    assert_eq!(
        home.document()["provider"]["opencode"],
        json!({ "displayName": "My OpenCode" })
    );
    let opencode = entry(&api.inventory().await, "opencode").clone();
    assert_eq!(opencode.source, ProviderSource::AutoDetected);
    assert_eq!(opencode.display_name, "My OpenCode");
    assert!(opencode.manual.is_none() && opencode.shadowed.is_empty());

    // Taken away with nothing beneath it, its name goes too, naming nothing.
    let (status, body) = api
        .send(
            Method::PUT,
            "/v1/providers/manual/lonely",
            Some(json!({ "display_name": "Lonely", "acp": { "command": MANUAL_COMMAND } })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = api
        .send(Method::DELETE, "/v1/providers/manual/lonely", None)
        .await;
    assert_eq!(status, 204, "{body}");
    assert!(home.document()["provider"].get("lonely").is_none());
    assert!(api.inventory().await.entry(&id("lonely")).is_none());

    let (status, body) = api
        .send(Method::DELETE, "/v1/providers/manual/opencode", None)
        .await;
    assert_eq!(status, 404, "{body}");
    stop(server).await;
}

#[tokio::test]
async fn the_registry_is_browsed_installed_updated_and_uninstalled_one_at_a_time_per_provider() {
    let cdn = Cdn::new();
    let base = serve(cdn.clone()).await;
    *cdn.manifest.lock().unwrap() = manifest_at(&base, "1.0.0");
    let (home, config) = Home::new(json!({}), json!({}));
    let timings = ServerTimings::default().with_acp_registry(
        AcpRegistryAccess::default()
            .for_loopback_fixtures()
            .with_registry_urls(
                format!("{base}/registry.json"),
                format!("{base}/quarantine.json"),
            )
            .with_cache_ttl(Duration::ZERO)
            .with_fetch_timeout(Duration::from_secs(5))
            .with_download_timeout(Duration::from_secs(5))
            .with_toolchain_lookup(Arc::new(|_| true)),
    );
    let server = start(&home, config, timings).await;
    let api = Api::of(&server);

    // Never read and not reachable, there is nothing to offer.
    cdn.down.store(true, Ordering::SeqCst);
    let (status, body) = api.send(Method::GET, "/v1/providers/registry", None).await;
    assert_eq!(status, 502, "{body}");
    cdn.down.store(false, Ordering::SeqCst);

    let (status, body) = api
        .send(Method::GET, "/v1/providers/registry?refresh=true", None)
        .await;
    assert_eq!(status, 200, "{body}");
    let catalog: RegistryCatalog = serde_json::from_value(body).unwrap();
    assert!(!catalog.stale);
    let tool = catalog
        .entries
        .iter()
        .find(|entry| entry.id == id("tool"))
        .unwrap();
    assert_eq!(tool.available_channels, [AcpChannel::Binary]);
    assert_eq!(tool.default_channel, Some(AcpChannel::Binary));
    assert!(tool.platform_supported && tool.installed_version.is_none());
    assert_eq!(tool.checksum_published, Some(true));
    let published = |provider: &str| {
        catalog
            .entries
            .iter()
            .find(|entry| entry.id == id(provider))
            .unwrap()
            .checksum_published
    };
    assert_eq!(published("unchecked"), Some(false));
    assert_eq!(
        published("gemini"),
        None,
        "a package's toolchain downloads it"
    );
    let (status, _) = api
        .send(Method::GET, "/v1/providers/registry?refresh=maybe", None)
        .await;
    assert_eq!(status, 400);

    // While one install of `tool` downloads, nothing else of it begins.
    let installing = {
        let api = Api::of(&server);
        tokio::spawn(async move {
            api.send(Method::POST, "/v1/providers/registry/tool/install", None)
                .await
        })
    };
    timeout(DEADLINE, cdn.asked.notified())
        .await
        .expect("the install downloads");
    for (method, path) in [
        (Method::POST, "/v1/providers/registry/tool/install"),
        (Method::POST, "/v1/providers/registry/tool/update"),
        (Method::DELETE, "/v1/providers/registry/tool"),
    ] {
        let (status, body) = api.send(method.clone(), path, None).await;
        assert_eq!(status, 409, "{method} {path}: {body}");
    }
    cdn.gate.add_permits(Semaphore::MAX_PERMITS);
    let (status, body) = installing.await.unwrap();
    assert_eq!(status, 200, "{body}");
    let installed: RegistryInstall = serde_json::from_value(body).unwrap();
    assert_eq!(installed.channel, AcpChannel::Binary);
    assert_eq!(installed.checksum_verified, Some(true));

    let (status, body) = api
        .send(Method::POST, "/v1/providers/registry/tool/install", None)
        .await;
    assert_eq!(status, 409, "installed already: {body}");

    let (status, body) = api
        .send(Method::POST, "/v1/providers/registry/tool/update", None)
        .await;
    assert_eq!(status, 200, "{body}");
    let update: RegistryUpdate = serde_json::from_value(body).unwrap();
    assert!(!update.changed, "nothing newer is offered");

    // A Session at work on the old version finishes its Turn there.
    working_session(&server, &home, "tool");
    *cdn.manifest.lock().unwrap() = manifest_at(&base, "1.1.0");
    let (status, body) = api
        .send(
            Method::POST,
            "/v1/providers/registry/tool/update",
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let update: RegistryUpdate = serde_json::from_value(body).unwrap();
    assert!(update.changed);
    assert_eq!(update.install.version, "1.1.0");
    assert_eq!(update.draining_sessions, 1);

    let tool = entry(&api.inventory().await, "tool").clone();
    assert_eq!(tool.source, ProviderSource::Registry);
    assert!(tool.enabled, "an install is on");
    assert_eq!(tool.registry.unwrap().version, "1.1.0");

    let (status, body) = api
        .send(
            Method::POST,
            "/v1/providers/registry/gemini/install",
            Some(json!({ "channel": "npx" })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["channel"], "npx");
    let (status, _) = api
        .send(
            Method::POST,
            "/v1/providers/registry/gemini/update",
            Some(json!({ "channel": "binary" })),
        )
        .await;
    assert_eq!(status, 409, "no binary build is offered");
    let (status, _) = api
        .send(Method::POST, "/v1/providers/registry/codex/install", None)
        .await;
    assert_eq!(status, 400, "a Native Provider's ID names no ACP Provider");
    let (status, _) = api
        .send(Method::POST, "/v1/providers/registry/absent/install", None)
        .await;
    assert_eq!(status, 404);

    // Uninstalled while a Session on it is Working, it stays.
    let (status, body) = api
        .send(Method::DELETE, "/v1/providers/registry/tool", None)
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "working_session");

    let (status, body) = api
        .send(Method::DELETE, "/v1/providers/registry/gemini", None)
        .await;
    assert_eq!(status, 204, "{body}");
    assert_eq!(ids(&api.inventory().await), ["codex", "tool"]);
    let (status, _) = api
        .send(Method::DELETE, "/v1/providers/registry/gemini", None)
        .await;
    assert_eq!(status, 404);
    stop(server).await;
}

#[test]
fn an_install_refused_by_what_the_registry_gave_is_a_bad_gateway_and_one_in_progress_a_conflict() {
    use crate::provider::{InstallRefusal, UnpackFailure};
    for (refusal, status) in [
        (
            InstallRefusal::InProgress {
                provider: id("tool"),
            },
            StatusCode::CONFLICT,
        ),
        (
            InstallRefusal::NotOffered {
                provider: id("tool"),
            },
            StatusCode::NOT_FOUND,
        ),
        (InstallRefusal::ChecksumMismatch, StatusCode::BAD_GATEWAY),
        (
            InstallRefusal::Unpack(UnpackFailure::Escapes("../x".to_owned())),
            StatusCode::BAD_GATEWAY,
        ),
        (
            InstallRefusal::Unpack(UnpackFailure::Io("disk full".to_owned())),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            InstallRefusal::Storage {
                detail: "disk full".to_owned(),
            },
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        assert_eq!(super::install_refusal_status(&refusal), status, "{refusal}");
    }
}
