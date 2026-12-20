//! An ACP Provider defined by hand in `shaman.jsonc`, end to end through a running Server and a
//! Client of it, over a scripted ACP Provider run as a real subprocess: how its Models are
//! discovered and learned, what is kept of them across a Provider that names none for a moment,
//! how its `mode` stays the user's alone, and how each posture and Decision meets what it asks
//! permission for.

use std::path::Path;

use serde_json::{Value, json};
use tokio::time::{Duration, timeout};

use super::fake_provider::{Fake, Rule, Script, broker_stdio_invocation};
use crate::{
    managed_client::{ManagedClient, ManagedClientConfig, ManagedEvent},
    protocol::{
        AcpPermissions, Activity, AdmitPromptRequest, AgentSelection, ApprovalOutcome,
        ApprovalPosture, CreateSessionRequest, Decision, ExecutionDirectory, InitialPrompt,
        ModelCatalog, ModelDescriptor, ModelId, ModelOptionChoiceId, ModelOptionId,
        ModelOptionRole, ModelOptionSelection, ModelOptionValue, PromptDelivery, PromptId,
        ProviderCatalogStatus, ProviderId, SessionId, SessionSnapshot, TurnStatus,
    },
    server::{RunningServer, ServerConfig},
};

/// Longer than any step a passing test waits on; bounds only a failure.
pub(super) const DEADLINE: Duration = Duration::from_secs(20);

pub(super) const PROVIDER: &str = "fake";

/// Directories a Server keeps across its restarts.
pub(super) struct Home {
    state: tempfile::TempDir,
    config: tempfile::TempDir,
    workspace: tempfile::TempDir,
    channel: String,
}

impl Home {
    pub(super) fn new(channel: &str) -> Self {
        Self {
            state: tempfile::tempdir().expect("create a state directory"),
            config: tempfile::tempdir().expect("create a config directory"),
            workspace: tempfile::tempdir().expect("create a Workspace"),
            channel: channel.to_owned(),
        }
    }

    /// Defines the fake by hand in `shaman.jsonc`, launched as `script` runs, beside `pins`, with
    /// no Title derived, so no Errand of the fake's runs beside the Sessions a test reads.
    pub(super) fn define(&self, fake: &Fake, script: &Script, pins: Value) {
        self.define_with(
            fake,
            script,
            pins,
            json!({ "derivation": { "errand": "off" } }),
        );
    }

    /// [`Self::define`] with `settings` beside it in the Config Document, in place of turning
    /// Title derivation off.
    pub(super) fn define_with(&self, fake: &Fake, script: &Script, pins: Value, settings: Value) {
        let (program, args, env) = fake.invocation(script);
        let mut provider = json!({
            "acp": {
                "command": program.to_string_lossy(),
                "args": args.iter().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>(),
                "env": env
                    .iter()
                    .map(|(name, value)| {
                        (name.to_string_lossy().into_owned(), json!(value.to_string_lossy()))
                    })
                    .collect::<serde_json::Map<_, _>>(),
            }
        });
        if let (Value::Object(provider), Value::Object(pins)) = (&mut provider, pins) {
            provider.extend(pins);
        }
        let mut document = json!({ "provider": { PROVIDER: provider } });
        if let (Value::Object(document), Value::Object(settings)) = (&mut document, settings) {
            document.extend(settings);
        }
        std::fs::write(
            self.config
                .path()
                .join(crate::settings::PRIMARY_CONFIG_FILE),
            serde_json::to_string_pretty(&document).expect("a Config Document serializes"),
        )
        .expect("write shaman.jsonc");
    }

    fn config(&self) -> ServerConfig {
        ServerConfig::new(self.state.path(), &self.channel)
            .expect("configure the Server")
            .with_config_dir(self.config.path())
    }

    /// Runs a Server hosting no Provider but what `shaman.jsonc` defines, and a Client of it.
    pub(super) async fn run(&self) -> Running {
        self.run_with(crate::server::ServerTimings::default()).await
    }

    /// Runs a Server keeping `timings`, hosting no Provider but what `shaman.jsonc` defines, each
    /// launching `__broker-stdio` from this test binary, and a Client of it.
    pub(super) async fn run_with(&self, timings: crate::server::ServerTimings) -> Running {
        let config = self.config();
        let data_dir = config.data_dir().to_owned();
        let probes = data_dir.join(crate::provider::registry::ACP_PROBE_DIRECTORY);
        let registry = crate::provider::ProviderRegistry::launching_acp_with(
            Vec::new(),
            std::sync::Arc::new(move |provider| {
                let (program, args) = broker_stdio_invocation();
                std::sync::Arc::new(
                    super::AcpRuntime::new(provider)
                        .with_probe_directory(probes.clone())
                        .with_broker_stdio(program, args),
                )
            }),
        );
        let server = crate::server::spawn_with_registry_and_timings(config, registry, timings)
            .await
            .expect("spawn the Server");
        let descriptor = server.descriptor();
        crate::managed_client::loopback_http_client()
            .put(format!("{}/v1/onboarded", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("mark the Server onboarded")
            .error_for_status()
            .expect("the Server marks itself onboarded");
        let mut client = ManagedClient::connect(
            ManagedClientConfig::new(self.state.path(), &self.channel)
                .expect("configure the Client"),
        )
        .await
        .expect("connect the Client");
        assert!(matches!(
            client.next().await,
            Some(ManagedEvent::Connecting)
        ));
        assert!(matches!(
            client.next().await,
            Some(ManagedEvent::Connected(_))
        ));
        Running {
            server,
            client,
            data_dir,
        }
    }

    pub(super) fn workspace(&self) -> &Path {
        self.workspace.path()
    }
}

pub(super) struct Running {
    pub(super) server: RunningServer,
    pub(super) client: ManagedClient,
    pub(super) data_dir: std::path::PathBuf,
}

impl Running {
    pub(super) async fn stop(self) {
        drop(self.client);
        timeout(DEADLINE, self.server.shutdown())
            .await
            .expect("the Server stops in time")
            .expect("the Server stops");
    }

    /// The fake's catalog once `settled` holds of it, refreshed until it does.
    async fn catalog_until(
        &self,
        settled: impl Fn(&[ModelDescriptor]) -> bool,
    ) -> Vec<ModelDescriptor> {
        timeout(DEADLINE, async {
            loop {
                // Waits out the discovery it asks for.
                let catalog: ModelCatalog =
                    self.client.refresh_models().await.expect("refresh Models");
                if let Some(provider) = catalog
                    .providers
                    .iter()
                    .find(|provider| provider.provider.as_str() == PROVIDER)
                    && provider.status == ProviderCatalogStatus::Fresh
                    && settled(&provider.models)
                {
                    return provider.models.clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the catalog settles as expected")
    }

    pub(super) async fn begin(
        &self,
        home: &Home,
        selection: AgentSelection,
        posture: Option<ApprovalPosture>,
    ) -> SessionId {
        self.client
            .create_session(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: Some(selection),
                execution_directory: ExecutionDirectory {
                    path: home.workspace().to_owned(),
                },
                prompt: prompt("Begin."),
                approval_posture: posture,
            })
            .await
            .expect("create a Session")
            .session
            .id
    }

    pub(super) async fn admit(&self, session: SessionId) {
        self.client
            .admit_prompt(
                session,
                AdmitPromptRequest {
                    prompt: prompt("Again."),
                    delivery: PromptDelivery::Queue,
                },
            )
            .await
            .expect("admit a Prompt");
    }

    pub(super) async fn read_until(
        &self,
        session: SessionId,
        settled: impl Fn(&SessionSnapshot) -> bool,
    ) -> SessionSnapshot {
        timeout(DEADLINE, async {
            loop {
                let snapshot = self
                    .client
                    .read_session(session)
                    .await
                    .expect("read the Session");
                if settled(&snapshot) {
                    return snapshot;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the Session settles as expected")
    }

    /// The Approval pending in `session` once one is.
    pub(super) async fn pending_approval(&self, session: SessionId) -> crate::protocol::ApprovalId {
        let snapshot = self
            .read_until(session, |snapshot| pending(snapshot).is_some())
            .await;
        pending(&snapshot).expect("an Approval is pending")
    }

    pub(super) async fn decide(
        &self,
        session: SessionId,
        approval: crate::protocol::ApprovalId,
        decision: Decision,
    ) {
        self.client
            .submit_decision(session, approval, decision)
            .await
            .expect("submit the Decision");
    }

    /// The Session once its `count`th Turn has settled.
    pub(super) async fn settled_turns(&self, session: SessionId, count: usize) -> SessionSnapshot {
        self.read_until(session, |snapshot| {
            snapshot.turns.len() == count
                && snapshot.turns.iter().all(|turn| turn.status.is_terminal())
        })
        .await
    }
}

pub(super) fn pending(snapshot: &SessionSnapshot) -> Option<crate::protocol::ApprovalId> {
    snapshot
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Approval {
                approval, outcome, ..
            } if *outcome == ApprovalOutcome::Pending => Some(approval.id),
            _ => None,
        })
}

fn approvals(snapshot: &SessionSnapshot) -> Vec<(ApprovalOutcome, Option<Decision>)> {
    snapshot
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::Approval {
                outcome, decision, ..
            } => Some((*outcome, *decision)),
            _ => None,
        })
        .collect()
}

pub(super) fn prompt(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    }
}

fn select(id: &str, category: &str, current: &str, values: &[&str]) -> Value {
    json!({
        "id": id, "name": id, "category": category, "type": "select", "currentValue": current,
        "options": values.iter().map(|value| json!({ "value": value })).collect::<Vec<_>>(),
    })
}

fn offering(model: &str, efforts: Option<(&str, &[&str])>, mode: &str) -> Vec<Value> {
    let mut options = vec![select("model", "model", model, &["pro", "flash"])];
    if let Some((current, values)) = efforts {
        options.push(select("thinking", "thought_level", current, values));
    }
    options.push(select("mode", "mode", mode, &["default", "yolo"]));
    options
}

fn selecting(model: &str, options: Vec<(&str, &str)>) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new(PROVIDER),
        model: ModelId::new(model),
        options: options
            .into_iter()
            .map(|(id, choice)| ModelOptionSelection {
                id: ModelOptionId::new(id),
                value: ModelOptionValue::Select {
                    choice: ModelOptionChoiceId::new(choice),
                },
            })
            .collect(),
    }
}

fn option_ids(model: &ModelDescriptor) -> Vec<&str> {
    model
        .options
        .iter()
        .map(|option| option.id.as_str())
        .collect()
}

fn model<'a>(models: &'a [ModelDescriptor], id: &str) -> &'a ModelDescriptor {
    models
        .iter()
        .find(|model| model.id.as_str() == id)
        .unwrap_or_else(|| panic!("{id} is catalogued: {models:#?}"))
}

/// A Provider opening every session on `pro`, which offers efforts of its own, and switching to
/// `flash`, which offers others; every Turn ends at once.
fn switching_models() -> Script {
    Script::acp(json!({ "loadSession": true, "sessionCapabilities": { "close": {} } }))
        .rule(Rule::on("session/prompt").result(json!({ "stopReason": "end_turn" })))
        .rule(Rule::on("session/set_config_option").result(json!({
            "configOptions": offering("flash", Some(("medium", &["low", "medium"])), "yolo")
        })))
        .rule(Rule::on("session/set_config_option").once().result(json!({
            "configOptions": offering("flash", Some(("low", &["low", "medium"])), "default")
        })))
        .rule(Rule::on("session/new").result(json!({
            "sessionId": "acp-session",
            "configOptions": offering("pro", Some(("high", &["low", "high"])), "default"),
        })))
}

#[tokio::test]
async fn a_provider_in_shaman_jsonc_is_discovered_learned_and_remembered_with_its_mode_the_users() {
    let home = Home::new("acp-catalog-end-to-end");
    let fake = Fake::new();
    home.define(&fake, &switching_models(), json!({}));
    let running = home.run().await;

    let models = running.catalog_until(|models| models.len() == 2).await;
    assert_eq!(option_ids(model(&models, "pro")), ["thinking", "mode"]);
    assert_eq!(
        option_ids(model(&models, "flash")),
        ["mode"],
        "a Model the probe did not run is offered what belongs to the session"
    );
    let mode = &model(&models, "pro").options[1];
    assert_eq!(mode.role, ModelOptionRole::Mode);
    assert!(
        model(&models, "pro")
            .options_for_an_agent()
            .all(|option| option.id != mode.id),
        "an Agent is never offered the mode"
    );
    let probe = &fake.launches()[0];
    assert_eq!(
        crate::paths::canonical(probe["cwd"].as_str().unwrap()).unwrap(),
        crate::paths::canonical(running.data_dir.join("acp-probe").join(PROVIDER)).unwrap(),
        "the probe runs in the Provider's own directory in acp-probe under the data directory"
    );

    // The user chooses flash and its mode; the Turn applies both, and flash is learned whole.
    let session = running
        .begin(&home, selecting("flash", vec![("mode", "yolo")]), None)
        .await;
    running.settled_turns(session, 1).await;
    let sets: Vec<Value> = fake
        .received("session/set_config_option")
        .into_iter()
        .map(|line| json!([line["params"]["configId"], line["params"]["value"]]))
        .collect();
    assert_eq!(
        sets,
        [json!(["model", "flash"]), json!(["mode", "yolo"])],
        "the user's mode reaches the Provider, after the model"
    );
    let models = running
        .catalog_until(|models| option_ids(model(models, "flash")).contains(&"thinking"))
        .await;
    assert_eq!(option_ids(model(&models, "pro")), ["thinking", "mode"]);
    assert_eq!(option_ids(model(&models, "flash")), ["thinking", "mode"]);
    running.stop().await;

    // What was learned is remembered: a probe running pro again leaves flash's efforts known.
    let running = home.run().await;
    let models = running.catalog_until(|models| models.len() == 2).await;
    assert_eq!(
        option_ids(model(&models, "flash")),
        ["thinking", "mode"],
        "flash keeps what it was taught in the last run"
    );
    running.stop().await;
}

/// A Peer held to any Posture Ceiling chooses no Mode of an ACP Provider's,
/// since some relax what it asks permission for; and of a Model the catalog
/// does not list, whose options cannot be told from one, it chooses none at
/// all (ADR-0107).
#[tokio::test]
async fn a_peer_held_to_a_ceiling_chooses_no_mode_of_an_acp_provider() {
    let home = Home::new("acp-peer-mode");
    let fake = Fake::new();
    home.define(&fake, &switching_models(), json!({}));
    let running = home.run().await;
    running.catalog_until(|models| models.len() == 2).await;
    // One this Server has not enrolled is held to the lowest ceiling.
    let peer = "a peer's fingerprint";
    let begin = async |selection, peer| {
        running
            .server
            .operations()
            .begin_session(
                CreateSessionRequest {
                    session_id: None,
                    preparation_id: None,
                    agent_selection: Some(selection),
                    execution_directory: ExecutionDirectory {
                        path: home.workspace().to_owned(),
                    },
                    prompt: prompt("Begin."),
                    approval_posture: None,
                    linked_issues: Vec::new(),
                    linked_pull_requests: Vec::new(),
                },
                peer,
            )
            .await
    };

    for selection in [
        selecting("flash", vec![("mode", "yolo")]),
        selecting("flash", vec![("mode", "default")]),
        selecting("unlisted", vec![("anything", "yolo")]),
    ] {
        let refused = begin(selection.clone(), Some(peer)).await;
        assert!(
            matches!(
                &refused,
                Err(crate::server::operations::PromptRefusal::PastCeiling(past))
                    if past.ceiling == crate::protocol::PostureCeiling::Ask
            ),
            "{selection:?}: {refused:?}"
        );
    }
    assert!(
        begin(selecting("flash", Vec::new()), Some(peer))
            .await
            .is_ok(),
        "one naming no Mode is begun, under the Provider's own"
    );
    assert!(
        begin(selecting("flash", vec![("mode", "yolo")]), None)
            .await
            .is_ok(),
        "and the user here chooses any"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_provider_naming_no_model_for_a_moment_leaves_the_remembered_models_alone() {
    let home = Home::new("acp-transient-empty-end-to-end");
    let fake = Fake::new();
    home.define(&fake, &switching_models(), json!({}));
    let running = home.run().await;
    running.catalog_until(|models| models.len() == 2).await;
    running.stop().await;

    // As agy may while it starts, the Provider names no Model now.
    let quiet = Fake::new();
    home.define(&quiet, &Script::acp(json!({})), json!({}));
    let running = home.run().await;
    timeout(DEADLINE, async {
        while quiet.received("session/new").is_empty() {
            let _ = running.client.list_models().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the Provider is asked again");
    let models = running.catalog_until(|_| true).await;
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(
        ids,
        ["pro", "flash"],
        "no stand-in replaces the Models remembered"
    );
    running.stop().await;

    // A Provider that never named any is offered under the stand-in.
    let fresh = Home::new("acp-stand-in-end-to-end");
    let fake = Fake::new();
    fresh.define(&fake, &Script::acp(json!({})), json!({}));
    let running = fresh.run().await;
    let models = running.catalog_until(|models| !models.is_empty()).await;
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id.as_str(), "default");
    assert!(matches!(models[0].options.as_slice(), []));
    running.stop().await;
}

/// A Provider every Turn of which asks permission to run `command` under `id`, and ends once
/// Shaman answers.
fn asking(id: &str, command: &str) -> Script {
    let call = format!("call-{id}");
    Script::acp(json!({ "sessionCapabilities": { "close": {} } }))
        .rule(
            Rule::on("session/prompt")
                .send(json!({
                    "jsonrpc": "2.0", "method": "session/update",
                    "params": { "sessionId": "acp-session", "update": {
                        "sessionUpdate": "tool_call", "toolCallId": call, "kind": "execute",
                        "title": "Run it", "rawInput": { "command": command }
                    }}
                }))
                .send(json!({
                    "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
                    "params": {
                        "sessionId": "acp-session",
                        "toolCall": { "toolCallId": call },
                        "options": [
                            { "optionId": "always", "name": "Always", "kind": "allow_always" },
                            { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                            { "optionId": "no", "name": "Reject", "kind": "reject_once" }
                        ]
                    }
                }))
                .hold(),
        )
        .rule(Rule::on_reply(id).answer_held("session/prompt", json!({ "stopReason": "end_turn" })))
        .rule(
            Rule::on("session/cancel")
                .answer_held("session/prompt", json!({ "stopReason": "cancelled" })),
        )
}

/// Every answer Shaman gave the fake's request `id`, in order.
fn answers(fake: &Fake, id: &str) -> Vec<Value> {
    fake.logged()
        .into_iter()
        .filter(|line| line["id"] == id && line.get("method").is_none())
        .map(|line| line["result"]["outcome"].clone())
        .collect()
}

fn selected(option: &str) -> Value {
    json!({ "outcome": "selected", "optionId": option })
}

async fn answered(fake: &Fake, id: &str, count: usize) -> Vec<Value> {
    timeout(DEADLINE, async {
        loop {
            let answers = answers(fake, id);
            if answers.len() >= count {
                return answers;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Shaman answers in time")
}

#[tokio::test]
async fn every_decision_answers_a_permission_request_once_and_accept_for_session_keeps_asking_away()
{
    let home = Home::new("acp-decisions-end-to-end");
    let fake = Fake::new();
    home.define(
        &fake,
        &asking("perm", "git status"),
        json!({ "permissions": "ask" }),
    );
    let running = home.run().await;
    let session = running
        .begin(&home, selecting("default", Vec::new()), None)
        .await;

    // Accept allows once.
    let approval = running.pending_approval(session).await;
    running.decide(session, approval, Decision::Accept).await;
    running.settled_turns(session, 1).await;
    assert_eq!(answered(&fake, "perm", 1).await, [selected("yes")]);

    // Decline rejects once.
    running.admit(session).await;
    let approval = running.pending_approval(session).await;
    running.decide(session, approval, Decision::Decline).await;
    running.settled_turns(session, 2).await;
    assert_eq!(answered(&fake, "perm", 2).await[1], selected("no"));

    // Accept for the session allows once, and the same executable from then on without asking.
    running.admit(session).await;
    let approval = running.pending_approval(session).await;
    running
        .decide(session, approval, Decision::AcceptForSession)
        .await;
    running.settled_turns(session, 3).await;
    running.admit(session).await;
    let snapshot = running.settled_turns(session, 4).await;
    assert_eq!(
        answered(&fake, "perm", 4).await[2..],
        [selected("yes"), selected("yes")]
    );
    assert_eq!(
        approvals(&snapshot).len(),
        3,
        "the fourth request raised nothing: {:?}",
        approvals(&snapshot)
    );
    running.stop().await;

    // Decline and interrupt rejects once and stops the Turn.
    let home = Home::new("acp-decline-interrupt-end-to-end");
    let fake = Fake::new();
    home.define(&fake, &asking("perm", "rm -rf build"), json!({}));
    let running = home.run().await;
    let session = running
        .begin(&home, selecting("default", Vec::new()), None)
        .await;
    let approval = running.pending_approval(session).await;
    running
        .decide(session, approval, Decision::DeclineAndInterrupt)
        .await;
    let snapshot = running.settled_turns(session, 1).await;
    assert_eq!(answered(&fake, "perm", 1).await, [selected("no")]);
    assert_eq!(snapshot.turns[0].status, TurnStatus::Interrupted);
    assert_eq!(fake.received("session/cancel").len(), 1);
    running.stop().await;
}

#[tokio::test]
async fn each_posture_meets_permission_requests_as_it_says_and_a_change_applies_at_once() {
    let home = Home::new("acp-postures-end-to-end");
    let fake = Fake::new();
    home.define(
        &fake,
        &asking("perm", "make"),
        json!({ "permissions": "dontAsk" }),
    );
    let running = home.run().await;
    let session = running
        .begin(&home, selecting("default", Vec::new()), None)
        .await;

    let snapshot = running.settled_turns(session, 1).await;
    assert_eq!(
        answered(&fake, "perm", 1).await,
        [selected("no")],
        "dontAsk declines"
    );
    assert!(approvals(&snapshot).is_empty(), "and raises nothing");

    running
        .client
        .update_approval_posture(
            session,
            crate::protocol::UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Acp {
                    provider_id: ProviderId::new(PROVIDER),
                    permissions: AcpPermissions::AllowAll,
                }),
            },
        )
        .await
        .expect("change the Session's posture");
    running.admit(session).await;
    let snapshot = running.settled_turns(session, 2).await;
    assert_eq!(
        answered(&fake, "perm", 2).await[1],
        selected("yes"),
        "allowAll allows once"
    );
    assert!(approvals(&snapshot).is_empty());

    running
        .client
        .update_approval_posture(
            session,
            crate::protocol::UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Acp {
                    provider_id: ProviderId::new(PROVIDER),
                    permissions: AcpPermissions::Ask,
                }),
            },
        )
        .await
        .expect("change the Session's posture");
    running.admit(session).await;
    let approval = running.pending_approval(session).await;
    running.decide(session, approval, Decision::Accept).await;
    running.settled_turns(session, 3).await;
    assert_eq!(
        answered(&fake, "perm", 3).await[2],
        selected("yes"),
        "ask asks"
    );
    running.stop().await;
}

/// A Session's Title follows its Provider: an ACP Provider names no Model of its own for
/// Errands, so its Title Errand runs at the Model it defaults to, on a process and session of
/// its own that the Session's Provider never shares.
#[tokio::test]
async fn a_sessions_title_is_derived_by_an_errand_on_its_acp_provider() {
    let home = Home::new("acp-title-errand-end-to-end");
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "delete": {} } })).rule(
        Rule::on("session/prompt")
            .send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": "acp-session", "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {
                        "type": "text",
                        "text": "{\"title\": \"Fix the flaky seam\", \"icon\": \"md-bug\"}"
                    }
                } }
            }))
            .result(json!({ "stopReason": "end_turn" })),
    );
    home.define_with(&fake, &script, json!({}), json!({}));
    let running = home.run().await;

    let session = running
        .begin(&home, selecting("default", Vec::new()), None)
        .await;
    let snapshot = running
        .read_until(session, |snapshot| snapshot.title == "Fix the flaky seam")
        .await;

    assert_eq!(snapshot.icon.as_deref(), Some("md-bug"));
    let prompts = fake.received("session/prompt");
    assert!(
        prompts.iter().any(|prompt| {
            prompt["params"]["prompt"][0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("JSON Schema"))
        }),
        "the Errand was sent its shape: {prompts:#?}"
    );
    assert!(
        fake.launches().len() >= 2,
        "the Errand ran on a process of its own"
    );
    assert!(!fake.received("session/delete").is_empty());
    running.stop().await;
}

/// Asks the Server `running` for a Move of `session` to `path`, as a Client's `/move` does.
async fn ask_to_move(running: &Running, session: SessionId, path: &Path) -> reqwest::Response {
    let descriptor = running.server.descriptor();
    crate::managed_client::loopback_http_client()
        .post(format!(
            "{}/v1/sessions/{session}/move",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .json(&crate::protocol::MoveSessionRequest {
            destination: crate::protocol::MoveDestination::Directory {
                path: path.to_owned(),
            },
        })
        .send()
        .await
        .expect("send the Move")
}

/// A Session on an ACP Provider never Moves, since ACP keeps a session in the directory it
/// opened in: the user's `/move` is refused while its Provider is hosted, and still once it no
/// longer is, so the Session cannot be stranded should the Provider come back.
#[tokio::test]
async fn a_session_on_an_acp_provider_is_refused_a_move_hosted_or_not() {
    let home = Home::new("acp-move-refused");
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(Rule::on("session/prompt").result(json!({ "stopReason": "end_turn" })));
    home.define(&fake, &script, json!({}));
    let there = home.workspace().join("there");
    std::fs::create_dir(&there).expect("create a directory");
    let running = home.run().await;
    let session = running
        .begin(&home, selecting("default", Vec::new()), None)
        .await;
    running.settled_turns(session, 1).await;

    let response = ask_to_move(&running, session, &there).await;

    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let refusal: Value = response.json().await.expect("decode the refusal");
    assert_eq!(refusal["code"], "move_unsupported", "{refusal}");
    assert_eq!(
        refusal["message"],
        "fake cannot move a session to another directory, so the session stays where it is."
    );
    running.stop().await;

    // The Provider taken out of `shaman.jsonc`, the Server starts hosting none.
    std::fs::write(
        home.config
            .path()
            .join(crate::settings::PRIMARY_CONFIG_FILE),
        r#"{ "derivation": { "errand": "off" } }"#,
    )
    .expect("write shaman.jsonc");
    let running = home.run().await;

    let response = ask_to_move(&running, session, &there).await;

    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let refusal: Value = response.json().await.expect("decode the refusal");
    assert_eq!(refusal["code"], "move_unsupported", "{refusal}");
    assert!(
        refusal["message"]
            .as_str()
            .is_some_and(|message| message.contains("is no longer hosted here")),
        "{refusal}"
    );
    let snapshot = running.read_until(session, |_| true).await;
    assert_eq!(
        crate::paths::canonical(&snapshot.session.execution_directory.path).unwrap(),
        crate::paths::canonical(home.workspace()).unwrap()
    );
    running.stop().await;
}

/// A Title Errand pinned to a Selection naming the Provider's `mode` runs without it, the mode
/// being the user's alone, while the rest of the pin applies.
#[tokio::test]
async fn a_pinned_errand_selection_runs_on_an_acp_provider_without_its_mode() {
    let home = Home::new("acp-pinned-errand-mode");
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "delete": {} } }))
        .rule(
            Rule::on("session/prompt")
                .send(json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": { "sessionId": "acp-session", "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {
                            "type": "text",
                            "text": "{\"title\": \"Pinned and plain\", \"icon\": \"md-bug\"}"
                        }
                    } }
                }))
                .result(json!({ "stopReason": "end_turn" })),
        )
        .rule(Rule::on("session/set_config_option").result(json!({
            "configOptions": offering("pro", Some(("low", &["low", "high"])), "default")
        })))
        .rule(Rule::on("session/new").result(json!({
            "sessionId": "acp-session",
            "configOptions": offering("pro", Some(("high", &["low", "high"])), "default"),
        })));
    home.define_with(
        &fake,
        &script,
        json!({}),
        json!({ "derivation": { "errand": {
            "provider": PROVIDER,
            "model": "pro",
            "options": [
                { "id": "thinking", "value": { "type": "select", "choice": "low" } },
                { "id": "mode", "value": { "type": "select", "choice": "yolo" } },
            ],
        } } }),
    );
    let running = home.run().await;

    // Named as the catalog has it, which once discovered refuses a Selection of
    // `pro` that says nothing of its effort.
    let session = running
        .begin(&home, selecting("pro", vec![("thinking", "high")]), None)
        .await;
    running
        .read_until(session, |snapshot| snapshot.title == "Pinned and plain")
        .await;

    let sets = fake
        .received("session/set_config_option")
        .into_iter()
        .map(|line| {
            (
                line["params"]["configId"].clone(),
                line["params"]["value"].clone(),
            )
        })
        .collect::<Vec<_>>();
    assert!(
        sets.contains(&(json!("thinking"), json!("low"))),
        "the pin's effort applies: {sets:?}"
    );
    assert!(
        !sets.iter().any(|(id, _)| id == "mode"),
        "no mode is set: {sets:?}"
    );
    running.stop().await;
}

/// An ACP Provider's form-mode `elicitation/create` surfaces as a live Questionnaire in the
/// Session's Transcript, accepts an Answer through the Client API, delivers `{ action: "accept",
/// content }` back to the Provider, and settles as Answered when the Turn completes.
#[tokio::test]
async fn an_acp_form_elicitation_surfaces_as_a_questionnaire_and_settles_through_the_client() {
    let home = Home::new("acp-elicitation-questionnaire");
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(Rule::on("session/prompt").once().hold().send(json!({
            "jsonrpc": "2.0",
            "id": "elicit-srv-1",
            "method": "elicitation/create",
            "params": {
                "sessionId": "acp-session",
                "toolCallId": "call-ask",
                "mode": "form",
                "message": "The agent has a question.",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "q1": {
                            "type": "string",
                            "title": "Favorite color?",
                            "oneOf": [
                                { "const": "1", "title": "(Recommended) Red" },
                                { "const": "2", "title": "Blue" }
                            ]
                        },
                        "q1_other": {
                            "type": "string",
                            "title": "Other",
                            "description": "Optional free-form answer to: Favorite color?"
                        }
                    }
                }
            }
        })))
        .rule(
            Rule::on_reply("elicit-srv-1")
                .answer_held("session/prompt", json!({ "stopReason": "end_turn" })),
        );
    home.define(&fake, &script, json!({}));
    let running = home.run().await;

    let session = running
        .begin(&home, selecting("default", Vec::new()), None)
        .await;
    let snapshot = running
        .read_until(session, |snapshot| {
            snapshot.activities.iter().any(|activity| {
                matches!(
                    activity,
                    Activity::Questionnaire {
                        outcome: crate::protocol::QuestionnaireOutcome::Pending,
                        ..
                    }
                )
            })
        })
        .await;
    let questionnaire_id = snapshot
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Questionnaire {
                questionnaire,
                outcome: crate::protocol::QuestionnaireOutcome::Pending,
                ..
            } => {
                assert_eq!(questionnaire.questions.len(), 1);
                assert_eq!(questionnaire.questions[0].text, "Favorite color?");
                assert!(questionnaire.questions[0].freeform);
                Some(questionnaire.id)
            }
            _ => None,
        })
        .expect("pending Questionnaire activity is present");

    timeout(
        DEADLINE,
        running.client.submit_questionnaire(
            session,
            questionnaire_id,
            crate::protocol::QuestionnaireSubmission::Answer {
                answer: crate::protocol::Answer {
                    questions: vec![crate::protocol::QuestionAnswer::Selected {
                        choices: vec!["1".to_owned()],
                    }],
                },
            },
        ),
    )
    .await
    .expect("submission finishes in time")
    .expect("submission succeeds");

    let reply = fake
        .wait_for("Shaman's elicitation reply", |line| {
            line["id"] == "elicit-srv-1" && line.get("method").is_none()
        })
        .await;
    assert_eq!(
        reply["result"],
        json!({ "action": "accept", "content": { "q1": "1" } })
    );

    let settled = running
        .read_until(session, |snapshot| {
            snapshot
                .turns
                .last()
                .is_some_and(|turn| turn.status == TurnStatus::Completed)
                && snapshot.activities.iter().any(|activity| {
                    matches!(
                        activity,
                        Activity::Questionnaire {
                            questionnaire,
                            outcome: crate::protocol::QuestionnaireOutcome::Answered,
                            ..
                        } if questionnaire.id == questionnaire_id
                    )
                })
        })
        .await;
    assert!(settled.activities.iter().any(|activity| {
        matches!(
            activity,
            Activity::Questionnaire {
                questionnaire,
                outcome: crate::protocol::QuestionnaireOutcome::Answered,
                answer: Some(answer),
                ..
            } if questionnaire.id == questionnaire_id
                && answer.questions
                    == vec![crate::protocol::QuestionAnswer::Selected {
                        choices: vec!["1".to_owned()],
                    }]
        )
    }));
    running.stop().await;
}
