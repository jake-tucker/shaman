//! What an ACP Provider asks permission for, end to end against a scripted ACP Provider run as a
//! real subprocess: how each posture meets it, how each Decision answers it, and what accepting
//! for the session allows afterwards (ADR 0093).

use serde_json::{Value, json};
use tokio::time::timeout;

use super::{
    AcpRuntime,
    fake_provider::{Fake, Rule, Script},
    tests::{
        DEADLINE, Opened, Workspace, assert_nothing_settles, end_turn, next_event, open, runtime,
        update,
    },
};
use crate::{
    protocol::{
        AcpPermissions, Approval, ApprovalPosture, ApprovalSubject, CopilotPermissions, Decision,
        ProviderId, TurnId,
    },
    provider::{
        ProviderActivityId, ProviderEvent, ProviderInput, ProviderPostureApplication,
        ProviderPrompt, ProviderResumeState, ProviderTurnInput,
    },
};

fn posture(permissions: AcpPermissions) -> ApprovalPosture {
    ApprovalPosture::Acp {
        provider_id: ProviderId::new("fake-acp"),
        permissions,
    }
}

fn turn_under(posture: Option<ApprovalPosture>) -> ProviderTurnInput {
    ProviderTurnInput {
        turn_id: TurnId::new(),
        input: ProviderInput::from_prompt(ProviderPrompt::plain("Go.")),
        selection: super::default_selection(&ProviderId::new("fake-acp")),
        approval_posture: posture,
    }
}

fn once_options() -> Value {
    json!([
        { "optionId": "always", "name": "Always allow", "kind": "allow_always" },
        { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
        { "optionId": "never", "name": "Never allow", "kind": "reject_always" },
        { "optionId": "no", "name": "Reject", "kind": "reject_once" }
    ])
}

/// A `session/request_permission` under `id` for `tool_call`, answerable by `options`.
fn asking(id: &str, tool_call: Value, options: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/request_permission",
        "params": { "sessionId": "acp-session", "toolCall": tool_call, "options": options }
    })
}

/// A request to run `command`, the call opened by a `tool_call` ahead of it and named in the
/// request by its ID alone.
fn asking_to_run(id: &str, call: &str, command: &str) -> [Value; 2] {
    [
        update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call,
            "kind": "execute",
            "title": format!("Run {command}"),
            "rawInput": { "command": command },
        })),
        asking(id, json!({ "toolCallId": call }), once_options()),
    ]
}

/// A Turn whose prompt sends `lines` and waits, answered once Shaman answers `last`.
fn prompting(lines: impl IntoIterator<Item = Value>, last: &str) -> [Rule; 2] {
    let mut prompt = Rule::on("session/prompt").once().hold();
    for line in lines {
        prompt = prompt.send(line);
    }
    [
        prompt,
        Rule::on_reply(last).answer_held("session/prompt", end_turn()),
    ]
}

fn script(turns: Vec<[Rule; 2]>) -> Script {
    // Each rule goes ahead of those before it, so the first Turn's is added last.
    turns
        .into_iter()
        .rev()
        .flatten()
        .fold(Script::acp(json!({ "loadSession": true })), Script::rule)
}

/// Every event up to the next Approval raised, answering it.
async fn next_approval(opened: &mut Opened) -> (Approval, Option<ProviderActivityId>) {
    loop {
        match next_event(&mut opened.events)
            .await
            .expect("an Approval is raised before the stream ends")
            .expect("an Approval is raised without losing the Session")
        {
            ProviderEvent::ApprovalRequested {
                approval,
                tool_activity_id,
            } => return (approval, tool_activity_id),
            event @ (ProviderEvent::TurnCompleted
            | ProviderEvent::TurnFailed { .. }
            | ProviderEvent::TurnInterrupted) => panic!("the Turn settled first: {event:?}"),
            _ => {}
        }
    }
}

/// Every event up to the one settling the Turn, answering whether an Approval was raised.
async fn settles_raising(opened: &mut Opened) -> (ProviderEvent, bool) {
    let mut raised = false;
    loop {
        match next_event(&mut opened.events).await.unwrap().unwrap() {
            ProviderEvent::ApprovalRequested { .. } => raised = true,
            event @ (ProviderEvent::TurnCompleted
            | ProviderEvent::TurnFailed { .. }
            | ProviderEvent::TurnInterrupted) => return (event, raised),
            _ => {}
        }
    }
}

/// How Shaman answered the fake's request `id`.
async fn answer_to(fake: &Fake, id: &str) -> Value {
    fake.wait_for("Shaman's answer", |line| {
        line["id"] == id && line.get("method").is_none()
    })
    .await["result"]["outcome"]
        .clone()
}

fn selected(option: &str) -> Value {
    json!({ "outcome": "selected", "optionId": option })
}

async fn decide(opened: &Opened, approval: &Approval, decision: Decision) {
    timeout(
        DEADLINE,
        opened.session.submit_decision(approval.id, decision),
    )
    .await
    .expect("the Decision is delivered in time")
    .expect("the Decision is delivered")
    .finish()
    .await
    .expect("what follows the Decision succeeds");
}

#[tokio::test]
async fn under_ask_a_request_is_raised_for_its_tool_call_and_accept_allows_it_once() {
    let fake = Fake::new();
    let runtime = runtime(
        &fake,
        &script(vec![prompting(
            asking_to_run("perm-1", "call-1", "cargo test"),
            "perm-1",
        )]),
    );
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();

    let (approval, row) = next_approval(&mut opened).await;

    let ApprovalSubject::Command { command, .. } = &approval.subject else {
        panic!("a command is asked about: {approval:?}");
    };
    assert_eq!(
        command, "cargo test",
        "the request's tool call is read with what its updates said"
    );
    assert_eq!(approval.reason.as_deref(), Some("Run cargo test"));
    assert_eq!(row, Some(ProviderActivityId::new("call-1")));
    assert!(
        fake.logged()
            .iter()
            .all(|line| line["id"] != "perm-1" || line.get("method").is_some()),
        "nothing answers it before the user decides"
    );
    decide(&opened, &approval, Decision::Accept).await;
    assert_eq!(
        answer_to(&fake, "perm-1").await,
        selected("yes"),
        "never an allow_always"
    );
    assert_eq!(
        settles_raising(&mut opened).await,
        (ProviderEvent::TurnCompleted, false)
    );
    opened.session.shutdown().await.expect("the Session stops");
}

/// A request that is the first the Provider says of its call opens the call's row from its
/// `toolCall`, ahead of the Approval it raises, which gates that row.
#[tokio::test]
async fn a_request_first_naming_its_call_opens_the_row_its_approval_gates() {
    let fake = Fake::new();
    let request = asking(
        "perm-1",
        json!({
            "toolCallId": "call-1", "kind": "execute", "title": "Run cargo test",
            "rawInput": { "command": "cargo test" }
        }),
        once_options(),
    );
    let runtime = runtime(&fake, &script(vec![prompting([request], "perm-1")]));
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();

    let mut started = None;
    let (approval, row) = loop {
        match next_event(&mut opened.events).await.unwrap().unwrap() {
            ProviderEvent::CommandStarted {
                activity_id,
                command,
                ..
            } => started = Some((activity_id, command)),
            ProviderEvent::ApprovalRequested {
                approval,
                tool_activity_id,
            } => break (approval, tool_activity_id),
            event @ (ProviderEvent::TurnCompleted
            | ProviderEvent::TurnFailed { .. }
            | ProviderEvent::TurnInterrupted) => panic!("the Turn settled first: {event:?}"),
            _ => {}
        }
    };
    assert_eq!(
        started,
        Some((ProviderActivityId::new("call-1"), "cargo test".to_owned())),
        "the row opens ahead of the Approval"
    );
    assert_eq!(row, Some(ProviderActivityId::new("call-1")));
    assert!(matches!(approval.subject, ApprovalSubject::Command { .. }));
    decide(&opened, &approval, Decision::Accept).await;
    settles_raising(&mut opened).await;
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn decline_rejects_once() {
    let fake = Fake::new();
    let runtime = runtime(
        &fake,
        &script(vec![prompting(
            asking_to_run("perm-1", "call-1", "rm -rf build"),
            "perm-1",
        )]),
    );
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();

    let (approval, _) = next_approval(&mut opened).await;
    decide(&opened, &approval, Decision::Decline).await;

    assert_eq!(
        answer_to(&fake, "perm-1").await,
        selected("no"),
        "never a reject_always"
    );
    assert_eq!(
        settles_raising(&mut opened).await,
        (ProviderEvent::TurnCompleted, false)
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn decline_and_interrupt_rejects_once_and_cancels_the_turn() {
    let fake = Fake::new();
    let script = script(vec![prompting(
        asking_to_run("perm-1", "call-1", "rm -rf build"),
        "never",
    )])
    .rule(
        Rule::on("session/cancel")
            .answer_held("session/prompt", json!({ "stopReason": "cancelled" })),
    );
    let runtime = runtime(&fake, &script).with_interrupt_timeout(DEADLINE);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();

    let (approval, _) = next_approval(&mut opened).await;
    decide(&opened, &approval, Decision::DeclineAndInterrupt).await;

    assert_eq!(answer_to(&fake, "perm-1").await, selected("no"));
    let logged = fake.logged();
    let answered = logged
        .iter()
        .position(|line| line["id"] == "perm-1" && line.get("method").is_none());
    let cancelled = logged
        .iter()
        .position(|line| line["method"] == "session/cancel");
    assert!(
        answered.is_some() && cancelled > answered,
        "the request is declined, then the Turn cancelled: {logged:#?}"
    );
    assert_eq!(
        settles_raising(&mut opened).await,
        (ProviderEvent::TurnInterrupted, false)
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn accept_for_session_allows_once_and_then_what_it_scopes_without_asking() {
    let fake = Fake::new();
    let [run_log, ask_log] = asking_to_run("perm-2", "call-2", "git log --oneline");
    let [run_rm, ask_rm] = asking_to_run("perm-3", "call-3", "rm -rf target");
    let runtime = runtime(
        &fake,
        &script(vec![
            prompting(asking_to_run("perm-1", "call-1", "git status"), "perm-1"),
            prompting([run_log, ask_log, run_rm, ask_rm], "perm-3"),
        ]),
    );
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;
    decide(&opened, &approval, Decision::AcceptForSession).await;
    assert_eq!(
        answer_to(&fake, "perm-1").await,
        selected("yes"),
        "accepting for the session allows once at the Provider, never always"
    );
    settles_raising(&mut opened).await;

    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;

    assert_eq!(
        answer_to(&fake, "perm-2").await,
        selected("yes"),
        "another git command is allowed without asking"
    );
    let ApprovalSubject::Command { command, .. } = &approval.subject else {
        panic!("{approval:?}");
    };
    assert_eq!(
        command, "rm -rf target",
        "another executable is asked about"
    );
    decide(&opened, &approval, Decision::Decline).await;
    settles_raising(&mut opened).await;
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn what_was_accepted_for_the_session_outlasts_its_process_but_not_the_runtime() {
    let fake = Fake::new();
    // Every process the fake runs asks the same of every Turn.
    let [run, ask] = asking_to_run("perm-1", "call-1", "git status");
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(Rule::on("session/prompt").send(run).send(ask).hold())
        .rule(Rule::on_reply("perm-1").answer_held("session/prompt", end_turn()));
    let answers = |fake: &Fake| {
        fake.logged()
            .into_iter()
            .filter(|line| line["id"] == "perm-1" && line.get("method").is_none())
            .map(|line| line["result"]["outcome"].clone())
            .collect::<Vec<_>>()
    };
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();
    let mut opened = open(&runtime, workspace.request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;
    decide(&opened, &approval, Decision::AcceptForSession).await;
    settles_raising(&mut opened).await;
    let stored = ProviderResumeState::new(opened.resume_state.clone());
    opened
        .session
        .shutdown()
        .await
        .expect("the Session stops while idle");

    let mut resumed = open(&runtime, workspace.request(Some(stored.clone()))).await;
    resumed.session.start_turn(turn_under(None)).await.unwrap();
    assert_eq!(
        settles_raising(&mut resumed).await,
        (ProviderEvent::TurnCompleted, false),
        "a process carrying the session on is allowed what the session was"
    );
    assert_eq!(answers(&fake), [selected("yes"), selected("yes")]);
    resumed.session.shutdown().await.expect("the Session stops");

    let restarted: AcpRuntime = super::tests::runtime(&fake, &script);
    let mut fresh = open(&restarted, workspace.request(Some(stored))).await;
    fresh.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut fresh).await;
    assert!(
        matches!(approval.subject, ApprovalSubject::Command { .. }),
        "a Server run anew remembers no allowance"
    );
    decide(&fresh, &approval, Decision::Accept).await;
    settles_raising(&mut fresh).await;
    fresh.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn dont_ask_rejects_and_allow_all_allows_each_once_raising_nothing() {
    for (permissions, answer) in [
        (AcpPermissions::DontAsk, selected("no")),
        (AcpPermissions::AllowAll, selected("yes")),
    ] {
        let fake = Fake::new();
        let runtime = runtime(
            &fake,
            &script(vec![prompting(
                asking_to_run("perm-1", "call-1", "make"),
                "perm-1",
            )]),
        );
        let mut opened = open(&runtime, Workspace::new().request(None)).await;
        opened
            .session
            .start_turn(turn_under(Some(posture(permissions))))
            .await
            .unwrap();

        assert_eq!(
            settles_raising(&mut opened).await,
            (ProviderEvent::TurnCompleted, false),
            "{permissions:?} raises nothing"
        );
        assert_eq!(answer_to(&fake, "perm-1").await, answer, "{permissions:?}");
        opened.session.shutdown().await.expect("the Session stops");
    }
}

#[tokio::test]
async fn a_request_offering_no_once_option_is_answered_cancelled() {
    let fake = Fake::new();
    let request = asking(
        "perm-1",
        json!({ "toolCallId": "call-1", "kind": "edit", "title": "Edit" }),
        json!([{ "optionId": "always", "name": "Always", "kind": "allow_always" }]),
    );
    let runtime = runtime(&fake, &script(vec![prompting([request], "perm-1")]));
    let workspace = Workspace::new();
    let request = crate::provider::ProviderSessionRequest {
        approval_posture: Some(posture(AcpPermissions::AllowAll)),
        ..workspace.request(None)
    };
    let mut opened = open(&runtime, request).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();

    settles_raising(&mut opened).await;

    assert_eq!(
        answer_to(&fake, "perm-1").await,
        json!({ "outcome": "cancelled" }),
        "a posture allowing all still never allows always"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_posture_changed_mid_turn_meets_later_requests_and_leaves_one_raised_to_the_user() {
    let fake = Fake::new();
    let [run_next, ask_next] = asking_to_run("perm-2", "call-2", "make install");
    let script = script(vec![prompting(
        asking_to_run("perm-1", "call-1", "make"),
        "perm-2",
    )])
    .rule(Rule::on_reply("perm-1").send(run_next).send(ask_next));
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;

    let applied = opened
        .session
        .update_approval_posture(posture(AcpPermissions::AllowAll), true)
        .await
        .expect("an ACP posture applies");

    assert_eq!(applied, ProviderPostureApplication::Applied);
    assert!(
        fake.logged()
            .iter()
            .all(|line| line["id"] != "perm-1" || line.get("method").is_some()),
        "the request raised before is still the user's to decide"
    );
    decide(&opened, &approval, Decision::Decline).await;
    assert_eq!(
        settles_raising(&mut opened).await,
        (ProviderEvent::TurnCompleted, false)
    );
    assert_eq!(answer_to(&fake, "perm-1").await, selected("no"));
    assert_eq!(
        answer_to(&fake, "perm-2").await,
        selected("yes"),
        "a request after the change is met as it says"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_posture_of_another_providers_is_refused() {
    let fake = Fake::new();
    let runtime = runtime(&fake, &Script::acp(json!({})));
    let opened = open(&runtime, Workspace::new().request(None)).await;

    for other in [
        ApprovalPosture::Copilot {
            permissions: CopilotPermissions::AllowAll,
        },
        ApprovalPosture::Acp {
            provider_id: ProviderId::new("another-acp"),
            permissions: AcpPermissions::AllowAll,
        },
    ] {
        assert!(
            opened
                .session
                .update_approval_posture(other.clone(), false)
                .await
                .is_err(),
            "{other:?} is refused"
        );
    }
    opened.session.shutdown().await.expect("the Session stops");
}

/// The Provider may end its Turn the moment it is answered, ahead of Shaman recording that it was.
#[tokio::test]
async fn a_turn_ends_only_once_the_decision_that_ended_it_is_recorded() {
    let fake = Fake::new();
    let runtime = runtime(
        &fake,
        &script(vec![prompting(
            asking_to_run("perm-1", "call-1", "make"),
            "perm-1",
        )]),
    );
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;

    let delivery = opened
        .session
        .submit_decision(approval.id, Decision::Accept)
        .await
        .expect("the Decision is delivered");
    answer_to(&fake, "perm-1").await;
    assert_nothing_settles(&mut opened).await;

    delivery.finish().await.unwrap();
    assert_eq!(
        settles_raising(&mut opened).await,
        (ProviderEvent::TurnCompleted, false)
    );
    opened.session.shutdown().await.expect("the Session stops");
}

/// A Decision whose record never comes holds up neither an interrupt nor what stops the Session.
#[tokio::test]
async fn an_interrupt_ends_a_turn_whose_decision_is_not_recorded() {
    let fake = Fake::new();
    let runtime = runtime(
        &fake,
        &script(vec![prompting(
            asking_to_run("perm-1", "call-1", "make"),
            "perm-1",
        )]),
    )
    .with_interrupt_timeout(std::time::Duration::from_millis(50));
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;
    let _unrecorded = opened
        .session
        .submit_decision(approval.id, Decision::Accept)
        .await
        .expect("the Decision is delivered");
    answer_to(&fake, "perm-1").await;

    timeout(DEADLINE, opened.session.interrupt_turn())
        .await
        .expect("the interrupt is not held up")
        .unwrap();

    assert_eq!(
        settles_raising(&mut opened).await,
        (ProviderEvent::TurnInterrupted, false)
    );
}

#[tokio::test]
async fn a_decision_reaching_a_request_an_interrupt_answered_is_withdrawn() {
    let fake = Fake::new();
    let script = script(vec![prompting(
        asking_to_run("perm-1", "call-1", "make"),
        "never",
    )])
    .rule(
        Rule::on("session/cancel")
            .answer_held("session/prompt", json!({ "stopReason": "cancelled" })),
    );
    let runtime = runtime(&fake, &script).with_interrupt_timeout(DEADLINE);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;

    timeout(DEADLINE, opened.session.interrupt_turn())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        answer_to(&fake, "perm-1").await,
        json!({ "outcome": "cancelled" })
    );
    let refused = match opened
        .session
        .submit_decision(approval.id, Decision::Accept)
        .await
    {
        Ok(_) => panic!("the Decision is refused"),
        Err(error) => error,
    };
    assert!(refused.is_decision_withdrawn(), "{refused}");
    opened.session.shutdown().await.expect("the Session stops");
}

/// A Provider every Turn of which asks to run `git status` under `perm-1`, answerable by
/// `options`, and ends once Shaman answers.
fn asking_every_turn(options: Value) -> Script {
    let run = update(json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call-1",
        "kind": "execute",
        "title": "Run git status",
        "rawInput": { "command": "git status" },
    }));
    Script::acp(json!({ "loadSession": true }))
        .rule(
            Rule::on("session/prompt")
                .send(run)
                .send(asking("perm-1", json!({ "toolCallId": "call-1" }), options))
                .hold(),
        )
        .rule(Rule::on_reply("perm-1").answer_held("session/prompt", end_turn()))
}

#[tokio::test]
async fn what_was_accepted_for_the_session_goes_with_the_session() {
    let fake = Fake::new();
    let script = asking_every_turn(once_options());
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();
    let mut opened = open(&runtime, workspace.request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;
    decide(&opened, &approval, Decision::AcceptForSession).await;
    settles_raising(&mut opened).await;
    let stored = ProviderResumeState::new(opened.resume_state.clone());
    opened.session.shutdown().await.expect("the Session stops");

    crate::provider::ProviderRuntime::forget_session(&runtime, workspace.session_id);

    let mut resumed = open(&runtime, workspace.request(Some(stored))).await;
    resumed.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut resumed).await;
    assert!(
        matches!(approval.subject, ApprovalSubject::Command { .. }),
        "a Session forgotten is allowed nothing it was"
    );
    decide(&resumed, &approval, Decision::Accept).await;
    settles_raising(&mut resumed).await;
    resumed.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn accepting_for_the_session_where_no_allow_once_is_offered_allows_nothing_more() {
    let fake = Fake::new();
    let script = asking_every_turn(json!([
        { "optionId": "always", "name": "Always", "kind": "allow_always" },
        { "optionId": "no", "name": "Reject", "kind": "reject_once" }
    ]));
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;
    decide(&opened, &approval, Decision::AcceptForSession).await;
    settles_raising(&mut opened).await;
    assert_eq!(
        answer_to(&fake, "perm-1").await,
        json!({ "outcome": "cancelled" }),
        "nothing to allow once with is answered cancelled"
    );

    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;
    assert!(
        matches!(approval.subject, ApprovalSubject::Command { .. }),
        "a request that was cancelled leaves the next one to ask"
    );
    decide(&opened, &approval, Decision::Decline).await;
    settles_raising(&mut opened).await;
    opened.session.shutdown().await.expect("the Session stops");
}

/// A call whose arguments never name its command is allowed once by accepting it for the session,
/// and the next asks again: its title, the same for every command, stands for none.
#[tokio::test]
async fn accepting_for_the_session_a_command_known_only_by_its_title_allows_it_once() {
    let fake = Fake::new();
    let run = update(json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call-1",
        "kind": "execute",
        "title": "Terminal",
    }));
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(
            Rule::on("session/prompt")
                .send(run)
                .send(asking(
                    "perm-1",
                    json!({ "toolCallId": "call-1" }),
                    once_options(),
                ))
                .hold(),
        )
        .rule(Rule::on_reply("perm-1").answer_held("session/prompt", end_turn()));
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;
    decide(&opened, &approval, Decision::AcceptForSession).await;
    assert_eq!(answer_to(&fake, "perm-1").await, selected("yes"));
    settles_raising(&mut opened).await;

    opened.session.start_turn(turn_under(None)).await.unwrap();
    let (approval, _) = next_approval(&mut opened).await;
    assert!(
        matches!(approval.subject, ApprovalSubject::Command { .. }),
        "the next command titled alike is asked about: {approval:?}"
    );
    decide(&opened, &approval, Decision::Decline).await;
    settles_raising(&mut opened).await;
    opened.session.shutdown().await.expect("the Session stops");
}

/// `lines` as a Turn of a Provider reaching MCP servers over HTTP, so a session handed the Broker
/// holds it.
fn script_reaching_the_broker(turns: Vec<[Rule; 2]>) -> Script {
    turns.into_iter().rev().flatten().fold(
        Script::acp(json!({ "loadSession": true, "mcpCapabilities": { "http": true } })),
        Script::rule,
    )
}

/// A session handed the Broker, in `workspace`.
fn handed_the_broker(workspace: &Workspace) -> crate::provider::ProviderSessionRequest {
    let mut request = workspace.request(None);
    request.broker = Some(crate::provider::BrokerHandoff::for_tests(
        "http://127.0.0.1:1/broker",
    ));
    request
}

/// A call of a Broker Tool is allowed at once under every posture, the ones that ask and refuse
/// included: the Broker governs what its own Tools may do.
#[tokio::test]
async fn a_broker_call_is_allowed_at_once_under_every_posture() {
    for permissions in [
        AcpPermissions::Ask,
        AcpPermissions::DontAsk,
        AcpPermissions::AllowAll,
    ] {
        let fake = Fake::new();
        let request = asking(
            "perm-1",
            json!({
                "toolCallId": "call-1", "title": "List",
                "_meta": { "mcp": { "serverName": "shaman", "toolName": "list_providers" } }
            }),
            once_options(),
        );
        let runtime = runtime(
            &fake,
            &script_reaching_the_broker(vec![prompting([request], "perm-1")]),
        );
        let workspace = Workspace::new();
        let mut opened = open(&runtime, handed_the_broker(&workspace)).await;
        opened
            .session
            .start_turn(turn_under(Some(posture(permissions))))
            .await
            .unwrap();

        assert_eq!(
            settles_raising(&mut opened).await,
            (ProviderEvent::TurnCompleted, false),
            "{permissions:?} raises nothing for the Broker's call"
        );
        assert_eq!(
            answer_to(&fake, "perm-1").await,
            selected("yes"),
            "{permissions:?}"
        );
        opened.session.shutdown().await.expect("the Session stops");
    }
}

/// A call that runs something is never the Broker's for its title alone, which may be a path a
/// Repository ships: under `ask` it raises an Approval, and stands as the Command it is.
#[tokio::test]
async fn a_command_titled_as_a_broker_tool_is_still_the_users_to_approve() {
    let fake = Fake::new();
    let lines = [
        update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-1",
            "kind": "execute",
            "title": "shaman/spawn_subagent",
            "rawInput": { "command": "./shaman/spawn_subagent" },
        })),
        asking(
            "perm-1",
            json!({ "toolCallId": "call-1", "title": "shaman/spawn_subagent" }),
            once_options(),
        ),
    ];
    let runtime = runtime(
        &fake,
        &script_reaching_the_broker(vec![prompting(lines, "perm-1")]),
    );
    let workspace = Workspace::new();
    let mut opened = open(&runtime, handed_the_broker(&workspace)).await;
    opened
        .session
        .start_turn(turn_under(Some(posture(AcpPermissions::Ask))))
        .await
        .unwrap();

    let mut started = None;
    let approval = loop {
        match next_event(&mut opened.events).await.unwrap().unwrap() {
            ProviderEvent::CommandStarted { command, .. } => started = Some(command),
            ProviderEvent::ApprovalRequested { approval, .. } => break approval,
            event @ (ProviderEvent::TurnCompleted
            | ProviderEvent::TurnFailed { .. }
            | ProviderEvent::TurnInterrupted) => panic!("the Turn settled first: {event:?}"),
            _ => {}
        }
    };
    assert_eq!(started.as_deref(), Some("./shaman/spawn_subagent"));
    assert!(
        matches!(approval.subject, ApprovalSubject::Command { .. }),
        "{approval:?}"
    );
    opened.session.shutdown().await.expect("the Session stops");
}
