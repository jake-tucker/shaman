//! A Peer working with the Sessions of a Serving Server, held to its Posture
//! Ceiling there (ADR-0107): what it asks for past that is refused, saying
//! how far it may go; what it leaves to the Server is held to it; and a
//! Session already past it does no work for the Peer until it is lowered,
//! while everything else the Peer may do with it goes on.

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use shaman::protocol::{
    AgentId, AgentIdentity, AgentSelection, Answer, Approval, ApprovalId, ApprovalPosture,
    ApprovalPostureApplication, ApprovalSubject, ClaudePermissionMode, ModelDescriptor, ModelId,
    ModelOptionChoice, ModelOptionChoiceId, ModelOptionDescriptor, ModelOptionId, ModelOptionKind,
    ModelOptionRole, ModelOptionSelection, ModelOptionValue, PostureCeiling, PromptDelivery,
    PromptId, PromptStatus, ProviderId, Question, QuestionAnswer, Questionnaire, QuestionnaireId,
    QuestionnaireSubmission, SessionApprovalPosture, SessionError, SessionErrorCode, SessionId,
    SessionSnapshot, SettingMutation, TurnStatus,
};
use shaman::provider::ProviderEvent;
use shaman::server::ServerTimings;
use tokio::time::timeout;

use crate::support::PROGRESS_DEADLINE;
use crate::support::broker::McpClient;
use crate::support::paired_servers::{HostedServer, PairedServers, REMOTE, claude_models};
use crate::support::provider::ControlledProviderSession;

use ClaudePermissionMode::{AcceptEdits, Auto, BypassPermissions, DontAsk};

fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

fn haiku() -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("haiku"),
        options: Vec::new(),
    }
}

/// A Session to begin in the Serving Server's own workspace, by whoever asks.
fn beginning(paired: &PairedServers) -> Value {
    json!({
        "agent_selection": haiku(),
        "execution_directory": { "path": paired.serving.workspace() },
        "prompt": prompt("Look around."),
    })
}

fn prompt(text: &str) -> Value {
    json!({ "id": PromptId::new(), "text": text, "skill_invocations": [], "attachments": [] })
}

/// The Peer asking `method` `path` of the Serving Server.
async fn ask(
    paired: &PairedServers,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> reqwest::Response {
    paired.peer.ask_remote(REMOTE, method, path, body).await
}

/// The Peer asking `path` of `session_id`.
async fn ask_of(
    paired: &PairedServers,
    session_id: SessionId,
    path: &str,
    body: &Value,
) -> reqwest::Response {
    ask(
        paired,
        Method::POST,
        &format!("/v1/sessions/{session_id}{path}"),
        Some(body),
    )
    .await
}

/// `answer` refused for going past `ceiling`, as the wire says it.
async fn refused_past(answer: reqwest::Response, ceiling: &str) {
    assert_eq!(answer.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        answer.headers()["x-shaman-error-code"],
        "peer_posture_ceiling_exceeded"
    );
    let raw: Value = answer.json().await.expect("a refusal is a Session error");
    assert_eq!(raw["code"], json!("peer_posture_ceiling_exceeded"));
    assert_eq!(raw["posture_ceiling"], json!(ceiling));
    let refusal: SessionError = serde_json::from_value(raw).unwrap();
    assert_eq!(refusal.code, SessionErrorCode::PeerPostureCeilingExceeded);
    assert!(
        refusal.message.contains(ceiling),
        "a Client that says nothing of it itself says the limit all the same: {}",
        refusal.message
    );
}

async fn begun(answer: reqwest::Response) -> SessionSnapshot {
    assert_eq!(answer.status(), StatusCode::CREATED);
    answer.json().await.expect("decode the Session")
}

async fn read(server: &HostedServer, session_id: SessionId) -> SessionSnapshot {
    let answer = server
        .ask(Method::GET, &format!("/v1/sessions/{session_id}"), None)
        .await;
    assert_eq!(answer.status(), StatusCode::OK);
    answer.json().await.expect("decode the Session")
}

async fn read_until(
    server: &HostedServer,
    session_id: SessionId,
    what: &str,
    settled: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = read(server, session_id).await;
            if settled(&snapshot) {
                return snapshot;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"))
}

fn held(snapshot: &SessionSnapshot) -> SessionApprovalPosture {
    snapshot
        .session
        .approval_posture
        .clone()
        .expect("it holds a posture")
}

/// The next Session's Provider on the Serving Server, its first Turn taken
/// up, and the posture that was handed it.
async fn at_work(paired: &mut PairedServers) -> (ControlledProviderSession, ApprovalPosture) {
    let mut session = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
        .await
        .expect("the Provider is asked to start")
        .succeed(AgentIdentity {
            agent: AgentId::new("claude-agent"),
            selection: haiku(),
        });
    let turn = timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("its Prompt reaches the Provider");
    let posture = turn.approval_posture().cloned().expect("under a posture");
    turn.succeed();
    (session, posture)
}

/// A Session of the Serving Server's own user, at work pinned at `mode`.
async fn users_own(
    paired: &mut PairedServers,
    mode: ClaudePermissionMode,
) -> (SessionId, ControlledProviderSession) {
    let mut request = beginning(paired);
    request["approval_posture"] = json!(claude(mode));
    let own = begun(
        paired
            .serving
            .ask(Method::POST, "/v1/sessions", Some(&request))
            .await,
    )
    .await;
    let (provider, posture) = at_work(paired).await;
    assert_eq!(posture, claude(mode));
    (own.session.id, provider)
}

async fn setting(paired: &PairedServers, mode: ClaudePermissionMode) {
    paired
        .serving
        .mutate_setting(SettingMutation::ProviderClaudePermissionMode { value: Some(mode) })
        .await;
}

#[tokio::test]
async fn a_peer_begins_no_session_past_its_ceiling_and_one_it_leaves_to_the_server_is_held_there() {
    let mut paired = PairedServers::start("peer-ceiling-begin", ServerTimings::default()).await;
    paired.hold(PostureCeiling::Routine).await;

    let mut explicit = beginning(&paired);
    explicit["approval_posture"] = json!(claude(DontAsk));
    refused_past(
        ask(&paired, Method::POST, "/v1/sessions", Some(&explicit)).await,
        "routine",
    )
    .await;
    let listed: Value = paired
        .serving
        .ask(Method::GET, "/v1/sessions", None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(listed, json!([]), "nothing is begun");
    assert!(paired.serving.provider.try_next_start().is_none());

    // The most it may have, asked for by name.
    explicit["approval_posture"] = json!(claude(Auto));
    begun(ask(&paired, Method::POST, "/v1/sessions", Some(&explicit)).await).await;
    let (_explicit, posture) = at_work(&mut paired).await;
    assert_eq!(posture, claude(Auto));

    // The Server's own Setting past it, left to the Server.
    setting(&paired, BypassPermissions).await;
    let request = beginning(&paired);
    let snapshot = begun(ask(&paired, Method::POST, "/v1/sessions", Some(&request)).await).await;
    let session_id = snapshot.session.id;
    let expected = (claude(AcceptEdits), true, false);
    let reading =
        |posture: SessionApprovalPosture| (posture.value, posture.pinned, posture.clamped);
    assert_eq!(reading(held(&snapshot)), expected);
    let (_provider, posture) = at_work(&mut paired).await;
    assert_eq!(posture, claude(AcceptEdits));
    let retried = ask(&paired, Method::POST, "/v1/sessions", Some(&request)).await;
    assert_eq!(retried.status(), StatusCode::OK, "a retry finds it begun");

    for mode in [DontAsk, BypassPermissions] {
        setting(&paired, mode).await;
        assert_eq!(
            reading(held(&read(&paired.serving, session_id).await)),
            expected,
            "a change of the Setting lifts it no further"
        );
    }
    paired.shutdown().await;
}

#[tokio::test]
async fn a_session_past_a_peers_ceiling_does_nothing_for_it_but_what_asks_no_work() {
    let mut paired = PairedServers::start("peer-ceiling-above", ServerTimings::default()).await;
    let (session_id, mut provider) = users_own(&mut paired, BypassPermissions).await;
    // Queued while the Peer still might.
    let queued = prompt("And then the tests.");
    let admitted = ask_of(
        &paired,
        session_id,
        "/prompts",
        &json!({ "prompt": queued, "delivery": "queue" }),
    )
    .await;
    assert_eq!(admitted.status(), StatusCode::CREATED);
    let queued_path = format!("/prompts/{}", queued["id"].as_str().unwrap());

    paired.hold(PostureCeiling::Contained).await;
    for delivery in ["steer", "queue"] {
        refused_past(
            ask_of(
                &paired,
                session_id,
                "/prompts",
                &json!({ "prompt": prompt("Do this too."), "delivery": delivery }),
            )
            .await,
            "contained",
        )
        .await;
    }
    refused_past(
        ask_of(
            &paired,
            session_id,
            &format!("{queued_path}/promote"),
            &json!({}),
        )
        .await,
        "contained",
    )
    .await;
    for posture in [Some(claude(BypassPermissions)), None] {
        setting(&paired, BypassPermissions).await;
        refused_past(
            ask_of(
                &paired,
                session_id,
                "/approval-posture",
                &json!({ "posture": posture }),
            )
            .await,
            "contained",
        )
        .await;
    }
    let after = read(&paired.serving, session_id).await;
    assert_eq!(
        held(&after).value,
        claude(BypassPermissions),
        "left as it is"
    );
    assert_eq!(after.prompts.len(), 2);
    assert_eq!(after.prompts[1].delivery, PromptDelivery::Queue);

    // What asks no work of it goes on.
    let seen = ask(
        &paired,
        Method::GET,
        &format!("/v1/sessions/{session_id}"),
        None,
    )
    .await;
    assert_eq!(seen.status(), StatusCode::OK);
    let approval = Approval {
        id: ApprovalId::new(),
        subject: ApprovalSubject::OtherTool {
            name: "deploy".to_owned(),
            input: json!({}),
        },
        reason: None,
    };
    provider
        .emit_and_wait_until_observed(ProviderEvent::ApprovalRequested {
            approval: approval.clone(),
            tool_activity_id: None,
        })
        .await;
    let decided = ask_of(
        &paired,
        session_id,
        &format!("/approvals/{}/decision", approval.id),
        &json!("decline"),
    )
    .await;
    assert!(decided.status().is_success(), "{}", decided.status());
    let cancelled = ask_of(
        &paired,
        session_id,
        &format!("{queued_path}/cancel"),
        &json!({}),
    )
    .await;
    assert_eq!(cancelled.status(), StatusCode::OK);
    let nothing = json!({});
    let (interrupted, ()) =
        tokio::join!(ask_of(&paired, session_id, "/interrupt", &nothing), async {
            timeout(PROGRESS_DEADLINE, provider.next_interrupt())
                .await
                .expect("the interrupt reaches the Provider")
                .succeed();
        });
    assert!(interrupted.status().is_success());
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    let stopped = read_until(&paired.serving, session_id, "its Turn ends", |snapshot| {
        snapshot.turns[0].status == TurnStatus::Interrupted
    })
    .await;
    assert_eq!(stopped.prompts[1].status, PromptStatus::Cancelled);

    // Idle, it is compacted for the Peer no more than it is prompted: that
    // is a Turn too, on instructions of the Peer's own.
    refused_past(
        ask_of(&paired, session_id, "/compact", &json!({})).await,
        "contained",
    )
    .await;

    // Lowered, as far as the ceiling or further, it works for the Peer again.
    let lowered = ask_of(
        &paired,
        session_id,
        "/approval-posture",
        &json!({ "posture": claude(DontAsk) }),
    )
    .await;
    assert_eq!(lowered.status(), StatusCode::OK);
    let admitted = ask_of(
        &paired,
        session_id,
        "/prompts",
        &json!({ "prompt": prompt("Now this."), "delivery": "steer" }),
    )
    .await;
    assert_eq!(admitted.status(), StatusCode::CREATED);
    let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the Prompt reaches the Provider");
    assert_eq!(turn.approval_posture(), Some(&claude(DontAsk)));
    turn.succeed();
    paired.shutdown().await;
}

/// A Provider that takes a lower posture only from its next Turn, as Codex
/// does, works on under the one before: lowering the Session gives the Peer no
/// way into that Turn, and what it sends once that is over runs under the
/// lower one.
#[tokio::test]
async fn a_peer_joins_no_turn_still_running_past_the_ceiling_it_lowered_the_session_to() {
    let mut paired = PairedServers::start("peer-ceiling-under-way", ServerTimings::default()).await;
    let (session_id, mut provider) = users_own(&mut paired, BypassPermissions).await;
    let queued = prompt("And then the tests.");
    let admitted = ask_of(
        &paired,
        session_id,
        "/prompts",
        &json!({ "prompt": queued, "delivery": "queue" }),
    )
    .await;
    assert_eq!(admitted.status(), StatusCode::CREATED);
    paired.hold(PostureCeiling::Contained).await;

    provider.gate_posture_updates();
    let lower = json!({ "posture": claude(DontAsk) });
    let (lowered, ()) = tokio::join!(
        ask_of(&paired, session_id, "/approval-posture", &lower),
        async {
            timeout(PROGRESS_DEADLINE, provider.next_posture_update())
                .await
                .expect("its Provider is told")
                .next_turn();
        }
    );
    assert_eq!(lowered.status(), StatusCode::OK);
    let send = |delivery: &str| json!({ "prompt": prompt("Do this too."), "delivery": delivery });
    for delivery in ["steer", "queue"] {
        refused_past(
            ask_of(&paired, session_id, "/prompts", &send(delivery)).await,
            "contained",
        )
        .await;
    }
    refused_past(
        ask_of(
            &paired,
            session_id,
            &format!("/prompts/{}/promote", queued["id"].as_str().unwrap()),
            &json!({}),
        )
        .await,
        "contained",
    )
    .await;

    // What was queued behind it begins a Turn of its own, under the lower
    // posture, and that one the Peer may join.
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the queued Prompt begins a Turn");
    assert_eq!(turn.approval_posture(), Some(&claude(DontAsk)));
    turn.succeed();
    read_until(&paired.serving, session_id, "it works again", |snapshot| {
        snapshot.turns.len() == 2
            && held(snapshot).application == ApprovalPostureApplication::Applied
    })
    .await;
    let steered = ask_of(&paired, session_id, "/prompts", &send("steer")).await;
    assert_eq!(steered.status(), StatusCode::CREATED);
    paired.shutdown().await;
}

/// The Server's own user is held to nothing, whatever any Peer of theirs is,
/// nor is another Peer held to more than its own ceiling.
#[tokio::test]
async fn a_ceiling_holds_its_own_peer_and_no_one_else() {
    let mut paired = PairedServers::start("peer-ceiling-others", ServerTimings::default()).await;
    let (other, _) = paired
        .another_peer("peer-ceiling-others", ServerTimings::default())
        .await;
    let (session_id, _provider) = users_own(&mut paired, BypassPermissions).await;
    paired.hold(PostureCeiling::Ask).await;

    let path = format!("/v1/sessions/{session_id}/prompts");
    let sent = || json!({ "prompt": prompt("Carry on."), "delivery": "queue" });
    refused_past(
        ask(&paired, Method::POST, &path, Some(&sent())).await,
        "ask",
    )
    .await;
    let from_other = other
        .ask_remote(REMOTE, Method::POST, &path, Some(&sent()))
        .await;
    assert_eq!(from_other.status(), StatusCode::CREATED);
    let from_user = paired.serving.ask(Method::POST, &path, Some(&sent())).await;
    assert_eq!(from_user.status(), StatusCode::CREATED);
    other.shutdown().await;
    paired.shutdown().await;
}

/// The next Session's Agent on the Serving Server, its first Turn taken up, as
/// the MCP client it is of that Server's Broker.
async fn on_broker(paired: &mut PairedServers) -> (ControlledProviderSession, McpClient) {
    let start = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
        .await
        .expect("the Provider is asked to start");
    let handoff = start.broker().cloned().expect("it is handed the Broker");
    let mut session = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: haiku(),
    });
    timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("its Prompt reaches the Provider")
        .succeed();
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;
    (session, client)
}

/// A Sidekick carries on what it is told, and sends Prompts of its own to any
/// Session here: one a Peer has written to sends none past that Peer's
/// ceiling, before a restart or after, where one only the user here has
/// written to sends what it likes.
#[tokio::test]
async fn a_peer_has_no_sidekick_here_prompt_a_session_past_its_ceiling_for_it() {
    let mut paired = PairedServers::start("peer-ceiling-sidekick", ServerTimings::default()).await;
    paired.hold(PostureCeiling::Routine).await;
    let (above, _above_provider) = users_own(&mut paired, BypassPermissions).await;
    let resolved: Value = ask(&paired, Method::POST, "/v1/workspaces/sidekick", None)
        .await
        .json()
        .await
        .expect("decode the Sidekick Workspace");
    let mut request = beginning(&paired);
    request["execution_directory"] = resolved["execution_directory"].clone();
    request["approval_posture"] = json!(claude(AcceptEdits));
    let peers = begun(ask(&paired, Method::POST, "/v1/sessions", Some(&request)).await).await;
    let (_peers_provider, mut peers_sidekick) = on_broker(&mut paired).await;
    request["prompt"] = prompt("Plan the week.");
    let users = begun(
        paired
            .serving
            .ask(Method::POST, "/v1/sessions", Some(&request))
            .await,
    )
    .await;
    let (users_provider, mut users_sidekick) = on_broker(&mut paired).await;

    let send = || json!({ "session_id": above, "prompt": "Push it.", "delivery": "queue" });
    let refused = peers_sidekick.refusal("send_prompt", send()).await;
    assert!(
        refused.contains("above `routine`") && refused.contains("nothing was sent"),
        "{refused}"
    );
    assert_eq!(read(&paired.serving, above).await.prompts.len(), 1);
    let sent = users_sidekick.call_tool("send_prompt", send()).await;
    assert_ne!(sent["isError"], json!(true), "{sent}");
    assert_eq!(read(&paired.serving, above).await.prompts.len(), 2);

    // Until the Peer writes to that one too, an Answer as good as a Prompt.
    let questionnaire = Questionnaire {
        id: QuestionnaireId::new(),
        questions: vec![Question {
            id: "next".to_owned(),
            title: None,
            text: "What next?".to_owned(),
            choices: Vec::new(),
            multiple: false,
            freeform: true,
            combine_freeform: false,
            secret: false,
            required: true,
        }],
    };
    users_provider
        .emit_and_wait_until_observed(ProviderEvent::QuestionnaireRequested {
            questionnaire: questionnaire.clone(),
        })
        .await;
    let answered = ask_of(
        &paired,
        users.session.id,
        &format!("/questionnaires/{}", questionnaire.id),
        &json!(QuestionnaireSubmission::Answer {
            answer: Answer {
                questions: vec![QuestionAnswer::Freeform {
                    text: "Have the other session push it.".to_owned(),
                }],
            },
        }),
    )
    .await;
    assert!(answered.status().is_success(), "{}", answered.status());
    users_sidekick.refusal("send_prompt", send()).await;

    paired.serving = paired.serving.restart().await;
    let again = paired
        .serving
        .ask(
            Method::POST,
            &format!("/v1/sessions/{}/prompts", peers.session.id),
            Some(&json!({ "prompt": prompt("Where were we?"), "delivery": "steer" })),
        )
        .await;
    assert_eq!(again.status(), StatusCode::CREATED);
    let (_resumed, mut peers_sidekick) = on_broker(&mut paired).await;
    peers_sidekick.refusal("send_prompt", send()).await;

    // Within the ceiling it sends as it ever did.
    let lowered = paired
        .serving
        .ask(
            Method::POST,
            &format!("/v1/sessions/{above}/approval-posture"),
            Some(&json!({ "posture": claude(AcceptEdits) })),
        )
        .await;
    assert_eq!(lowered.status(), StatusCode::OK);
    let sent = peers_sidekick.call_tool("send_prompt", send()).await;
    assert_ne!(sent["isError"], json!(true), "{sent}");

    // Removing every Peer frees nothing one of them said.
    let removed = paired
        .serving
        .ask(Method::DELETE, "/v1/pairing/peers", None)
        .await;
    assert!(removed.status().is_success(), "{}", removed.status());
    let refused = peers_sidekick.refusal("send_prompt", send()).await;
    assert!(refused.contains("above `ask`"), "{refused}");
    paired.shutdown().await;
}

/// Pairing with this Server gives a Peer no way through it to one it paired
/// with itself (ADR-0105), nor has a Sidekick here for its messenger: the
/// Server one on would judge the Sidekick's Prompt by this Server's Grant
/// there. What the Sidekick spawns there runs as it does itself, and goes on.
#[tokio::test]
async fn a_peer_has_no_sidekick_here_prompt_a_session_one_server_on() {
    const ATTIC: &str = "attic";
    let mut paired = PairedServers::start("peer-ceiling-transit", ServerTimings::default()).await;
    paired.hold(PostureCeiling::Routine).await;
    let mut attic =
        HostedServer::start("peer-ceiling-transit-attic", ServerTimings::default()).await;
    attic.serve().await;
    paired.serving.pair_with(&attic, ATTIC).await;
    let mut there = beginning(&paired);
    there["execution_directory"] = json!({ "path": attic.workspace() });
    there["approval_posture"] = json!(claude(BypassPermissions));
    let above = begun(attic.ask(Method::POST, "/v1/sessions", Some(&there)).await)
        .await
        .session
        .id;

    let resolved: Value = ask(&paired, Method::POST, "/v1/workspaces/sidekick", None)
        .await
        .json()
        .await
        .expect("decode the Sidekick Workspace");
    let mut request = beginning(&paired);
    request["execution_directory"] = resolved["execution_directory"].clone();
    request["approval_posture"] = json!(claude(AcceptEdits));
    begun(ask(&paired, Method::POST, "/v1/sessions", Some(&request)).await).await;
    let (_peers_provider, mut peers_sidekick) = on_broker(&mut paired).await;
    request["prompt"] = prompt("Plan the week.");
    begun(
        paired
            .serving
            .ask(Method::POST, "/v1/sessions", Some(&request))
            .await,
    )
    .await;
    let (_users_provider, mut users_sidekick) = on_broker(&mut paired).await;

    let send = || {
        json!({
            "session_id": above, "origin": ATTIC, "prompt": "Push it.", "delivery": "queue",
        })
    };
    let refused = peers_sidekick.refusal("send_prompt", send()).await;
    assert!(
        refused.contains("another server") && refused.contains("`routine`"),
        "{refused}"
    );
    assert_eq!(read(&attic, above).await.prompts.len(), 1);
    let sent = users_sidekick.call_tool("send_prompt", send()).await;
    assert_ne!(sent["isError"], json!(true), "{sent}");
    assert_eq!(read(&attic, above).await.prompts.len(), 2);

    let spawned = peers_sidekick
        .call_tool(
            "spawn_subagent",
            json!({
                "provider": "claude",
                "model": "haiku",
                "name": "Reader",
                "description": "Read the tests",
                "prompt": "Read the tests.",
                "origin": ATTIC,
                "directory": attic.workspace(),
            }),
        )
        .await;
    assert_ne!(spawned["isError"], json!(true), "{spawned}");
    let spawned: SessionId =
        serde_json::from_value(spawned["structuredContent"]["session_id"].clone()).unwrap();
    assert_eq!(
        held(&read(&attic, spawned).await).value,
        claude(AcceptEdits),
        "it runs no further than the Sidekick does"
    );

    // Held to nothing, the Peer's Sidekick is as the user's.
    paired.hold(PostureCeiling::Unrestricted).await;
    let sent = peers_sidekick.call_tool("send_prompt", send()).await;
    assert_ne!(sent["isError"], json!(true), "{sent}");
    attic.shutdown().await;
    paired.shutdown().await;
}

/// The Claude double's Models, Haiku offering a Mode as an ACP Provider may.
fn with_a_mode() -> Vec<ModelDescriptor> {
    let mut models = claude_models();
    models[1].options.push(ModelOptionDescriptor {
        id: ModelOptionId::new("approval_mode"),
        label: "Mode".to_owned(),
        description: None,
        role: ModelOptionRole::Mode,
        kind: ModelOptionKind::Select {
            choices: ["default", "yolo"]
                .map(|id| ModelOptionChoice {
                    id: ModelOptionChoiceId::new(id),
                    label: id.to_owned(),
                    description: None,
                    availability: shaman::protocol::ModelAvailability::Available,
                })
                .to_vec(),
            default: ModelOptionChoiceId::new("default"),
        },
    });
    models
}

/// Some values of a Mode relax what a Provider asks permission for, whatever
/// the Session's posture says, so a Peer held to anything chooses none: not
/// for a Session it begins or has, nor for the next the user here begins; and
/// the one the user here last chose is not handed it with the Landing.
#[tokio::test]
async fn a_peer_held_to_a_ceiling_chooses_no_mode_and_is_handed_none() {
    let mut paired = PairedServers::start_hosting(
        "peer-ceiling-mode",
        ServerTimings::default(),
        (ProviderId::new("claude"), with_a_mode()),
    )
    .await;
    timeout(PROGRESS_DEADLINE, async {
        // Until its Models are known, none of them is told from another.
        while paired
            .serving
            .ask(Method::GET, "/v1/models", None)
            .await
            .json::<Value>()
            .await
            .unwrap()["providers"][0]["models"]
            .as_array()
            .is_none_or(Vec::is_empty)
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the Models are discovered");
    let yolo = AgentSelection {
        options: vec![ModelOptionSelection {
            id: ModelOptionId::new("approval_mode"),
            value: ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new("yolo"),
            },
        }],
        ..haiku()
    };
    let landing = async |server: &HostedServer| {
        server
            .ask(Method::GET, "/health", None)
            .await
            .json::<Value>()
            .await
            .unwrap()["landing_agent_selection"]
            .clone()
    };
    let chosen = paired
        .serving
        .ask(
            Method::PUT,
            "/v1/landing-agent-selection",
            Some(&json!(yolo)),
        )
        .await;
    assert_eq!(chosen.status(), StatusCode::OK);
    paired.hold(PostureCeiling::Contained).await;

    let mut explicit = beginning(&paired);
    explicit["agent_selection"] = json!(yolo);
    refused_past(
        ask(&paired, Method::POST, "/v1/sessions", Some(&explicit)).await,
        "contained",
    )
    .await;
    refused_past(
        ask(
            &paired,
            Method::PUT,
            "/v1/landing-agent-selection",
            Some(&json!(yolo)),
        )
        .await,
        "contained",
    )
    .await;

    let mut left = beginning(&paired);
    left.as_object_mut().unwrap().remove("agent_selection");
    let snapshot = begun(ask(&paired, Method::POST, "/v1/sessions", Some(&left)).await).await;
    assert_eq!(snapshot.session.agent_selection, Some(haiku()));
    at_work(&mut paired).await;
    assert_eq!(
        landing(&paired.serving).await,
        json!(yolo),
        "what the user here chose is theirs still"
    );
    let choose = |selection: &AgentSelection| {
        json!({
            "operation_id": shaman::protocol::AgentSelectionOperationId::new(),
            "selection": selection,
        })
    };
    let session_id = snapshot.session.id;
    refused_past(
        ask_of(&paired, session_id, "/agent-selection", &choose(&yolo)).await,
        "contained",
    )
    .await;
    let without = ask_of(&paired, session_id, "/agent-selection", &choose(&haiku())).await;
    assert_eq!(without.status(), StatusCode::OK);

    paired.hold(PostureCeiling::Unrestricted).await;
    let allowed = ask_of(&paired, session_id, "/agent-selection", &choose(&yolo)).await;
    assert_eq!(allowed.status(), StatusCode::OK);
    paired.shutdown().await;
}
