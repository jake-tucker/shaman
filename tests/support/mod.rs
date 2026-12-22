//! Fixtures shared by the integration targets. Each binary needs its own build
//! marker and detached-server watcher, even when run on its own.
#![allow(dead_code)]

mod build_id;

pub mod attachments;
pub mod broker;
pub mod connect_proxy;
pub mod deadlines;
pub mod detached_servers;
pub mod drawn;
pub mod enabled_server;
pub mod failing_provider;
pub mod fake_github;
pub mod git_fixture;
pub mod log;
#[cfg(unix)]
pub mod managed_worktree;
pub mod observed_tcp_proxy;
pub mod paired_servers;
pub mod promoted_prompt;
pub mod provider;
pub mod qr_code;
pub mod queued_at_stop;
pub mod relay_voice;
#[cfg(unix)]
pub mod scripted_binary;
pub mod serving_connection;
pub mod test_stub;
pub mod usage;
pub mod waiting_steer;

pub use deadlines::PROGRESS_DEADLINE;

use futures_util::StreamExt;
use shaman::{
    managed_client::{ManagedClient, ManagedEvent},
    protocol::{
        CreateSessionRequest, DerivationErrand, ExecutionDirectory, Health, InitialPrompt,
        ModelCatalog, PromptId, RuntimeDescriptor, SESSION_CATALOG_UPDATED_EVENT, ServerShutdown,
        SessionCatalogChange, SessionCatalogUpdate, SessionId, SessionTitleChanged, ShutdownReason,
        SkillCatalog, WorkspaceDescriptionChanged, WorkspaceIconChanged,
    },
};
use shaman_client::sse::Eventsource;
use tokio::time::timeout;

/// An HTTP client for a Server under test, which listens on loopback. It never
/// asks the system for an HTTP proxy: on macOS that lookup costs most of a
/// second in each test process, and a proxy has no business with loopback.
/// A home of a Server's own, made beneath its `state_dir`: what it reads or
/// scans beneath `~` — a Workspace Root named so, a directory a Session is
/// moved to — is then never the home of whoever runs the tests.
pub fn own_home(state_dir: &std::path::Path) -> std::path::PathBuf {
    let home = state_dir.join("home");
    std::fs::create_dir_all(&home).expect("make the Server's own home");
    home
}

pub fn loopback_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("a loopback HTTP client needs nothing that can fail")
}

/// Marks the linked Worktree at `root` as one Shaman made, for a test that stands
/// one up with Git rather than by preparing it.
pub fn mark_managed(root: &std::path::Path) {
    let pointer = std::fs::read_to_string(root.join(".git")).expect("a linked Worktree's pointer");
    let metadata = pointer
        .trim_end()
        .strip_prefix("gitdir: ")
        .expect("a linked Worktree's pointer names its registration");
    std::fs::write(std::path::Path::new(metadata).join("shaman-managed"), "")
        .expect("mark the registration");
}

pub fn write_runtime_descriptor(path: impl AsRef<std::path::Path>, descriptor: &RuntimeDescriptor) {
    let path = path.as_ref();
    serde_json::to_writer(
        std::fs::File::create(path)
            .unwrap_or_else(|error| panic!("create runtime descriptor {path:?}: {error}")),
        descriptor,
    )
    .unwrap_or_else(|error| panic!("write runtime descriptor {path:?}: {error}"));
}

pub fn read_runtime_descriptor(path: impl AsRef<std::path::Path>) -> RuntimeDescriptor {
    let path = path.as_ref();
    serde_json::from_reader(
        std::fs::File::open(path)
            .unwrap_or_else(|error| panic!("open runtime descriptor {path:?}: {error}")),
    )
    .unwrap_or_else(|error| panic!("decode runtime descriptor {path:?}: {error}"))
}

/// Marks the Server `descriptor` names onboarded, as a Client does once its
/// reader takes Onboarding. A test attaching a TUI to a fresh Server seeds
/// this so the TUI opens on the Landing rather than on the flow.
pub async fn mark_onboarded(descriptor: &RuntimeDescriptor) {
    loopback_client()
        .put(format!("{}/v1/onboarded", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("mark the Server onboarded")
        .error_for_status()
        .expect("the Server marks itself onboarded");
}

/// Seeds `shaman.jsonc` before spawning a test Server so its built-in Native
/// Providers, which start disabled, start enabled, without opening any HTTP or
/// SSE connections. Manual and Registry Providers start enabled already, so a
/// Server hosting only those gets no document, leaving it to a test that owns
/// one; `AutoDetected` ones stay off as they would.
///
/// - When `config` has no `config_dir`, a `test-config` directory inside its
///   isolated `state_dir` is used so nothing ever touches the host machine's
///   config directory.
/// - When `shaman.jsonc` already exists and parses as a JSON object, any hosted
///   Provider that does not already carry an explicit `"enabled"` pin gets
///   `"enabled": true` merged in (leaving explicit `"enabled": false` pins,
///   unreadable directories, and non-JSON files untouched).
pub fn seed_enabled_providers(
    config: shaman::server::ServerConfig,
    runtimes: &[std::sync::Arc<dyn shaman::provider::ProviderRuntime>],
) -> shaman::server::ServerConfig {
    let providers: Vec<shaman::protocol::ProviderId> = runtimes
        .iter()
        .filter(|runtime| runtime.source() == shaman::protocol::ProviderSource::Native)
        .map(|runtime| runtime.provider_id())
        .collect();
    if providers.is_empty() {
        return config;
    }
    let (config, dir) = match config.config_dir().map(std::path::Path::to_path_buf) {
        Some(dir) => (config, dir),
        None => {
            let dir = config.state_dir().join("test-config");
            (config.with_config_dir(&dir), dir)
        }
    };
    if std::fs::create_dir_all(&dir).is_ok() {
        let document_path = dir.join("shaman.jsonc");
        let existing = std::fs::read_to_string(&document_path);
        let mut root = match existing {
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(serde_json::Value::Object(map)) => map,
                // Leave custom JSONC (with comments/trailing commas) or malformed documents alone.
                _ => return config,
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
            // Unreadable document/directory (e.g. chmod 000 tests): leave untouched.
            Err(_) => return config,
        };
        let mut provider_map = root
            .remove("provider")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let mut changed = false;
        for provider in providers {
            let entry = provider_map
                .entry(provider.as_str().to_owned())
                .or_insert_with(|| {
                    changed = true;
                    serde_json::Value::Object(serde_json::Map::new())
                });
            if let Some(obj) = entry.as_object_mut()
                && !obj.contains_key("enabled")
            {
                obj.insert("enabled".to_owned(), serde_json::Value::Bool(true));
                changed = true;
            }
        }
        if changed {
            root.insert(
                "provider".to_owned(),
                serde_json::Value::Object(provider_map),
            );
            let body = serde_json::to_string_pretty(&serde_json::Value::Object(root))
                .expect("serialize test Provider enablement config");
            let _ = std::fs::write(&document_path, format!("{body}\n"));
        }
    }
    config
}

/// Writes `document` as `shaman.jsonc` under `config_dir`, adding
/// `"provider": { <provider>: { "enabled": true } }` when `document` does not
/// already contain a `"provider"` key.
pub fn write_config_enabling(config_dir: &std::path::Path, document: &str, provider: &str) {
    let content = match serde_json::from_str::<serde_json::Value>(document) {
        Ok(serde_json::Value::Object(mut map)) if !map.contains_key("provider") => {
            map.insert(
                "provider".to_owned(),
                serde_json::json!({ provider: { "enabled": true } }),
            );
            serde_json::to_string_pretty(&serde_json::Value::Object(map))
                .expect("serialize merged test Config Document")
        }
        _ => document.to_owned(),
    };
    std::fs::write(config_dir.join("shaman.jsonc"), content).expect("write Config Document");
}

/// Begins a Session in the Sidekick Workspace through `client`, as `/sidekick` does, so its Agent
/// is a Sidekick.
pub async fn begin_sidekick(client: &ManagedClient) -> SessionId {
    let directory = client
        .sidekick_workspace()
        .await
        .expect("ask for the Sidekick Workspace")
        .execution_directory
        .expect("a Session can work in the Sidekick Workspace")
        .path;
    client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory { path: directory },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "What is going on across my work?".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create the Sidekick's Session")
        .session
        .id
}

pub async fn receive_initial_state(client: &mut ManagedClient) -> Health {
    receive_initial_state_and_relays(client).await.0
}

/// Reads what every connect is told, as [`receive_initial_state`] does,
/// answering the Server's Relays as well, which follow its Model Catalog.
pub async fn receive_initial_state_and_relays(
    client: &mut ManagedClient,
) -> (Health, shaman::protocol::RelayListing) {
    let (identity, relays, _) = receive_connect_state(client).await;
    (identity, relays)
}

/// The next event `client` hears, past the Workspace listings its Server
/// pushes — as the client connects, and again whenever what it lists moves
/// (ADR 0052) — and past the listings of its Remotes and Peers, what it
/// remembers of the Landing and how its identity key stands, each pushed the same way, which a strict reading of everything
/// else a Server says has no stake in.
pub async fn next_event(client: &mut ManagedClient) -> Option<ManagedEvent> {
    loop {
        match client.next().await {
            Some(
                ManagedEvent::WorkspaceListing(_)
                | ManagedEvent::ServingDirectAddresses(_)
                | ManagedEvent::InteractiveBusy(_)
                | ManagedEvent::InviteStanding(_)
                | ManagedEvent::Remotes(_)
                | ManagedEvent::LandingMemory(_)
                | ManagedEvent::Peers(_)
                | ManagedEvent::OwnFingerprint(_)
                | ManagedEvent::IdentityStanding(_),
            ) => {}
            event => return event,
        }
    }
}

/// The next event a connect is told in its order, past what its Session
/// catalog says: that runs on a stream of its own, and a Session at work as the
/// client connects changes whenever it does.
async fn next_told_connecting(client: &mut ManagedClient) -> Option<ManagedEvent> {
    loop {
        match next_event(client).await {
            Some(event) if is_of_the_session_catalog(&event) => {}
            event => return event,
        }
    }
}

fn is_of_the_session_catalog(event: &ManagedEvent) -> bool {
    event.moves_the_session_catalog()
        || matches!(
            event,
            ManagedEvent::SessionUsageChanged(_)
                | ManagedEvent::SessionLinkedPullRequestsChanged(_)
                | ManagedEvent::BranchPullRequestChanged(_)
        )
}

/// The names of the Remotes `client`'s Server next lists, past whatever
/// else it hears first: as the client connects, and again whenever one is
/// gained, renamed or removed, by whichever Client.
pub async fn next_remote_names(client: &mut ManagedClient) -> Vec<String> {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let ManagedEvent::Remotes(remotes) =
                client.next().await.expect("the Client stays attached")
            {
                return remotes.into_iter().map(|remote| remote.name).collect();
            }
        }
    })
    .await
    .expect("the Server lists its Remotes")
}

/// The next Workspace listing heard of what `next` reads — a client's own
/// events, or a Session catalog subscription's — past whatever else is
/// heard first.
pub async fn next_workspace_listing(
    mut next: impl AsyncFnMut() -> Option<ManagedEvent>,
) -> shaman::protocol::WorkspaceListing {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let ManagedEvent::WorkspaceListing(listing) =
                next().await.expect("what is followed stays open")
            {
                return listing;
            }
        }
    })
    .await
    .expect("a Workspace listing is heard")
}

/// Reads what every connect is told, answering the Server's identity, its
/// Relays, and how its Serving listener stands, which follows them.
pub async fn receive_connect_state(
    client: &mut ManagedClient,
) -> (
    Health,
    shaman::protocol::RelayListing,
    shaman::protocol::ListenerState,
) {
    assert!(matches!(
        timeout(PROGRESS_DEADLINE, next_event(client))
            .await
            .expect("connecting event arrives"),
        Some(ManagedEvent::Connecting)
    ));
    let connected = timeout(PROGRESS_DEADLINE, next_event(client))
        .await
        .expect("connected event arrives")
        .expect("managed client remains open");
    let ManagedEvent::Connected(identity) = connected else {
        panic!("expected connected event, got {connected:?}");
    };
    let settings = timeout(PROGRESS_DEADLINE, next_event(client))
        .await
        .expect("settings snapshot arrives")
        .expect("managed client remains open");
    assert!(
        matches!(settings, ManagedEvent::SettingsSnapshot(_)),
        "expected settings snapshot event, got {settings:?}"
    );
    receive_model_catalog(client).await;
    let relays = receive_relays(client).await;
    let listener = receive_serving_listener(client).await;
    receive_onboarded(client).await;
    (identity, relays, listener)
}

/// Reads whether the Server has been onboarded, which follows how its Serving
/// listener stands on every connect, and the offers to pair back it holds,
/// where there are any; then the listings of its Remotes and of its Peers that
/// follow, and how its identity key stands, the last thing every connect is told, so a reader
/// of what the client hears next starts past everything connecting said.
pub async fn receive_onboarded(client: &mut ManagedClient) -> bool {
    let mut event = timeout(PROGRESS_DEADLINE, next_told_connecting(client))
        .await
        .expect("whether the Server has been onboarded arrives")
        .expect("managed client remains open");
    if matches!(event, ManagedEvent::PairBack(_)) {
        event = timeout(PROGRESS_DEADLINE, next_told_connecting(client))
            .await
            .expect("whether the Server has been onboarded arrives")
            .expect("managed client remains open");
    }
    let ManagedEvent::Onboarded(onboarded) = event else {
        panic!("expected whether the Server has been onboarded, got {event:?}");
    };
    next_remote_names(client).await;
    receive_identity_standing(client).await;
    onboarded
}

/// How a Server's identity key stands where it has made none yet, as a
/// fixture standing in for a Server tells its Clients on every connect.
pub fn no_identity_key_yet() -> shaman::protocol::IdentityStanding {
    shaman::protocol::IdentityStanding {
        review: Some([1; 32]),
        backing: shaman::protocol::IdentityBacking::None,
        allow_software: None,
        release_build: false,
        blast_radius: shaman::protocol::IdentityBlastRadius::default(),
        startup_serving_blocked: None,
        runtime_permanent_failure: None,
        record: None,
        upgrade_offer: None,
        software_consent: None,
    }
}

/// Reads how the Server's identity key stands, which follows the listings of
/// its Remotes and of its Peers on every connect, past what the Session
/// catalog pushes on its own stream, whenever that arrives.
pub async fn receive_identity_standing(
    client: &mut ManagedClient,
) -> shaman::protocol::IdentityStanding {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match client.next().await.expect("managed client remains open") {
                ManagedEvent::IdentityStanding(standing) => return standing,
                ManagedEvent::LandingMemory(_)
                | ManagedEvent::Peers(_)
                | ManagedEvent::ServingDirectAddresses(_)
                | ManagedEvent::InteractiveBusy(_)
                | ManagedEvent::InviteStanding(_)
                | ManagedEvent::WorkspaceListing(_) => {}
                event if is_of_the_session_catalog(&event) => {}
                event => panic!("expected how the identity key stands, got {event:?}"),
            }
        }
    })
    .await
    .expect("how the identity key stands arrives")
}

/// Reads how the Server's Serving listener stands, which follows its Relays
/// on every connect.
pub async fn receive_serving_listener(
    client: &mut ManagedClient,
) -> shaman::protocol::ListenerState {
    let event = timeout(PROGRESS_DEADLINE, next_told_connecting(client))
        .await
        .expect("the Serving listener's state arrives")
        .expect("managed client remains open");
    let ManagedEvent::ServingListener(state, _) = event else {
        panic!("expected the Serving listener's state, got {event:?}");
    };
    state
}

/// Reads the Server's Relays that follow every connect's Model Catalog.
pub async fn receive_relays(client: &mut ManagedClient) -> shaman::protocol::RelayListing {
    let event = timeout(PROGRESS_DEADLINE, next_told_connecting(client))
        .await
        .expect("the Server's Relays arrive")
        .expect("managed client remains open");
    let ManagedEvent::Relays(listing) = event else {
        panic!("expected the Server's Relays, got {event:?}");
    };
    listing
}

/// Reads the Model Catalog that follows every connect's Settings snapshot.
/// A managed client connecting asks nothing of any Provider — a TUI does, by
/// a request of its own — so this is the whole of the connect-time catalog.
pub async fn receive_model_catalog(client: &mut ManagedClient) -> ModelCatalog {
    let event = timeout(PROGRESS_DEADLINE, next_told_connecting(client))
        .await
        .expect("Model Catalog arrives")
        .expect("managed client remains open");
    let ManagedEvent::ModelCatalog(catalog) = event else {
        panic!("expected Model Catalog event, got {event:?}");
    };
    catalog
}

pub async fn next_skill_catalog(client: &mut ManagedClient) -> SkillCatalog {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(ManagedEvent::SkillCatalogUpdated(catalog)) = client.next().await {
                return catalog;
            }
        }
    })
    .await
    .expect("Skill Catalog update reaches attached client")
}

/// The next derived Title to reach this client, past whatever else the catalog announced first —
/// the Session being made, most of all.
pub async fn next_derived_title(client: &mut ManagedClient) -> SessionTitleChanged {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(ManagedEvent::SessionTitleChanged(changed)) = client.next().await {
                return changed;
            }
        }
    })
    .await
    .expect("a derived Title reaches the client")
}

/// The next derived Workspace Icon to reach this client, past whatever else
/// the catalog announced first.
pub async fn next_workspace_icon_changed(client: &mut ManagedClient) -> WorkspaceIconChanged {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(ManagedEvent::WorkspaceIconChanged(changed)) = client.next().await {
                return changed;
            }
        }
    })
    .await
    .expect("a derived Workspace Icon reaches the client")
}

/// The next change to a Workspace's Description to reach this client, past
/// whatever else the catalog announced first.
pub async fn next_workspace_description_changed(
    client: &mut ManagedClient,
) -> WorkspaceDescriptionChanged {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(ManagedEvent::WorkspaceDescriptionChanged(changed)) = client.next().await {
                return changed;
            }
        }
    })
    .await
    .expect("a Workspace Description change reaches the client")
}

/// Proves nothing retitled `session_id` without waiting out a deadline: the Session is deleted, and
/// the deletion is the last the client hears of it, so a Title change would have arrived in front
/// of it — among whatever else the catalog announced about a Session being made and taken away.
///
/// A Working Session cannot be deleted, and an Errand runs beside the first Turn rather than after
/// it, so the Errand settling says nothing about the Turn: the Turn is waited out first.
pub async fn assert_no_title_reaches(
    client: &mut ManagedClient,
    session_id: SessionId,
    what: &str,
) {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let session = client
                .read_session(session_id)
                .await
                .expect("read the Session while its first Turn finishes");
            if session.session.working_since.is_none() {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the Session's first Turn finishes");
    client
        .delete_session(session_id)
        .await
        .expect("delete the Session");
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match client.next().await.expect("the client stays connected") {
                ManagedEvent::SessionTitleChanged(_) => panic!("{what}"),
                ManagedEvent::SessionDeleted(deleted) if deleted.session_id == session_id => break,
                _ => {}
            }
        }
    })
    .await
    .expect("the deletion reaches the client");
}

pub async fn request_server_shutdown(
    descriptor: &RuntimeDescriptor,
    reason: ShutdownReason,
) -> reqwest::Response {
    loopback_client()
        .post(format!("{}/v1/server/stop", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&ServerShutdown {
            instance_id: descriptor.instance_id,
            reason,
        })
        .send()
        .await
        .expect("request authenticated server shutdown")
}

/// The raw Session catalog stream, opened now, so a test can read what
/// fired on it rather than only what a client made of it.
pub async fn open_raw_catalog_stream(
    descriptor: &RuntimeDescriptor,
) -> impl futures_util::Stream<Item = shaman_client::sse::Event> + Unpin + use<> {
    let response = loopback_client()
        .get(format!("{}/v1/session-events", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("open the Session catalog stream")
        .error_for_status()
        .expect("the catalog stream authenticates");
    Box::pin(
        response
            .bytes_stream()
            .eventsource()
            .map(|event| event.expect("the catalog stream stays open")),
    )
}

/// Of `events`, those named `name`, each decoded as a `T`.
pub fn named_events<S, T>(
    events: S,
    name: &'static str,
) -> impl futures_util::Stream<Item = T> + Unpin + use<S, T>
where
    S: futures_util::Stream<Item = shaman_client::sse::Event> + Unpin,
    T: serde::de::DeserializeOwned,
{
    Box::pin(events.filter_map(move |event| async move {
        (event.event == name).then(|| {
            serde_json::from_str::<T>(&event.data)
                .unwrap_or_else(|error| panic!("decode a {name} event: {error}"))
        })
    }))
}

/// The events named `name` on the raw Session catalog stream opened now,
/// each decoded as a `T`.
pub async fn open_catalog_events<T: serde::de::DeserializeOwned>(
    descriptor: &RuntimeDescriptor,
    name: &'static str,
) -> impl futures_util::Stream<Item = T> + Unpin + use<T> {
    named_events(open_raw_catalog_stream(descriptor).await, name)
}

/// The raw catalog stream's updates, so a test can count what fired on it
/// rather than only what a client made of it.
pub async fn open_catalog_stream(
    descriptor: &RuntimeDescriptor,
) -> impl futures_util::Stream<Item = SessionCatalogUpdate> + Unpin + use<> {
    open_catalog_events(descriptor, SESSION_CATALOG_UPDATED_EVENT).await
}

/// The next change the Session catalog stream announces, however long the
/// commits between it stream for.
///
/// This is the strict reading: it asserts adjacency, that the change a test
/// names is the one that arrives next and nothing was announced in between.
/// Reach for it only when that is the point. Several independent publishers
/// share this one stream — Session lifecycle, Title derivation, and the
/// Worktree readings checkout observation takes on its own cadence — so a test
/// that merely wants a particular change is asserting a race it has no stake
/// in, and [`next_catalog_change_matching`] is what it means.
pub async fn next_catalog_change(
    catalog: &mut (impl futures_util::Stream<Item = SessionCatalogUpdate> + Unpin),
) -> SessionCatalogChange {
    timeout(PROGRESS_DEADLINE, catalog.next())
        .await
        .expect("a catalog change arrives")
        .expect("the catalog stream stays open")
        .change
}

/// The first change satisfying `wanted`, skipping the ones that do not.
///
/// A test waiting for one publisher's change should not be woken by another's.
/// The whole wait shares a single [`PROGRESS_DEADLINE`], so a stream that stays
/// busy without ever announcing the awaited change fails the test rather than
/// spinning — which is what open-coding this as a loop around
/// [`next_catalog_change`] gets wrong, since that bounds each read and never
/// the wait.
pub async fn next_catalog_change_matching(
    catalog: &mut (impl futures_util::Stream<Item = SessionCatalogUpdate> + Unpin),
    wanted: impl Fn(&SessionCatalogChange) -> bool,
) -> SessionCatalogChange {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let update = catalog.next().await.expect("the catalog stream stays open");
            if wanted(&update.change) {
                return update.change;
            }
        }
    })
    .await
    .expect("the awaited catalog change arrives")
}

/// Every catalog change up to and including the derived Title.
pub async fn catalog_changes_through_title(
    catalog: &mut (impl futures_util::Stream<Item = SessionCatalogUpdate> + Unpin),
) -> Vec<SessionCatalogChange> {
    timeout(PROGRESS_DEADLINE, async {
        let mut changes = Vec::new();
        while let Some(update) = catalog.next().await {
            let done = matches!(update.change, SessionCatalogChange::TitleChanged { .. });
            changes.push(update.change);
            if done {
                return changes;
            }
        }
        changes
    })
    .await
    .expect("the derived Title reaches the catalog stream")
}

/// A config root holding one Config Document that pins `derivation.errand` to `errand`, which is
/// how the Setting reaches a spawned server.
pub fn config_root_pinning(errand: &DerivationErrand) -> tempfile::TempDir {
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let document = serde_json::json!({ "derivation": { "errand": errand } });
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        serde_json::to_string_pretty(&document).expect("serialize the Config Document"),
    )
    .expect("write Config Document");
    config_dir
}
