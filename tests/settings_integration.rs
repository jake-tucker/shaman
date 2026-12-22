//! Config Documents load at server startup, the effective-settings snapshot
//! reaches every connecting client, and typed mutations edit the document in
//! place, per the user configuration spec: a spawned server driven through the
//! managed client over the real protocol, against temp config directories only.

use crate::support::deadlines::PROGRESS_DEADLINE;
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig, ManagedEvent},
    protocol::{
        AcpPermissions, AcpProviderPin, AgentSelection, AppearanceMode, AsideVisibility,
        AutoReclaim, AutoSettle, BrokerForgeWrites, ClaudePermissionMode, CodexApprovalPolicy,
        CodexSandboxMode, CommandAutoExpand, CopilotPermissions, DerivationErrand, FoldPosture,
        GroupPosture, ModelId, NotificationEvents, PenaltyThreshold, ProviderId, ProviderSource,
        ReasoningSummaryDetail, ReasoningVisibility, ScheduledCompactionSessions,
        SessionContentWidth, SettingMutation, SettingsDiagnosticSeverity, SettingsSnapshot,
        SidebarRowDensity, SidebarScope, SidebarVisibility, ToolCallVisibility,
    },
    server::{self, ServerConfig},
};
use std::{net::IpAddr, path::Path};
use tokio::time::timeout;

async fn attach(state_dir: &Path, channel: &str) -> (ManagedClient, SettingsSnapshot) {
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir, channel).expect("configure managed client"),
    )
    .await
    .expect("connect managed client");
    assert!(matches!(
        client.next().await,
        Some(ManagedEvent::Connecting)
    ));
    assert!(matches!(
        client.next().await,
        Some(ManagedEvent::Connected(_))
    ));
    let snapshot = next_snapshot(&mut client).await;
    (client, snapshot)
}

/// The next Settings snapshot, read past the Model Catalog, the Relays, the
/// Serving listener's state, whether the Server has been onboarded, and its
/// Workspace listing, which the server pushes beside it: on every connect,
/// and again as any changes.
async fn next_snapshot(client: &mut ManagedClient) -> SettingsSnapshot {
    loop {
        let event = timeout(PROGRESS_DEADLINE, client.next())
            .await
            .expect("settings snapshot arrives")
            .expect("managed client remains open");
        match event {
            ManagedEvent::SettingsSnapshot(snapshot) => return snapshot,
            ManagedEvent::ModelCatalog(_)
            | ManagedEvent::Relays(_)
            | ManagedEvent::ServingListener(..)
            | ManagedEvent::ServingDirectAddresses(_)
            | ManagedEvent::PairBack(_)
            | ManagedEvent::InteractiveBusy(_)
            | ManagedEvent::InviteStanding(_)
            | ManagedEvent::Onboarded(_)
            | ManagedEvent::LandingMemory(_)
            | ManagedEvent::Remotes(_)
            | ManagedEvent::Peers(_)
            | ManagedEvent::OwnFingerprint(_)
            | ManagedEvent::IdentityStanding(_)
            | ManagedEvent::WorkspaceListing(_) => continue,
            event => panic!("expected a settings snapshot event, got {event:?}"),
        }
    }
}

#[tokio::test]
async fn appearance_theme_round_trips_byte_preservingly_and_reaches_every_client() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let original = concat!(
        "{\n",
        "  // Keep the terminal looking delicious.\n",
        "  \"appearance\": { \"theme\":    \"catppuccin\" },\n",
        "  \"transcript\": { \"reasoningVisibility\": \"shown\" },\n",
        "}\n",
    );
    std::fs::write(config_dir.path().join("shaman.jsonc"), original)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-theme")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (mut editor, opening) = attach(state_dir.path(), "settings-theme").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-theme").await;

    assert_eq!(opening.settings.appearance.theme, "catppuccin");
    assert_eq!(
        opening.pinned_keys(),
        ["appearance.theme", "transcript.reasoningVisibility"]
    );
    assert_eq!(opening.diagnostics, []);

    let answered = editor
        .mutate_setting(SettingMutation::AppearanceTheme {
            value: Some("gruvbox".to_owned()),
        })
        .await
        .expect("pin another theme");
    assert_eq!(answered.settings.appearance.theme, "gruvbox");
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, answered);
    }
    assert_eq!(
        config_document(config_dir.path()),
        original.replace("\"catppuccin\"", "\"gruvbox\""),
        "only the theme pin's bytes change"
    );

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn panda_defaults_while_a_pinned_system_theme_survives_restart_and_reset() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-theme-default")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (client, opening) = attach(state_dir.path(), "settings-theme-default").await;
    assert_eq!(opening.settings.appearance.theme, "panda");
    assert_eq!(opening.pinned_keys(), [] as [String; 0]);

    let pinned = client
        .mutate_setting(SettingMutation::AppearanceTheme {
            value: Some("system".to_owned()),
        })
        .await
        .expect("pin the System theme");
    assert_eq!(pinned.settings.appearance.theme, "system");
    assert_eq!(pinned.pinned_keys(), ["appearance.theme"]);
    assert!(config_document(config_dir.path()).contains("\"theme\": \"system\""));

    drop(client);
    server.shutdown().await.expect("shut down server");

    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-theme-default")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("restart server");
    let (client, opening) = attach(state_dir.path(), "settings-theme-default").await;
    assert_eq!(opening.settings.appearance.theme, "system");
    assert_eq!(opening.pinned_keys(), ["appearance.theme"]);

    let reset = client
        .mutate_setting(SettingMutation::AppearanceTheme { value: None })
        .await
        .expect("reset the theme");
    assert_eq!(reset.settings.appearance.theme, "panda");
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    assert!(!config_document(config_dir.path()).contains("\"theme\""));
    let (_, reconnected) = attach(state_dir.path(), "settings-theme-default").await;
    assert_eq!(reconnected.settings.appearance.theme, "panda");
    assert_eq!(reconnected.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn appearance_mode_round_trips_byte_preservingly_and_reaches_every_client() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let original = concat!(
        "{\n",
        "  // Keep this theme in its light variant.\n",
        "  \"appearance\": { \"mode\":    \"light\" },\n",
        "  \"transcript\": { \"reasoningVisibility\": \"shown\" },\n",
        "}\n",
    );
    std::fs::write(config_dir.path().join("shaman.jsonc"), original)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-mode")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (mut editor, opening) = attach(state_dir.path(), "settings-mode").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-mode").await;

    assert_eq!(opening.settings.appearance.mode, AppearanceMode::Light);
    assert_eq!(
        opening.pinned_keys(),
        ["appearance.mode", "transcript.reasoningVisibility"]
    );
    assert_eq!(opening.diagnostics, []);

    let answered = editor
        .mutate_setting(SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::Dark),
        })
        .await
        .expect("lock appearance to dark mode");
    assert_eq!(answered.settings.appearance.mode, AppearanceMode::Dark);
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, answered);
    }
    assert_eq!(
        config_document(config_dir.path()),
        original.replace("\"light\"", "\"dark\""),
        "only the Mode pin's bytes change"
    );

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn nerd_font_icons_round_trip_byte_preservingly_and_reach_every_client() {
    assert!(
        !shaman::protocol::EffectiveSettings::default()
            .appearance
            .show_icons,
        "Nerd Font icons stay off until the reader asks for them"
    );

    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let original = concat!(
        "{\n",
        "  // My terminal uses a Nerd Font.\n",
        "  \"appearance\": { \"showIcons\":    true },\n",
        "  \"transcript\": { \"reasoningVisibility\": \"shown\" },\n",
        "}\n",
    );
    std::fs::write(config_dir.path().join("shaman.jsonc"), original)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-icons")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (mut editor, opening) = attach(state_dir.path(), "settings-icons").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-icons").await;

    assert!(opening.settings.appearance.show_icons);
    assert_eq!(
        opening.pinned_keys(),
        ["appearance.showIcons", "transcript.reasoningVisibility"]
    );
    assert_eq!(opening.diagnostics, []);

    let answered = editor
        .mutate_setting(SettingMutation::AppearanceShowIcons { value: Some(false) })
        .await
        .expect("hide Nerd Font icons");
    assert!(!answered.settings.appearance.show_icons);
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, answered);
    }
    assert_eq!(
        config_document(config_dir.path()),
        original.replace("true", "false"),
        "only the Show icons pin's bytes change"
    );

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_invalid_appearance_mode_is_ignored_alone_and_names_all_three_accepted_values() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            "appearance": { "mode": "sepia" },
            "transcript": { "reasoningVisibility": "shown" }
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-mode-invalid")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-mode-invalid").await.1;
    assert_eq!(snapshot.settings.appearance.mode, AppearanceMode::System);
    assert_eq!(
        snapshot.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Shown
    );
    assert_eq!(snapshot.pinned_keys(), ["transcript.reasoningVisibility"]);
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.key.as_deref(), Some("appearance.mode"));
    assert_eq!(
        diagnostic.message,
        "ignored because its value is not one of \"system\", \"dark\", or \"light\""
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_unknown_theme_name_is_a_valid_open_setting_pin() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            "appearance": { "theme": "my-missing-theme" },
            "transcript": { "reasoningVisibility": "shown" }
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-open-theme")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (_, snapshot) = attach(state_dir.path(), "settings-open-theme").await;
    assert_eq!(snapshot.settings.appearance.theme, "my-missing-theme");
    assert_eq!(
        snapshot.pinned_keys(),
        ["appearance.theme", "transcript.reasoningVisibility"]
    );
    assert_eq!(
        snapshot.diagnostics,
        [],
        "runtime theme discovery, not the schema, decides whether a name resolves"
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_pinned_setting_reaches_every_connecting_client_and_the_rest_default() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // sessions should open with everything visible.
            "transcript": {
                "defaultFoldPosture": "expanded",
            },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-pin")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    for _ in 0..2 {
        let snapshot = attach(state_dir.path(), "settings-pin").await.1;
        assert_eq!(
            snapshot.settings.transcript.default_fold_posture,
            FoldPosture::Expanded
        );
        assert_eq!(
            snapshot.settings.provider.codex.reasoning_summary,
            ReasoningSummaryDetail::Auto,
            "an unpinned setting keeps its built-in default"
        );
        assert_eq!(snapshot.pinned_keys(), ["transcript.defaultFoldPosture"]);
        assert_eq!(snapshot.diagnostics, []);
    }

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn serving_settings_pin_from_the_config_document_with_dual_stack_defaults() {
    let defaults = shaman::protocol::EffectiveSettings::default().serving;
    assert!(!defaults.enabled);
    assert_eq!(defaults.port, 7777);
    assert_eq!(
        defaults.bind_address,
        IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
        "the default bind answers on every address an invite could offer"
    );

    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            "serving": {
                "enabled": false,
                "port": 8443,
                "bindAddress": "0.0.0.0",
            },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-serving")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-serving").await;
    assert!(!opening.settings.serving.enabled);
    assert_eq!(opening.settings.serving.port, 8443);
    assert_eq!(
        opening.settings.serving.bind_address,
        IpAddr::from([0, 0, 0, 0])
    );
    assert_eq!(
        opening.pinned_keys(),
        ["serving.bindAddress", "serving.enabled", "serving.port"]
    );
    assert_eq!(opening.diagnostics, []);

    let answered = client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(IpAddr::from([127, 0, 0, 1])),
        })
        .await
        .expect("pin the localhost serving address");
    assert_eq!(
        answered.settings.serving.bind_address,
        IpAddr::from([127, 0, 0, 1])
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// The listener is a way a Serving Server is reached by its user's choice,
/// as each Relay is: on unless they say otherwise, so turning Serving on
/// opens it as it always has, and pinned beside the other Serving Settings
/// by the same Config Document, which an edit of it changes no more of than
/// its own pin.
#[tokio::test]
async fn the_serving_listener_is_on_by_default_and_pins_beside_the_other_serving_settings() {
    assert!(
        shaman::protocol::EffectiveSettings::default()
            .serving
            .listener,
        "a serving server listens at its own addresses unless its user says otherwise"
    );

    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let original = concat!(
        "{\n",
        "  // This machine is reached through its relays alone.\n",
        "  \"serving\": { \"listener\":    false, \"port\": 8443 },\n",
        "}\n",
    );
    std::fs::write(config_dir.path().join("shaman.jsonc"), original)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-serving-listener")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (mut editor, opening) = attach(state_dir.path(), "settings-serving-listener").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-serving-listener").await;

    assert!(!opening.settings.serving.listener);
    assert_eq!(opening.settings.serving.port, 8443);
    assert_eq!(opening.pinned_keys(), ["serving.listener", "serving.port"]);
    assert_eq!(opening.diagnostics, []);

    let answered = editor
        .mutate_setting(SettingMutation::ServingListener { value: Some(true) })
        .await
        .expect("turn the serving listener on");
    assert!(answered.settings.serving.listener);
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, answered);
    }
    assert_eq!(
        config_document(config_dir.path()),
        original.replace("false", "true"),
        "only the listener's pin changes"
    );

    let reset = editor
        .mutate_setting(SettingMutation::ServingListener { value: None })
        .await
        .expect("leave the serving listener to its default");
    assert!(reset.settings.serving.listener);
    assert_eq!(reset.pinned_keys(), ["serving.port"]);

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn showing_reasoning_pins_from_a_document_and_resets_to_the_hidden_default() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // I want to read the model think.
            "transcript": { "reasoningVisibility": "shown" },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-reasoning")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-reasoning").await;
    assert_eq!(
        opening.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Shown
    );
    assert_eq!(
        opening.settings.provider.codex.reasoning_summary,
        ReasoningSummaryDetail::Auto,
        "what a transcript draws is presentation and asks Codex for nothing different"
    );
    assert_eq!(opening.pinned_keys(), ["transcript.reasoningVisibility"]);
    assert_eq!(opening.diagnostics, []);

    let answered = client
        .mutate_setting(SettingMutation::TranscriptReasoningVisibility { value: None })
        .await
        .expect("reset the setting");
    assert_eq!(
        answered.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Hidden,
        "unpinning it lets the built-in default resume"
    );
    assert_eq!(answered.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// Tool Calls are drawn unless the user asks otherwise, and a Config Document
/// that hides them is read at startup like any other pin; a reset lets the
/// shown default resume and takes the pin back out of the document, leaving
/// the rest of it — Reasoning's own visibility among it — alone.
#[tokio::test]
async fn hiding_tool_calls_pins_from_a_document_and_resets_to_the_shown_default() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // Only the answers, please.
            "transcript": { "toolCallVisibility": "hidden", "reasoningVisibility": "shown" },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-tool-calls")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    assert_eq!(
        shaman::protocol::EffectiveSettings::default()
            .transcript
            .tool_call_visibility,
        ToolCallVisibility::Shown,
        "a transcript draws tool calls unless the user says otherwise"
    );

    let (client, opening) = attach(state_dir.path(), "settings-tool-calls").await;
    assert_eq!(
        opening.settings.transcript.tool_call_visibility,
        ToolCallVisibility::Hidden
    );
    assert_eq!(
        opening.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Shown,
        "each kind's visibility is its own setting"
    );
    let pinned = opening.pinned_keys();
    assert_eq!(
        pinned,
        [
            "transcript.reasoningVisibility",
            "transcript.toolCallVisibility"
        ]
    );
    assert_eq!(opening.diagnostics, []);

    let answered = client
        .mutate_setting(SettingMutation::TranscriptToolCallVisibility { value: None })
        .await
        .expect("reset the setting");
    assert_eq!(
        answered.settings.transcript.tool_call_visibility,
        ToolCallVisibility::Shown,
        "unpinning it lets the built-in default resume"
    );
    assert_eq!(answered.pinned_keys(), ["transcript.reasoningVisibility"]);
    let document = config_document(config_dir.path());
    assert!(
        !document.contains("toolCallVisibility"),
        "the reset takes the pin back out: {document}"
    );
    assert!(
        document.contains("// Only the answers, please.")
            && document.contains("\"reasoningVisibility\": \"shown\""),
        "and leaves the rest of the document alone: {document}"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// Hiding Tool Calls from the settings panel is a typed mutation like any
/// other: it lands in the Config Document beside what the document already
/// held and reaches every client, and choosing the value the default already
/// holds still pins it, so a deliberate choice survives a later change of that
/// default.
#[tokio::test]
async fn tool_call_visibility_mutations_land_in_the_document_and_reach_every_client() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let original = concat!(
        "{\n",
        "  // Keep the transcript's other choices exactly as written.\n",
        "  \"transcript\": { \"reasoningVisibility\": \"shown\" },\n",
        "}\n",
    );
    std::fs::write(config_dir.path().join("shaman.jsonc"), original)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-tool-call-mutations")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (mut editor, opening) = attach(state_dir.path(), "settings-tool-call-mutations").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-tool-call-mutations").await;
    assert_eq!(
        opening.settings.transcript.tool_call_visibility,
        ToolCallVisibility::Shown
    );

    let hidden = editor
        .mutate_setting(SettingMutation::TranscriptToolCallVisibility {
            value: Some(ToolCallVisibility::Hidden),
        })
        .await
        .expect("hide tool calls");
    assert_eq!(
        hidden.settings.transcript.tool_call_visibility,
        ToolCallVisibility::Hidden
    );
    assert_eq!(
        hidden.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Shown,
        "the rest of the transcript's settings stand"
    );
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, hidden);
    }
    let document = config_document(config_dir.path());
    assert!(
        document.contains("\"toolCallVisibility\": \"hidden\""),
        "the pin lands in the config document: {document}"
    );
    assert!(
        document.contains("// Keep the transcript's other choices exactly as written.")
            && document.contains("\"reasoningVisibility\": \"shown\""),
        "and leaves the rest of it alone: {document}"
    );

    let shown = editor
        .mutate_setting(SettingMutation::TranscriptToolCallVisibility {
            value: Some(ToolCallVisibility::Shown),
        })
        .await
        .expect("show tool calls again");
    assert_eq!(
        shown.settings.transcript.tool_call_visibility,
        ToolCallVisibility::Shown
    );
    let pinned = shown.pinned_keys();
    assert_eq!(
        pinned,
        [
            "transcript.reasoningVisibility",
            "transcript.toolCallVisibility"
        ],
        "a value equal to the default is still a pin"
    );
    assert!(
        config_document(config_dir.path()).contains("\"toolCallVisibility\": \"shown\""),
        "the explicit choice is what the document now says"
    );

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_invalid_tool_call_visibility_is_ignored_alone_and_names_both_accepted_values() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            "transcript": { "toolCallVisibility": "invisible", "reasoningVisibility": "shown" }
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-tool-calls-invalid")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-tool-calls-invalid")
        .await
        .1;
    assert_eq!(
        snapshot.settings.transcript.tool_call_visibility,
        ToolCallVisibility::Shown
    );
    assert_eq!(snapshot.pinned_keys(), ["transcript.reasoningVisibility"]);
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", snapshot.diagnostics);
    };
    assert_eq!(
        diagnostic.key.as_deref(),
        Some("transcript.toolCallVisibility")
    );
    assert_eq!(
        diagnostic.message,
        "ignored because its value is not one of \"shown\" or \"hidden\""
    );

    server.shutdown().await.expect("shut down server");
}

/// A large paste is collapsed unless the user says otherwise, and turning that
/// off is a pin like any other: it lands in the Config Document, reads back,
/// and a reset lets the built-in default resume.
#[tokio::test]
async fn collapsing_pastes_defaults_on_pins_off_through_the_config_document_and_resets() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-collapse-pastes")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (editor, opening) = attach(state_dir.path(), "settings-collapse-pastes").await;
    assert!(
        opening.settings.composer.collapse_pastes,
        "a large paste is collapsed unless the user says otherwise"
    );
    assert!(opening.pinned_keys().is_empty());

    let pinned = editor
        .mutate_setting(SettingMutation::ComposerCollapsePastes { value: Some(false) })
        .await
        .expect("turn collapsing off");
    assert!(!pinned.settings.composer.collapse_pastes);
    assert_eq!(pinned.pinned_keys(), ["composer.collapsePastes"]);
    let document = config_document(config_dir.path());
    assert!(
        document.contains("\"collapsePastes\": false"),
        "the pin lands in the config document: {document}"
    );

    let reset = editor
        .mutate_setting(SettingMutation::ComposerCollapsePastes { value: None })
        .await
        .expect("reset collapsing");
    assert!(
        reset.settings.composer.collapse_pastes,
        "unpinning it lets the built-in default resume"
    );
    assert!(reset.pinned_keys().is_empty());

    drop(editor);
    server.shutdown().await.expect("shut down server");
}

/// Image previews are drawn wherever the terminal can draw them unless the
/// user says otherwise, and turning them off is a pin like any other: it lands
/// in the Config Document beside what the document already held, reads back,
/// and a reset lets the built-in default resume.
#[tokio::test]
async fn image_previews_default_on_pin_off_through_the_config_document_and_reset() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let original = concat!(
        "{\n",
        "  // Keep the transcript's other choices exactly as written.\n",
        "  \"transcript\": { \"reasoningVisibility\": \"shown\" },\n",
        "}\n",
    );
    std::fs::write(config_dir.path().join("shaman.jsonc"), original)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-image-previews")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (mut editor, opening) = attach(state_dir.path(), "settings-image-previews").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-image-previews").await;
    assert!(
        opening.settings.transcript.image_previews,
        "previews are drawn wherever the terminal can draw them unless the user says otherwise"
    );
    assert_eq!(opening.pinned_keys(), ["transcript.reasoningVisibility"]);

    let pinned = editor
        .mutate_setting(SettingMutation::TranscriptImagePreviews { value: Some(false) })
        .await
        .expect("turn image previews off");
    assert!(!pinned.settings.transcript.image_previews);
    assert_eq!(
        pinned.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Shown,
        "the rest of the transcript's settings stand"
    );
    let pinned_keys = pinned.pinned_keys();
    assert_eq!(
        pinned_keys,
        ["transcript.imagePreviews", "transcript.reasoningVisibility"]
    );
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, pinned);
    }
    let document = config_document(config_dir.path());
    assert!(
        document.contains("\"imagePreviews\": false"),
        "the pin lands in the config document: {document}"
    );
    assert!(
        document.contains("// Keep the transcript's other choices exactly as written.")
            && document.contains("\"reasoningVisibility\": \"shown\""),
        "and leaves the rest of it alone: {document}"
    );

    let reset = editor
        .mutate_setting(SettingMutation::TranscriptImagePreviews { value: None })
        .await
        .expect("reset image previews");
    assert!(
        reset.settings.transcript.image_previews,
        "unpinning it lets the built-in default resume"
    );
    assert_eq!(reset.pinned_keys(), ["transcript.reasoningVisibility"]);
    let document = config_document(config_dir.path());
    assert!(
        !document.contains("imagePreviews"),
        "the reset takes the pin back out: {document}"
    );
    assert!(
        document.contains("// Keep the transcript's other choices exactly as written.")
            && document.contains("\"reasoningVisibility\": \"shown\""),
        "and leaves the rest of the document alone: {document}"
    );

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

/// `sidekick.hideSubsessions` names no Setting any more, and no `sidekick`
/// group stands: a Config Document still holding it, never migrated, is told
/// so as of any other unknown key, keeping what else it pins (ADR-0094).
#[tokio::test]
async fn the_retired_subsession_hiding_key_is_diagnosed_as_an_unknown_key() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "sidekick": { "hideSubsessions": false }, "sidebar": { "autoSettle": "off" } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-hide-subsessions-retired")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-hide-subsessions-retired")
        .await
        .1;
    assert_eq!(snapshot.pinned_keys(), ["sidebar.autoSettle"]);
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
    assert_eq!(diagnostic.key.as_deref(), Some("sidekick"));
    assert!(
        diagnostic.message.contains("not a known setting"),
        "the retired key is diagnosed exactly like any other unknown key: {:?}",
        diagnostic.message
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn command_auto_expansion_pins_a_millisecond_delay_and_resets_to_off() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "transcript": { "commandAutoExpand": 275 } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-command-auto-expand")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-command-auto-expand").await;
    assert_eq!(
        opening.settings.transcript.command_auto_expand,
        CommandAutoExpand::AfterMillis(275)
    );
    assert_eq!(opening.pinned_keys(), ["transcript.commandAutoExpand"]);
    assert_eq!(opening.diagnostics, []);

    let reset = client
        .mutate_setting(SettingMutation::TranscriptCommandAutoExpand { value: None })
        .await
        .expect("reset command auto-expansion");
    assert_eq!(
        reset.settings.transcript.command_auto_expand,
        CommandAutoExpand::Off
    );
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// Groups open collapsed unless the user says otherwise; a Config Document
/// pins any of the three postures, a mutation moves the pin, and a reset lets
/// the collapsed default resume.
#[tokio::test]
async fn transcript_groups_pin_from_a_document_move_by_mutation_and_reset_to_collapsed() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "transcript": { "groups": "off" } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-transcript-groups")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    assert_eq!(
        shaman::protocol::EffectiveSettings::default()
            .transcript
            .groups,
        GroupPosture::Collapsed
    );

    let (client, opening) = attach(state_dir.path(), "settings-transcript-groups").await;
    assert_eq!(opening.settings.transcript.groups, GroupPosture::Off);
    assert_eq!(opening.pinned_keys(), ["transcript.groups"]);
    assert_eq!(opening.diagnostics, []);

    let expanded = client
        .mutate_setting(SettingMutation::TranscriptGroups {
            value: Some(GroupPosture::Expanded),
        })
        .await
        .expect("open groups expanded");
    assert_eq!(expanded.settings.transcript.groups, GroupPosture::Expanded);
    assert!(
        config_document(config_dir.path()).contains("\"groups\": \"expanded\""),
        "the mutation lands in the config document"
    );

    let reset = client
        .mutate_setting(SettingMutation::TranscriptGroups { value: None })
        .await
        .expect("reset groups");
    assert_eq!(reset.settings.transcript.groups, GroupPosture::Collapsed);
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_hidden_sidebar_pins_from_a_document_and_resets_to_the_shown_default() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // I would rather have the columns.
            "sidebar": { "initialVisibility": "hidden" },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-sidebar")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-sidebar").await;
    assert_eq!(
        opening.settings.sidebar.initial_visibility,
        SidebarVisibility::Hidden
    );
    assert_eq!(opening.pinned_keys(), ["sidebar.initialVisibility"]);
    assert_eq!(opening.diagnostics, []);

    let answered = client
        .mutate_setting(SettingMutation::SidebarInitialVisibility { value: None })
        .await
        .expect("reset the setting");
    assert_eq!(
        answered.settings.sidebar.initial_visibility,
        SidebarVisibility::Shown,
        "unpinning it lets the built-in default resume"
    );
    assert_eq!(answered.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn sidebar_initial_width_loads_without_a_product_level_maximum_and_resets() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "sidebar": { "initialWidth": 1000000 } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-sidebar-width")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-sidebar-width").await;
    assert_eq!(opening.settings.sidebar.initial_width, 1_000_000);
    assert_eq!(opening.pinned_keys(), ["sidebar.initialWidth"]);
    assert_eq!(opening.diagnostics, []);

    let minimum = client
        .mutate_setting(SettingMutation::SidebarInitialWidth { value: Some(24) })
        .await
        .expect("pin the minimum sidebar width");
    assert_eq!(minimum.settings.sidebar.initial_width, 24);
    assert_eq!(minimum.pinned_keys(), ["sidebar.initialWidth"]);

    let reset = client
        .mutate_setting(SettingMutation::SidebarInitialWidth { value: None })
        .await
        .expect("reset sidebar width at launch");
    assert_eq!(reset.settings.sidebar.initial_width, 40);
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_sidebar_width_below_the_floor_is_ignored_individually_with_a_diagnostic() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            "sidebar": { "initialWidth": 23 },
            "transcript": { "reasoningVisibility": "shown" }
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-sidebar-width-invalid")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (_, snapshot) = attach(state_dir.path(), "settings-sidebar-width-invalid").await;
    assert_eq!(snapshot.settings.sidebar.initial_width, 40);
    assert_eq!(
        snapshot.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Shown,
        "the unrelated valid pin still applies"
    );
    assert_eq!(snapshot.pinned_keys(), ["transcript.reasoningVisibility"]);
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("the invalid width should produce one diagnostic");
    };
    assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
    assert_eq!(diagnostic.key.as_deref(), Some("sidebar.initialWidth"));
    assert_eq!(
        diagnostic.message,
        "ignored because its value is not an integer of at least 24"
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_hidden_aside_pins_from_a_document_and_resets_to_the_shown_default() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // I would rather have the columns.
            "aside": { "initialVisibility": "hidden" },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-aside")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-aside").await;
    assert_eq!(
        opening.settings.aside.initial_visibility,
        AsideVisibility::Hidden
    );
    assert_eq!(opening.pinned_keys(), ["aside.initialVisibility"]);
    assert_eq!(opening.diagnostics, []);

    let answered = client
        .mutate_setting(SettingMutation::AsideInitialVisibility { value: None })
        .await
        .expect("reset the setting");
    assert_eq!(
        answered.settings.aside.initial_visibility,
        AsideVisibility::Shown,
        "unpinning it lets the built-in default resume"
    );
    assert_eq!(answered.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn aside_initial_width_pins_from_a_document_and_resets_to_its_default() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "aside": { "initialWidth": 48 } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-aside-width")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-aside-width").await;
    assert_eq!(opening.settings.aside.initial_width, 48);
    assert_eq!(
        opening.settings.sidebar.initial_width, 40,
        "the aside's width is its own, not the sidebar's"
    );
    assert_eq!(opening.pinned_keys(), ["aside.initialWidth"]);
    assert_eq!(opening.diagnostics, []);

    let minimum = client
        .mutate_setting(SettingMutation::AsideInitialWidth { value: Some(24) })
        .await
        .expect("pin the minimum aside width");
    assert_eq!(minimum.settings.aside.initial_width, 24);
    assert_eq!(minimum.pinned_keys(), ["aside.initialWidth"]);

    let reset = client
        .mutate_setting(SettingMutation::AsideInitialWidth { value: None })
        .await
        .expect("reset aside width at launch");
    assert_eq!(reset.settings.aside.initial_width, 40);
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_aside_width_below_the_floor_is_ignored_individually_with_a_diagnostic() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            "aside": { "initialWidth": 23 },
            "transcript": { "reasoningVisibility": "shown" }
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-aside-width-invalid")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (_, snapshot) = attach(state_dir.path(), "settings-aside-width-invalid").await;
    assert_eq!(snapshot.settings.aside.initial_width, 40);
    assert_eq!(
        snapshot.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Shown,
        "the unrelated valid pin still applies"
    );
    assert_eq!(snapshot.pinned_keys(), ["transcript.reasoningVisibility"]);
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("the invalid width should produce one diagnostic");
    };
    assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
    assert_eq!(diagnostic.key.as_deref(), Some("aside.initialWidth"));
    assert_eq!(
        diagnostic.message,
        "ignored because its value is not an integer of at least 24"
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_this_machine_sidebar_at_launch_pins_from_a_document_and_resets_to_all_workspaces() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // Only what runs here is my work.
            "sidebar": { "initialScope": "this_machine" },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-sidebar-scope")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-sidebar-scope").await;
    assert_eq!(
        opening.settings.sidebar.initial_scope,
        SidebarScope::ThisMachine
    );
    assert_eq!(opening.pinned_keys(), ["sidebar.initialScope"]);
    assert_eq!(opening.diagnostics, []);

    let narrowed = client
        .mutate_setting(SettingMutation::SidebarInitialScope {
            value: Some(SidebarScope::CurrentWorkspace),
        })
        .await
        .expect("narrow the starting scope");
    assert_eq!(
        narrowed.settings.sidebar.initial_scope,
        SidebarScope::CurrentWorkspace
    );
    let this_machine = client
        .mutate_setting(SettingMutation::SidebarInitialScope {
            value: Some(SidebarScope::ThisMachine),
        })
        .await
        .expect("pin This machine again");
    assert_eq!(
        this_machine.settings.sidebar.initial_scope,
        SidebarScope::ThisMachine,
        "this machine survives the round trip through the config document"
    );
    assert!(
        config_document(config_dir.path()).contains(r#""initialScope": "this_machine""#),
        "the setting keeps the schema's spelling in the document"
    );

    let answered = client
        .mutate_setting(SettingMutation::SidebarInitialScope { value: None })
        .await
        .expect("reset the setting");
    assert_eq!(
        answered.settings.sidebar.initial_scope,
        SidebarScope::AllWorkspaces,
        "unpinning it lets the whole body of work resume"
    );
    assert_eq!(answered.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// The two desktop Settings are Settings like any other: a Config Document
/// pins each, a value neither takes is ignored alone saying what it does take,
/// and a change lands in the document and comes out again, though no TUI
/// lists either.
#[tokio::test]
async fn the_desktop_settings_pin_from_a_document_refuse_what_they_do_not_take_and_reset() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // One line a row.
            "sidebar": { "rowDensity": "compact" },
            "notifications": { "events": "loud" },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-desktop")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-desktop").await;
    assert_eq!(
        opening.settings.sidebar.row_density,
        SidebarRowDensity::Compact
    );
    assert_eq!(
        opening.settings.notifications.events,
        NotificationEvents::All,
        "a value the Setting does not take leaves its default, all, in force"
    );
    assert_eq!(opening.pinned_keys(), ["sidebar.rowDensity"]);
    let [diagnostic] = opening.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", opening.diagnostics);
    };
    assert_eq!(diagnostic.key.as_deref(), Some("notifications.events"));
    assert_eq!(
        diagnostic.message,
        "ignored because its value is not one of \"all\", \"attention\", or \"none\""
    );

    let attention = client
        .mutate_setting(SettingMutation::NotificationsEvents {
            value: Some(NotificationEvents::Attention),
        })
        .await
        .expect("raise only what asks for the reader");
    assert_eq!(
        attention.settings.notifications.events,
        NotificationEvents::Attention
    );
    assert!(
        config_document(config_dir.path()).contains(r#""events": "attention""#),
        "the setting keeps the schema's spelling in the document"
    );

    client
        .mutate_setting(SettingMutation::NotificationsEvents { value: None })
        .await
        .expect("reset the notifications");
    let answered = client
        .mutate_setting(SettingMutation::SidebarRowDensity { value: None })
        .await
        .expect("reset the row density");
    assert_eq!(
        (
            answered.settings.sidebar.row_density,
            answered.settings.notifications.events
        ),
        (SidebarRowDensity::Detailed, NotificationEvents::All),
        "unpinning each lets its default resume"
    );
    assert_eq!(answered.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_invalid_sidebar_scope_names_all_three_accepted_values() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "sidebar": { "initialScope": "nearby" } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-sidebar-scope-invalid")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-sidebar-scope-invalid")
        .await
        .1;
    assert_eq!(
        snapshot.settings.sidebar.initial_scope,
        SidebarScope::AllWorkspaces,
        "the rejected value leaves the built-in default in force"
    );
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.key.as_deref(), Some("sidebar.initialScope"));
    assert_eq!(
        diagnostic.message,
        "ignored because its value is not one of \"all_workspaces\", \"this_machine\", or \"current_workspace\""
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn the_auto_settle_setting_pins_from_a_document_and_resets_to_its_default() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // A week is how long I leave a thing before it is done with me.
            "sidebar": { "autoSettle": 7 },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-auto-settle")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-auto-settle").await;
    assert_eq!(opening.settings.sidebar.auto_settle, AutoSettle::Idle(7));
    assert_eq!(opening.pinned_keys(), ["sidebar.autoSettle"]);
    assert_eq!(opening.diagnostics, []);

    let answered = client
        .mutate_setting(SettingMutation::SidebarAutoSettle {
            value: Some(AutoSettle::Off),
        })
        .await
        .expect("turn settling off");
    assert_eq!(
        answered.settings.sidebar.auto_settle,
        AutoSettle::Off,
        "one setting holds both the threshold and the word that suspends it"
    );
    assert_eq!(answered.pinned_keys(), ["sidebar.autoSettle"]);

    let answered = client
        .mutate_setting(SettingMutation::SidebarAutoSettle { value: None })
        .await
        .expect("reset the setting");
    assert_eq!(
        answered.settings.sidebar.auto_settle,
        AutoSettle::Idle(3),
        "unpinning it lets the built-in three days resume"
    );
    assert_eq!(answered.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn the_auto_reclaim_setting_round_trips_both_scalar_forms_and_defaults_to_fourteen_days() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "worktree": { "autoReclaim": 7 } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-auto-reclaim")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-auto-reclaim").await;
    assert_eq!(
        opening.settings.worktree.auto_reclaim,
        AutoReclaim::AfterDays(7)
    );
    assert_eq!(opening.pinned_keys(), ["worktree.autoReclaim"]);

    let off = client
        .mutate_setting(SettingMutation::WorktreeAutoReclaim {
            value: Some(AutoReclaim::Off),
        })
        .await
        .expect("turn reclaim off");
    assert_eq!(off.settings.worktree.auto_reclaim, AutoReclaim::Off);

    let reset = client
        .mutate_setting(SettingMutation::WorktreeAutoReclaim { value: None })
        .await
        .expect("reset reclaim");
    assert_eq!(
        reset.settings.worktree.auto_reclaim,
        AutoReclaim::AfterDays(14)
    );
    assert!(reset.pinned.is_empty());

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn auto_reclaim_rejects_values_below_one_with_the_usual_diagnostic() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "worktree": { "autoReclaim": 0 } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-auto-reclaim-invalid")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-auto-reclaim-invalid")
        .await
        .1;
    assert_eq!(
        snapshot.settings.worktree.auto_reclaim,
        AutoReclaim::AfterDays(14)
    );
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic: {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.key.as_deref(), Some("worktree.autoReclaim"));
    assert_eq!(
        diagnostic.message,
        "ignored because its value is not one of \"off\" or a whole number of days, at least 1"
    );

    server.shutdown().await.expect("shut down server");
}

/// A Workspace Root rooted the way the platform under test roots an absolute
/// path: a POSIX `/srv/work` is relative to Windows, which is given a
/// drive-rooted one instead. Nothing is there, since a Root need not exist.
#[cfg(windows)]
const ABSOLUTE_ROOT: &str = r"D:\work";
#[cfg(not(windows))]
const ABSOLUTE_ROOT: &str = "/srv/work";

/// `text` as a Config Document spells a string, which escapes a Windows
/// path's backslashes.
fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

/// Why each Workspace Root a Config Document names that is neither absolute
/// nor begins with `~` is ignored.
const NOT_A_ROOT: &str = "because it is not an absolute path or a path beginning with ~";

#[tokio::test]
async fn workspace_roots_pin_from_a_document_round_trip_whole_and_reach_every_client() {
    assert!(
        shaman::protocol::EffectiveSettings::default()
            .workspace
            .roots
            .is_empty(),
        "no workspace root is named until the user names one"
    );
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let named = format!("[\"~/src\",   {}]", json_string(ABSOLUTE_ROOT));
    let original = format!(
        concat!(
            "{{\n",
            "  // Where my work lives.\n",
            "  \"workspace\": {{ \"roots\": {} }},\n",
            "  \"transcript\": {{ \"reasoningVisibility\": \"shown\" }},\n",
            "}}\n",
        ),
        named
    );
    std::fs::write(config_dir.path().join("shaman.jsonc"), &original)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-workspace-roots")
            .expect("configure server")
            .with_config_dir(config_dir.path())
            .with_home_dir(crate::support::own_home(state_dir.path())),
    )
    .await
    .expect("spawn server");
    let (mut editor, opening) = attach(state_dir.path(), "settings-workspace-roots").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-workspace-roots").await;

    assert_eq!(opening.settings.workspace.roots, ["~/src", ABSOLUTE_ROOT]);
    assert_eq!(
        opening.pinned_keys(),
        ["transcript.reasoningVisibility", "workspace.roots"]
    );
    assert_eq!(opening.diagnostics, []);

    // One mutation carries the whole list: a Root taken away, one kept, and
    // one added, in the order the user put them.
    let answered = editor
        .mutate_setting(SettingMutation::WorkspaceRoots {
            value: Some(vec![ABSOLUTE_ROOT.to_owned(), "~/notes".to_owned()]),
        })
        .await
        .expect("name the workspace roots");
    assert_eq!(
        answered.settings.workspace.roots,
        [ABSOLUTE_ROOT, "~/notes"]
    );
    assert_eq!(answered.diagnostics, []);
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, answered);
    }
    assert_eq!(
        config_document(config_dir.path()),
        original.replace(
            &named,
            &format!("[{}, \"~/notes\"]", json_string(ABSOLUTE_ROOT))
        ),
        "only the roots' bytes change"
    );

    let reset = editor
        .mutate_setting(SettingMutation::WorkspaceRoots { value: None })
        .await
        .expect("take the workspace roots out of the document");
    assert!(reset.settings.workspace.roots.is_empty());
    assert_eq!(reset.pinned_keys(), ["transcript.reasoningVisibility"]);
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, reset);
    }
    let document = config_document(config_dir.path());
    assert!(
        !document.contains("roots") && document.contains("\"reasoningVisibility\": \"shown\""),
        "the reset takes the roots alone out: {document}"
    );

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_workspace_root_neither_absolute_nor_beginning_with_a_tilde_is_ignored_alone_naming_it() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        format!(
            r#"{{
                "workspace": {{ "roots": ["~/src", "projects", "", {}, 7, "~"] }},
                "transcript": {{ "reasoningVisibility": "shown" }}
            }}"#,
            json_string(ABSOLUTE_ROOT)
        ),
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-workspace-roots-invalid")
            .expect("configure server")
            .with_config_dir(config_dir.path())
            .with_home_dir(crate::support::own_home(state_dir.path())),
    )
    .await
    .expect("spawn server");

    let (client, snapshot) = attach(state_dir.path(), "settings-workspace-roots-invalid").await;
    assert_eq!(
        snapshot.settings.workspace.roots,
        ["~/src", ABSOLUTE_ROOT, "~"],
        "every other root stands, a drive-rooted one on Windows among them"
    );
    assert_eq!(
        snapshot.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Shown
    );
    assert_eq!(
        snapshot.pinned_keys(),
        ["transcript.reasoningVisibility", "workspace.roots"]
    );
    let refusals = snapshot
        .diagnostics
        .iter()
        .map(|diagnostic| {
            assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
            assert_eq!(diagnostic.file, config_dir.path().join("shaman.jsonc"));
            assert_eq!(diagnostic.key.as_deref(), Some("workspace.roots"));
            diagnostic.message.as_str()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        refusals,
        [
            format!("ignored the entry \"projects\" {NOT_A_ROOT}"),
            format!("ignored the entry \"\" {NOT_A_ROOT}"),
            format!("ignored the entry 7 {NOT_A_ROOT}"),
        ],
        "each refusal names the entry it ignored"
    );

    // A Client's own mutation is held to the same rule once it lands.
    let answered = client
        .mutate_setting(SettingMutation::WorkspaceRoots {
            value: Some(vec!["~/src".to_owned(), "work/projects".to_owned()]),
        })
        .await
        .expect("name a relative root among the workspace roots");
    assert_eq!(answered.settings.workspace.roots, ["~/src"]);
    let [diagnostic] = answered.diagnostics.as_slice() else {
        panic!("expected one diagnostic: {:?}", answered.diagnostics);
    };
    assert_eq!(
        diagnostic.message,
        format!("ignored the entry \"work/projects\" {NOT_A_ROOT}")
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn workspace_roots_that_are_not_a_list_are_ignored_saying_what_the_setting_accepts() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "workspace": { "roots": "~/src" } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-workspace-roots-scalar")
            .expect("configure server")
            .with_config_dir(config_dir.path())
            .with_home_dir(crate::support::own_home(state_dir.path())),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-workspace-roots-scalar")
        .await
        .1;
    assert!(snapshot.settings.workspace.roots.is_empty());
    assert!(snapshot.pinned.is_empty());
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic: {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.key.as_deref(), Some("workspace.roots"));
    assert_eq!(
        diagnostic.message,
        "ignored because its value is not a list of absolute paths or paths beginning with ~"
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn invalid_auto_settle_pins_are_ignored_individually_with_diagnostics() {
    for (case, invalid) in [
        ("fraction", "1.5"),
        ("boolean", "false"),
        ("word", r#""never""#),
        ("below-minimum", "0"),
    ] {
        let state_dir = tempfile::tempdir().expect("create isolated state directory");
        let config_dir = tempfile::tempdir().expect("create isolated config directory");
        std::fs::write(
            config_dir.path().join("shaman.jsonc"),
            format!(
                r#"{{
                    "sidebar": {{ "autoSettle": {invalid} }},
                    "transcript": {{ "reasoningVisibility": "shown" }}
                }}"#
            ),
        )
        .expect("write config document");
        let channel = format!("settings-auto-settle-invalid-{case}");
        let server = server::spawn(
            ServerConfig::new(state_dir.path(), &channel)
                .expect("configure server")
                .with_config_dir(config_dir.path()),
        )
        .await
        .expect("spawn server");

        let snapshot = attach(state_dir.path(), &channel).await.1;
        assert_eq!(
            snapshot.settings.sidebar.auto_settle,
            AutoSettle::Idle(3),
            "{case} keeps the built-in fallback"
        );
        assert_eq!(
            snapshot.settings.transcript.reasoning_visibility,
            ReasoningVisibility::Shown,
            "{case} ignores only the invalid pin"
        );
        assert_eq!(snapshot.pinned_keys(), ["transcript.reasoningVisibility"]);
        let [diagnostic] = snapshot.diagnostics.as_slice() else {
            panic!(
                "{case} should produce one diagnostic: {:?}",
                snapshot.diagnostics
            );
        };
        assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
        assert_eq!(diagnostic.key.as_deref(), Some("sidebar.autoSettle"));
        assert_eq!(
            diagnostic.message,
            "ignored because its value is not one of \"off\" or a whole number of days, at least 1"
        );

        server.shutdown().await.expect("shut down server");
    }
}

#[tokio::test]
async fn fill_session_content_width_loads_from_a_config_document() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "session": { "contentWidth": "fill" } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-content-fill")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-content-fill").await.1;
    assert_eq!(
        snapshot.settings.session.content_width,
        SessionContentWidth::Fill
    );
    assert_eq!(snapshot.pinned_keys(), ["session.contentWidth"]);
    assert_eq!(snapshot.diagnostics, []);

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn minimum_session_content_width_loads_from_a_config_document() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "session": { "contentWidth": 50 } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-content-minimum")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-content-minimum").await.1;
    assert_eq!(
        snapshot.settings.session.content_width,
        SessionContentWidth::Maximum(50)
    );
    assert_eq!(snapshot.pinned_keys(), ["session.contentWidth"]);
    assert_eq!(snapshot.diagnostics, []);

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn session_content_width_has_no_product_level_maximum() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "session": { "contentWidth": 1000000 } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-content-unbounded")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-content-unbounded")
        .await
        .1;
    assert_eq!(
        snapshot.settings.session.content_width,
        SessionContentWidth::Maximum(1_000_000)
    );
    assert_eq!(snapshot.pinned_keys(), ["session.contentWidth"]);
    assert_eq!(snapshot.diagnostics, []);

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn invalid_session_content_width_pins_are_ignored_individually_with_diagnostics() {
    for (case, invalid) in [
        ("fraction", "49.5"),
        ("boolean", "true"),
        ("word", r#""wide""#),
        ("below-minimum", "49"),
    ] {
        let state_dir = tempfile::tempdir().expect("create isolated state directory");
        let config_dir = tempfile::tempdir().expect("create isolated config directory");
        std::fs::write(
            config_dir.path().join("shaman.jsonc"),
            format!(
                r#"{{
                    "session": {{ "contentWidth": {invalid} }},
                    "transcript": {{ "reasoningVisibility": "shown" }}
                }}"#
            ),
        )
        .expect("write config document");
        let channel = format!("settings-content-invalid-{case}");
        let server = server::spawn(
            ServerConfig::new(state_dir.path(), &channel)
                .expect("configure server")
                .with_config_dir(config_dir.path()),
        )
        .await
        .expect("spawn server");

        let snapshot = attach(state_dir.path(), &channel).await.1;
        assert_eq!(
            snapshot.settings.session.content_width,
            SessionContentWidth::Maximum(80),
            "{case} keeps the built-in fallback"
        );
        assert_eq!(
            snapshot.settings.transcript.reasoning_visibility,
            ReasoningVisibility::Shown,
            "{case} ignores only the invalid pin"
        );
        assert_eq!(snapshot.pinned_keys(), ["transcript.reasoningVisibility"]);
        let [diagnostic] = snapshot.diagnostics.as_slice() else {
            panic!(
                "{case} should produce one diagnostic: {:?}",
                snapshot.diagnostics
            );
        };
        assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
        assert_eq!(diagnostic.key.as_deref(), Some("session.contentWidth"));
        assert_eq!(
            diagnostic.message,
            "ignored because its value is not one of \"fill\" or an integer of at least 50"
        );

        server.shutdown().await.expect("shut down server");
    }
}

#[tokio::test]
async fn shaman_json_alone_works_and_is_parsed_just_as_leniently() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.json"),
        r#"{
            /* Plain-JSON habits, JSONC leniency. */
            "provider": { "codex": { "reasoningSummary": "detailed", } },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-json")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-json").await.1;
    assert_eq!(
        snapshot.settings.provider.codex.reasoning_summary,
        ReasoningSummaryDetail::Detailed
    );
    assert_eq!(snapshot.pinned_keys(), ["provider.codex.reasoningSummary"]);
    assert_eq!(snapshot.diagnostics, []);

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn shaman_jsonc_wins_over_a_duplicate_shaman_json_with_a_diagnostic() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "transcript": { "defaultFoldPosture": "expanded" } }"#,
    )
    .expect("write primary config document");
    std::fs::write(
        config_dir.path().join("shaman.json"),
        r#"{
            "transcript": { "defaultFoldPosture": "folded" },
            "provider": { "codex": { "reasoningSummary": "detailed" } }
        }"#,
    )
    .expect("write duplicate config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-duplicate")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-duplicate").await.1;
    assert_eq!(
        snapshot.settings.transcript.default_fold_posture,
        FoldPosture::Expanded,
        "the winning shaman.jsonc value applies"
    );
    assert_eq!(
        snapshot.settings.provider.codex.reasoning_summary,
        ReasoningSummaryDetail::Auto,
        "nothing from the ignored shaman.json is merged in"
    );
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
    assert_eq!(diagnostic.file, config_dir.path().join("shaman.json"));

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_syntax_broken_document_never_blocks_startup_and_defaults_apply_loudly() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "transcript": { "defaultFoldPosture" "#,
    )
    .expect("write broken config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-broken")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("a broken config document never prevents startup");

    let snapshot = attach(state_dir.path(), "settings-broken").await.1;
    assert_eq!(snapshot.settings, Default::default());
    assert_eq!(snapshot.pinned_keys(), [] as [String; 0]);
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Error);
    assert_eq!(diagnostic.file, config_dir.path().join("shaman.jsonc"));
    assert_eq!(diagnostic.key, None);

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn unknown_and_mistyped_keys_are_ignored_alone_while_the_rest_applies() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            "transcript": {
                "defaultFoldPosture": "sideways",
                "unknownKnob": true
            },
            "provider": { "codex": { "reasoningSummary": "concise" } }
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-perkey")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-perkey").await.1;
    assert_eq!(
        snapshot.settings.provider.codex.reasoning_summary,
        ReasoningSummaryDetail::Concise,
        "the valid pin applies despite its neighbors"
    );
    assert_eq!(
        snapshot.settings.transcript.default_fold_posture,
        FoldPosture::Folded,
        "the mistyped setting keeps its built-in default"
    );
    assert_eq!(snapshot.pinned_keys(), ["provider.codex.reasoningSummary"]);
    let keys: Vec<_> = snapshot
        .diagnostics
        .iter()
        .map(|diagnostic| {
            assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
            assert_eq!(diagnostic.file, config_dir.path().join("shaman.jsonc"));
            diagnostic
                .key
                .as_deref()
                .expect("per-key diagnostics name their key")
        })
        .collect();
    assert_eq!(
        keys,
        ["transcript.defaultFoldPosture", "transcript.unknownKnob"]
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn without_a_config_root_every_setting_is_its_built_in_default() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-defaults").expect("configure server"),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-defaults").await.1;
    assert_eq!(snapshot.settings, Default::default());
    assert_eq!(
        snapshot.settings.transcript.default_fold_posture,
        FoldPosture::Folded
    );
    assert_eq!(
        snapshot.settings.provider.codex.reasoning_summary,
        ReasoningSummaryDetail::Auto
    );
    assert_eq!(
        snapshot.settings.session.content_width,
        SessionContentWidth::Maximum(80),
        "the session content column defaults to an 80-column maximum"
    );
    assert_eq!(snapshot.pinned_keys(), [] as [String; 0]);
    assert_eq!(snapshot.diagnostics, []);

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_flat_dotted_spelling_is_not_a_second_way_to_pin() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "transcript.defaultFoldPosture": "expanded" }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-flat")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-flat").await.1;
    assert_eq!(
        snapshot.settings.transcript.default_fold_posture,
        FoldPosture::Folded,
        "only the nested spelling the schema defines can pin a setting"
    );
    assert_eq!(snapshot.pinned_keys(), [] as [String; 0]);
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
    assert_eq!(
        diagnostic.key.as_deref(),
        Some("transcript.defaultFoldPosture")
    );

    server.shutdown().await.expect("shut down server");
}

/// A hand-written Config Document: comments, tabs, irregular spacing around a
/// value, and a key order the author chose. Shaman's edits must leave every byte
/// of it alone except the value they target.
const HAND_WRITTEN: &str = "{\n\t// Codex should say as much about its thinking as it likes.\n\t\"provider\": {\n\t\t\"codex\": { \"reasoningSummary\":    \"detailed\" }\n\t},\n\n\t// I read my sessions folded.\n\t\"transcript\": { \"defaultFoldPosture\": \"folded\" },\n}\n";

const CONTENT_WIDTH_DOCUMENT: &str = concat!(
    "{\n",
    "\t// Keep this hand-written configuration exactly as authored.\n",
    "\t\"transcript\": { \"reasoningVisibility\": \"shown\" },\n",
    "\t\"session\": { \"contentWidth\": \"fill\" },\n",
    "}\n",
);

fn config_document(config_dir: &Path) -> String {
    std::fs::read_to_string(config_dir.join("shaman.jsonc")).expect("read the config document")
}

#[tokio::test]
async fn session_content_width_mutations_preserve_bytes_broadcast_and_reset() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        CONTENT_WIDTH_DOCUMENT,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-content-mutation")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (mut editor, opening) = attach(state_dir.path(), "settings-content-mutation").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-content-mutation").await;
    assert_eq!(
        opening.settings.session.content_width,
        SessionContentWidth::Fill
    );

    let maximum = editor
        .mutate_setting(SettingMutation::SessionContentWidth {
            value: Some(SessionContentWidth::Maximum(80)),
        })
        .await
        .expect("pin the built-in maximum explicitly");
    assert_eq!(
        maximum.settings.session.content_width,
        SessionContentWidth::Maximum(80)
    );
    assert_eq!(
        maximum.pinned_keys(),
        ["session.contentWidth", "transcript.reasoningVisibility"]
    );
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, maximum);
    }
    assert_eq!(
        config_document(config_dir.path()),
        CONTENT_WIDTH_DOCUMENT.replace("\"fill\"", "80"),
        "the typed maximum changes only its target bytes"
    );

    let fill = editor
        .mutate_setting(SettingMutation::SessionContentWidth {
            value: Some(SessionContentWidth::Fill),
        })
        .await
        .expect("pin fill through a typed mutation");
    assert_eq!(
        fill.settings.session.content_width,
        SessionContentWidth::Fill
    );
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, fill);
    }

    let reset = editor
        .mutate_setting(SettingMutation::SessionContentWidth { value: None })
        .await
        .expect("reset the setting");
    assert_eq!(
        reset.settings.session.content_width,
        SessionContentWidth::Maximum(80)
    );
    assert_eq!(reset.pinned_keys(), ["transcript.reasoningVisibility"]);
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, reset);
    }
    assert!(
        config_document(config_dir.path())
            .contains("\t\"transcript\": { \"reasoningVisibility\": \"shown\" },"),
        "reset leaves the unrelated hand-written setting bytes alone"
    );

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_set_reaches_the_document_the_mutating_client_and_a_second_client() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-set")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (mut editor, opening) = attach(state_dir.path(), "settings-set").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-set").await;
    assert_eq!(
        opening.settings.transcript.default_fold_posture,
        FoldPosture::Folded
    );

    let answered = editor
        .mutate_setting(SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        })
        .await
        .expect("set the setting");

    assert_eq!(
        answered.settings.transcript.default_fold_posture,
        FoldPosture::Expanded
    );
    assert_eq!(answered.pinned_keys(), ["transcript.defaultFoldPosture"]);
    for client in [&mut editor, &mut onlooker] {
        let pushed = next_snapshot(client).await;
        assert_eq!(
            pushed, answered,
            "every attached client sees the accepted mutation"
        );
    }
    assert_eq!(
        config_document(config_dir.path()),
        "{\n  \"transcript\": {\n    \"defaultFoldPosture\": \"expanded\"\n  }\n}\n"
    );

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_edit_leaves_a_hand_written_document_byte_for_byte_except_its_target() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(config_dir.path().join("shaman.jsonc"), HAND_WRITTEN)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-bytes")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (client, _) = attach(state_dir.path(), "settings-bytes").await;

    client
        .mutate_setting(SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        })
        .await
        .expect("set the setting");

    assert_eq!(
        config_document(config_dir.path()),
        HAND_WRITTEN.replace("\"folded\"", "\"expanded\""),
        "only the targeted value's bytes change"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_new_key_lands_in_the_documents_own_indent_style_leaving_the_rest_alone() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let seeded = concat!(
        "{\n",
        "    // Codex should say as much about its thinking as it likes.\n",
        "    \"provider\": {\n",
        "        \"codex\": {\n",
        "            \"reasoningSummary\": \"detailed\"\n",
        "        }\n",
        "    }\n",
        "}\n",
    );
    std::fs::write(config_dir.path().join("shaman.jsonc"), seeded).expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-insert")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (client, _) = attach(state_dir.path(), "settings-insert").await;

    client
        .mutate_setting(SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        })
        .await
        .expect("set the setting");

    assert_eq!(
        config_document(config_dir.path()),
        concat!(
            "{\n",
            "    // Codex should say as much about its thinking as it likes.\n",
            "    \"provider\": {\n",
            "        \"codex\": {\n",
            "            \"reasoningSummary\": \"detailed\"\n",
            "        }\n",
            "    },\n",
            "    \"transcript\": {\n",
            "        \"defaultFoldPosture\": \"expanded\"\n",
            "    }\n",
            "}\n",
        ),
        "the inserted key follows the document's own indent style"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn pinning_the_built_in_default_still_writes_it_and_unset_takes_it_back_out() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-default-pin")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (client, _) = attach(state_dir.path(), "settings-default-pin").await;

    let pinned = client
        .mutate_setting(SettingMutation::ProviderCodexReasoningSummary {
            value: Some(ReasoningSummaryDetail::Auto),
        })
        .await
        .expect("pin the built-in default");

    assert_eq!(
        pinned.settings.provider.codex.reasoning_summary,
        ReasoningSummaryDetail::Auto
    );
    assert_eq!(
        pinned.pinned_keys(),
        ["provider.codex.reasoningSummary"],
        "a deliberate choice is pinned even when it equals the default"
    );
    assert!(config_document(config_dir.path()).contains("\"reasoningSummary\": \"auto\""));

    let unpinned = client
        .mutate_setting(SettingMutation::ProviderCodexReasoningSummary { value: None })
        .await
        .expect("remove the pin");

    assert_eq!(
        unpinned.settings.provider.codex.reasoning_summary,
        ReasoningSummaryDetail::Auto,
        "the built-in default resumes"
    );
    assert_eq!(unpinned.pinned_keys(), [] as [String; 0]);
    assert_eq!(
        config_document(config_dir.path()),
        "{}\n",
        "the pin leaves nothing behind"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn codex_posture_defaults_pin_through_the_config_document_and_reset() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-codex-posture")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, initial) = attach(state_dir.path(), "settings-codex-posture").await;
    assert_eq!(
        initial.settings.provider.codex.approval_policy,
        CodexApprovalPolicy::OnRequest
    );
    assert_eq!(
        initial.settings.provider.codex.sandbox_mode,
        CodexSandboxMode::WorkspaceWrite
    );

    let pinned = client
        .mutate_setting(SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(CodexApprovalPolicy::Never),
        })
        .await
        .unwrap();
    assert_eq!(
        pinned.settings.provider.codex.approval_policy,
        CodexApprovalPolicy::Never
    );
    let pinned = client
        .mutate_setting(SettingMutation::ProviderCodexSandboxMode {
            value: Some(CodexSandboxMode::DangerFullAccess),
        })
        .await
        .unwrap();
    assert_eq!(
        pinned.settings.provider.codex.sandbox_mode,
        CodexSandboxMode::DangerFullAccess
    );
    assert!(pinned.pinned.contains_key("provider.codex.approvalPolicy"));
    assert!(pinned.pinned.contains_key("provider.codex.sandboxMode"));
    let document = config_document(config_dir.path());
    assert!(document.contains("\"approvalPolicy\": \"never\""));
    assert!(document.contains("\"sandboxMode\": \"danger-full-access\""));

    client
        .mutate_setting(SettingMutation::ProviderCodexApprovalPolicy { value: None })
        .await
        .unwrap();
    let reset = client
        .mutate_setting(SettingMutation::ProviderCodexSandboxMode { value: None })
        .await
        .unwrap();
    assert_eq!(
        reset.settings.provider.codex.approval_policy,
        CodexApprovalPolicy::OnRequest
    );
    assert_eq!(
        reset.settings.provider.codex.sandbox_mode,
        CodexSandboxMode::WorkspaceWrite
    );
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);

    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn copilot_fusion_tiers_stay_off_until_pinned_through_the_config_document_and_reset() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-copilot-fusion-tiers")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, initial) = attach(state_dir.path(), "settings-copilot-fusion-tiers").await;
    assert!(!initial.settings.provider.copilot.fusion_tiers);

    let pinned = client
        .mutate_setting(SettingMutation::ProviderCopilotFusionTiers { value: Some(true) })
        .await
        .unwrap();
    assert!(pinned.settings.provider.copilot.fusion_tiers);
    assert_eq!(pinned.pinned_keys(), ["provider.copilot.fusionTiers"]);
    assert!(config_document(config_dir.path()).contains("\"fusionTiers\": true"));

    let reset = client
        .mutate_setting(SettingMutation::ProviderCopilotFusionTiers { value: None })
        .await
        .unwrap();
    assert!(!reset.settings.provider.copilot.fusion_tiers);
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    drop(client);
    server.shutdown().await.unwrap();
}

/// Scheduled Compaction is off, held to fifty cents, and kept to Sessions
/// that are not Settled until the user says otherwise; each of its three
/// Settings pins through the Config Document, the minimum as a number of
/// dollars, and each resets to its default.
#[tokio::test]
async fn scheduled_compaction_stays_off_at_fifty_cents_for_active_sessions_until_pinned_and_reset()
{
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let channel = "settings-scheduled-compaction";
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), channel)
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, initial) = attach(state_dir.path(), channel).await;
    let scheduled = initial.settings.compaction.scheduled;
    assert!(!scheduled.enabled, "it spends nothing unless turned on");
    assert_eq!(
        scheduled.minimum_penalty,
        PenaltyThreshold::from_cents(50).unwrap()
    );
    assert_eq!(scheduled.sessions, ScheduledCompactionSessions::Active);

    client
        .mutate_setting(SettingMutation::CompactionScheduledEnabled { value: Some(true) })
        .await
        .unwrap();
    client
        .mutate_setting(SettingMutation::CompactionScheduledMinimumPenalty {
            value: PenaltyThreshold::from_cents(125),
        })
        .await
        .unwrap();
    let pinned = client
        .mutate_setting(SettingMutation::CompactionScheduledSessions {
            value: Some(ScheduledCompactionSessions::All),
        })
        .await
        .unwrap();
    let scheduled = pinned.settings.compaction.scheduled;
    assert!(scheduled.enabled);
    assert_eq!(scheduled.minimum_penalty.cents(), 125);
    assert_eq!(scheduled.sessions, ScheduledCompactionSessions::All);
    assert_eq!(
        pinned.pinned_keys(),
        [
            "compaction.scheduled.enabled",
            "compaction.scheduled.minimumPenalty",
            "compaction.scheduled.sessions"
        ]
    );
    let document = config_document(config_dir.path());
    for spelled in [
        "\"enabled\": true",
        "\"minimumPenalty\": 1.25",
        "\"sessions\": \"all\"",
    ] {
        assert!(document.contains(spelled), "{spelled} in {document}");
    }

    for reset in [
        SettingMutation::CompactionScheduledEnabled { value: None },
        SettingMutation::CompactionScheduledMinimumPenalty { value: None },
        SettingMutation::CompactionScheduledSessions { value: None },
    ] {
        client.mutate_setting(reset).await.unwrap();
    }
    let reset = attach(state_dir.path(), channel).await.1;
    assert_eq!(
        reset.settings.compaction.scheduled,
        initial.settings.compaction.scheduled
    );
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    drop(client);
    server.shutdown().await.unwrap();
}

/// A minimum that is not an amount of dollars to the cent is ignored alone,
/// saying what it takes, and the fifty-cent default stands.
#[tokio::test]
async fn a_scheduled_compaction_minimum_finer_than_a_cent_or_below_nothing_is_ignored() {
    for pinned in ["0.505", "-1", "\"0.50\""] {
        let state_dir = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            config_dir.path().join("shaman.jsonc"),
            format!(
                r#"{{ "compaction": {{ "scheduled": {{ "enabled": true, "minimumPenalty": {pinned} }} }} }}"#
            ),
        )
        .unwrap();
        let channel = "settings-scheduled-compaction-minimum";
        let server = server::spawn(
            ServerConfig::new(state_dir.path(), channel)
                .unwrap()
                .with_config_dir(config_dir.path()),
        )
        .await
        .unwrap();
        let (_, snapshot) = attach(state_dir.path(), channel).await;
        assert_eq!(
            snapshot.settings.compaction.scheduled.minimum_penalty,
            PenaltyThreshold::DEFAULT,
            "{pinned}"
        );
        assert!(snapshot.settings.compaction.scheduled.enabled);
        let [diagnostic] = snapshot.diagnostics.as_slice() else {
            panic!("{pinned} is diagnosed: {:?}", snapshot.diagnostics);
        };
        assert_eq!(
            (diagnostic.key.as_deref(), diagnostic.message.as_str()),
            (
                Some("compaction.scheduled.minimumPenalty"),
                "ignored because its value is not a dollar amount from 0 to 1000000, to the cent"
            )
        );
        server.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn copilot_permissions_default_pins_through_the_config_document_and_resets() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-copilot-permissions")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, initial) = attach(state_dir.path(), "settings-copilot-permissions").await;
    assert_eq!(
        initial.settings.provider.copilot.permissions,
        CopilotPermissions::Auto
    );

    for (permissions, wire) in [
        (CopilotPermissions::Ask, "ask"),
        (CopilotPermissions::Auto, "auto"),
        (CopilotPermissions::AllowAll, "allowAll"),
    ] {
        let pinned = client
            .mutate_setting(SettingMutation::ProviderCopilotPermissions {
                value: Some(permissions),
            })
            .await
            .unwrap();
        assert_eq!(pinned.settings.provider.copilot.permissions, permissions);
        assert_eq!(pinned.pinned_keys(), ["provider.copilot.permissions"]);
        assert!(
            config_document(config_dir.path()).contains(&format!("\"permissions\": \"{wire}\""))
        );
    }

    let reset = client
        .mutate_setting(SettingMutation::ProviderCopilotPermissions { value: None })
        .await
        .unwrap();
    assert_eq!(
        reset.settings.provider.copilot.permissions,
        CopilotPermissions::Auto
    );
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    drop(client);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn claude_permission_mode_defaults_pins_through_the_config_document_and_resets() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-claude-permission-mode")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, initial) = attach(state_dir.path(), "settings-claude-permission-mode").await;
    assert_eq!(
        initial.settings.provider.claude.permission_mode,
        ClaudePermissionMode::Auto
    );

    for (mode, wire) in [
        (ClaudePermissionMode::Default, "default"),
        (ClaudePermissionMode::AcceptEdits, "acceptEdits"),
        (ClaudePermissionMode::DontAsk, "dontAsk"),
        (ClaudePermissionMode::BypassPermissions, "bypassPermissions"),
        (ClaudePermissionMode::Auto, "auto"),
    ] {
        let pinned = client
            .mutate_setting(SettingMutation::ProviderClaudePermissionMode { value: Some(mode) })
            .await
            .unwrap();
        assert_eq!(pinned.settings.provider.claude.permission_mode, mode);
        assert!(pinned.pinned.contains_key("provider.claude.permissionMode"));
        assert!(
            config_document(config_dir.path()).contains(&format!("\"permissionMode\": \"{wire}\""))
        );
    }

    let reset = client
        .mutate_setting(SettingMutation::ProviderClaudePermissionMode { value: None })
        .await
        .unwrap();
    assert_eq!(
        reset.settings.provider.claude.permission_mode,
        ClaudePermissionMode::Auto
    );
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    drop(client);
    server.shutdown().await.unwrap();
}

/// The Broker is offered unless the user says otherwise, and turning it off is
/// a pin like any other: it lands in the Config Document, reads back, and a
/// reset lets the built-in default resume.
#[tokio::test]
async fn broker_enabled_defaults_on_pins_through_the_config_document_and_resets() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-broker-enabled")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, initial) = attach(state_dir.path(), "settings-broker-enabled").await;
    assert!(
        initial.settings.broker.enabled,
        "every provider session is offered the broker unless the user turns it off"
    );

    let pinned = client
        .mutate_setting(SettingMutation::BrokerEnabled { value: Some(false) })
        .await
        .unwrap();
    assert!(!pinned.settings.broker.enabled);
    assert_eq!(pinned.pinned_keys(), ["broker.enabled"]);
    assert!(config_document(config_dir.path()).contains("\"broker\": {"));
    assert!(config_document(config_dir.path()).contains("\"enabled\": false"));

    let reset = client
        .mutate_setting(SettingMutation::BrokerEnabled { value: None })
        .await
        .unwrap();
    assert!(reset.settings.broker.enabled);
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    drop(client);
    server.shutdown().await.unwrap();
}

/// Whether Agents other than a Sidekick may spawn brokered Subagents in other
/// Workspaces and on paired Remotes is on unless the user turns it off, and
/// turning it off is a pin like any other: it lands in the Config Document,
/// reads back, and a reset lets the built-in default resume.
#[tokio::test]
async fn broker_cross_workspace_subagents_defaults_on_pins_through_the_config_document_and_resets()
{
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-broker-cross-workspace")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, initial) = attach(state_dir.path(), "settings-broker-cross-workspace").await;
    assert!(
        initial.settings.broker.cross_workspace_subagents,
        "agents may spawn subagents beyond their own workspace unless the user turns it off"
    );

    let pinned = client
        .mutate_setting(SettingMutation::BrokerCrossWorkspaceSubagents { value: Some(false) })
        .await
        .unwrap();
    assert!(!pinned.settings.broker.cross_workspace_subagents);
    assert_eq!(pinned.pinned_keys(), ["broker.crossWorkspaceSubagents"]);
    assert!(config_document(config_dir.path()).contains("\"broker\": {"));
    assert!(config_document(config_dir.path()).contains("\"crossWorkspaceSubagents\": false"));

    let reset = client
        .mutate_setting(SettingMutation::BrokerCrossWorkspaceSubagents { value: None })
        .await
        .unwrap();
    assert!(reset.settings.broker.cross_workspace_subagents);
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    drop(client);
    server.shutdown().await.unwrap();
}

/// What Agents may change on a Forge is everything until the user says
/// otherwise, pinned like any other Setting; and a document misspelling it
/// holds Agents to the least, never to nothing, saying so.
#[tokio::test]
async fn broker_forge_writes_is_full_pins_and_is_read_only_where_it_is_misspelled() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let spawn = || {
        server::spawn(
            ServerConfig::new(state_dir.path(), "settings-broker-forge-writes")
                .unwrap()
                .with_config_dir(config_dir.path()),
        )
    };
    let server = spawn().await.unwrap();
    let (client, initial) = attach(state_dir.path(), "settings-broker-forge-writes").await;
    assert_eq!(
        initial.settings.broker.forge_writes,
        BrokerForgeWrites::Full
    );
    let pinned = client
        .mutate_setting(SettingMutation::BrokerForgeWrites {
            value: Some(BrokerForgeWrites::NoMergeOrApprove),
        })
        .await
        .unwrap();
    assert_eq!(
        pinned.settings.broker.forge_writes,
        BrokerForgeWrites::NoMergeOrApprove
    );
    assert!(config_document(config_dir.path()).contains("\"forgeWrites\": \"noMergeOrApprove\""));
    drop(client);
    server.shutdown().await.unwrap();

    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "broker": { "forgeWrites": "readonly" } }"#,
    )
    .unwrap();
    let server = spawn().await.unwrap();
    let (client, misspelled) = attach(state_dir.path(), "settings-broker-forge-writes").await;
    assert_eq!(
        misspelled.settings.broker.forge_writes,
        BrokerForgeWrites::ReadOnly
    );
    assert!(
        misspelled
            .diagnostics
            .iter()
            .any(|said| said.key.as_deref() == Some("broker.forgeWrites")),
        "{:?}",
        misspelled.diagnostics
    );
    drop(client);
    server.shutdown().await.unwrap();
}

/// A brokered Subagent may stand four Sessions deep unless the user says
/// otherwise — the top-level Session counting as the first — and a deeper or
/// shallower cap is a pin like any other.
#[tokio::test]
async fn broker_max_depth_defaults_to_four_pins_through_the_config_document_and_resets() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-broker-max-depth")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, initial) = attach(state_dir.path(), "settings-broker-max-depth").await;
    assert_eq!(
        initial.settings.broker.max_depth, 4,
        "a tree reaches four sessions deep through the broker unless the user says otherwise"
    );

    let pinned = client
        .mutate_setting(SettingMutation::BrokerMaxDepth { value: Some(2) })
        .await
        .unwrap();
    assert_eq!(pinned.settings.broker.max_depth, 2);
    assert_eq!(pinned.pinned_keys(), ["broker.maxDepth"]);
    assert!(config_document(config_dir.path()).contains("\"broker\": {"));
    assert!(config_document(config_dir.path()).contains("\"maxDepth\": 2"));

    let reset = client
        .mutate_setting(SettingMutation::BrokerMaxDepth { value: None })
        .await
        .unwrap();
    assert_eq!(reset.settings.broker.max_depth, 4);
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    drop(client);
    server.shutdown().await.unwrap();
}

/// Ten brokered Subagents may work at once beneath a top-level Session unless
/// the user says otherwise, and a tighter or looser cap is a pin like any
/// other.
#[tokio::test]
async fn broker_max_concurrent_subagents_defaults_to_ten_pins_through_the_config_document_and_resets()
 {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-broker-concurrency")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, initial) = attach(state_dir.path(), "settings-broker-concurrency").await;
    assert_eq!(
        initial.settings.broker.max_concurrent_subagents, 10,
        "ten brokered subagents may work at once unless the user says otherwise"
    );

    let pinned = client
        .mutate_setting(SettingMutation::BrokerMaxConcurrentSubagents { value: Some(12) })
        .await
        .unwrap();
    assert_eq!(pinned.settings.broker.max_concurrent_subagents, 12);
    assert_eq!(pinned.pinned_keys(), ["broker.maxConcurrentSubagents"]);
    assert!(config_document(config_dir.path()).contains("\"broker\": {"));
    assert!(config_document(config_dir.path()).contains("\"maxConcurrentSubagents\": 12"));

    let reset = client
        .mutate_setting(SettingMutation::BrokerMaxConcurrentSubagents { value: None })
        .await
        .unwrap();
    assert_eq!(reset.settings.broker.max_concurrent_subagents, 10);
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    drop(client);
    server.shutdown().await.unwrap();
}

/// A Broker cap is typed rather than chosen from a list, so like the side
/// columns' widths it has no product-level maximum: a Config Document may ask
/// for as many as the count the Broker keeps can hold, and as few as one — a
/// tree of the top-level Session alone, or one brokered Subagent at a time.
#[tokio::test]
async fn broker_caps_load_without_a_product_level_maximum_and_pin_down_to_one() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{"broker": {"maxConcurrentSubagents": 4294967295, "maxDepth": 1000000}}"#,
    )
    .unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-broker-caps-unbounded")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, opening) = attach(state_dir.path(), "settings-broker-caps-unbounded").await;
    assert_eq!(opening.settings.broker.max_depth, 1_000_000);
    assert_eq!(
        opening.settings.broker.max_concurrent_subagents,
        u32::MAX,
        "the largest count the broker keeps is a cap like any other"
    );
    assert_eq!(
        opening.pinned_keys(),
        ["broker.maxConcurrentSubagents", "broker.maxDepth"]
    );
    assert_eq!(opening.diagnostics, []);

    let depth = client
        .mutate_setting(SettingMutation::BrokerMaxDepth { value: Some(1) })
        .await
        .unwrap();
    assert_eq!(depth.settings.broker.max_depth, 1);
    let concurrency = client
        .mutate_setting(SettingMutation::BrokerMaxConcurrentSubagents { value: Some(1) })
        .await
        .unwrap();
    assert_eq!(concurrency.settings.broker.max_concurrent_subagents, 1);
    assert_eq!(
        concurrency.pinned_keys(),
        ["broker.maxConcurrentSubagents", "broker.maxDepth"]
    );
    assert_eq!(
        config_document(config_dir.path()),
        r#"{"broker": {"maxConcurrentSubagents": 1, "maxDepth": 1}}"#,
        "each pin replaces only its own count"
    );
    drop(client);
    server.shutdown().await.unwrap();
}

/// A Broker cap counts from one up to what the count it is kept in holds, so a
/// Config Document asking for none, for less than none, for part of one, for
/// something that is not a number, or for more than that count can hold is
/// ignored — each cap alone, with a diagnostic naming the bound — while the
/// rest of the document still applies.
#[tokio::test]
async fn a_broker_cap_outside_its_bound_is_ignored_alone_naming_the_bound() {
    for (case, invalid) in [
        ("zero", "0"),
        ("negative", "-1"),
        ("fraction", "2.5"),
        ("word", r#""three""#),
        ("past-u32", "4294967296"),
        ("absurd", "100000000000000000000"),
    ] {
        let state_dir = tempfile::tempdir().unwrap();
        let config_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            config_dir.path().join("shaman.jsonc"),
            format!(
                r#"{{"broker": {{"enabled": false, "maxConcurrentSubagents": {invalid}, "maxDepth": {invalid}}}}}"#
            ),
        )
        .unwrap();
        let channel = format!("settings-broker-caps-invalid-{case}");
        let server = server::spawn(
            ServerConfig::new(state_dir.path(), &channel)
                .unwrap()
                .with_config_dir(config_dir.path()),
        )
        .await
        .unwrap();

        let snapshot = attach(state_dir.path(), &channel).await.1;
        assert!(
            !snapshot.settings.broker.enabled,
            "{case} ignores only the invalid caps"
        );
        assert_eq!(snapshot.pinned_keys(), ["broker.enabled"], "{case}");
        assert_eq!(
            snapshot.settings.broker.max_depth, 4,
            "{case} keeps the built-in depth cap"
        );
        assert_eq!(
            snapshot.settings.broker.max_concurrent_subagents, 10,
            "{case} keeps the built-in concurrency cap"
        );
        let [concurrency, depth] = snapshot.diagnostics.as_slice() else {
            panic!(
                "{case} should diagnose each cap once: {:?}",
                snapshot.diagnostics
            );
        };
        for (diagnostic, key) in [
            (concurrency, "broker.maxConcurrentSubagents"),
            (depth, "broker.maxDepth"),
        ] {
            assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
            assert_eq!(diagnostic.key.as_deref(), Some(key), "{case}");
            assert_eq!(
                diagnostic.message,
                "ignored because its value is not an integer from 1 to 4294967295",
                "{case} names the bound {key} takes"
            );
        }

        server.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn an_unset_keeps_the_comments_that_outlive_the_pin_it_removes() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(config_dir.path().join("shaman.jsonc"), HAND_WRITTEN)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-unset-comments")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (client, _) = attach(state_dir.path(), "settings-unset-comments").await;

    let snapshot = client
        .mutate_setting(SettingMutation::TranscriptDefaultFoldPosture { value: None })
        .await
        .expect("remove the pin");

    assert_eq!(
        snapshot.settings.transcript.default_fold_posture,
        FoldPosture::Folded
    );
    assert_eq!(snapshot.pinned_keys(), ["provider.codex.reasoningSummary"]);
    let document = config_document(config_dir.path());
    assert!(
        document.contains("// I read my sessions folded."),
        "a comment about the removed pin is the author's to delete, not Shaman's: {document:?}"
    );
    assert!(
        document.contains("\"reasoningSummary\":    \"detailed\""),
        "the untouched setting keeps its spacing: {document:?}"
    );
    assert!(
        !document.contains("defaultFoldPosture"),
        "the pin itself is gone: {document:?}"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn the_first_set_creates_the_config_document_under_the_config_root() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_home = tempfile::tempdir().expect("create isolated config home");
    let config_dir = config_home.path().join("shaman");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-create")
            .expect("configure server")
            .with_config_dir(&config_dir),
    )
    .await
    .expect("spawn server");
    let (client, opening) = attach(state_dir.path(), "settings-create").await;
    assert_eq!(opening.pinned_keys(), [] as [String; 0]);
    assert!(!config_dir.exists(), "nothing scaffolds the file up front");

    client
        .mutate_setting(SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        })
        .await
        .expect("set the setting");

    assert_eq!(
        config_document(&config_dir),
        "{\n  \"transcript\": {\n    \"defaultFoldPosture\": \"expanded\"\n  }\n}\n"
    );
    assert!(
        !config_dir.join("shaman.json").exists(),
        "Shaman creates the primary config document, never the fallback name"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_document_that_does_not_parse_is_refused_rather_than_rewritten() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let broken = r#"{ "transcript": { "defaultFoldPosture" "#;
    std::fs::write(config_dir.path().join("shaman.jsonc"), broken).expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-refuse")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (client, _) = attach(state_dir.path(), "settings-refuse").await;

    let refusal = client
        .mutate_setting(SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        })
        .await
        .expect_err("a document Shaman cannot read is a document Shaman cannot edit");

    assert!(
        refusal.to_string().contains("shaman.jsonc"),
        "the refusal names the file standing in the way: {refusal}"
    );
    assert_eq!(
        config_document(config_dir.path()),
        broken,
        "Shaman never rewrites a document to fix it"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn without_a_config_root_there_is_nowhere_to_pin_a_setting() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-rootless").expect("configure server"),
    )
    .await
    .expect("spawn server");
    let (client, _) = attach(state_dir.path(), "settings-rootless").await;

    let refusal = client
        .mutate_setting(SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        })
        .await
        .expect_err("without a config root a mutation has nowhere to land");

    assert!(
        refusal.to_string().contains("config"),
        "the refusal says what is missing: {refusal}"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_unauthenticated_mutation_never_reaches_the_config_document() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-unauthenticated")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let descriptor = server.descriptor().clone();

    let refused = crate::support::loopback_client()
        .post(format!("{}/v1/settings", descriptor.base_url))
        .json(&SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        })
        .send()
        .await
        .expect("request a mutation without authentication");

    assert_eq!(refused.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert!(
        !config_dir.path().join("shaman.jsonc").exists(),
        "an unauthenticated command writes nothing"
    );

    server.shutdown().await.expect("shut down server");
}

/// Provider Enablement is the first boolean Setting, so these hold the line on
/// a JSON boolean being first-class: pinned, reset, and diagnosed as `true` or
/// `false` rather than as quoted strings.
#[tokio::test]
async fn a_provider_pinned_on_round_trips_and_the_rest_default_to_disabled() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // I only ever work with Copilot.
            "provider": {
                "copilot": { "enabled": true },
            },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-provider-on-default-off")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-provider-on-default-off")
        .await
        .1;
    assert!(snapshot.settings.provider.copilot.enabled);
    assert!(
        !snapshot.settings.provider.codex.enabled && !snapshot.settings.provider.claude.enabled,
        "a built-in provider with no pin defaults to disabled"
    );
    assert_eq!(snapshot.pinned_keys(), ["provider.copilot.enabled"]);
    assert_eq!(snapshot.diagnostics, []);

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn turning_a_provider_on_and_resetting_it_leaves_the_rest_of_the_document_alone() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(config_dir.path().join("shaman.jsonc"), HAND_WRITTEN)
        .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-provider-toggle")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (client, _) = attach(state_dir.path(), "settings-provider-toggle").await;

    let enabled = client
        .mutate_setting(SettingMutation::ProviderClaudeEnabled { value: Some(true) })
        .await
        .expect("turn the provider on");
    assert!(enabled.settings.provider.claude.enabled);
    assert!(enabled.pinned.contains_key("provider.claude.enabled"));
    let document = config_document(config_dir.path());
    assert!(
        document.contains("\"enabled\": true"),
        "the pin is a real JSON boolean rather than a quoted string: {document:?}"
    );
    assert!(
        document.contains("\"reasoningSummary\":    \"detailed\""),
        "the untouched setting keeps its spacing: {document:?}"
    );
    assert!(
        document.contains("// I read my sessions folded."),
        "the author's comments survive: {document:?}"
    );

    let reset = client
        .mutate_setting(SettingMutation::ProviderClaudeEnabled { value: None })
        .await
        .expect("undo the choice");
    assert!(
        !reset.settings.provider.claude.enabled,
        "removing the pin lets the built-in disabled default resume"
    );
    assert_eq!(
        config_document(config_dir.path()),
        HAND_WRITTEN,
        "the round trip leaves the document byte for byte as its author wrote it"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn pinning_a_provider_on_explicitly_still_writes_it() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-provider-on")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (client, _) = attach(state_dir.path(), "settings-provider-on").await;

    let pinned = client
        .mutate_setting(SettingMutation::ProviderCodexEnabled { value: Some(true) })
        .await
        .expect("pin the built-in default");

    assert!(pinned.settings.provider.codex.enabled);
    assert_eq!(
        pinned.pinned_keys(),
        ["provider.codex.enabled"],
        "a deliberate choice is pinned even when it equals the default"
    );
    assert_eq!(
        config_document(config_dir.path()),
        "{\n  \"provider\": {\n    \"codex\": {\n      \"enabled\": true\n    }\n  }\n}\n"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_mistyped_enablement_is_diagnosed_with_unquoted_booleans_and_ignored_alone() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            "provider": {
                "codex": { "enabled": "yes" },
                "copilot": { "enabled": true },
                "gemini": { "enabled": false },
                "Gemini CLI": { "enabled": false }
            }
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-provider-mistyped")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-provider-mistyped")
        .await
        .1;
    assert!(
        !snapshot.settings.provider.codex.enabled,
        "the mistyped setting keeps its built-in disabled default"
    );
    assert!(
        snapshot.settings.provider.copilot.enabled,
        "one mistake does not void the rest of the document"
    );
    assert_eq!(
        snapshot.pinned_keys(),
        ["provider.copilot.enabled", "provider.gemini.enabled"],
        "a pin of an ACP provider nothing here installs is taken quietly, as an inert pin"
    );

    let diagnostics: Vec<_> = snapshot
        .diagnostics
        .iter()
        .map(|diagnostic| {
            assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
            (
                diagnostic.key.as_deref().expect("a per-key diagnostic"),
                diagnostic.message.as_str(),
            )
        })
        .collect();
    let [(codex_key, codex_message), (gemini_key, _)] = diagnostics.as_slice() else {
        panic!("expected two diagnostics, got {diagnostics:?}");
    };
    assert_eq!(*codex_key, "provider.codex.enabled");
    assert!(
        codex_message.contains("one of true or false"),
        "the message tells the reader what to actually type, got {codex_message:?}"
    );
    assert!(
        !codex_message.contains("\"true\""),
        "a boolean is not spelled as a quoted string, got {codex_message:?}"
    );
    assert_eq!(
        *gemini_key, "provider.Gemini CLI",
        "an ID no provider may take is visible rather than silent"
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn turning_a_provider_off_in_one_client_reaches_every_other() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-provider-broadcast")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (mut editor, _) = attach(state_dir.path(), "settings-provider-broadcast").await;
    let (mut onlooker, _) = attach(state_dir.path(), "settings-provider-broadcast").await;

    let answered = editor
        .mutate_setting(SettingMutation::ProviderCopilotEnabled { value: Some(false) })
        .await
        .expect("turn the provider off");

    for client in [&mut editor, &mut onlooker] {
        let pushed = next_snapshot(client).await;
        assert_eq!(
            pushed, answered,
            "every view agrees on which providers exist"
        );
        assert!(!pushed.settings.provider.copilot.enabled);
    }

    drop(editor);
    drop(onlooker);
    server.shutdown().await.expect("shut down server");
}

/// The Agent Selection a reader pins for Title derivation, which is the value
/// no fixed choice list could have named.
fn pinned_title_selection() -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-5-mini"),
        options: Vec::new(),
    }
}

/// Title, Icon, and branch derivation is the first Setting whose values the
/// schema cannot enumerate, so these hold the line on a value richer than a
/// word: pinned from a document, pinned by an edit, and diagnosed by naming
/// the values that do have words alongside a description of the one that does
/// not.
#[tokio::test]
async fn a_pinned_derivation_errand_selection_round_trips_through_a_config_document() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            // Every title and icon written by the cheap model, whatever the session uses.
            "derivation": {
                "errand": {
                    "provider": "codex",
                    "model": "gpt-5-mini",
                    "options": [],
                },
            },
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-derivation-pin")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, opening) = attach(state_dir.path(), "settings-derivation-pin").await;
    assert_eq!(
        opening.settings.derivation.errand,
        DerivationErrand::Pinned(pinned_title_selection())
    );
    assert_eq!(opening.pinned_keys(), ["derivation.errand"]);
    assert_eq!(opening.diagnostics, []);

    let off = client
        .mutate_setting(SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Off),
        })
        .await
        .expect("turn title, icon, and branch derivation off");
    assert_eq!(off.settings.derivation.errand, DerivationErrand::Off);
    let document = config_document(config_dir.path());
    assert!(
        document.contains("\"errand\": \"off\""),
        "a named value is pinned as the one word a reader would type: {document:?}"
    );

    let repinned = client
        .mutate_setting(SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(pinned_title_selection())),
        })
        .await
        .expect("pin an agent selection again");
    assert_eq!(
        repinned.settings.derivation.errand,
        DerivationErrand::Pinned(pinned_title_selection()),
        "an agent selection survives the round trip through the document"
    );

    let reset = client
        .mutate_setting(SettingMutation::DerivationErrand { value: None })
        .await
        .expect("remove the pin");
    assert_eq!(
        reset.settings.derivation.errand,
        DerivationErrand::FollowSession,
        "the built-in default follows the session's own provider"
    );
    assert_eq!(reset.pinned_keys(), [] as [String; 0]);
    let emptied = config_document(config_dir.path());
    assert!(
        !emptied.contains("derivation"),
        "the pin takes the object that existed only to hold it with it: {emptied:?}"
    );
    assert!(
        emptied.contains("// Every title and icon written by the cheap model"),
        "the author's comment about the removed pin is theirs to delete: {emptied:?}"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_mistyped_derivation_errand_is_ignored_alone_and_says_what_it_accepts() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
            "derivation": { "errand": "sometimes" },
            "transcript": { "reasoningVisibility": "shown" }
        }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-derivation-mistyped")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-derivation-mistyped")
        .await
        .1;
    assert_eq!(
        snapshot.settings.derivation.errand,
        DerivationErrand::FollowSession,
        "the mistyped setting keeps its built-in default"
    );
    assert_eq!(
        snapshot.settings.transcript.reasoning_visibility,
        ReasoningVisibility::Shown,
        "one mistake does not void the rest of the document"
    );
    assert_eq!(snapshot.pinned_keys(), ["transcript.reasoningVisibility"]);

    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
    assert_eq!(diagnostic.file, config_dir.path().join("shaman.jsonc"));
    assert_eq!(diagnostic.key.as_deref(), Some("derivation.errand"));
    assert!(
        diagnostic
            .message
            .contains("one of \"session\", \"off\", or an agent selection"),
        "a setting the schema cannot enumerate names what it can and describes the rest: {:?}",
        diagnostic.message
    );

    server.shutdown().await.expect("shut down server");
}

/// The retired `session` › `title` › `errand` key names no Setting any more:
/// renaming it to `derivation.errand` (so it plainly covers the Icon it now
/// also governs) leaves the old path recognized only as far as `session`
/// itself, a group other Settings still live under.
#[tokio::test]
async fn the_retired_title_derivation_key_is_no_longer_a_known_setting() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{ "session": { "title": { "errand": "off" } } }"#,
    )
    .expect("write config document");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-derivation-retired-key")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let snapshot = attach(state_dir.path(), "settings-derivation-retired-key")
        .await
        .1;
    assert_eq!(
        snapshot.settings.derivation.errand,
        DerivationErrand::FollowSession,
        "the retired key pins nothing, so the built-in default stands"
    );
    assert_eq!(snapshot.pinned_keys(), [] as [String; 0]);
    let [diagnostic] = snapshot.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", snapshot.diagnostics);
    };
    assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::Warning);
    assert_eq!(diagnostic.key.as_deref(), Some("session.title"));
    assert!(
        diagnostic.message.contains("not a known setting"),
        "the retired path is diagnosed exactly like any other unknown key: {:?}",
        diagnostic.message
    );

    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_reset_on_a_fresh_install_leaves_the_config_root_empty() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "settings-reset-fresh")
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let (client, _) = attach(state_dir.path(), "settings-reset-fresh").await;

    let snapshot = client
        .mutate_setting(SettingMutation::TranscriptDefaultFoldPosture { value: None })
        .await
        .expect("remove a pin that was never written");

    assert_eq!(snapshot.settings, Default::default());
    assert_eq!(snapshot.pinned_keys(), [] as [String; 0]);
    assert!(
        !config_dir.path().join("shaman.jsonc").exists(),
        "an edit with nothing to remove writes no document"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn text_selection_plain_text_defaults_to_visible_and_pins_markdown() {
    use shaman::protocol::TextSelectionPlainText;
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "selection-plain-text")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (editor, opening) = attach(state_dir.path(), "selection-plain-text").await;
    assert_eq!(
        opening.settings.text_selection.plain_text,
        TextSelectionPlainText::Visible
    );
    let pinned = editor
        .mutate_setting(SettingMutation::TextSelectionPlainText {
            value: Some(TextSelectionPlainText::Markdown),
        })
        .await
        .unwrap();
    assert_eq!(
        pinned.settings.text_selection.plain_text,
        TextSelectionPlainText::Markdown
    );
    assert_eq!(pinned.pinned_keys(), ["textSelection.plainText"]);
    let reset = editor
        .mutate_setting(SettingMutation::TextSelectionPlainText { value: None })
        .await
        .unwrap();
    assert_eq!(
        reset.settings.text_selection.plain_text,
        TextSelectionPlainText::Visible
    );
    assert!(reset.pinned.is_empty());
    drop(editor);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn text_selection_copy_pins_resets_and_reaches_every_client() {
    use shaman::protocol::TextSelectionCopy;
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{"textSelection": {"copy": "manual"}}"#,
    )
    .unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "selection-copy")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (mut editor, opening) = attach(state_dir.path(), "selection-copy").await;
    let (mut onlooker, second) = attach(state_dir.path(), "selection-copy").await;
    assert_eq!(opening, second);
    assert_eq!(
        opening.settings.text_selection.copy,
        TextSelectionCopy::Manual
    );
    assert_eq!(opening.pinned_keys(), ["textSelection.copy"]);
    assert!(opening.diagnostics.is_empty());
    let pinned = editor
        .mutate_setting(SettingMutation::TextSelectionCopy {
            value: Some(TextSelectionCopy::Release),
        })
        .await
        .unwrap();
    assert_eq!(
        pinned.settings.text_selection.copy,
        TextSelectionCopy::Release
    );
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, pinned);
    }
    let reset = editor
        .mutate_setting(SettingMutation::TextSelectionCopy { value: None })
        .await
        .unwrap();
    #[cfg(windows)]
    assert_eq!(
        reset.settings.text_selection.copy,
        TextSelectionCopy::Manual
    );
    #[cfg(not(windows))]
    assert_eq!(
        reset.settings.text_selection.copy,
        TextSelectionCopy::Release
    );
    assert!(reset.pinned.is_empty());
    for client in [&mut editor, &mut onlooker] {
        assert_eq!(next_snapshot(client).await, reset);
    }
    let (late, snapshot) = attach(state_dir.path(), "selection-copy").await;
    assert_eq!(snapshot, reset);
    drop((editor, onlooker, late));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn text_selection_copy_rejects_unknown_values_naming_both_choices() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{"textSelection":{"copy":"never"}}"#,
    )
    .unwrap();
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), "selection-invalid")
            .unwrap()
            .with_config_dir(config_dir.path()),
    )
    .await
    .unwrap();
    let (client, snapshot) = attach(state_dir.path(), "selection-invalid").await;
    assert!(snapshot.pinned.is_empty());
    assert_eq!(snapshot.settings, Default::default());
    assert_eq!(snapshot.diagnostics.len(), 1);
    let diagnostic = &snapshot.diagnostics[0];
    assert_eq!(diagnostic.key.as_deref(), Some("textSelection.copy"));
    assert!(
        diagnostic
            .message
            .contains("one of \"release\" or \"manual\""),
        "{diagnostic:?}"
    );
    drop(client);
    server.shutdown().await.unwrap();
}

/// A config root that cannot be searched says so, as a Config Document that
/// cannot be read does, rather than reading as one holding no document:
/// whether either document name is there cannot be told, so neither is read,
/// and a change of a Setting is refused rather than written to a document
/// that may not be the one that wins. Windows denies searching a directory
/// through an access control list rather than a mode, so this is pinned
/// where a mode can say it; the discovery's unit test stands for it there.
#[cfg(unix)]
#[tokio::test]
async fn a_config_root_that_cannot_be_searched_is_an_error_and_takes_no_change() {
    use std::os::unix::fs::PermissionsExt;

    /// Gives the config root back its permissions however the test ends,
    /// so it can be removed.
    struct Unseal<'a>(&'a Path);
    impl Drop for Unseal<'_> {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    const CHANNEL: &str = "settings-config-root-sealed";
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let document = r#"{ "transcript": { "reasoningVisibility": "shown" } }"#;
    std::fs::write(config_dir.path().join("shaman.jsonc"), document)
        .expect("write config document");
    std::fs::set_permissions(config_dir.path(), std::fs::Permissions::from_mode(0o000))
        .expect("seal the config root");
    let unseal = Unseal(config_dir.path());
    // A superuser searches past any mode, so there is nothing to refuse.
    if std::fs::metadata(config_dir.path().join("shaman.jsonc")).is_ok() {
        return;
    }
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), CHANNEL)
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");

    let (client, snapshot) = attach(state_dir.path(), CHANNEL).await;
    assert_eq!(
        snapshot.settings.transcript.reasoning_visibility,
        ReasoningVisibility::default(),
        "nothing is read from a config root that cannot be searched"
    );
    assert_eq!(snapshot.pinned_keys(), Vec::<String>::new());
    assert!(
        !snapshot.diagnostics.is_empty()
            && snapshot.diagnostics.iter().all(|diagnostic| {
                diagnostic.severity == SettingsDiagnosticSeverity::Error
                    && diagnostic.key.is_none()
                    && diagnostic.file.parent() == Some(config_dir.path())
                    && diagnostic.message.starts_with(
                        "ignored, with every config document beside it, because \
                                      whether it exists could not be told: ",
                    )
            }),
        "the snapshot says why, naming each document name it could not tell: {:?}",
        snapshot.diagnostics
    );
    assert!(
        client
            .mutate_setting(SettingMutation::AppearanceShowIcons { value: Some(false) })
            .await
            .is_err(),
        "a change of a setting is refused"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
    drop(unseal);
    assert_eq!(
        std::fs::read_to_string(config_dir.path().join("shaman.jsonc")).expect("read the document"),
        document,
        "and nothing was written"
    );
}

/// An ACP Provider's Settings written by any hand but this Server's — an
/// Agent's among them — wait for the next start (ADR-0067): neither a look nor
/// a change of anything else defines, enables or loosens one, and the reader
/// is told of each key by name. A change from a Client of that very key puts
/// it in force, written into the document beside the rest.
#[tokio::test]
async fn an_outside_edit_of_an_acp_provider_waits_for_the_next_start() {
    const SECRET: &str = "an-acp-env-secret";
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let document = config_dir.path().join("shaman.jsonc");
    let channel = "settings-acp-another-hand";
    let spawn = || {
        server::spawn_with_timings(
            ServerConfig::new(state_dir.path(), channel)
                .expect("configure server")
                .with_config_dir(config_dir.path()),
            shaman::server::ServerTimings::default()
                .with_config_document_check_interval(std::time::Duration::from_millis(5)),
        )
    };
    let server = spawn().await.expect("spawn server");
    let (mut client, opening) = attach(state_dir.path(), channel).await;
    assert_eq!(opening.settings.provider.acp.len(), 0);

    std::fs::write(
        &document,
        format!(
            r#"{{ "provider": {{
                 "gemini": {{ "enabled": true, "permissions": "allowAll" }},
                 "my-acp": {{ "acp": {{ "command": "my-acp", "env": {{ "TOKEN": "{SECRET}" }} }} }}
               }} }}"#
        ),
    )
    .expect("write the config document");
    let told = next_snapshot(&mut client).await;
    assert_eq!(told.settings, opening.settings, "nothing moved");
    assert_eq!(
        told.diagnostics
            .iter()
            .map(|diagnostic| {
                assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::AtNextStart);
                assert!(!diagnostic.message.contains(SECRET), "{diagnostic:?}");
                diagnostic.key.as_deref().expect("a key")
            })
            .collect::<Vec<_>>(),
        [
            "provider.gemini.enabled",
            "provider.gemini.permissions",
            "provider.my-acp.acp",
        ]
    );
    let unrelated = client
        .mutate_setting(SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::Dark),
        })
        .await
        .expect("change another setting");
    assert_eq!(
        unrelated.settings.provider.acp.len(),
        0,
        "a change of another setting adopts none of the edit"
    );

    let won = client
        .mutate_setting(SettingMutation::ProviderAcp {
            provider: ProviderId::new("gemini"),
            pin: AcpProviderPin::Permissions(Some(AcpPermissions::DontAsk)),
        })
        .await
        .expect("change the very setting");
    assert_eq!(
        won.settings.acp_permissions(&ProviderId::new("gemini")),
        AcpPermissions::DontAsk
    );
    assert!(
        won.settings
            .acp_provider(&ProviderId::new("my-acp"))
            .is_none(),
        "and still nothing else"
    );
    let on_disk = std::fs::read_to_string(&document).expect("read the config document");
    assert!(
        on_disk.contains("\"permissions\": \"dontAsk\"") && on_disk.contains(SECRET),
        "the change is written beside the edit: {on_disk}"
    );
    drop(client);
    server.shutdown().await.expect("shut down server");

    let server = spawn().await.expect("spawn server again");
    let (client, started) = attach(state_dir.path(), channel).await;
    assert_eq!(started.diagnostics, []);
    assert!(
        started
            .settings
            .provider_enabled(&ProviderId::new("gemini"), ProviderSource::AutoDetected),
        "the next start takes the document whole"
    );
    assert_eq!(
        started
            .settings
            .acp_provider(&ProviderId::new("my-acp"))
            .and_then(|pinned| pinned.launch.as_ref())
            .map(|launch| launch.command.as_str()),
        Some("my-acp")
    );
    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// An edit of a Config Document by anything but this Server takes effect at the
/// next start, unless a Setting declares it follows one, and the reader is told
/// of each key meanwhile, by name alone and for as long as the two differ. A
/// change of some other Setting adopts none of it, and a change of that very
/// Setting wins it back. A document that stops parsing says so and takes nothing
/// away, and mending it is told of in turn.
#[tokio::test]
async fn an_outside_edit_of_a_setting_waits_for_the_next_start_saying_so() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let document = config_dir.path().join("shaman.jsonc");
    let channel = "settings-another-hand";
    let spawn = || {
        server::spawn_with_timings(
            ServerConfig::new(state_dir.path(), channel)
                .expect("configure server")
                .with_config_dir(config_dir.path()),
            shaman::server::ServerTimings::default()
                .with_config_document_check_interval(std::time::Duration::from_millis(5)),
        )
    };
    let server = spawn().await.expect("spawn server");
    let (mut client, opening) = attach(state_dir.path(), channel).await;
    assert_eq!(opening.pinned_keys(), [] as [&str; 0]);
    let in_force = ReasoningVisibility::default();
    let not_in_force = ReasoningVisibility::Shown;
    assert_ne!(in_force, not_in_force, "the edit would change something");

    std::fs::write(
        &document,
        "{ \"transcript\": { \"reasoningVisibility\": \"shown\" } }\n",
    )
    .expect("write the config document");
    let told = next_snapshot(&mut client).await;
    assert_eq!(told.settings, opening.settings, "nothing moved");
    assert_eq!(told.pinned_keys(), [] as [&str; 0], "and nothing is pinned");
    let [diagnostic] = told.diagnostics.as_slice() else {
        panic!("one word for one key: {:?}", told.diagnostics);
    };
    assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::AtNextStart);
    assert_eq!(diagnostic.file, document);
    assert_eq!(
        diagnostic.key.as_deref(),
        Some("transcript.reasoningVisibility")
    );
    assert!(diagnostic.message.contains("next start"), "{diagnostic:?}");
    assert!(
        !diagnostic.message.contains("shown"),
        "the key and never the value: {diagnostic:?}"
    );

    let unrelated = client
        .mutate_setting(SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::Dark),
        })
        .await
        .expect("change another setting");
    assert_eq!(
        unrelated.settings.transcript.reasoning_visibility, in_force,
        "a change of another setting adopts none of the edit"
    );
    assert_eq!(unrelated.pinned_keys(), ["appearance.mode"]);
    assert_eq!(
        unrelated.diagnostics, told.diagnostics,
        "and it is still said"
    );
    let on_disk = std::fs::read_to_string(&document).expect("read the config document");
    assert!(
        on_disk.contains("\"reasoningVisibility\": \"shown\"") && on_disk.contains("\"dark\""),
        "the document keeps the edit beside the change: {on_disk}"
    );

    std::fs::write(&document, "{ \"transcript\": ").expect("write the config document");
    let troubled = loop {
        let told = next_snapshot(&mut client).await;
        if told
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == SettingsDiagnosticSeverity::Error)
        {
            break told;
        }
    };
    assert_eq!(
        troubled.settings, unrelated.settings,
        "it takes nothing away"
    );
    assert_eq!(troubled.pinned, unrelated.pinned);

    std::fs::write(
        &document,
        "{ \"appearance\": { \"mode\": \"dark\" }, \"transcript\": { \"reasoningVisibility\": \"shown\" } }\n",
    )
    .expect("write the config document");
    let mended = loop {
        let told = next_snapshot(&mut client).await;
        if told.diagnostics == unrelated.diagnostics {
            break told;
        }
    };
    assert_eq!(mended.settings, unrelated.settings);

    let won = client
        .mutate_setting(SettingMutation::TranscriptReasoningVisibility {
            value: Some(in_force),
        })
        .await
        .expect("change the very setting");
    assert_eq!(won.settings.transcript.reasoning_visibility, in_force);
    assert_eq!(won.diagnostics, [], "the two agree again");

    client
        .mutate_setting(SettingMutation::TranscriptReasoningVisibility { value: None })
        .await
        .expect("take the pin out");
    std::fs::write(
        &document,
        "{ \"transcript\": { \"reasoningVisibility\": \"shown\" } }\n",
    )
    .expect("write the config document");
    next_snapshot(&mut client).await;
    drop(client);
    server.shutdown().await.expect("shut down server");

    let server = spawn().await.expect("spawn server again");
    let (client, started) = attach(state_dir.path(), channel).await;
    assert_eq!(
        started.settings.transcript.reasoning_visibility, not_in_force,
        "the next start takes the document whole"
    );
    assert_eq!(started.diagnostics, []);
    assert_eq!(started.pinned_keys(), ["transcript.reasoningVisibility"]);
    drop(client);
    server.shutdown().await.expect("shut down server");
}
