//! The ACP client and its process lifecycle, against a scripted ACP Provider run as a real
//! subprocess ([`super::fake_provider`]).

use std::time::Instant;

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::time::{Duration, timeout};

use super::{
    AcpProvider, AcpRuntime,
    fake_provider::{Fake, PROBE_VAR, Rule, Script},
    transport::{AcpIncoming, AcpTransport},
    wire::{METHOD_NOT_FOUND, RESOURCE_NOT_FOUND, RestoreSessionParams, SessionUpdate},
};
use crate::{
    protocol::{ProviderId, ProviderSource, ProviderUnavailability, SessionId, TurnId},
    provider::{
        ProviderError, ProviderEvent, ProviderEventStream, ProviderInput, ProviderInterruption,
        ProviderPrompt, ProviderResumeState, ProviderRuntime, ProviderSession,
        ProviderSessionConnection, ProviderSessionRequest, ProviderTurnInput,
        harness::ProcessRegistry,
    },
};

/// Longer than any step a passing test waits on; bounds only a failure.
pub(super) const DEADLINE: Duration = Duration::from_secs(10);
/// The bound injected for each RPC timeout a test exercises.
pub(super) const SHORT: Duration = Duration::from_millis(100);

pub(super) const NAME: &str = "Fake ACP";

pub(super) fn provider(fake: &Fake, script: &Script) -> AcpProvider {
    let (program, args, env) = fake.invocation(script);
    AcpProvider::new(
        ProviderId::new("fake-acp"),
        ProviderSource::Manual,
        NAME,
        program,
    )
    .with_args(args)
    .with_env(env.into_iter().chain([(
        PROBE_VAR.into(),
        // Literal, as a Config Document's `acp.env` is: nothing is interpolated.
        "literal ${HOME}".into(),
    )]))
}

pub(super) fn runtime(fake: &Fake, script: &Script) -> AcpRuntime {
    AcpRuntime::new(provider(fake, script))
        .with_initialize_timeout(DEADLINE)
        .with_control_timeout(DEADLINE)
        .with_interrupt_timeout(SHORT)
        .with_shutdown_cancel_timeout(SHORT)
        .with_close_timeouts(SHORT, SHORT)
        .with_process_exit_grace(Duration::from_millis(500))
}

/// A Shaman Session's Execution Directory, and the Session every start a test makes of it is
/// for.
pub(super) struct Workspace {
    directory: tempfile::TempDir,
    pub(super) session_id: SessionId,
}

impl Workspace {
    pub(super) fn new() -> Self {
        Self {
            directory: tempfile::tempdir().expect("create a workspace"),
            session_id: SessionId::new(),
        }
    }

    pub(super) fn path(&self) -> std::path::PathBuf {
        crate::paths::canonical(self.directory.path()).expect("canonicalize the workspace")
    }

    pub(super) fn cwd(&self) -> String {
        self.path().to_str().expect("a UTF-8 workspace").to_owned()
    }

    /// A Resume State naming the Provider's session `stored-session`, opened here, which it
    /// can carry into a fresh process.
    pub(super) fn resumable(&self) -> ProviderResumeState {
        ProviderResumeState::new(json!({
            "acp_session_id": "stored-session",
            "cwd": self.cwd(),
            "resumable": true,
        }))
    }

    /// A start carrying on the session [`Self::resumable`] names.
    pub(super) fn resumed(&self) -> ProviderSessionRequest {
        self.request(Some(self.resumable()))
    }

    pub(super) fn request(
        &self,
        resume_state: Option<ProviderResumeState>,
    ) -> ProviderSessionRequest {
        ProviderSessionRequest {
            session_id: Some(self.session_id),
            execution_directory: self.path(),
            resume_state,
            approval_posture: None,
            broker: None,
        }
    }
}

pub(super) struct Opened {
    pub(super) session: std::sync::Arc<dyn ProviderSession>,
    pub(super) events: ProviderEventStream,
    pub(super) resume_state: Value,
}

pub(super) async fn open(runtime: &AcpRuntime, request: ProviderSessionRequest) -> Opened {
    let connection = timeout(DEADLINE, runtime.start_session(request))
        .await
        .expect("the Session starts in time")
        .expect("the Session starts");
    opened(connection)
}

fn opened(connection: ProviderSessionConnection) -> Opened {
    let (_, resume_state, session, events) = connection.into_parts();
    Opened {
        session,
        events,
        resume_state: resume_state.expect("a Resume State").into_payload(),
    }
}

pub(super) async fn start_failure(
    runtime: &AcpRuntime,
    request: ProviderSessionRequest,
) -> ProviderError {
    match timeout(DEADLINE, runtime.start_session(request))
        .await
        .expect("the start ends in time")
    {
        Ok(_) => panic!("the Session was refused"),
        Err(error) => error,
    }
}

pub(super) fn turn(text: &str) -> ProviderTurnInput {
    ProviderTurnInput {
        turn_id: TurnId::new(),
        input: ProviderInput::from_prompt(ProviderPrompt::plain(text)),
        selection: super::default_selection(&ProviderId::new("fake-acp")),
        approval_posture: None,
    }
}

pub(super) async fn next_event(
    events: &mut ProviderEventStream,
) -> Option<Result<ProviderEvent, ProviderError>> {
    timeout(DEADLINE, events.next())
        .await
        .expect("an event arrives in time")
        .map(|event| event.map(|event| event.event))
}

/// Fails if the Turn settles in the moment a Provider that has already ended it leaves for that.
pub(super) async fn assert_nothing_settles(opened: &mut Opened) {
    let settled = timeout(Duration::from_millis(100), async {
        while let Some(event) = opened.events.next().await {
            if let Ok(event) = event
                && matches!(
                    event.event,
                    ProviderEvent::TurnCompleted
                        | ProviderEvent::TurnFailed { .. }
                        | ProviderEvent::TurnInterrupted
                )
            {
                return event.event;
            }
        }
        panic!("the Session ended");
    })
    .await;
    assert!(settled.is_err(), "the Turn settled: {settled:?}");
}

pub(super) fn update(update: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": "acp-session", "update": update }
    })
}

pub(super) fn message_chunk(text: &str) -> Value {
    update(json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": text }
    }))
}

pub(super) fn end_turn() -> Value {
    json!({ "stopReason": "end_turn" })
}

// --- handshake and launch -----------------------------------------------------------------------

#[tokio::test]
async fn a_session_launches_in_its_execution_directory_and_opens_with_shamans_handshake() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }));
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();

    let opened = open(&runtime, workspace.request(None)).await;

    let launches = fake.launches();
    assert_eq!(launches.len(), 1);
    assert_eq!(
        crate::paths::canonical(launches[0]["cwd"].as_str().unwrap()).unwrap(),
        workspace.path(),
        "the process starts in the Execution Directory"
    );
    assert_eq!(
        launches[0]["probe"], "literal ${HOME}",
        "the Provider's environment is set literally"
    );
    assert_eq!(
        launches[0]["inherited"],
        json!(std::env::var("CARGO_MANIFEST_DIR").ok()),
        "over the environment it inherits from the Server"
    );
    let initialize = &fake.received("initialize")[0];
    assert_eq!(initialize["jsonrpc"], "2.0");
    assert_eq!(initialize["params"]["protocolVersion"], 1);
    assert_eq!(initialize["params"]["clientInfo"]["name"], "shaman");
    assert_eq!(
        initialize["params"]["clientCapabilities"],
        json!({
            "elicitation": { "form": {} },
            "session": { "compaction": {}, "configOptions": { "boolean": {} }, "notices": {} }
        })
    );
    let new = &fake.received("session/new")[0];
    assert_eq!(
        new["params"],
        json!({ "cwd": workspace.cwd(), "mcpServers": [] })
    );
    assert_eq!(
        opened.resume_state,
        json!({ "acp_session_id": "acp-session", "cwd": workspace.cwd(), "resumable": true })
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_provider_speaking_a_newer_protocol_is_unavailable_until_shaman_is_updated() {
    let fake = Fake::new();
    let script = Script::default().rule(
        Rule::on("initialize").result(json!({ "protocolVersion": 2, "agentCapabilities": {} })),
    );

    let error = start_failure(&runtime(&fake, &script), Workspace::new().request(None)).await;

    assert_eq!(
        error.unavailability_with_fix(),
        Some((ProviderUnavailability::IncompatibleVersion, "update Shaman"))
    );
    assert_reader_never_reads_version_or_floor(&error);
    assert!(fake.received("session/new").is_empty());
}

#[tokio::test]
async fn a_provider_speaking_an_older_protocol_is_unavailable_until_it_is_updated() {
    let fake = Fake::new();
    let script = Script::default().rule(
        Rule::on("initialize").result(json!({ "protocolVersion": 0, "agentCapabilities": {} })),
    );

    let error = start_failure(&runtime(&fake, &script), Workspace::new().request(None)).await;

    assert_eq!(
        error.unavailability_with_fix(),
        Some((
            ProviderUnavailability::IncompatibleVersion,
            "update Fake ACP"
        ))
    );
    assert_reader_never_reads_version_or_floor(&error);
}

fn assert_reader_never_reads_version_or_floor(error: &ProviderError) {
    let (_, fix) = error.unavailability_with_fix().unwrap();
    for read in [error.to_string(), fix.to_owned()] {
        let lower = read.to_lowercase();
        assert!(
            !lower.contains("version") && !lower.contains("floor"),
            "{read}"
        );
    }
}

#[tokio::test]
async fn a_provider_that_will_not_let_shaman_in_is_not_signed_in() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/new").error(-32000, "Authentication required"));

    let error = start_failure(&runtime(&fake, &script), Workspace::new().request(None)).await;

    assert_eq!(
        error.unavailability(),
        Some(ProviderUnavailability::NotSignedIn)
    );
}

#[tokio::test]
async fn a_provider_that_never_answers_the_handshake_fails_within_its_bound() {
    let fake = Fake::new();
    let script = Script::default().rule(Rule::on("initialize").hold());
    let runtime = runtime(&fake, &script).with_initialize_timeout(SHORT);

    let started = Instant::now();
    let error = start_failure(&runtime, Workspace::new().request(None)).await;

    assert!(started.elapsed() < DEADLINE);
    assert!(
        error
            .to_string()
            .contains("did not answer `initialize` in time"),
        "{error}"
    );
}

// --- transport tolerance ------------------------------------------------------------------------

#[tokio::test]
async fn noise_unknown_notifications_and_unknown_updates_leave_the_turn_running() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .preamble(json!("Starting fake provider v0.0.0…"))
        .preamble(json!("{ not json"))
        .preamble(json!(42))
        .rule(
            Rule::on("session/prompt")
                .send(json!("progress: 50%"))
                .send(json!({ "jsonrpc": "2.0", "method": "_vendor/telemetry", "params": {} }))
                .send(update(
                    json!({ "sessionUpdate": "hologram_update", "beam": 1 }),
                ))
                .send(update(
                    json!({ "sessionUpdate": "tool_call", "toolCallId": 42 }),
                ))
                .send(json!({ "jsonrpc": "2.0", "result": {} }))
                .result(end_turn()),
        );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    opened
        .session
        .start_turn(turn("Go."))
        .await
        .expect("the Turn starts");

    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::TurnCompleted
    );
    let prompt = &fake.received("session/prompt")[0];
    assert_eq!(
        prompt["params"],
        json!({ "sessionId": "acp-session", "prompt": [{ "type": "text", "text": "Go." }] })
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn requests_shaman_never_offered_are_refused_not_found_and_the_session_runs_on() {
    let fake = Fake::new();
    let request = |id: &str, method: &str| json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": { "sessionId": "acp-session" } });
    let script = Script::acp(json!({})).rule(
        Rule::on("session/prompt")
            .send(request("fs-1", "fs/read_text_file"))
            .send(request("fs-2", "fs/write_text_file"))
            .send(request("term-1", "terminal/create"))
            .send(json!({ "jsonrpc": "2.0", "id": 7, "method": "_vendor/whatever" }))
            .result(end_turn()),
    );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    opened.session.start_turn(turn("Go.")).await.unwrap();

    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::TurnCompleted
    );
    for id in [json!("fs-1"), json!("fs-2"), json!("term-1"), json!(7)] {
        let answer = fake
            .wait_for("Shaman's answer", |line| {
                line["id"] == id && line.get("method").is_none()
            })
            .await;
        assert_eq!(answer["error"]["code"], METHOD_NOT_FOUND, "{answer}");
        assert_eq!(answer["jsonrpc"], "2.0");
    }
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_provider_that_exits_mid_turn_loses_the_session() {
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(Rule::on("session/prompt").hold().exit());
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    opened.session.start_turn(turn("Go.")).await.unwrap();

    let error = next_event(&mut opened.events)
        .await
        .expect("the end is reported")
        .expect_err("as a failure");
    assert!(error.is_session_lost(), "{error}");
    assert!(next_event(&mut opened.events).await.is_none());
}

// --- interrupt ----------------------------------------------------------------------------------

pub(super) fn permission_request(id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/request_permission",
        "params": {
            "sessionId": "acp-session",
            "toolCall": { "toolCallId": "call-1", "kind": "execute", "title": "rm -rf build" },
            "options": [
                { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                { "optionId": "no", "name": "Reject", "kind": "reject_once" }
            ]
        }
    })
}

#[tokio::test]
async fn an_interrupt_cancels_the_turn_and_answers_every_waiting_permission_cancelled() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(
            Rule::on("session/prompt")
                .send(permission_request("perm-1"))
                .send(permission_request("perm-2"))
                .hold(),
        )
        .rule(
            Rule::on("session/cancel")
                .answer_held("session/prompt", json!({ "stopReason": "cancelled" })),
        );
    let runtime = runtime(&fake, &script).with_interrupt_timeout(DEADLINE);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    // The first request opens the row of the call it first names, and both are waiting on the
    // user before the interrupt.
    assert!(matches!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::CommandStarted { .. }
    ));
    for _ in ["perm-1", "perm-2"] {
        assert!(
            matches!(
                next_event(&mut opened.events).await.unwrap().unwrap(),
                ProviderEvent::ApprovalRequested { .. }
            ),
            "each request the posture asks about is raised"
        );
    }

    let interruption = timeout(DEADLINE, opened.session.interrupt_turn())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(interruption, ProviderInterruption::Stopped);
    assert!(matches!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::CommandCompleted {
            status: crate::provider::ProviderCommandStatus::Interrupted,
            ..
        }
    ));
    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::TurnInterrupted
    );
    assert_eq!(
        fake.received("session/cancel")[0]["params"],
        json!({ "sessionId": "acp-session" })
    );
    for id in ["perm-1", "perm-2"] {
        let answer = fake
            .wait_for("the permission's answer", |line| line["id"] == id)
            .await;
        assert_eq!(
            answer["result"],
            json!({ "outcome": { "outcome": "cancelled" } })
        );
    }
    let logged = fake.logged();
    let cancel = logged
        .iter()
        .position(|line| line["method"] == "session/cancel")
        .unwrap();
    assert!(
        logged
            .iter()
            .position(|line| line["id"] == "perm-1")
            .unwrap()
            > cancel,
        "the permissions are answered as the cancel goes"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_turn_ignoring_its_cancel_settles_interrupted_and_its_process_is_ended() {
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(Rule::on("session/prompt").hold());
    let runtime = runtime(&fake, &script).with_process_exit_grace(DEADLINE * 6);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    fake.wait_for("the prompt", |line| line["method"] == "session/prompt")
        .await;

    let started = Instant::now();
    let interruption = timeout(DEADLINE, opened.session.interrupt_turn())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(interruption, ProviderInterruption::Stopped);
    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::TurnInterrupted
    );
    let lost = next_event(&mut opened.events)
        .await
        .expect("the process's end is reported")
        .expect_err("as the connection lost");
    assert!(lost.is_session_lost());
    assert!(
        started.elapsed() < DEADLINE,
        "the process is ended at the interrupt bound, not after its exit grace"
    );
    assert!(
        !fake
            .logged()
            .iter()
            .any(|line| line.get("stdin_closed").is_some()),
        "the process was ended, not let exit"
    );
}

#[tokio::test]
async fn an_interrupt_finding_no_turn_running_stops_nothing() {
    let fake = Fake::new();
    let script = Script::acp(json!({}));
    let runtime = runtime(&fake, &script);
    let opened = open(&runtime, Workspace::new().request(None)).await;

    let interruption = opened.session.interrupt_turn().await.unwrap();

    assert_eq!(interruption, ProviderInterruption::AlreadyEnded);
    assert!(fake.received("session/cancel").is_empty());
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_turn_cannot_be_steered() {
    let fake = Fake::new();
    let script = Script::acp(json!({}));
    let runtime = runtime(&fake, &script);
    let opened = open(&runtime, Workspace::new().request(None)).await;

    let refusal = opened
        .session
        .steer_turn(crate::provider::ProviderSteerInput {
            input: ProviderInput::from_prompt(ProviderPrompt::plain("And also.")),
        })
        .await
        .expect_err("steering is refused");

    assert_eq!(
        refusal.to_string(),
        "This provider does not support steering an active turn"
    );
    assert!(!runtime.supports_steer());
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_prompt_carrying_attachments_is_refused_rather_than_sent_without_them() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "promptCapabilities": { "image": false } }));
    let runtime = runtime(&fake, &script);
    let opened = open(&runtime, Workspace::new().request(None)).await;
    let mut input = turn("Look at [Image 1].");
    input
        .input
        .prompt
        .as_mut()
        .unwrap()
        .attachments
        .push(crate::provider::ProviderAttachment {
            label: "[Image 1]".to_owned(),
            mime_type: "image/png".to_owned(),
            bytes: vec![1, 2, 3],
        });

    let refusal = opened.session.start_turn(input).await.expect_err("refused");

    assert!(refusal.to_string().contains(NAME), "{refusal}");
    assert!(fake.received("session/prompt").is_empty());
    assert!(
        !runtime.supports_image_attachments(),
        "a Provider that takes no images is offered none"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

// --- graceful stop and idle shutdown ------------------------------------------------------------

#[tokio::test]
async fn a_stop_closes_the_providers_session_where_it_offers_that_then_lets_it_exit() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "close": {} } }));
    let runtime = runtime(&fake, &script);
    let opened = open(&runtime, Workspace::new().request(None)).await;

    timeout(DEADLINE, opened.session.shutdown())
        .await
        .unwrap()
        .expect("the Session stops");

    assert_eq!(
        fake.received("session/close")[0]["params"],
        json!({ "sessionId": "acp-session" })
    );
    let logged = fake.logged();
    let close = logged
        .iter()
        .position(|line| line["method"] == "session/close")
        .unwrap();
    let stdin_closed = logged
        .iter()
        .position(|line| line.get("stdin_closed").is_some())
        .expect("the Provider's stdin was closed for it to exit");
    assert!(close < stdin_closed);
}

#[tokio::test]
async fn a_stop_takes_a_session_the_provider_no_longer_has_for_one_already_closed() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "close": {} } }))
        .rule(Rule::on("session/close").error(RESOURCE_NOT_FOUND, "Session not found"));
    let runtime = runtime(&fake, &script);
    let opened = open(&runtime, Workspace::new().request(None)).await;

    timeout(DEADLINE, opened.session.shutdown())
        .await
        .unwrap()
        .expect("the Session stops");

    assert_eq!(fake.received("session/close").len(), 1);
}

#[tokio::test]
async fn a_stop_sends_no_close_a_provider_never_offered() {
    let fake = Fake::new();
    let script = Script::acp(json!({}));
    let runtime = runtime(&fake, &script);
    let opened = open(&runtime, Workspace::new().request(None)).await;

    opened.session.shutdown().await.expect("the Session stops");

    assert!(fake.received("session/close").is_empty());
    assert!(
        fake.logged()
            .iter()
            .any(|line| line.get("stdin_closed").is_some())
    );
}

#[tokio::test]
async fn a_close_left_unanswered_and_a_provider_ignoring_its_stdin_stop_within_their_bounds() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "close": {} } }))
        .rule(Rule::on("session/close").hold())
        .linger_after_eof();
    let runtime = runtime(&fake, &script).with_process_exit_grace(SHORT);
    let opened = open(&runtime, Workspace::new().request(None)).await;

    let started = Instant::now();
    timeout(DEADLINE, opened.session.shutdown())
        .await
        .expect("the stop ends within its bounds")
        .expect("the Session stops");

    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(fake.received("session/close").len(), 1);
}

#[tokio::test]
async fn a_stop_with_a_turn_running_cancels_it_first() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "close": {} } })).rule(
        Rule::on("session/prompt")
            .send(permission_request("perm-1"))
            .hold(),
    );
    let runtime = runtime(&fake, &script);
    let opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    fake.wait_for("the permission request's delivery", |line| {
        line["method"] == "session/prompt"
    })
    .await;

    timeout(DEADLINE, opened.session.shutdown())
        .await
        .unwrap()
        .expect("the Session stops");

    let logged = fake.logged();
    let at = |found: &dyn Fn(&Value) -> bool| logged.iter().position(found);
    let cancel = at(&|line| line["method"] == "session/cancel").expect("a cancel");
    let close = at(&|line| line["method"] == "session/close").expect("a close");
    assert!(cancel < close);
}

#[tokio::test]
async fn a_server_stopping_says_goodbye_to_every_session_its_runtime_started() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "close": {} } }))
        .rule(Rule::on("session/close").hold());
    let runtime = runtime(&fake, &script)
        .with_close_timeouts(DEADLINE, SHORT)
        .with_process_exit_grace(SHORT);
    let first = open(&runtime, Workspace::new().request(None)).await;
    let second = open(&runtime, Workspace::new().request(None)).await;

    let started = Instant::now();
    timeout(DEADLINE, runtime.shutdown())
        .await
        .expect("the runtime stops in a hurry")
        .expect("the runtime stops");

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "each close is bounded by the shutdown bound, not the ordinary one"
    );
    assert_eq!(fake.received("session/close").len(), 2);
    drop((first, second));
}

#[tokio::test]
async fn only_a_session_its_provider_can_carry_into_a_fresh_process_stops_when_idle() {
    for (capabilities, stops) in [
        (json!({ "loadSession": true }), true),
        (json!({ "sessionCapabilities": { "resume": {} } }), true),
        (json!({}), false),
        (
            json!({ "loadSession": false, "sessionCapabilities": { "resume": null } }),
            false,
        ),
    ] {
        let fake = Fake::new();
        let script = Script::acp(capabilities.clone());
        let runtime = runtime(&fake, &script);
        let opened = open(&runtime, Workspace::new().request(None)).await;

        assert_eq!(opened.session.can_stop_when_idle(), stops, "{capabilities}");
        assert_eq!(opened.resume_state["resumable"], stops);
        opened.session.shutdown().await.expect("the Session stops");
    }
}

// --- resume -------------------------------------------------------------------------------------

#[tokio::test]
async fn a_resumable_session_resumes_by_session_resume_where_the_provider_offers_it() {
    let fake = Fake::new();
    let script =
        Script::acp(json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } }));
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();

    let opened = open(&runtime, workspace.resumed()).await;

    assert_eq!(
        fake.received("session/resume")[0]["params"],
        json!({ "sessionId": "stored-session", "cwd": workspace.cwd(), "mcpServers": [] })
    );
    assert!(fake.received("session/load").is_empty());
    assert!(fake.received("session/new").is_empty());
    assert_eq!(opened.resume_state["acp_session_id"], "stored-session");
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_resume_the_provider_turns_out_not_to_have_falls_back_to_load() {
    let fake = Fake::new();
    let script =
        Script::acp(json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } })).rule(
            Rule::on("session/resume")
                .once()
                .error(METHOD_NOT_FOUND, "Method not found"),
        );
    let runtime = runtime(&fake, &script);

    let opened = open(&runtime, Workspace::new().resumed()).await;

    assert_eq!(fake.received("session/resume").len(), 1);
    assert_eq!(
        fake.received("session/load")[0]["params"]["sessionId"],
        "stored-session"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_provider_without_resume_loads_the_session() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }));
    let runtime = runtime(&fake, &script);

    let opened = open(&runtime, Workspace::new().resumed()).await;

    assert!(fake.received("session/resume").is_empty());
    assert_eq!(fake.received("session/load").len(), 1);
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_session_the_provider_no_longer_has_is_refused_never_begun_again_blank() {
    let fake = Fake::new();
    let script =
        Script::acp(json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } }))
            .rule(Rule::on("session/resume").error(RESOURCE_NOT_FOUND, "Session not found"));
    let runtime = runtime(&fake, &script);

    let error = start_failure(&runtime, Workspace::new().resumed()).await;

    assert!(
        error.to_string().contains("no longer holds this session"),
        "{error}"
    );
    assert!(
        fake.received("session/load").is_empty(),
        "a session the Provider says it lacks is not loaded either"
    );
    assert!(fake.received("session/new").is_empty());
}

#[tokio::test]
async fn a_session_its_provider_could_not_carry_is_refused_without_launching_anything() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }));
    let runtime = runtime(&fake, &script);
    let stored = ProviderResumeState::new(json!({
        "acp_session_id": "stored-session",
        "cwd": "/wherever",
        "resumable": false,
    }));

    let error = start_failure(&runtime, Workspace::new().request(Some(stored))).await;

    assert!(
        error.to_string().contains("no longer holds this session"),
        "{error}"
    );
    assert!(fake.launches().is_empty());
}

#[tokio::test]
async fn a_session_asked_to_carry_on_in_another_directory_is_refused_without_launching_anything() {
    let fake = Fake::new();
    let script =
        Script::acp(json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } }));
    let runtime = runtime(&fake, &script);
    let began = Workspace::new();
    let elsewhere = Workspace::new();

    let error = start_failure(&runtime, elsewhere.request(Some(began.resumable()))).await;

    let message = error.to_string();
    assert!(
        message.contains(&began.cwd()) && message.contains(&elsewhere.cwd()),
        "{message}"
    );
    assert!(message.contains("start a new session"), "{message}");
    assert!(fake.launches().is_empty());
}

#[tokio::test]
async fn a_provider_that_has_since_stopped_offering_a_way_back_is_refused() {
    let fake = Fake::new();
    let script = Script::acp(json!({}));
    let runtime = runtime(&fake, &script);

    let error = start_failure(&runtime, Workspace::new().resumed()).await;

    assert!(
        error.to_string().contains("no longer holds this session"),
        "{error}"
    );
    assert!(fake.received("session/new").is_empty());
}

/// Launches `script` and drains what reaches the Session's stream, the transport alone.
async fn transport_over(fake: &Fake, script: &Script) -> super::transport::AcpLaunch {
    let provider = provider(fake, script);
    AcpTransport::launch(&provider.harness(None), ProcessRegistry::new(NAME))
        .await
        .expect("launch the fake")
}

fn drain_updates(incoming: &mut tokio::sync::mpsc::UnboundedReceiver<AcpIncoming>) -> Vec<String> {
    let mut texts = Vec::new();
    while let Ok(incoming) = incoming.try_recv() {
        if let AcpIncoming::Update(notification) = incoming {
            match notification.update {
                SessionUpdate::AgentMessageChunk(chunk) => match chunk.content {
                    super::wire::ContentBlock::Text { text } => texts.push(text),
                    other => texts.push(format!("{other:?}")),
                },
                other => texts.push(other.tag().to_owned()),
            }
        }
    }
    texts
}

#[tokio::test]
async fn every_update_replayed_while_a_session_is_restored_is_passed_over() {
    for (method, fallback) in [
        ("session/resume", false),
        ("session/load", false),
        ("session/resume", true),
    ] {
        let fake = Fake::new();
        let mut script = Script::default()
            .rule(
                Rule::on("session/prompt")
                    .send(message_chunk("after"))
                    .result(end_turn()),
            )
            .rule(
                Rule::on("session/load")
                    .send(message_chunk("replayed by load"))
                    .send(update(
                        json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "title": "x" }),
                    ))
                    .result(json!({})),
            );
        script = if fallback {
            script.rule(
                Rule::on("session/resume")
                    .send(message_chunk("replayed by resume"))
                    .error(METHOD_NOT_FOUND, "Method not found"),
            )
        } else {
            script.rule(
                Rule::on("session/resume")
                    .send(message_chunk("replayed by resume"))
                    .result(json!({})),
            )
        };
        let mut launch = transport_over(&fake, &script).await;
        let params = RestoreSessionParams {
            session_id: "stored-session",
            cwd: "/wherever",
            mcp_servers: &[],
            system_prompt: None,
        };

        let restored = launch.transport.restore(method, &params, DEADLINE).await;
        if fallback {
            assert_eq!(restored.unwrap_err().code(), Some(METHOD_NOT_FOUND));
            launch
                .transport
                .restore("session/load", &params, DEADLINE)
                .await
                .expect("the load answers");
        } else {
            restored.expect("the restore answers");
        }
        launch
            .transport
            .request("session/prompt", &json!({}), Some(DEADLINE))
            .await
            .expect("the prompt answers");

        assert_eq!(
            drain_updates(&mut launch.incoming),
            vec!["after".to_owned()],
            "{method} (falling back: {fallback})"
        );
        launch.process.begin_shutdown();
        launch.transport.close().await;
    }
}

#[tokio::test]
async fn updates_reach_the_session_in_the_order_the_provider_sent_them() {
    let fake = Fake::new();
    let script = Script::default().rule(
        Rule::on("session/prompt")
            .send(message_chunk("one"))
            .send(update(json!({ "sessionUpdate": "mystery" })))
            .send(message_chunk("two"))
            .result(end_turn()),
    );
    let mut launch = transport_over(&fake, &script).await;

    launch
        .transport
        .request("session/prompt", &json!({}), Some(DEADLINE))
        .await
        .expect("the prompt answers");

    assert_eq!(
        drain_updates(&mut launch.incoming),
        vec!["one".to_owned(), "two".to_owned()],
        "an update of an unknown kind is passed over, the rest kept in order"
    );
    launch.process.begin_shutdown();
    launch.transport.close().await;
}

#[tokio::test]
async fn a_control_request_left_unanswered_fails_within_its_bound() {
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(Rule::on("session/new").hold());
    let runtime = runtime(&fake, &script).with_control_timeout(SHORT);

    let error = start_failure(&runtime, Workspace::new().request(None)).await;

    assert!(
        error
            .to_string()
            .contains("did not answer `session/new` in time"),
        "{error}"
    );
}

#[tokio::test]
async fn a_provider_naming_no_protocol_it_speaks_is_unavailable_until_it_is_updated() {
    for answer in [
        json!({ "agentCapabilities": {} }),
        json!({ "protocolVersion": "one" }),
    ] {
        let fake = Fake::new();
        let script = Script::default().rule(Rule::on("initialize").result(answer.clone()));

        let error = start_failure(&runtime(&fake, &script), Workspace::new().request(None)).await;

        assert_eq!(
            error.unavailability_with_fix(),
            Some((
                ProviderUnavailability::IncompatibleVersion,
                "update Fake ACP"
            )),
            "{answer}"
        );
        assert_reader_never_reads_version_or_floor(&error);
    }
}

#[test]
fn a_providers_environment_shows_its_names_and_never_its_values() {
    let provider = AcpProvider::new(
        ProviderId::new("fake-acp"),
        ProviderSource::Manual,
        NAME,
        "fake",
    )
    .with_env([("API_TOKEN", "hunter2-secret")]);

    let shown = format!("{provider:?} {:?}", provider.harness(None));

    assert!(shown.contains("API_TOKEN"), "{shown}");
    assert!(!shown.contains("hunter2-secret"), "{shown}");
}

#[tokio::test]
async fn a_stop_let_go_of_before_its_goodbye_ends_still_stops_the_providers_process() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "sessionCapabilities": { "close": {} } }))
        .rule(Rule::on("session/prompt").hold())
        .rule(Rule::on("session/close").hold())
        .linger_after_eof();
    // A goodbye far longer than the stop waiting on it: the Provider answers nothing.
    let runtime = runtime(&fake, &script)
        .with_interrupt_timeout(DEADLINE)
        .with_close_timeouts(DEADLINE, DEADLINE)
        .with_process_exit_grace(SHORT);
    let opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    fake.wait_for("the prompt", |line| line["method"] == "session/prompt")
        .await;

    let abandoned = timeout(SHORT, opened.session.shutdown()).await;
    drop(opened);

    assert!(abandoned.is_err(), "the stop is let go of mid-goodbye");
    let started = Instant::now();
    while !runtime.processes.is_idle() {
        assert!(
            started.elapsed() < DEADLINE,
            "the Provider's process outlived the stop let go of"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        fake.logged()
            .iter()
            .any(|line| line.get("stdin_closed").is_some()),
        "the process was asked to stop before it was ended"
    );
}

#[tokio::test]
async fn a_permission_asked_after_the_cancel_is_answered_cancelled_as_it_arrives() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/prompt").hold())
        .rule(Rule::on("session/cancel").send(permission_request("late")));
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    fake.wait_for("the prompt", |line| line["method"] == "session/prompt")
        .await;

    timeout(DEADLINE, opened.session.interrupt_turn())
        .await
        .unwrap()
        .unwrap();

    let answer = fake
        .wait_for("the late permission's answer", |line| line["id"] == "late")
        .await;
    assert_eq!(
        answer["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::TurnInterrupted
    );
}

#[tokio::test]
async fn an_interrupted_turn_settles_interrupted_whatever_its_prompt_answers() {
    let answers = [
        Rule::on("session/cancel").answer_held("session/prompt", end_turn()),
        Rule::on("session/cancel")
            .answer_held("session/prompt", json!({ "stopReason": "refusal" })),
    ];
    for answer in answers {
        let fake = Fake::new();
        let script = Script::acp(json!({}))
            .rule(Rule::on("session/prompt").hold())
            .rule(answer);
        let runtime = runtime(&fake, &script).with_interrupt_timeout(DEADLINE);
        let mut opened = open(&runtime, Workspace::new().request(None)).await;
        opened.session.start_turn(turn("Go.")).await.unwrap();
        fake.wait_for("the prompt", |line| line["method"] == "session/prompt")
            .await;

        timeout(DEADLINE, opened.session.interrupt_turn())
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            next_event(&mut opened.events).await.unwrap().unwrap(),
            ProviderEvent::TurnInterrupted
        );
        opened.session.shutdown().await.expect("the Session stops");
    }
}

#[tokio::test]
async fn an_interrupted_turn_whose_prompt_is_refused_settles_interrupted_too() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/prompt").hold())
        .rule(Rule::on("session/cancel").send(json!({
            "jsonrpc": "2.0", "id": 3, "error": { "code": -32603, "message": "aborted" }
        })));
    let runtime = runtime(&fake, &script).with_interrupt_timeout(DEADLINE);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    fake.wait_for("the prompt", |line| line["method"] == "session/prompt")
        .await;

    timeout(DEADLINE, opened.session.interrupt_turn())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::TurnInterrupted
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_load_of_a_session_the_provider_no_longer_has_is_refused() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(Rule::on("session/load").error(RESOURCE_NOT_FOUND, "Session not found"));
    let runtime = runtime(&fake, &script);

    let error = start_failure(&runtime, Workspace::new().resumed()).await;

    assert!(
        error.to_string().contains("no longer holds this session"),
        "{error}"
    );
    assert!(fake.received("session/new").is_empty());
}

#[tokio::test]
async fn a_restore_left_unanswered_fails_within_its_bound() {
    let fake = Fake::new();
    let script =
        Script::acp(json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } }))
            .rule(Rule::on("session/resume").hold());
    let runtime = runtime(&fake, &script).with_control_timeout(SHORT);

    let error = start_failure(&runtime, Workspace::new().resumed()).await;

    assert!(
        error
            .to_string()
            .contains("did not answer `session/resume` in time"),
        "{error}"
    );
    assert!(
        fake.received("session/load").is_empty(),
        "only a resume the Provider says it lacks falls back to a load"
    );
    assert!(fake.received("session/new").is_empty());
}
