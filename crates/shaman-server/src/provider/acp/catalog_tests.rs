//! An ACP Provider's Model Catalog end to end, against a scripted ACP Provider run as a real
//! subprocess: how the catalog probe finds the Provider and asks it what it offers, and how a
//! Turn's Selection is applied to a session and what the session teaches the catalog.

use serde_json::{Value, json};
use tokio::time::{Duration, timeout};

use super::{
    AcpProvider, AcpRuntime,
    fake_provider::{Fake, Rule, Script},
    tests::{DEADLINE, NAME, Workspace, end_turn, next_event, open, runtime, update},
    turn_tests::settled,
};
use crate::{
    protocol::{
        AgentSelection, ModelId, ModelOptionChoiceId, ModelOptionId, ModelOptionRole,
        ModelOptionSelection, ModelOptionValue, ProviderId, ProviderSource, ProviderUnavailability,
        TurnId,
    },
    provider::{
        ProviderError, ProviderEvent, ProviderInput, ProviderModelDiscovery, ProviderPrompt,
        ProviderRuntime, ProviderTurnInput,
    },
};

fn select(id: &str, category: &str, current: &str, values: &[&str]) -> Value {
    json!({
        "id": id,
        "name": id,
        "category": category,
        "type": "select",
        "currentValue": current,
        "options": values.iter().map(|value| json!({ "value": value })).collect::<Vec<_>>(),
    })
}

fn model_option(current: &str) -> Value {
    select("model", "model", current, &["pro", "flash"])
}

fn effort_option(current: &str, values: &[&str]) -> Value {
    select("thinking", "thought_level", current, values)
}

fn mode_option(current: &str) -> Value {
    select("mode", "mode", current, &["default", "yolo"])
}

/// What `session/new` answers: the session, and what it offers.
fn opened_with(config_options: Vec<Value>) -> Value {
    json!({ "sessionId": "acp-session", "configOptions": config_options })
}

fn offering(config_options: Vec<Value>) -> Value {
    json!({ "configOptions": config_options })
}

fn ids(discovery: &ProviderModelDiscovery) -> Vec<&str> {
    discovery
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect()
}

fn option_ids(discovery: &ProviderModelDiscovery, model: usize) -> Vec<&str> {
    discovery.models[model]
        .options
        .iter()
        .map(|option| option.id.as_str())
        .collect()
}

async fn discover(runtime: &AcpRuntime) -> Result<ProviderModelDiscovery, ProviderError> {
    timeout(DEADLINE, runtime.list_models())
        .await
        .expect("discovery ends in time")
}

/// A runtime probing in a directory of the test's own.
fn probing(fake: &Fake, script: &Script, directory: &tempfile::TempDir) -> AcpRuntime {
    runtime(fake, script).with_probe_directory(directory.path().join("acp-probe"))
}

// --- the catalog probe --------------------------------------------------------------------------

/// A probe answers only once the process it launched has exited, ended after its exit grace
/// where it lingers, so nothing of it still holds the probe's directory for the next to empty.
#[tokio::test]
async fn a_probe_answers_only_once_its_process_has_exited() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/new").result(opened_with(vec![model_option("pro")])))
        .linger_after_eof();
    let directory = tempfile::tempdir().unwrap();
    let runtime =
        probing(&fake, &script, &directory).with_process_exit_grace(Duration::from_millis(50));

    discover(&runtime).await.expect("discovery succeeds");

    assert!(
        runtime.processes.is_idle(),
        "the probed process is gone as the probe answers"
    );
}

#[tokio::test]
async fn the_probe_opens_a_session_in_its_own_directory_and_offers_what_it_offers() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "delete": {}, "close": {} } })).rule(
        Rule::on("session/new").result(opened_with(vec![
            model_option("pro"),
            effort_option("high", &["low", "high"]),
            mode_option("default"),
        ])),
    );
    let directory = tempfile::tempdir().unwrap();

    let discovery = discover(&probing(&fake, &script, &directory))
        .await
        .expect("discovery succeeds");

    assert_eq!(ids(&discovery), ["pro", "flash"]);
    assert_eq!(option_ids(&discovery, 0), ["thinking", "mode"]);
    assert_eq!(
        option_ids(&discovery, 1),
        ["mode"],
        "a Model not yet run is offered what belongs to the session"
    );
    assert_eq!(discovery.fully_known, Some(vec![ModelId::new("pro")]));
    assert!(!discovery.stand_in);
    assert_eq!(
        discovery.models[0].options[1].role,
        ModelOptionRole::Mode,
        "a mode is the user's alone"
    );
    let probe =
        crate::paths::canonical(directory.path().join("acp-probe").join("fake-acp")).unwrap();
    assert_eq!(
        crate::paths::canonical(fake.launches()[0]["cwd"].as_str().unwrap()).unwrap(),
        probe,
        "the Provider is launched in the probe's directory"
    );
    assert_eq!(
        crate::paths::canonical(
            fake.received("session/new")[0]["params"]["cwd"]
                .as_str()
                .unwrap()
        )
        .unwrap(),
        probe
    );
    assert_eq!(
        fake.received("session/delete")[0]["params"],
        json!({ "sessionId": "acp-session" }),
        "the probe's session is deleted where the Provider offers that"
    );
    assert!(fake.received("session/close").is_empty());
}

#[tokio::test]
async fn the_probe_closes_its_session_where_the_provider_offers_no_delete_and_else_leaves_it() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "close": {} } }));
    let directory = tempfile::tempdir().unwrap();
    discover(&probing(&fake, &script, &directory))
        .await
        .expect("discovery succeeds");
    assert_eq!(fake.received("session/close").len(), 1);
    assert!(fake.received("session/delete").is_empty());

    let fake = Fake::new();
    let script = Script::acp(json!({}));
    discover(&probing(&fake, &script, &directory))
        .await
        .expect("discovery succeeds");
    assert!(fake.received("session/close").is_empty());
    assert!(fake.received("session/delete").is_empty());
}

#[tokio::test]
async fn a_provider_naming_no_model_is_offered_under_a_stand_in_carrying_its_options() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/new").result(opened_with(vec![mode_option("default")])));
    let directory = tempfile::tempdir().unwrap();

    let discovery = discover(&probing(&fake, &script, &directory))
        .await
        .expect("discovery succeeds");

    assert_eq!(ids(&discovery), ["default"]);
    assert!(discovery.stand_in, "the Model stands in for none named");
    assert!(discovery.models[0].is_default);
    assert_eq!(option_ids(&discovery, 0), ["mode"]);
}

#[tokio::test]
async fn legacy_models_and_modes_are_offered_where_no_config_option_offers_them() {
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(Rule::on("session/new").result(json!({
        "sessionId": "acp-session",
        "models": {
            "currentModelId": "gemini-pro",
            "availableModels": [
                { "modelId": "gemini-pro", "name": "Gemini Pro" },
                { "modelId": "gemini-flash", "name": "Gemini Flash" }
            ]
        },
        "modes": {
            "currentModeId": "default",
            "availableModes": [{ "id": "default" }, { "id": "yolo" }]
        }
    })));
    let directory = tempfile::tempdir().unwrap();

    let discovery = discover(&probing(&fake, &script, &directory))
        .await
        .expect("discovery succeeds");

    assert_eq!(ids(&discovery), ["gemini-pro", "gemini-flash"]);
    assert_eq!(discovery.models[0].display_name, "Gemini Pro");
    assert_eq!(option_ids(&discovery, 1), ["mode"]);
    assert_eq!(discovery.models[1].options[0].role, ModelOptionRole::Mode);
}

fn signing_in(auth_methods: Value) -> Script {
    Script::acp(json!({}))
        .rule(Rule::on("initialize").result(json!({
            "protocolVersion": 1,
            "agentCapabilities": {},
            "authMethods": auth_methods,
        })))
        .rule(Rule::on("session/new").error(-32000, "Authentication required"))
}

#[tokio::test]
async fn a_provider_asking_for_sign_in_is_not_signed_in_with_guidance_on_signing_in() {
    let directory = tempfile::tempdir().unwrap();
    let fix_of = |error: ProviderError| {
        let (reason, fix) = error
            .unavailability_with_fix()
            .expect("the Provider is unavailable");
        assert_eq!(reason, ProviderUnavailability::NotSignedIn);
        fix.to_owned()
    };

    let fake = Fake::new();
    let script = signing_in(json!([
        { "id": "oauth", "name": "Google", "description": "Run agy and sign in with Google." }
    ]));
    let error = discover(&probing(&fake, &script, &directory))
        .await
        .expect_err("the Provider will not let Shaman in");
    assert_eq!(
        fix_of(error),
        format!(
            "sign in to {NAME} outside Shaman (Run agy and sign in with Google), then try again"
        ),
        "what the Provider says of signing in is told"
    );

    let fake = Fake::new();
    let script = signing_in(json!([{ "id": "oauth", "name": "Google" }]));
    let error = discover(&probing(&fake, &script, &directory))
        .await
        .unwrap_err();
    assert_eq!(
        fix_of(error),
        format!("sign in to {NAME} outside Shaman, then try again")
    );

    let fake = Fake::new();
    let script = signing_in(json!([
        { "id": "oauth", "name": "Google", "description": "Run agy and sign in." }
    ]));
    let curated = AcpRuntime::new(
        super::tests::provider(&fake, &script).with_sign_in_fix("run `agy` once and sign in"),
    )
    .with_probe_directory(directory.path().join("acp-probe"));
    let error = discover(&curated).await.unwrap_err();
    assert_eq!(
        fix_of(error),
        "run `agy` once and sign in",
        "a curated word on signing in is told ahead of the Provider's own"
    );
}

#[tokio::test]
async fn a_provider_failing_its_session_otherwise_fails_with_what_it_said() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/new").error(-32603, "Internal error: model registry offline"));
    let directory = tempfile::tempdir().unwrap();

    let error = discover(&probing(&fake, &script, &directory))
        .await
        .expect_err("the probe fails");

    assert_eq!(
        error.unavailability(),
        None,
        "a failure, not an unavailability"
    );
    assert!(
        error.to_string().contains("model registry offline"),
        "{error}"
    );
}

#[tokio::test]
async fn a_provider_not_installed_is_found_missing_without_launching_anything() {
    let missing = tempfile::tempdir().unwrap();
    for (command, fix) in [
        (
            missing.path().join("npx").into_os_string(),
            format!("install Node.js, which provides npx, so Shaman can launch {NAME}"),
        ),
        (
            missing.path().join("uvx").into_os_string(),
            format!("install uv, which provides uvx, so Shaman can launch {NAME}"),
        ),
        (
            "shaman-no-such-acp-provider".into(),
            format!("install {NAME}, or correct the command Shaman launches it with"),
        ),
    ] {
        let runtime = AcpRuntime::new(AcpProvider::new(
            ProviderId::new("fake-acp"),
            ProviderSource::Manual,
            NAME,
            command,
        ));

        let error = discover(&runtime).await.expect_err("nothing is installed");

        assert_eq!(
            error.unavailability_with_fix(),
            Some((ProviderUnavailability::NotInstalled, fix.as_str()))
        );
        assert!(!fix.contains('`'), "a fix is plain text");
    }
}

#[tokio::test]
async fn a_clean_verdict_stands_for_its_ttl_and_an_unusable_one_never() {
    let directory = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/new").result(opened_with(vec![model_option("pro")])));
    let runtime = probing(&fake, &script, &directory);
    let first = discover(&runtime).await.unwrap();
    let second = discover(&runtime).await.unwrap();
    assert_eq!(fake.launches().len(), 1, "a clean verdict stands");
    assert_eq!(ids(&first), ids(&second));

    let fake = Fake::new();
    let runtime = probing(&fake, &script, &directory).with_availability_ttl(Duration::ZERO);
    discover(&runtime).await.unwrap();
    discover(&runtime).await.unwrap();
    assert_eq!(fake.launches().len(), 2, "until its TTL runs out");

    let fake = Fake::new();
    let runtime = probing(&fake, &signing_in(json!([])), &directory);
    discover(&runtime).await.unwrap_err();
    discover(&runtime).await.unwrap_err();
    assert_eq!(fake.launches().len(), 2, "an unusable verdict never stands");

    let fake = Fake::new();
    let runtime = probing(&fake, &Script::acp(json!({})), &directory);
    assert!(discover(&runtime).await.unwrap().stand_in);
    discover(&runtime).await.unwrap();
    assert_eq!(
        fake.launches().len(),
        2,
        "nor one that only stands in, so a Provider naming no Model for a moment is asked again"
    );
}

#[tokio::test]
async fn each_probe_runs_in_a_directory_emptied_for_it() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/new").result(opened_with(vec![model_option("pro")])));
    let directory = tempfile::tempdir().unwrap();
    let left = directory
        .path()
        .join("acp-probe")
        .join("fake-acp")
        .join("left-behind");
    std::fs::create_dir_all(left.parent().unwrap()).unwrap();
    std::fs::write(&left, "from an earlier probe").unwrap();

    discover(&probing(&fake, &script, &directory))
        .await
        .unwrap();

    assert!(!left.exists(), "what an earlier probe left is gone");
    assert_eq!(
        crate::paths::canonical(fake.launches()[0]["cwd"].as_str().unwrap()).unwrap(),
        crate::paths::canonical(left.parent().unwrap()).unwrap(),
        "each Provider is asked in a directory of its own"
    );
}

// --- applying a Turn's Selection ----------------------------------------------------------------

fn choose(id: &str, choice: &str) -> ModelOptionSelection {
    ModelOptionSelection {
        id: ModelOptionId::new(id),
        value: ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new(choice),
        },
    }
}

fn selecting(model: &str, options: Vec<ModelOptionSelection>) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("fake-acp"),
        model: ModelId::new(model),
        options,
    }
}

fn turn_under(selection: AgentSelection) -> ProviderTurnInput {
    ProviderTurnInput {
        turn_id: TurnId::new(),
        input: ProviderInput::from_prompt(ProviderPrompt::plain("Go.")),
        selection,
        approval_posture: None,
    }
}

/// What the fake was asked to set, in order, each `(configId or method, value)`, up to the
/// Turn's prompt.
fn sets(fake: &Fake) -> Vec<(String, Value)> {
    fake.logged()
        .into_iter()
        .take_while(|line| line["method"] != "session/prompt")
        .filter_map(|line| match line["method"].as_str()? {
            "session/set_config_option" => Some((
                line["params"]["configId"].as_str()?.to_owned(),
                line["params"]["value"].clone(),
            )),
            "session/set_model" => Some((
                "session/set_model".to_owned(),
                line["params"]["modelId"].clone(),
            )),
            "session/set_mode" => Some((
                "session/set_mode".to_owned(),
                line["params"]["modeId"].clone(),
            )),
            _ => None,
        })
        .collect()
}

fn set(id: &str, value: Value) -> (String, Value) {
    (id.to_owned(), value)
}

/// A Provider opening its session on `pro`, which switching to `flash` changes the efforts of.
fn switching_models() -> Script {
    let after = |model: &str, effort: &str, mode: &str| {
        offering(vec![
            model_option(model),
            effort_option(effort, &["low", "medium"]),
            mode_option(mode),
        ])
    };
    let opened = opened_with(vec![
        model_option("pro"),
        effort_option("high", &["low", "high"]),
        mode_option("default"),
    ]);
    Script::acp(json!({ "loadSession": true }))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(Rule::on("session/set_config_option").result(after("flash", "medium", "yolo")))
        .rule(
            Rule::on("session/set_config_option")
                .once()
                .result(after("flash", "medium", "default")),
        )
        .rule(
            Rule::on("session/set_config_option")
                .once()
                .result(after("flash", "low", "default")),
        )
        .rule(Rule::on("session/new").result(opened.clone()))
        .rule(Rule::on("session/load").result(offering(vec![
            model_option("pro"),
            effort_option("high", &["low", "high"]),
            mode_option("default"),
        ])))
}

#[tokio::test]
async fn a_turn_applies_its_model_first_and_then_each_option_against_what_the_model_offers() {
    let fake = Fake::new();
    let runtime = runtime(&fake, &switching_models());
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    let selection = selecting(
        "flash",
        vec![choose("thinking", "medium"), choose("mode", "yolo")],
    );
    opened
        .session
        .start_turn(turn_under(selection))
        .await
        .unwrap();
    let events = settled(&mut opened).await;

    assert_eq!(
        sets(&fake),
        [
            set("model", json!("flash")),
            set("thinking", json!("medium")),
            set("mode", json!("yolo")),
        ],
        "the model first, then the options, an effort only flash offers among them"
    );
    assert_eq!(
        fake.received("session/set_config_option")[0]["params"]["sessionId"],
        "acp-session"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::AgentSelectionChanged { .. })),
        "the Turn runs as it asked: {events:?}"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn an_option_already_at_its_value_or_no_longer_offered_is_passed_over() {
    let fake = Fake::new();
    let runtime = runtime(&fake, &switching_models());
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    opened
        .session
        .start_turn(turn_under(selecting(
            "pro",
            vec![choose("thinking", "high"), choose("gone", "away")],
        )))
        .await
        .unwrap();
    let events = settled(&mut opened).await;

    assert!(sets(&fake).is_empty(), "{:?}", sets(&fake));
    assert!(
        events.contains(&ProviderEvent::AgentSelectionChanged {
            selection: selecting("pro", vec![choose("thinking", "high")]),
        }),
        "the Turn is told it runs without what is no longer offered: {events:?}"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_process_resumed_after_a_restart_has_the_selection_applied_again() {
    let fake = Fake::new();
    let runtime = runtime(&fake, &switching_models());
    let mut opened = open(&runtime, Workspace::new().resumed()).await;

    opened
        .session
        .start_turn(turn_under(selecting(
            "flash",
            vec![choose("thinking", "medium")],
        )))
        .await
        .unwrap();
    settled(&mut opened).await;

    assert_eq!(
        sets(&fake),
        [
            set("model", json!("flash")),
            set("thinking", json!("medium"))
        ],
        "what the restored session says is what the Selection is applied against"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_legacy_session_takes_its_model_and_mode_by_their_own_requests() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(Rule::on("session/set_model"))
        .rule(Rule::on("session/set_mode"))
        .rule(Rule::on("session/new").result(json!({
            "sessionId": "acp-session",
            "models": {
                "currentModelId": "pro",
                "availableModels": [{ "modelId": "pro" }, { "modelId": "flash" }]
            },
            "modes": {
                "currentModeId": "default",
                "availableModes": [{ "id": "default" }, { "id": "yolo" }]
            }
        })));
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    opened
        .session
        .start_turn(turn_under(selecting("flash", vec![choose("mode", "yolo")])))
        .await
        .unwrap();
    let events = settled(&mut opened).await;

    assert_eq!(
        sets(&fake),
        [
            set("session/set_model", json!("flash")),
            set("session/set_mode", json!("yolo")),
        ]
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::AgentSelectionChanged { .. })),
        "{events:?}"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_stand_in_model_is_never_applied_but_a_model_of_the_providers_called_default_is() {
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(Rule::on("session/prompt").result(end_turn()));
    let stand_in = runtime(&fake, &script);
    let mut opened = open(&stand_in, Workspace::new().request(None)).await;
    opened
        .session
        .start_turn(turn_under(selecting("default", Vec::new())))
        .await
        .unwrap();
    settled(&mut opened).await;
    assert!(
        sets(&fake).is_empty(),
        "a session offering no Model is asked to set none"
    );
    opened.session.shutdown().await.expect("the Session stops");

    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(Rule::on("session/new").result(opened_with(vec![select(
            "model",
            "model",
            "other",
            &["default", "other"],
        )])));
    let real = runtime(&fake, &script);
    let mut opened = open(&real, Workspace::new().request(None)).await;
    opened
        .session
        .start_turn(turn_under(selecting("default", Vec::new())))
        .await
        .unwrap();
    settled(&mut opened).await;
    assert_eq!(sets(&fake), [set("model", json!("default"))]);
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn an_option_escaped_from_routing_tier_is_set_by_the_providers_own_id() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(Rule::on("session/set_config_option").result(offering(vec![
            model_option("pro"),
            select("routing_tier", "routing", "slow", &["fast", "slow"]),
        ])))
        .rule(Rule::on("session/new").result(opened_with(vec![
            model_option("pro"),
            select("routing_tier", "routing", "fast", &["fast", "slow"]),
        ])));
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    opened
        .session
        .start_turn(turn_under(selecting(
            "pro",
            vec![choose("acp:routing_tier", "slow")],
        )))
        .await
        .unwrap();
    settled(&mut opened).await;

    assert_eq!(sets(&fake), [set("routing_tier", json!("slow"))]);
    opened.session.shutdown().await.expect("the Session stops");
}

// --- what a session teaches the catalog ---------------------------------------------------------

async fn learned(
    learning: &mut tokio::sync::broadcast::Receiver<ProviderModelDiscovery>,
) -> ProviderModelDiscovery {
    timeout(DEADLINE, learning.recv())
        .await
        .expect("something is learned in time")
        .expect("the runtime teaches on")
}

#[tokio::test]
async fn a_session_teaches_the_catalog_each_model_it_runs_and_each_change_it_hears() {
    let fake = Fake::new();
    let mode_update =
        update(json!({ "sessionUpdate": "current_mode_update", "currentModeId": "yolo" }));
    let options_update = update(json!({
        "sessionUpdate": "config_option_update",
        "configOptions": [
            model_option("flash"),
            effort_option("medium", &["low", "medium", "max"]),
            mode_option("yolo"),
        ]
    }));
    let script = switching_models().rule(
        Rule::on("session/prompt")
            .send(mode_update)
            .send(options_update)
            .result(end_turn()),
    );
    let runtime = runtime(&fake, &script);
    let mut learning = runtime
        .subscribe_learned_models()
        .expect("an ACP runtime teaches what it learns");
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    let opening = learned(&mut learning).await;
    assert_eq!(ids(&opening), ["pro", "flash"]);
    assert_eq!(option_ids(&opening, 0), ["thinking", "mode"]);
    assert_eq!(opening.fully_known, Some(vec![ModelId::new("pro")]));

    opened
        .session
        .start_turn(turn_under(selecting("flash", Vec::new())))
        .await
        .unwrap();
    let switched = learned(&mut learning).await;
    assert_eq!(
        switched.fully_known,
        Some(vec![ModelId::new("flash")]),
        "the Model switched to is learned whole"
    );
    assert_eq!(option_ids(&switched, 1), ["thinking", "mode"]);
    assert_eq!(option_ids(&switched, 0), ["mode"]);

    let moded = learned(&mut learning).await;
    let mode = |discovery: &ProviderModelDiscovery| match &discovery.models[1].options[1].kind {
        crate::protocol::ModelOptionKind::Select { default, .. } => default.as_str().to_owned(),
        kind => panic!("a mode is a select: {kind:?}"),
    };
    assert_eq!(mode(&moded), "yolo", "a mode update is heard");
    let updated = learned(&mut learning).await;
    match &updated.models[1].options[0].kind {
        crate::protocol::ModelOptionKind::Select { choices, .. } => {
            assert_eq!(choices.len(), 3, "a config option update is heard");
        }
        kind => panic!("an effort is a select: {kind:?}"),
    }
    settled(&mut opened).await;
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_change_the_provider_makes_mid_turn_is_told_to_the_turn() {
    let fake = Fake::new();
    let script = switching_models().rule(
        Rule::on("session/prompt")
            .send(update(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": [
                    model_option("pro"),
                    effort_option("high", &["low", "high"]),
                    mode_option("yolo"),
                ]
            })))
            .result(end_turn()),
    );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    opened
        .session
        .start_turn(turn_under(selecting(
            "pro",
            vec![choose("mode", "default")],
        )))
        .await
        .unwrap();
    let mut events = Vec::new();
    loop {
        let event = next_event(&mut opened.events).await.unwrap().unwrap();
        let done = event == ProviderEvent::TurnCompleted;
        events.push(event);
        if done {
            break;
        }
    }

    assert!(
        events.contains(&ProviderEvent::AgentSelectionChanged {
            selection: selecting("pro", vec![choose("mode", "yolo")]),
        }),
        "{events:?}"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn an_interrupt_while_the_selection_is_applied_settles_the_turn_and_keeps_the_process() {
    let fake = Fake::new();
    let script = switching_models().rule(Rule::on("session/set_config_option").once().hold());
    let runtime = runtime(&fake, &script).with_interrupt_timeout(DEADLINE);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened
        .session
        .start_turn(turn_under(selecting("flash", Vec::new())))
        .await
        .unwrap();
    fake.wait_for("the model's request", |line| {
        line["method"] == "session/set_config_option"
    })
    .await;

    let began = std::time::Instant::now();
    let interruption = timeout(DEADLINE, opened.session.interrupt_turn())
        .await
        .expect("the interrupt ends in time")
        .expect("the interrupt succeeds");

    assert_eq!(interruption, crate::provider::ProviderInterruption::Stopped);
    assert!(
        began.elapsed() < DEADLINE / 2,
        "the interrupt never waits out its bound for the request it found out"
    );
    assert_eq!(
        settled(&mut opened).await.last(),
        Some(&ProviderEvent::TurnInterrupted)
    );
    assert!(
        fake.received("session/prompt").is_empty(),
        "the Turn never reached the Provider"
    );
    opened
        .session
        .start_turn(turn_under(selecting("pro", Vec::new())))
        .await
        .expect("the process the Session runs in still runs");
    assert_eq!(
        settled(&mut opened).await.last(),
        Some(&ProviderEvent::TurnCompleted)
    );
    opened.session.shutdown().await.expect("the Session stops");
}

/// The note heading a conversation's first Turn is spent only on a prompt the Provider is sent:
/// a Turn an interrupt settles while its Selection applies leaves it to the next.
#[tokio::test]
async fn a_turn_settled_before_its_prompt_was_sent_leaves_the_brokers_note_to_the_next() {
    let fake = Fake::new();
    let script = switching_models()
        .rule(Rule::on("initialize").result(json!({
            "protocolVersion": 1,
            "agentCapabilities": { "mcpCapabilities": { "http": true } },
        })))
        .rule(Rule::on("session/set_config_option").once().hold());
    let runtime = runtime(&fake, &script).with_interrupt_timeout(DEADLINE);
    let workspace = Workspace::new();
    let mut request = workspace.request(None);
    request.broker = Some(crate::provider::BrokerHandoff::for_tests(
        "http://127.0.0.1:1/broker",
    ));
    let mut opened = open(&runtime, request).await;
    opened
        .session
        .start_turn(turn_under(selecting("flash", Vec::new())))
        .await
        .unwrap();
    fake.wait_for("the model's request", |line| {
        line["method"] == "session/set_config_option"
    })
    .await;
    timeout(DEADLINE, opened.session.interrupt_turn())
        .await
        .expect("the interrupt ends in time")
        .expect("the interrupt succeeds");
    assert_eq!(
        settled(&mut opened).await.last(),
        Some(&ProviderEvent::TurnInterrupted)
    );

    opened
        .session
        .start_turn(turn_under(selecting("pro", Vec::new())))
        .await
        .unwrap();
    settled(&mut opened).await;
    let prompts = fake.received("session/prompt");
    assert_eq!(prompts.len(), 1, "the interrupted Turn sent no prompt");
    let blocks = &prompts[0]["params"]["prompt"];
    assert!(
        blocks[0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("Shaman, the app hosting this session")),
        "the next Turn carries the note: {blocks}"
    );
    assert_eq!(blocks[1]["text"], "Go.");
    opened.session.shutdown().await.expect("the Session stops");
}

/// A Provider whose session, resumed, says nothing of its Models and options.
fn resuming_silently(set_config: Option<Value>) -> Script {
    let mut script = Script::acp(json!({ "loadSession": true }))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(Rule::on("session/new").result(opened_with(vec![
            model_option("pro"),
            mode_option("default"),
        ])));
    if let Some(answer) = set_config {
        script = script.rule(Rule::on("session/set_config_option").result(answer));
    }
    script
}

#[tokio::test]
async fn a_session_resumed_saying_nothing_has_its_selection_applied_against_what_it_said_before() {
    let fake = Fake::new();
    let script = resuming_silently(Some(offering(vec![
        model_option("flash"),
        mode_option("yolo"),
    ])));
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();
    let opened = open(&runtime, workspace.request(None)).await;
    let stored = crate::provider::ProviderResumeState::new(opened.resume_state.clone());
    opened.session.shutdown().await.expect("the Session stops");

    let mut resumed = open(&runtime, workspace.request(Some(stored))).await;
    resumed
        .session
        .start_turn(turn_under(selecting(
            "pro",
            vec![choose("mode", "default")],
        )))
        .await
        .unwrap();
    let events = settled(&mut resumed).await;

    assert_eq!(
        sets(&fake),
        [set("model", json!("pro")), set("mode", json!("default"))],
        "nothing it is set to is known in a fresh process, so all of it is applied"
    );
    assert!(
        events.contains(&ProviderEvent::AgentSelectionChanged {
            selection: selecting("flash", vec![choose("mode", "yolo")]),
        }),
        "the Turn is told what the Provider says it runs: {events:?}"
    );
    resumed.session.shutdown().await.expect("the Session stops");
}

/// A Server restarting forgets what its runtime remembered of a session, so a session resumed
/// after it, saying nothing of its Models and options, has its Selection applied against what
/// its Resume State carried of them.
#[tokio::test]
async fn a_session_resumed_saying_nothing_after_a_restart_has_its_selection_applied_all_the_same() {
    let fake = Fake::new();
    let script = resuming_silently(Some(offering(vec![
        model_option("flash"),
        mode_option("yolo"),
    ])));
    let workspace = Workspace::new();
    let opened = open(&runtime(&fake, &script), workspace.request(None)).await;
    let stored = crate::provider::ProviderResumeState::new(opened.resume_state.clone());
    opened.session.shutdown().await.expect("the Session stops");

    // A runtime of its own, as the restarted Server's is.
    let restarted = runtime(&fake, &script);
    let mut resumed = open(&restarted, workspace.request(Some(stored))).await;
    resumed
        .session
        .start_turn(turn_under(selecting(
            "pro",
            vec![choose("mode", "default")],
        )))
        .await
        .unwrap();
    let events = settled(&mut resumed).await;

    assert_eq!(
        sets(&fake),
        [set("model", json!("pro")), set("mode", json!("default"))],
        "the Selection is applied, never silently lost"
    );
    assert!(
        events.contains(&ProviderEvent::AgentSelectionChanged {
            selection: selecting("flash", vec![choose("mode", "yolo")]),
        }),
        "the Turn is told what the Provider says it runs: {events:?}"
    );
    resumed.session.shutdown().await.expect("the Session stops");
}

/// Which Models and options a session offers is carried in its Resume State as the session
/// says it changes, none of them set to anything.
#[tokio::test]
async fn what_a_session_offers_is_carried_in_its_resume_state_as_it_changes() {
    let fake = Fake::new();
    let script = resuming_silently(Some(offering(vec![
        select("model", "model", "flash", &["pro", "flash", "lite"]),
        mode_option("default"),
    ])));
    let workspace = Workspace::new();
    let mut opened = open(&runtime(&fake, &script), workspace.request(None)).await;
    let carried = |resume_state: &Value| -> Vec<String> {
        resume_state["surface"]["configOptions"][0]["options"]
            .as_array()
            .expect("the model option is carried")
            .iter()
            .map(|choice| choice["value"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(carried(&opened.resume_state), ["pro", "flash"]);
    assert_eq!(
        opened.resume_state["surface"]["configOptions"][0]["currentValue"],
        Value::Null,
        "what it is set to is not carried"
    );

    opened
        .session
        .start_turn(turn_under(selecting("flash", Vec::new())))
        .await
        .unwrap();
    let events = settled(&mut opened).await;

    let changed = events
        .iter()
        .find_map(|event| match event {
            ProviderEvent::ResumeStateChanged { resume_state } => {
                Some(resume_state.clone().into_payload())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("the Resume State is reported again: {events:?}"));
    assert_eq!(carried(&changed), ["pro", "flash", "lite"]);
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_selection_the_session_cannot_confirm_is_said_so_in_the_turn() {
    let fake = Fake::new();
    let runtime = runtime(&fake, &resuming_silently(None));
    let workspace = Workspace::new();
    let opened = open(&runtime, workspace.request(None)).await;
    let stored = crate::provider::ProviderResumeState::new(opened.resume_state.clone());
    opened.session.shutdown().await.expect("the Session stops");

    let mut resumed = open(&runtime, workspace.request(Some(stored))).await;
    resumed
        .session
        .start_turn(turn_under(selecting("flash", Vec::new())))
        .await
        .unwrap();
    let events = settled(&mut resumed).await;

    assert!(
        events.contains(&ProviderEvent::StatusMessage {
            text: format!("{NAME} did not say it runs the model as this turn asked"),
        }),
        "a Provider refusing the model and saying nothing of it is never taken to run it: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::AgentSelectionChanged { .. })),
        "{events:?}"
    );
    resumed.session.shutdown().await.expect("the Session stops");
}
