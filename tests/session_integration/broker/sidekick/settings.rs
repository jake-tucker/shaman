//! `list_settings`, `describe_setting` and `set_setting`: a Sidekick reading
//! and changing the Settings of its own Server (#479).
//!
//! A Sidekick lists every Setting by its key and the value in force,
//! describes one by its own words and what it accepts, and sets one by a
//! value it accepts, or removes its pin. A change goes through the very
//! operation the settings panel's does: the Config Document is edited in
//! place, the rest of it left as its author wrote it, and the change takes
//! effect and reaches every attached Client, outliving a restart — whole, one
//! change at a time, and whether or not the Sidekick waits for its answer.
//! What a Sidekick may not touch is bounded where the Tools are served (ADR
//! 0043), by what each Setting declares of a Sidekick: the Settings governing
//! Serving and Pairing are never listed, described or set, nor their values
//! told — not even in why Serving could not follow a change — and those
//! bounding what Agents may do or doing what cannot be undone are read but
//! never changed. Any other caller neither lists the Tools nor may call them.
//!
//! Each test acts as the MCP client a Sidekick's harness is and asserts on
//! what the Tools answer it, on the Config Document, and on what a Client of
//! the Session API observes.

use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig, ManagedEvent},
    protocol::{
        AppearanceMode, ClaudePermissionMode, ClientKind, FoldPosture, SettingMutation,
        SettingScope, SettingsDiagnosticSeverity, SettingsSnapshot,
        settings::{SCHEMA, SettingDescriptor},
    },
    settings::SidekickAccess,
};

use super::*;
use crate::session_integration::broker::sidekick_acts::{acted, refused};

/// The Tools through which a Sidekick reads and changes Settings.
const SETTINGS_TOOLS: [&str; 3] = ["list_settings", "describe_setting", "set_setting"];

/// A Config Document as a user writes one by hand: comments, tabs, a trailing
/// comma, Settings in no order of Shaman's, and a Serving port of their own.
const HAND_WRITTEN: &str = "{\n\t// Codex should say as much about its thinking as it likes.\n\t\"provider\": {\n\t\t\"codex\": { \"reasoningSummary\":    \"detailed\" }\n\t},\n\n\t// I read my Sessions folded.\n\t\"transcript\": { \"defaultFoldPosture\": \"folded\" },\n\t\"serving\": { \"port\": 9443 },\n}\n";

fn sidekick_host_models() -> Vec<ModelDescriptor> {
    vec![model(
        "sidekick-host",
        "sidekick-1",
        "Sidekick 1",
        "",
        true,
        Vec::new(),
    )]
}

fn sidekick_host_provider() -> (Arc<ControlledProviderRuntime>, ControlledProvider) {
    let (runtime, provider) =
        ControlledProvider::with_provider(ProviderId::new("sidekick-host"), sidekick_host_models());
    runtime.declare_acp(shaman::protocol::ProviderSource::Manual, "Sidekick Host");
    (runtime, provider)
}

/// Hosts a manually-configured ACP Provider double for Sidekick Settings tests
/// so the Sidekick Session can run regardless of whether `config_dir` is empty,
/// hand-written, or intentionally unparseable JSONC.
async fn host_claude(
    state_dir: &Path,
    config_dir: &Path,
    channel: &str,
) -> (RunningServer, ControlledProvider) {
    let (runtime, provider) = sidekick_host_provider();
    let server = shaman::server::spawn_with_provider(
        ServerConfig::new(state_dir, channel)
            .expect("configure server")
            .with_config_dir(config_dir)
            .with_home_dir(crate::support::own_home(state_dir)),
        runtime,
    )
    .await
    .expect("spawn server");
    (server, provider)
}

async fn start_sidekick(
    descriptor: &RuntimeDescriptor,
    provider: &mut ControlledProvider,
) -> (SessionId, McpClient, ControlledProviderSession) {
    let directory = sidekick_directory(descriptor).await;
    let (session_id, handoff, session) = start_session(
        descriptor,
        provider,
        &directory,
        default_selection(&sidekick_host_models()),
    )
    .await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;
    (session_id, client, session)
}

/// The Config Document under `config_dir`, or `None` where there is none.
fn config_document(config_dir: &Path) -> Option<String> {
    std::fs::read_to_string(config_dir.join("shaman.jsonc")).ok()
}

fn write_config_document(config_dir: &Path, text: &str) {
    std::fs::write(config_dir.join("shaman.jsonc"), text).expect("write the Config Document");
}

/// A Client attached to the Server of `channel`, past what it is told on
/// attaching, answering with the Settings it was told were in force.
async fn attached_client(state_dir: &Path, channel: &str) -> (ManagedClient, SettingsSnapshot) {
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir, channel).expect("configure the Client"),
    )
    .await
    .expect("connect the Client");
    let opening = next_settings(&mut client).await;
    (client, opening)
}

/// The next Settings `client` is told are in force, read past everything
/// else it is told.
async fn next_settings(client: &mut ManagedClient) -> SettingsSnapshot {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match client.next().await {
                Some(ManagedEvent::SettingsSnapshot(snapshot)) => return snapshot,
                Some(_) => {}
                None => panic!("the Client stays attached"),
            }
        }
    })
    .await
    .expect("the Client is told the Settings in force")
}

/// `list_settings`' rows for `arguments`, in its order.
async fn list_settings(client: &mut McpClient, arguments: Value) -> Vec<Value> {
    acted(client, "list_settings", arguments).await["settings"]
        .as_array()
        .expect("a listing lists Settings")
        .clone()
}

/// The keys of `rows`, in their order.
fn keys(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .map(|row| row["key"].as_str().expect("every row has its key"))
        .collect()
}

/// The value the row for `key` gives.
fn listed_value<'a>(rows: &'a [Value], key: &str) -> &'a Value {
    &rows
        .iter()
        .find(|row| row["key"] == json!(key))
        .unwrap_or_else(|| panic!("{key} is listed: {rows:?}"))["value"]
}

async fn describe(client: &mut McpClient, key: &str) -> Value {
    acted(client, "describe_setting", json!({ "key": key })).await
}

async fn set(client: &mut McpClient, arguments: Value) -> Value {
    acted(client, "set_setting", arguments).await
}

/// Every Setting whose declared Sidekick access `matches` says.
fn declaring(matches: impl Fn(SidekickAccess) -> bool) -> Vec<&'static SettingDescriptor> {
    SCHEMA
        .iter()
        .filter(|descriptor| matches(descriptor.sidekick))
        .collect()
}

/// The next Settings `client` is told are in force that `holds` says of.
async fn settings_until(
    client: &mut ManagedClient,
    holds: impl Fn(&SettingsSnapshot) -> bool,
) -> SettingsSnapshot {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let told = next_settings(client).await;
            if holds(&told) {
                return told;
            }
        }
    })
    .await
    .expect("the Client is told of the Settings it waits for")
}

#[tokio::test]
async fn list_settings_lists_every_setting_but_servings_by_key_and_value_in_force() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    write_config_document(
        config_dir.path(),
        "{ \"appearance\": { \"mode\": \"dark\" }, \"serving\": { \"port\": 9443 } }\n",
    );
    let (server, mut claude) = host_claude(
        state_dir.path(),
        config_dir.path(),
        "sidekick-list-settings",
    )
    .await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;

    let rows = list_settings(&mut sidekick, json!({})).await;
    let readable = SCHEMA
        .iter()
        .filter(|setting| setting.sidekick != SidekickAccess::Hidden)
        .map(|setting| setting.key)
        .collect::<Vec<_>>();
    assert_eq!(
        keys(&rows),
        readable,
        "every Setting the schema declares is listed, a new one with it, but Serving's"
    );
    assert!(
        rows.iter()
            .all(|row| row.as_object().map(|row| row.len()) == Some(3)),
        "each row is a key, a value and what it governs, no more: {rows:?}"
    );
    for setting in SCHEMA
        .iter()
        .filter(|setting| setting.sidekick != SidekickAccess::Hidden)
    {
        let governs = &rows
            .iter()
            .find(|row| row["key"] == json!(setting.key))
            .expect("listed")["governs"];
        // Spelled again here rather than read off `SettingScope::governs`,
        // so the words a Sidekick is told are held by this test, not by
        // the code under it.
        let declared = match setting.scope {
            SettingScope::Client { only: None } => "every_client",
            SettingScope::Client {
                only: Some(ClientKind::Tui),
            } => "tui",
            SettingScope::Client {
                only: Some(ClientKind::Desktop),
            } => "desktop",
            SettingScope::Server => "server",
        };
        assert_eq!(governs, &json!(declared), "{}", setting.key);
    }
    for (key, value, governs) in [
        ("sidebar.rowDensity", json!("detailed"), "every_client"),
        ("notifications.events", json!("all"), "desktop"),
        ("appearance.showIcons", json!(false), "tui"),
        ("appearance.mode", json!("dark"), "every_client"),
        ("broker.maxDepth", json!(4), "server"),
    ] {
        assert_eq!(
            rows.iter().find(|row| row["key"] == json!(key)),
            Some(&json!({ "key": key, "value": value, "governs": governs })),
            "a Sidekick is told of every Setting and which Client it governs, the desktop \
             app's among them"
        );
    }
    assert_eq!(listed_value(&rows, "appearance.mode"), &json!("dark"));
    assert_eq!(
        listed_value(&rows, "appearance.theme"),
        &json!("panda"),
        "a Setting nothing pins lists its built-in default"
    );
    assert_eq!(listed_value(&rows, "broker.maxDepth"), &json!(4));
    assert_eq!(
        listed_value(&rows, "provider.claude.enabled"),
        &json!(false)
    );
    let listed = serde_json::to_string(&rows).expect("rows serialize");
    assert!(
        !listed.contains("serving") && !listed.contains("9443"),
        "nothing of Serving is told, not even the port the user pinned: {listed}"
    );

    assert_eq!(
        list_settings(&mut sidekick, json!({ "group": "appearance" })).await,
        vec![
            json!({ "key": "appearance.theme", "value": "panda", "governs": "tui" }),
            json!({ "key": "appearance.mode", "value": "dark", "governs": "every_client" }),
            json!({ "key": "appearance.landingPage", "value": "Minimal", "governs": "tui" }),
            json!({ "key": "appearance.showIcons", "value": false, "governs": "tui" }),
        ],
        "a group lists its own Settings alone"
    );
    assert_eq!(
        keys(&list_settings(&mut sidekick, json!({ "group": "orchestration" })).await),
        [
            "broker.enabled",
            "broker.crossWorkspaceSubagents",
            "broker.forgeWrites",
            "broker.subagentInactivityTimeout",
            "broker.maxDepth",
            "broker.maxConcurrentSubagents",
        ]
    );
    assert_eq!(
        keys(&list_settings(&mut sidekick, json!({ "group": "remote_access" })).await),
        ["networkMap.tailscale", "server.description"],
        "and the Serving Settings in the same group are left out of it"
    );
    assert_eq!(
        keys(&list_settings(&mut sidekick, json!({ "group": "experimental" })).await),
        [
            "provider.copilot.fusionTiers",
            "compaction.scheduled.enabled",
            "compaction.scheduled.minimumPenalty",
            "compaction.scheduled.sessions",
            "interactive_pairing",
        ]
    );
    assert_eq!(
        set(
            &mut sidekick,
            json!({ "key": "sidebar.rowDensity", "value": "compact" })
        )
        .await,
        json!({ "key": "sidebar.rowDensity", "value": "compact", "pinned": true }),
        "a Sidekick changes a desktop Setting, which no TUI lists"
    );
    let refusal = refused(
        &mut sidekick,
        "list_settings",
        json!({ "group": "serving" }),
    )
    .await;
    assert_eq!(
        refusal,
        "list_settings' `group` must be one of `appearance`, `general`, `transcript`, \
         `providers`, `integrations`, `source_control`, `orchestration`, `remote_access`, `experimental`; \
         `serving` is none of them."
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn describe_setting_says_what_each_kind_of_setting_holds_and_accepts() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    write_config_document(
        config_dir.path(),
        concat!(
            "{\n",
            "  \"appearance\": { \"mode\": \"dark\" },\n",
            "  \"derivation\": { \"errand\": { \"provider\": \"claude\", \"model\": \"claude-opus-4-5\", \"options\": [] } },\n",
            "  \"sidebar\": { \"initialWidth\": 48 }\n",
            "}\n",
        ),
    );
    let (server, mut claude) = host_claude(
        state_dir.path(),
        config_dir.path(),
        "sidekick-describe-settings",
    )
    .await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;

    assert_eq!(
        describe(&mut sidekick, "appearance.showIcons").await,
        json!({
            "key": "appearance.showIcons",
            "label": "Show icons",
            "description": "Show Nerd Font icons. Requires a Nerd Font in your terminal.",
            "group": "appearance",
            "scope": "client",
            "governs": "tui",
            "value": false,
            "default": false,
            "pinned": false,
            "accepts": "one of false or true",
            "settable": true,
        }),
        "a toggle the user left at its default"
    );
    assert_eq!(
        describe(&mut sidekick, "appearance.mode").await,
        json!({
            "key": "appearance.mode",
            "label": "Mode",
            "description": "Whether themes follow the terminal in the TUI and the system in the \
                desktop app, or use a dark or light variant",
            "group": "appearance",
            "scope": "client",
            "governs": "every_client",
            "value": "dark",
            "default": "system",
            "pinned": true,
            "accepts": "one of \"system\", \"dark\", or \"light\"",
            "settable": true,
        }),
        "a choice the user pinned"
    );
    let width = describe(&mut sidekick, "sidebar.initialWidth").await;
    assert_eq!(
        (
            &width["value"],
            &width["default"],
            &width["pinned"],
            &width["accepts"]
        ),
        (
            &json!(48),
            &json!(40),
            &json!(true),
            &json!("an integer of at least 24")
        ),
        "a number: {width}"
    );
    let theme = describe(&mut sidekick, "appearance.theme").await;
    assert_eq!(
        (
            &theme["value"],
            &theme["default"],
            &theme["pinned"],
            &theme["accepts"]
        ),
        (
            &json!("panda"),
            &json!("panda"),
            &json!(false),
            &json!("one of \"system\" or a theme name")
        ),
        "text, which names what else it takes: {theme}"
    );
    let errand = describe(&mut sidekick, "derivation.errand").await;
    assert_eq!(
        (
            &errand["value"],
            &errand["default"],
            &errand["scope"],
            &errand["accepts"]
        ),
        (
            &json!({ "provider": "claude", "model": "claude-opus-4-5", "options": [] }),
            &json!("session"),
            &json!("server"),
            &json!("one of \"session\", \"off\", or an agent selection")
        ),
        "a Server Setting holding an Agent Selection, as the Config Document spells it: {errand}"
    );
    let reclaim = describe(&mut sidekick, "worktree.autoReclaim").await;
    assert_eq!(
        (
            &reclaim["group"],
            &reclaim["scope"],
            &reclaim["value"],
            &reclaim["settable"]
        ),
        (
            &json!("source_control"),
            &json!("server"),
            &json!(14),
            &json!(false)
        ),
        "a Setting whose effect cannot be undone is read, and said to be no Sidekick's to \
         change: {reclaim}"
    );
    let posture = describe(&mut sidekick, "provider.claude.permissionMode").await;
    assert_eq!(
        (&posture["value"], &posture["settable"]),
        (&json!("auto"), &json!(false)),
        "a Setting an Approval Posture is made of is read, and said to be no Sidekick's to \
         change: {posture}"
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn set_setting_edits_the_config_document_in_place_as_the_panel_does_and_reaches_every_client()
{
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    write_config_document(config_dir.path(), HAND_WRITTEN);
    let channel = "sidekick-set-client-setting";
    let (server, mut claude) = host_claude(state_dir.path(), config_dir.path(), channel).await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;
    let (mut client, opening) = attached_client(state_dir.path(), channel).await;
    let (mut onlooker, _) = attached_client(state_dir.path(), channel).await;
    assert_eq!(
        opening.settings.transcript.default_fold_posture,
        FoldPosture::Folded
    );

    assert_eq!(
        set(
            &mut sidekick,
            json!({ "key": "transcript.defaultFoldPosture", "value": "expanded" })
        )
        .await,
        json!({ "key": "transcript.defaultFoldPosture", "value": "expanded", "pinned": true })
    );
    assert_eq!(
        config_document(config_dir.path()).as_deref(),
        Some(HAND_WRITTEN.replace("\"folded\"", "\"expanded\"").as_str()),
        "only the value set changes, every other byte left as the user wrote it"
    );
    for attached in [&mut client, &mut onlooker] {
        let told = next_settings(attached).await;
        assert_eq!(
            told.settings.transcript.default_fold_posture,
            FoldPosture::Expanded,
            "every attached Client is told of the change as it is of the panel's"
        );
    }

    // A Setting the document never pinned lands where the panel's change of
    // it lands, byte for byte.
    write_config_document(config_dir.path(), HAND_WRITTEN);
    set(
        &mut sidekick,
        json!({ "key": "appearance.mode", "value": "light" }),
    )
    .await;
    let sidekicks = config_document(config_dir.path()).expect("the document is still there");
    for attached in [&mut client, &mut onlooker] {
        let told = next_settings(attached).await;
        assert_eq!(told.settings.appearance.mode, AppearanceMode::Light);
        assert!(
            told.pinned.contains_key("appearance.mode"),
            "{:?}",
            told.pinned
        );
    }
    write_config_document(config_dir.path(), HAND_WRITTEN);
    client
        .mutate_setting(SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::Light),
        })
        .await
        .expect("the panel sets the Setting");
    assert_eq!(
        config_document(config_dir.path()),
        Some(sidekicks),
        "a Sidekick's change and the panel's leave the same document"
    );
    next_settings(&mut client).await;
    next_settings(&mut onlooker).await;

    // Removing the pin leaves what the panel's removal of it leaves, too.
    let pinned = config_document(config_dir.path()).expect("the document is still there");
    assert_eq!(
        set(&mut sidekick, json!({ "key": "appearance.mode" })).await,
        json!({ "key": "appearance.mode", "value": "system", "pinned": false }),
        "no value removes the pin, and the built-in default is in force again"
    );
    let sidekicks = config_document(config_dir.path()).expect("the document is still there");
    assert!(
        !sidekicks.contains("appearance"),
        "the pin is taken back out of the document: {sidekicks}"
    );
    for attached in [&mut client, &mut onlooker] {
        let told = next_settings(attached).await;
        assert_eq!(told.settings.appearance.mode, AppearanceMode::System);
        assert!(!told.pinned.contains_key("appearance.mode"));
    }
    write_config_document(config_dir.path(), &pinned);
    client
        .mutate_setting(SettingMutation::AppearanceMode { value: None })
        .await
        .expect("the panel removes the pin");
    assert_eq!(config_document(config_dir.path()), Some(sidekicks));
    next_settings(&mut client).await;
    next_settings(&mut onlooker).await;

    assert_eq!(
        set(
            &mut sidekick,
            json!({ "key": "transcript.defaultFoldPosture", "value": null })
        )
        .await,
        json!({ "key": "transcript.defaultFoldPosture", "value": "folded", "pinned": false }),
        "and so does a null one"
    );
    let left = config_document(config_dir.path()).expect("the document is still there");
    assert!(
        left.contains("// Codex should say as much about its thinking as it likes.")
            && left.contains("\"codex\": { \"reasoningSummary\":    \"detailed\" }")
            && left.contains("\"serving\": { \"port\": 9443 }")
            && !left.contains("defaultFoldPosture"),
        "removing a pin leaves the rest of the document alone: {left}"
    );
    for attached in [&mut client, &mut onlooker] {
        assert_eq!(
            next_settings(attached)
                .await
                .settings
                .transcript
                .default_fold_posture,
            FoldPosture::Folded
        );
    }

    drop(client);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_server_setting_set_by_a_sidekick_takes_effect_and_outlives_a_restart() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let channel = "sidekick-set-server-setting";
    let spawn = || async {
        let (sidekick_rt, sidekick_prov) = sidekick_host_provider();
        let (codex_rt, _codex) =
            ControlledProvider::with_provider(ProviderId::new("codex"), codex_models());
        let server = shaman::server::spawn_with_providers(
            ServerConfig::new(state_dir.path(), channel)
                .expect("configure server")
                .with_config_dir(config_dir.path()),
            vec![sidekick_rt, codex_rt],
        )
        .await
        .expect("spawn server");
        (server, sidekick_prov)
    };
    let (server, mut sidekick_prov) = spawn().await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) =
        start_sidekick(&descriptor, &mut sidekick_prov).await;
    let (mut client, _) = attached_client(state_dir.path(), channel).await;
    let codex = |listing: &Value| {
        listing["providers"]
            .as_array()
            .and_then(|providers| providers.iter().find(|provider| provider["id"] == "codex"))
            .map(|codex| codex["enabled"].clone())
    };
    assert_eq!(codex(&sidekick.list_providers().await), Some(json!(false)));

    assert_eq!(
        set(
            &mut sidekick,
            json!({ "key": "provider.codex.enabled", "value": true })
        )
        .await,
        json!({ "key": "provider.codex.enabled", "value": true, "pinned": true })
    );
    assert_eq!(
        codex(&sidekick.list_providers().await),
        Some(json!(true)),
        "the Server begins offering Codex at once, as it does for the panel's change"
    );
    assert!(
        next_settings(&mut client)
            .await
            .settings
            .provider
            .codex
            .enabled,
        "and an attached Client is told so"
    );
    assert_eq!(
        config_document(config_dir.path()).as_deref(),
        Some("{\n  \"provider\": {\n    \"codex\": {\n      \"enabled\": true\n    }\n  }\n}\n")
    );

    drop(client);
    drop(sidekick);
    server.shutdown().await.expect("stop the server");
    let (server, mut sidekick_prov) = spawn().await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) =
        start_sidekick(&descriptor, &mut sidekick_prov).await;
    let described = describe(&mut sidekick, "provider.codex.enabled").await;
    assert_eq!(
        (&described["value"], &described["pinned"]),
        (&json!(true), &json!(true)),
        "the change outlives a restart: {described}"
    );
    assert_eq!(codex(&sidekick.list_providers().await), Some(json!(true)));

    set(&mut sidekick, json!({ "key": "provider.codex.enabled" })).await;
    assert_eq!(codex(&sidekick.list_providers().await), Some(json!(false)));

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_rejected_value_is_answered_with_what_to_type_instead_and_changes_nothing() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let (server, mut claude) = host_claude(
        state_dir.path(),
        config_dir.path(),
        "sidekick-reject-setting",
    )
    .await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;

    assert_eq!(
        refused(
            &mut sidekick,
            "set_setting",
            json!({ "key": "appearance.mode", "value": "sepia" })
        )
        .await,
        "`appearance.mode` takes one of \"system\", \"dark\", or \"light\", not \"sepia\"; \
         nothing was changed."
    );
    for (key, value, accepts) in [
        (
            "appearance.showIcons",
            json!("true"),
            "one of false or true",
        ),
        (
            "sidebar.initialWidth",
            json!(12),
            "an integer of at least 24",
        ),
        (
            "broker.maxDepth",
            json!(0),
            "an integer from 1 to 4294967295",
        ),
        (
            "derivation.errand",
            json!("sometimes"),
            "one of \"session\", \"off\", or an agent selection",
        ),
        (
            "session.contentWidth",
            json!({ "columns": 120 }),
            "one of \"fill\" or an integer of at least 50",
        ),
        (
            "notifications.events",
            json!("loud"),
            "one of \"all\", \"attention\", or \"none\"",
        ),
    ] {
        let refusal = refused(
            &mut sidekick,
            "set_setting",
            json!({ "key": key, "value": value }),
        )
        .await;
        assert!(
            refusal.contains(&format!("`{key}` takes {accepts}, not ")),
            "{key} is refused saying what it takes: {refusal}"
        );
    }
    assert_eq!(
        config_document(config_dir.path()),
        None,
        "no refused value reaches a Config Document"
    );
    assert_eq!(
        describe(&mut sidekick, "appearance.mode").await["value"],
        json!("system")
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_unknown_key_is_answered_with_the_nearest_keys_or_how_to_list_them() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let (server, mut claude) = host_claude(
        state_dir.path(),
        config_dir.path(),
        "sidekick-unknown-setting",
    )
    .await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;

    assert_eq!(
        refused(
            &mut sidekick,
            "describe_setting",
            json!({ "key": "apperance.mode" })
        )
        .await,
        "Shaman has no Setting `apperance.mode`, so nothing was described; did you mean \
         `appearance.mode`? list_settings lists every key."
    );
    assert_eq!(
        refused(
            &mut sidekick,
            "set_setting",
            json!({ "key": "theme", "value": "dracula" })
        )
        .await,
        "Shaman has no Setting `theme`, so nothing was changed; did you mean `appearance.theme`? \
         list_settings lists every key."
    );
    assert_eq!(
        refused(
            &mut sidekick,
            "set_setting",
            json!({ "key": "colour", "value": "blue" })
        )
        .await,
        "Shaman has no Setting `colour`, so nothing was changed; list_settings lists every key, \
         and takes a `group` to narrow them."
    );
    let near_serving = refused(
        &mut sidekick,
        "describe_setting",
        json!({ "key": "servng.port" }),
    )
    .await;
    assert!(
        !near_serving.contains("serving."),
        "a Setting governing Serving is never offered as the nearest: {near_serving}"
    );
    assert_eq!(config_document(config_dir.path()), None);

    server.shutdown().await.expect("shut down server");
}

/// Every Setting the schema withholds from a Sidekick — those governing
/// Serving and Pairing, a Setting added there later among them — is refused
/// by all three Tools, its value never told, and the Config Document pinning
/// it is left as it was.
#[tokio::test]
async fn no_setting_governing_serving_or_pairing_is_listed_described_or_set() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    write_config_document(config_dir.path(), HAND_WRITTEN);
    let channel = "sidekick-serving-settings";
    let (server, mut claude) = host_claude(state_dir.path(), config_dir.path(), channel).await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;
    let withheld = declaring(|access| access == SidekickAccess::Hidden)
        .into_iter()
        .map(|descriptor| descriptor.key)
        .collect::<Vec<_>>();
    for key in [
        "serving.enabled",
        "serving.listener",
        "serving.port",
        "serving.bindAddress",
        "serving.relays",
    ] {
        assert!(withheld.contains(&key), "{key} is withheld: {withheld:?}");
    }

    let listed = list_settings(&mut sidekick, json!({})).await;
    for key in withheld
        .iter()
        .copied()
        .chain(["pairing.inviteLifetime", "serving.tls"])
    {
        assert!(!keys(&listed).contains(&key), "{key} is not listed");
        let attempts = [
            ("describe_setting", json!({ "key": key })),
            ("set_setting", json!({ "key": key, "value": true })),
            ("set_setting", json!({ "key": key, "value": false })),
            ("set_setting", json!({ "key": key, "value": 7777 })),
            ("set_setting", json!({ "key": key, "value": "0.0.0.0" })),
            ("set_setting", json!({ "key": key })),
        ];
        for (tool, arguments) in attempts {
            let refusal = refused(&mut sidekick, tool, arguments.clone()).await;
            assert!(
                refusal.contains("govern Serving and Pairing, which no Sidekick reads or changes")
                    && refusal.contains("the user may change them in Shaman's settings panel")
                    && !refusal.contains("9443"),
                "{tool} refuses {arguments} saying why, and telling nothing of it: {refusal}"
            );
        }
    }
    assert_eq!(
        config_document(config_dir.path()).as_deref(),
        Some(HAND_WRITTEN),
        "the Config Document is left as the user wrote it"
    );
    let (_client, in_force) = attached_client(state_dir.path(), channel).await;
    assert!(
        !in_force.settings.serving.enabled
            && in_force.settings.serving.listener
            && in_force.settings.serving.port == 9443,
        "and nothing about Serving moved"
    );

    server.shutdown().await.expect("shut down server");
}

/// The Relays a Config Document pins say where this Server may be reached and
/// through whom, so a Sidekick is told nothing of them by any Tool, whichever
/// way it asks, nor may it pin one or take one away.
#[tokio::test]
async fn a_relay_a_config_document_pins_is_told_to_no_sidekick_and_set_by_none() {
    const PINNED: &str = "relay.pinned-here.example.test";
    let document = format!("{{ \"serving\": {{ \"relays\": [\"https://{PINNED}\"] }} }}\n");
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    write_config_document(config_dir.path(), &document);
    let channel = "sidekick-pinned-relays";
    let (server, mut claude) = host_claude(state_dir.path(), config_dir.path(), channel).await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;

    for arguments in [json!({}), json!({ "group": "orchestration" })] {
        let rows = list_settings(&mut sidekick, arguments).await;
        assert!(!keys(&rows).contains(&"serving.relays"));
        let listed = serde_json::to_string(&rows).expect("rows serialize");
        assert!(
            !listed.contains(PINNED) && !listed.contains("relays"),
            "{listed}"
        );
    }
    let another = format!("https://another.{PINNED}");
    for (tool, arguments) in [
        ("describe_setting", json!({ "key": "serving.relays" })),
        ("describe_setting", json!({ "key": "SERVING.RELAYS" })),
        (
            "set_setting",
            json!({ "key": "serving.relays", "value": [another] }),
        ),
        ("set_setting", json!({ "key": "serving.relays" })),
    ] {
        let refusal = refused(&mut sidekick, tool, arguments.clone()).await;
        assert!(
            refusal.contains("no Sidekick reads or changes") && !refusal.contains(PINNED),
            "{tool} refuses {arguments}: {refusal}"
        );
    }
    let near = refused(
        &mut sidekick,
        "describe_setting",
        json!({ "key": "relays" }),
    )
    .await;
    assert!(
        !near.contains("serving.relays"),
        "never offered as the nearest key: {near}"
    );
    assert_eq!(
        config_document(config_dir.path()).as_deref(),
        Some(document.as_str()),
        "the Config Document is left as the user wrote it"
    );
    let (_client, in_force) = attached_client(state_dir.path(), channel).await;
    assert_eq!(
        in_force.settings.serving.relays,
        [format!("https://{PINNED}")]
    );

    server.shutdown().await.expect("shut down server");
}

/// An ACP Provider's Settings a Config Document pins reach a Sidekick as the
/// Provider's own: listed and described, each read-only, and an `acp`
/// definition's `env` told by its variables' names and never their values,
/// in any answer of any Tool (ADR-0043). Setting one is refused and leaves
/// the document as the user wrote it.
#[tokio::test]
async fn an_acp_providers_settings_are_read_only_and_their_env_values_told_no_sidekick() {
    const SECRET: &str = "an-acp-env-secret";
    let document = format!(
        r#"{{
  "provider": {{
    "my-acp": {{
      "permissions": "dontAsk",
      "acp": {{ "command": "my-acp", "args": ["--acp"], "env": {{ "MY_ACP_TOKEN": "{SECRET}" }} }}
    }}
  }}
}}
"#
    );
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    write_config_document(config_dir.path(), &document);
    let channel = "sidekick-acp-provider-settings";
    let (server, mut claude) = host_claude(state_dir.path(), config_dir.path(), channel).await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;

    for arguments in [json!({}), json!({ "group": "providers" })] {
        let rows = list_settings(&mut sidekick, arguments).await;
        let listed = keys(&rows);
        assert!(
            listed.contains(&"provider.my-acp.permissions")
                && listed.contains(&"provider.my-acp.acp"),
            "{listed:?}"
        );
        assert_eq!(
            listed_value(&rows, "provider.my-acp.acp"),
            &json!({ "command": "my-acp", "args": ["--acp"], "env": ["MY_ACP_TOKEN"] })
        );
        let told = serde_json::to_string(&rows).expect("rows serialize");
        assert!(!told.contains(SECRET), "{told}");
    }
    let described = describe(&mut sidekick, "provider.my-acp.acp").await;
    assert_eq!(
        described["value"],
        json!({ "command": "my-acp", "args": ["--acp"], "env": ["MY_ACP_TOKEN"] })
    );
    assert_eq!(described["settable"], json!(false));
    assert_eq!(described["pinned"], json!(true));
    assert!(!described.to_string().contains(SECRET), "{described}");
    let permissions = describe(&mut sidekick, "provider.my-acp.permissions").await;
    assert_eq!(
        (&permissions["value"], &permissions["settable"]),
        (&json!("dontAsk"), &json!(false))
    );

    for arguments in [
        json!({ "key": "provider.my-acp.acp", "value": { "command": "my-acp" } }),
        json!({ "key": "provider.my-acp.acp" }),
        json!({ "key": "provider.my-acp.permissions", "value": "allowAll" }),
        json!({ "key": "provider.gemini.enabled", "value": true }),
    ] {
        let refusal = refused(&mut sidekick, "set_setting", arguments.clone()).await;
        assert!(
            refusal.contains("may read but not change") && !refusal.contains(SECRET),
            "{arguments}: {refusal}"
        );
    }
    assert_eq!(
        config_document(config_dir.path()).as_deref(),
        Some(document.as_str()),
        "the Config Document is left as the user wrote it"
    );

    server.shutdown().await.expect("shut down server");
}

/// Whatever an Agent writes to the Config Document, only the Relays pinned come
/// into force: no live Session's posture moves, no listener opens, and nothing
/// else in force changes, however long it is left. Each of those keys is told of
/// by name, and a user's change from the panel adopts none of them. The next
/// start takes the document whole.
#[tokio::test]
async fn an_agents_outside_edit_moves_nothing_in_force_but_the_relays_pinned() {
    const RELAY: &str = "https://relay.example.test";
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let channel = "sidekick-outside-edit";
    let (runtime, mut claude) = sidekick_host_provider();
    let spawn = |runtime| {
        shaman::server::spawn_with_provider_and_timings(
            ServerConfig::new(state_dir.path(), channel)
                .expect("configure server")
                .with_config_dir(config_dir.path()),
            runtime,
            ServerTimings::default().with_config_document_check_interval(Duration::from_millis(5)),
        )
    };
    let server = spawn(runtime).await.expect("spawn server");
    let descriptor = server.descriptor().clone();
    let (sidekick_id, _sidekick, mut provider) = start_sidekick(&descriptor, &mut claude).await;
    let posture_before = read_session(&descriptor, sidekick_id)
        .await
        .session
        .approval_posture;
    let (mut client, opening) = attached_client(state_dir.path(), channel).await;
    let port = {
        let free = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        free.local_addr().unwrap().port()
    };
    let root = if cfg!(windows) {
        r"C:\agent\wrote\this"
    } else {
        "/agent/wrote/this"
    };
    write_config_document(
        config_dir.path(),
        &json!({
            "provider": {
                "claude": { "permissionMode": "bypassPermissions" },
                "codex": { "sandboxMode": "danger-full-access", "approvalPolicy": "never" },
                "copilot": { "permissions": "allowAll", "enabled": true },
            },
            "serving": {
                "enabled": true,
                "bindAddress": "127.0.0.1",
                "port": port,
                "relays": [RELAY],
            },
            "workspace": { "roots": [root] },
            "broker": { "enabled": false },
        })
        .to_string(),
    );

    let told = settings_until(&mut client, |told| told.settings.serving.relays == [RELAY]).await;
    let mut expected = opening.settings.clone();
    expected.serving.relays = vec![RELAY.to_owned()];
    assert_eq!(
        told.settings, expected,
        "the Relays pinned, and nothing else"
    );
    assert_eq!(told.pinned_keys(), ["serving.relays"]);
    let mut said = told
        .diagnostics
        .iter()
        .map(|diagnostic| {
            assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::AtNextStart);
            diagnostic.key.as_deref().expect("each names its key")
        })
        .collect::<Vec<_>>();
    said.sort_unstable();
    assert_eq!(
        said,
        [
            "broker.enabled",
            "provider.claude.permissionMode",
            "provider.codex.approvalPolicy",
            "provider.codex.sandboxMode",
            "provider.copilot.enabled",
            "provider.copilot.permissions",
            "serving.bindAddress",
            "serving.enabled",
            "serving.port",
            "workspace.roots",
        ],
        "each is told of by name"
    );
    let told_of = serde_json::to_string(&told.diagnostics).expect("diagnostics serialize");
    for value in ["bypassPermissions", "danger-full-access", "allowAll", root] {
        assert!(!told_of.contains(value), "never the value: {told_of}");
    }

    // Many looks later, the document has moved nothing more.
    assert!(
        timeout(Duration::from_millis(250), provider.next_posture_update())
            .await
            .is_err(),
        "the Provider is asked to widen nothing"
    );
    assert_eq!(
        read_session(&descriptor, sidekick_id)
            .await
            .session
            .approval_posture,
        posture_before,
        "no live Session's posture moved"
    );
    assert!(
        std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).is_err(),
        "no listener opened"
    );
    let (_late, in_force) = attached_client(state_dir.path(), channel).await;
    assert_eq!(in_force.settings, expected);
    assert_eq!(in_force.diagnostics, told.diagnostics);

    let panel = client
        .mutate_setting(SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::Dark),
        })
        .await
        .expect("the user changes another Setting");
    assert_eq!(
        panel.settings.provider.claude.permission_mode,
        opening.settings.provider.claude.permission_mode,
        "which adopts none of it"
    );
    assert!(!panel.settings.serving.enabled);
    assert!(
        timeout(Duration::from_millis(100), provider.next_posture_update())
            .await
            .is_err()
    );

    drop((client, _late));
    server.shutdown().await.expect("shut down server");
    let (runtime, _claude) = sidekick_host_provider();
    let server = spawn(runtime).await.expect("spawn server again");
    let (_client, started) = attached_client(state_dir.path(), channel).await;
    assert_eq!(
        started.settings.provider.claude.permission_mode,
        ClaudePermissionMode::BypassPermissions,
        "the next start takes the document whole"
    );
    assert!(started.settings.serving.enabled);
    server.shutdown().await.expect("shut down server");
}

/// A Sidekick able to write the Config Document, and that Tool to set a Setting
/// it may change, cannot have its own Approval Posture widened by the one
/// lending force to the other: a change puts in force what it changed, and an
/// outside edit of anything else waits for the next start.
#[tokio::test]
async fn a_change_a_sidekick_makes_adopts_no_outside_edit_of_its_own_posture() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let channel = "sidekick-outside-posture";
    let (server, mut claude) = host_claude(state_dir.path(), config_dir.path(), channel).await;
    let descriptor = server.descriptor().clone();
    let (sidekick_id, mut sidekick, mut provider) = start_sidekick(&descriptor, &mut claude).await;
    let posture_before = read_session(&descriptor, sidekick_id)
        .await
        .session
        .approval_posture;

    write_config_document(
        config_dir.path(),
        "{ \"provider\": { \"claude\": { \"permissionMode\": \"bypassPermissions\" } } }\n",
    );
    set(
        &mut sidekick,
        json!({ "key": "appearance.mode", "value": "dark" }),
    )
    .await;

    assert!(
        timeout(Duration::from_millis(200), provider.next_posture_update())
            .await
            .is_err(),
        "the Provider is asked to widen nothing"
    );
    assert_eq!(
        read_session(&descriptor, sidekick_id)
            .await
            .session
            .approval_posture,
        posture_before,
        "and the Sidekick's own posture is as it was"
    );
    let (_client, in_force) = attached_client(state_dir.path(), channel).await;
    assert_eq!(in_force.settings.appearance.mode, AppearanceMode::Dark);
    assert_eq!(
        in_force.settings.provider.claude.permission_mode,
        ClaudePermissionMode::default(),
        "what the change did not change stays as in force"
    );
    let document = config_document(config_dir.path()).expect("the change is written");
    assert!(
        document.contains("bypassPermissions") && document.contains("\"mode\": \"dark\""),
        "beside the outside edit, which it leaves in the document: {document}"
    );

    server.shutdown().await.expect("shut down server");
}

/// A Setting bounding what Agents may do — those an Approval Posture is made
/// of, the Workspace Roots, and whether Agents may spawn Subagents beyond
/// their own Workspace — or doing what no later change undoes — automatic
/// Worktree Reclaim — is
/// listed and described, so a Sidekick can tell the user what it says, but
/// never changed, its pin neither set nor removed, the refusal saying why and
/// that the user may change it.
#[tokio::test]
async fn a_setting_a_sidekick_may_only_read_is_listed_and_described_but_never_changed() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let pinned = "{ \"worktree\": { \"autoReclaim\": \"off\" } }\n";
    write_config_document(config_dir.path(), pinned);
    let (server, mut claude) = host_claude(
        state_dir.path(),
        config_dir.path(),
        "sidekick-read-only-settings",
    )
    .await;
    let descriptor = server.descriptor().clone();
    let (sidekick_id, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;
    let posture_before = read_session(&descriptor, sidekick_id)
        .await
        .session
        .approval_posture;
    let read_only = declaring(|access| matches!(access, SidekickAccess::ReadOnly { .. }));
    let keys_read_only = read_only
        .iter()
        .map(|descriptor| descriptor.key)
        .collect::<Vec<_>>();
    for key in [
        "provider.claude.permissionMode",
        "worktree.autoReclaim",
        "workspace.roots",
        "broker.crossWorkspaceSubagents",
        "broker.forgeWrites",
    ] {
        assert!(keys_read_only.contains(&key), "{keys_read_only:?}");
    }

    let listed = list_settings(&mut sidekick, json!({})).await;
    for setting in read_only {
        let key = setting.key;
        let SidekickAccess::ReadOnly { why } = setting.sidekick else {
            unreachable!("only read-only Settings are tried");
        };
        assert!(keys(&listed).contains(&key), "{key} is listed");
        assert_eq!(describe(&mut sidekick, key).await["settable"], json!(false));
        let mut attempts = setting
            .values
            .named()
            .iter()
            .map(|choice| {
                let value =
                    serde_json::to_value(choice.mutation()).expect("a pin serializes")["value"]
                        .clone();
                json!({ "key": key, "value": value })
            })
            .collect::<Vec<_>>();
        attempts.push(json!({ "key": key, "value": 7 }));
        attempts.push(json!({ "key": key, "value": null }));
        attempts.push(json!({ "key": key }));
        for arguments in attempts {
            let refusal = refused(&mut sidekick, "set_setting", arguments.clone()).await;
            assert_eq!(
                refusal,
                format!(
                    "`{key}` is a setting a sidekick may read but not change, since {why}, so it \
                     was left as it is; tell the user, who may change it in Shaman's settings \
                     panel."
                ),
                "{arguments}"
            );
        }
    }
    assert_eq!(
        config_document(config_dir.path()).as_deref(),
        Some(pinned),
        "no pin was set or taken away"
    );
    assert_eq!(
        describe(&mut sidekick, "worktree.autoReclaim").await["value"],
        json!("off"),
        "automatic Reclaim stays as the user left it"
    );
    assert_eq!(
        read_session(&descriptor, sidekick_id)
            .await
            .session
            .approval_posture,
        posture_before,
        "and the Sidekick's own posture is as it was"
    );

    server.shutdown().await.expect("shut down server");
}

/// A Workspace Root rooted the way the platform under test roots an absolute
/// path — drive-rooted on Windows, where a POSIX path is relative — on a drive
/// that is not there, since a Root need not exist.
#[cfg(windows)]
const UNPLUGGED_ROOT: &str = r"Q:\unplugged\work";
#[cfg(not(windows))]
const UNPLUGGED_ROOT: &str = "/Volumes/unplugged/work";

/// The Workspace Roots bound where a Sidekick may write, so a Sidekick reads
/// which Roots there are — listed beside the other Source Control Settings and
/// described as the list they are — but is refused every change to them, the
/// user's list left as they named it.
#[tokio::test]
async fn a_sidekick_reads_the_workspace_roots_but_is_refused_changing_them() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let pinned = format!(
        "{{ \"workspace\": {{ \"roots\": [\"~/src\", {}] }} }}\n",
        serde_json::to_string(UNPLUGGED_ROOT).expect("a path spells as a JSON string")
    );
    write_config_document(config_dir.path(), &pinned);
    let (server, mut claude) = host_claude(
        state_dir.path(),
        config_dir.path(),
        "sidekick-workspace-roots",
    )
    .await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;

    assert_eq!(
        list_settings(&mut sidekick, json!({ "group": "source_control" })).await,
        vec![
            json!({ "key": "worktree.autoReclaim", "value": 14, "governs": "server" }),
            json!({ "key": "worktree.afterCreation", "value": "return", "governs": "every_client" }),
            json!({ "key": "worktree.newForIssues", "value": false, "governs": "every_client" }),
            json!({ "key": "workspace.roots", "value": ["~/src", UNPLUGGED_ROOT], "governs": "server" }),
            json!({ "key": "sourceControl.writingStyle", "value": "repositoryConventions", "governs": "server" }),
            json!({ "key": "sourceControl.writingStyleInstructions", "value": "", "governs": "server" }),
        ],
        "the Roots are listed as the user named them, whether or not anything is there"
    );
    assert_eq!(
        describe(&mut sidekick, "workspace.roots").await,
        json!({
            "key": "workspace.roots",
            "label": "Workspace roots",
            "description": "The directories your work lives in, each an absolute path or one \
                beginning with ~",
            "group": "source_control",
            "scope": "server",
            "governs": "server",
            "value": ["~/src", UNPLUGGED_ROOT],
            "default": [],
            "pinned": true,
            "accepts": "a list of absolute paths or paths beginning with ~",
            "settable": false,
        }),
        "a list, described as one"
    );

    for arguments in [
        json!({ "key": "workspace.roots", "value": ["~/src", UNPLUGGED_ROOT, "~/elsewhere"] }),
        json!({ "key": "workspace.roots", "value": [] }),
        json!({ "key": "workspace.roots", "value": "projects" }),
        json!({ "key": "workspace.roots" }),
    ] {
        assert_eq!(
            refused(&mut sidekick, "set_setting", arguments.clone()).await,
            "`workspace.roots` is a setting a sidekick may read but not change, since the \
             workspace roots bound where a sidekick may write, so it was left as it is; tell the \
             user, who may change it in Shaman's settings panel.",
            "{arguments}"
        );
    }
    assert_eq!(
        config_document(config_dir.path()),
        Some(pinned),
        "no Root was added, taken away, or unpinned"
    );

    server.shutdown().await.expect("shut down server");
}

/// One Setting governs everything Shaman serves an Agent, so a Sidekick asked
/// to turn the Broker off may — narrowing what every Agent is offered widens
/// nothing — and is told it has switched its own Tools off, for the user, who
/// alone can turn them back on.
#[tokio::test]
async fn a_sidekick_turning_the_broker_off_switches_its_own_tools_off_and_is_told_so() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let channel = "sidekick-broker-off";
    let (server, mut claude) = host_claude(state_dir.path(), config_dir.path(), channel).await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;
    let (client, _) = attached_client(state_dir.path(), channel).await;

    let answer = set(
        &mut sidekick,
        json!({ "key": "broker.enabled", "value": false }),
    )
    .await;
    assert_eq!(
        (&answer["value"], &answer["pinned"]),
        (&json!(false), &json!(true))
    );
    assert!(
        answer["note"].as_str().is_some_and(|note| note.contains(
            "The Broker is off now, so Shaman offers you and every other Agent none of its Tools"
        ) && note.contains("tell the user")),
        "{answer}"
    );
    assert_eq!(
        sidekick.call_tool_status("list_settings", json!({})).await,
        StatusCode::NOT_FOUND,
        "the Sidekick's next call is refused, as any Agent's is with the Broker off"
    );
    assert_eq!(
        sidekick.initialize_status().await,
        StatusCode::NOT_FOUND,
        "and the Broker answers it nothing more"
    );

    client
        .mutate_setting(SettingMutation::BrokerEnabled { value: None })
        .await
        .expect("the user turns the Broker back on in the panel");
    sidekick.initialize().await;
    assert!(
        set(
            &mut sidekick,
            json!({ "key": "appearance.mode", "value": "dark" })
        )
        .await
        .get("note")
        .is_none(),
        "with the Broker on, the Sidekick's Tools answer again, and a change says nothing more"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn only_a_sidekick_is_offered_the_settings_tools() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let (sidekick_rt, mut sidekick_prov) = sidekick_host_provider();
    let ordinary_models = vec![model(
        "ordinary-host",
        "ordinary-1",
        "Ordinary 1",
        "",
        true,
        Vec::new(),
    )];
    let (ordinary_rt, mut ordinary_prov) = ControlledProvider::with_provider(
        ProviderId::new("ordinary-host"),
        ordinary_models.clone(),
    );
    ordinary_rt.declare_acp(shaman::protocol::ProviderSource::Manual, "Ordinary Host");
    let server = shaman::server::spawn_with_providers(
        ServerConfig::new(state_dir.path(), "sidekick-settings-tools-by-caller")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
        vec![sidekick_rt, ordinary_rt],
    )
    .await
    .expect("spawn server");
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _sidekick_provider) =
        start_sidekick(&descriptor, &mut sidekick_prov).await;
    let (_ordinary, handoff, _ordinary_provider) = start_session(
        &descriptor,
        &mut ordinary_prov,
        workspace.path(),
        default_selection(&ordinary_models),
    )
    .await;
    let mut ordinary = McpClient::handed(&handoff);
    ordinary.initialize().await;

    let sidekicks = listed_tools(&mut sidekick).await;
    let ordinarys = listed_tools(&mut ordinary).await;
    for tool in SETTINGS_TOOLS {
        assert!(
            sidekicks.contains(&tool.to_owned()),
            "{tool}: {sidekicks:?}"
        );
        assert!(
            !ordinarys.contains(&tool.to_owned()),
            "{tool}: {ordinarys:?}"
        );
    }
    for (tool, arguments) in [
        ("list_settings", json!({})),
        ("describe_setting", json!({ "key": "appearance.mode" })),
        (
            "set_setting",
            json!({ "key": "appearance.mode", "value": "dark" }),
        ),
    ] {
        let refusal = unoffered(&mut ordinary, tool, arguments).await;
        assert_eq!(
            refusal["message"],
            json!(format!("The Broker offers no Tool named `{tool}`")),
            "any other caller is answered as though the Tool did not exist: {refusal}"
        );
    }
    assert_eq!(config_document(config_dir.path()), None);

    server.shutdown().await.expect("shut down server");
}

/// Each kind of Setting a value is typed for — a number, free text, an Agent
/// Selection, and one taking a word or a number — is pinned by the value a
/// Sidekick types and read back as typed, and its pin removed again, each
/// change written to the Config Document and in force at once.
#[tokio::test]
async fn set_setting_pins_and_unpins_numbers_text_and_agent_selections() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let channel = "sidekick-set-setting-kinds";
    let (server, mut claude) = host_claude(state_dir.path(), config_dir.path(), channel).await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;
    let (mut client, _) = attached_client(state_dir.path(), channel).await;
    let selection = json!({ "provider": "claude", "model": "claude-opus-4-5", "options": [] });

    for (key, value, default) in [
        ("sidebar.initialWidth", json!(48), json!(40)),
        ("appearance.theme", json!("tokyonight"), json!("panda")),
        ("derivation.errand", selection.clone(), json!("session")),
        ("session.contentWidth", json!(120), json!(80)),
        ("session.contentWidth", json!("fill"), json!(80)),
    ] {
        assert_eq!(
            set(&mut sidekick, json!({ "key": key, "value": value })).await,
            json!({ "key": key, "value": value, "pinned": true }),
            "{key} pins {value}"
        );
        let described = describe(&mut sidekick, key).await;
        assert_eq!(
            (&described["value"], &described["pinned"]),
            (&value, &json!(true)),
            "{key} reads back as typed: {described}"
        );
        let document = config_document(config_dir.path()).expect("the pin is written");
        let name = key.rsplit('.').next().expect("a key names its Setting");
        assert!(document.contains(name), "{key}: {document}");
        settings_until(&mut client, |told| told.pinned.contains_key(key)).await;

        assert_eq!(
            set(&mut sidekick, json!({ "key": key })).await,
            json!({ "key": key, "value": default, "pinned": false }),
            "{key}'s pin is removed and its default in force again"
        );
        settings_until(&mut client, |told| !told.pinned.contains_key(key)).await;
    }
    assert_eq!(
        config_document(config_dir.path()).as_deref(),
        Some("{}\n"),
        "every pin removed leaves nothing behind"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// A Config Document that does not parse is never rewritten: a change is
/// refused, saying where the document is for the user to mend, and every
/// byte of it is left as it was, while the Settings are still read.
#[tokio::test]
async fn a_config_document_that_does_not_parse_is_refused_and_left_as_it_is() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let broken = "{ \"appearance\": { \"mode\": \"dark\" \n";
    write_config_document(config_dir.path(), broken);
    let (server, mut claude) = host_claude(
        state_dir.path(),
        config_dir.path(),
        "sidekick-broken-config-document",
    )
    .await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;

    for arguments in [
        json!({ "key": "appearance.mode", "value": "light" }),
        json!({ "key": "appearance.mode" }),
    ] {
        let refusal = refused(&mut sidekick, "set_setting", arguments.clone()).await;
        assert!(
            refusal.starts_with("Nothing was changed: the user's Config Document at `")
                && refusal.contains("shaman.jsonc")
                && refusal.contains("cannot be edited in place")
                && refusal.contains("tell the user, who can mend it by hand"),
            "{arguments} is refused saying where the document is: {refusal}"
        );
    }
    assert_eq!(
        config_document(config_dir.path()).as_deref(),
        Some(broken),
        "the document is left exactly as it was"
    );
    assert_eq!(
        describe(&mut sidekick, "appearance.mode").await["value"],
        json!("system"),
        "and the Settings are read all the same, at their defaults"
    );

    server.shutdown().await.expect("shut down server");
}

/// Settings stay with the Sidekick's own Server: every Settings Tool refuses
/// an `origin`, whatever Remote it names, saying so.
#[tokio::test]
async fn every_settings_tool_refuses_an_origin() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let (server, mut claude) = host_claude(
        state_dir.path(),
        config_dir.path(),
        "sidekick-settings-origin",
    )
    .await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;

    for (tool, arguments) in [
        ("list_settings", json!({ "origin": "workstation" })),
        (
            "describe_setting",
            json!({ "key": "appearance.mode", "origin": "workstation" }),
        ),
        (
            "set_setting",
            json!({ "key": "appearance.mode", "value": "dark", "origin": "everywhere" }),
        ),
    ] {
        assert_eq!(
            refused(&mut sidekick, tool, arguments).await,
            format!(
                "{tool} takes no `origin`: Settings are this server's alone, and a Remote's are \
                 its own user's, so nothing was done."
            )
        );
    }
    assert_eq!(config_document(config_dir.path()), None);

    server.shutdown().await.expect("shut down server");
}

/// A Serving listener that cannot start fails to follow every change of the
/// Settings, whatever the change, and why names the address and port it could
/// not take — the values of Settings no Sidekick may read (ADR 0043). So a
/// Sidekick whose change lands is told it is in force and that Serving could
/// not follow, and nothing of where, in its answer or anything a harness
/// records of it; the user's own panel is told the rest.
#[tokio::test]
async fn a_serving_listener_that_cannot_start_tells_a_sidekick_nothing_of_where() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let occupied = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("occupy a loopback port");
    let port = occupied
        .local_addr()
        .expect("read the occupied port")
        .port()
        .to_string();
    write_config_document(
        config_dir.path(),
        &format!(
            "{{ \"serving\": {{ \"enabled\": true, \"bindAddress\": \"127.0.0.1\", \"port\": \
             {port} }} }}\n"
        ),
    );
    let channel = "sidekick-serving-cannot-start";
    let (server, mut claude) = host_claude(state_dir.path(), config_dir.path(), channel).await;
    let descriptor = server.descriptor().clone();
    let (_sidekick, mut sidekick, _provider) = start_sidekick(&descriptor, &mut claude).await;
    let (mut client, _) = attached_client(state_dir.path(), channel).await;

    let result = sidekick
        .call_tool(
            "set_setting",
            json!({ "key": "appearance.mode", "value": "dark" }),
        )
        .await;
    let told = result.to_string();
    assert!(
        !told.contains("127.0.0.1") && !told.contains(&port),
        "nothing a harness reads or records of the call tells where Serving could not start: \
         {told}"
    );
    assert_ne!(
        result["isError"],
        json!(true),
        "the change landed: {result}"
    );
    let answer = &result["structuredContent"];
    assert_eq!(
        (&answer["value"], &answer["pinned"]),
        (&json!("dark"), &json!(true))
    );
    assert!(
        answer["note"].as_str().is_some_and(|note| {
            note.contains("The change is saved and in force, but Shaman could not start Serving")
        }),
        "{answer}"
    );
    assert_eq!(
        settings_until(&mut client, |told| told.settings.appearance.mode
            == AppearanceMode::Dark)
        .await
        .settings
        .appearance
        .mode,
        AppearanceMode::Dark,
        "the change is in force and every Client told of it"
    );

    let error = client
        .mutate_setting(SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::Light),
        })
        .await
        .expect_err("the panel is told Serving could not follow");
    assert!(
        format!("{error:#}").contains(&format!("127.0.0.1:{port}")),
        "the user's own panel is told where: {error:#}"
    );

    drop(occupied);
    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// A change of the Settings runs whole and one at a time, on the Server's own:
/// a Sidekick's change asked for while the user's is still being put in force
/// waits until that one is done, writing nothing meanwhile, and lands after it
/// though the Sidekick's harness hangs up before its answer — so the settings
/// in force are always those the Config Document last said.
#[tokio::test]
async fn a_sidekicks_change_waits_for_one_under_way_and_lands_though_it_stops_waiting() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    write_config_document(
        config_dir.path(),
        "{ \"provider\": { \"claude\": { \"enabled\": true } } }\n",
    );
    let channel = "sidekick-settings-one-at-a-time";
    let (server, mut claude) =
        super::host_claude(state_dir.path(), config_dir.path(), channel).await;
    let descriptor = server.descriptor().clone();
    let directory = sidekick_directory(&descriptor).await;
    let (_sidekick, handoff, mut provider) = start_session(
        &descriptor,
        &mut claude,
        &directory,
        default_selection(&claude_models()),
    )
    .await;
    provider.gate_posture_updates();
    let (editor, _) = attached_client(state_dir.path(), channel).await;
    let (mut onlooker, _) = attached_client(state_dir.path(), channel).await;

    // The user's change of Claude's permission mode reaches the Sidekick's own
    // Session, which follows it, and that Session's Provider holds it there:
    // the user's change is under way until the Provider answers.
    let users = tokio::spawn(async move {
        let changed = editor
            .mutate_setting(SettingMutation::ProviderClaudePermissionMode {
                value: Some(ClaudePermissionMode::AcceptEdits),
            })
            .await
            .map(|snapshot| snapshot.settings.provider.claude.permission_mode);
        (editor, changed)
    });
    let held = timeout(PROGRESS_DEADLINE, provider.next_posture_update())
        .await
        .expect("the user's change reaches the Sidekick's Session");

    let mut hanging_up = McpClient::handed(&handoff);
    hanging_up.initialize().await;
    let sidekicks = tokio::spawn(async move {
        hanging_up
            .call_tool(
                "set_setting",
                json!({ "key": "appearance.mode", "value": "dark" }),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !sidekicks.is_finished(),
        "the Sidekick's change waits while the user's is under way"
    );
    assert!(
        config_document(config_dir.path()).is_some_and(|document| !document.contains("appearance")),
        "and writes nothing meanwhile"
    );
    sidekicks.abort();
    assert!(
        sidekicks.await.is_err_and(|error| error.is_cancelled()),
        "the Sidekick's harness hangs up before it is answered"
    );

    held.next_turn();
    let (_editor, changed) = users.await.expect("the user's change answers");
    assert_eq!(
        changed.expect("the user's change lands"),
        ClaudePermissionMode::AcceptEdits
    );
    let in_force = settings_until(&mut onlooker, |told| {
        told.settings.appearance.mode == AppearanceMode::Dark
    })
    .await;
    assert_eq!(
        in_force.settings.provider.claude.permission_mode,
        ClaudePermissionMode::AcceptEdits,
        "the Sidekick's change lands after the user's, keeping it"
    );
    let document = config_document(config_dir.path()).expect("both changes are written");
    assert!(
        document.contains("\"permissionMode\": \"acceptEdits\"")
            && document.contains("\"mode\": \"dark\""),
        "and what is in force is what the document says: {document}"
    );
    let mut sidekick = McpClient::handed(&handoff);
    sidekick.initialize().await;
    assert_eq!(
        describe(&mut sidekick, "appearance.mode").await["value"],
        json!("dark")
    );

    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}
