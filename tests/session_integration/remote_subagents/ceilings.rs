//! A remote brokered Subagent held to the Posture Ceiling of the Peer owning
//! it (ADR-0107): what it inherits past it is held to it, with everything
//! beneath it here, whenever it is told; a ceiling lowered brings down what
//! already works, stopping what its Provider cannot bring down as it works;
//! and a ceiling raised lifts nothing until its spawner is heard of again.

use shaman::protocol::{
    ActId, ApprovalPosture, ClaudePermissionMode, PostureCeiling, SessionApprovalPosture,
    TurnStatus,
};

use super::*;

use ClaudePermissionMode::{AcceptEdits, BypassPermissions, DontAsk};

fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

/// What a Peer asks to spawn a Subagent as `session_id`, its spawner holding
/// `mode`.
fn inheriting(paired: &PairedServers, session_id: SessionId, mode: ClaudePermissionMode) -> Value {
    let mut request = spawn_request(
        session_id,
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );
    request["spawner_posture"] = json!({ "value": claude(mode), "pinned": true });
    request
}

/// Has the Peer say its spawner of `session_id` holds `mode` now.
async fn tell(paired: &PairedServers, session_id: SessionId, mode: ClaudePermissionMode) {
    let told = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::PUT,
            &format!("/v1/sessions/{session_id}/remote-parent-posture"),
            Some(&json!({ "spawner_posture": { "value": claude(mode), "pinned": true } })),
        )
        .await;
    assert_eq!(told.status(), StatusCode::NO_CONTENT);
}

async fn posture(server: &HostedServer, session_id: SessionId) -> SessionApprovalPosture {
    read_session(server, session_id)
        .await
        .session
        .approval_posture
        .expect("it holds a posture")
}

/// Reads `session_id` until it holds `mode`, answering whether it says it is
/// held lower than its spawner would have it.
async fn comes_to_hold(
    paired: &PairedServers,
    session_id: SessionId,
    mode: ClaudePermissionMode,
) -> bool {
    read_until(
        &paired.serving,
        session_id,
        "it comes to hold the posture",
        |snapshot| {
            snapshot
                .session
                .approval_posture
                .as_ref()
                .is_some_and(|held| held.value == claude(mode))
        },
    )
    .await
    .session
    .approval_posture
    .unwrap()
    .clamped
}

#[tokio::test]
async fn what_a_subagent_inherits_past_its_peers_ceiling_is_held_to_it_however_it_is_told() {
    let mut paired = PairedServers::start("remote-ceiling-inherits", timings()).await;
    paired.hold(PostureCeiling::Contained).await;
    let session_id = SessionId::new();
    let request = inheriting(&paired, session_id, BypassPermissions);
    spawned(&paired.peer, &request).await;
    let start = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
        .await
        .expect("the Subagent's Provider is asked to start");
    assert_eq!(start.approval_posture(), Some(&claude(DontAsk)));
    let handoff = start.broker().cloned().expect("it is handed the Broker");
    let mut provider = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: haiku(),
    });
    let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the Delegation reaches it");
    assert_eq!(turn.approval_posture(), Some(&claude(DontAsk)));
    turn.succeed();
    let held = posture(&paired.serving, session_id).await;
    assert_eq!((held.value, held.clamped), (claude(DontAsk), true));
    let raw: Value = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{session_id}"),
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        raw["session"]["approval_posture"]["clamped"],
        json!(true),
        "its Peer reads that it is held lower"
    );

    let mut client = McpClient::handed(&handoff);
    client.initialize().await;
    let child = client.spawn_subagent(local_spawn("reader")).await;
    let (_child, _) = started_on_broker(&mut paired.serving.provider).await;
    let below = posture(&paired.serving, child).await;
    assert_eq!((below.value, below.clamped), (claude(DontAsk), true));

    // Told of a posture within the ceiling, both take it up as it is.
    tell(&paired, session_id, AcceptEdits).await;
    for id in [session_id, child] {
        let held = posture(&paired.serving, id).await;
        assert_eq!((held.value, held.clamped), (claude(AcceptEdits), false));
    }
    tell(&paired, session_id, BypassPermissions).await;
    for id in [session_id, child] {
        let held = posture(&paired.serving, id).await;
        assert_eq!((held.value, held.clamped), (claude(DontAsk), true));
    }

    // And so a Delegation carries it.
    tell(&paired, session_id, AcceptEdits).await;
    complete(&provider).await;
    read_until(&paired.serving, session_id, "its own Turn ends", |read| {
        read.turns[0].status == TurnStatus::Completed
    })
    .await;
    let mut more = delegation(ActId::new(), "Now the tests.", "steer");
    more["spawner_posture"] = json!({ "value": claude(BypassPermissions), "pinned": false });
    let (answer, ()) = tokio::join!(delegate(&paired.peer, session_id, &more), async {
        let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
            .await
            .expect("the Delegation resumes it");
        assert_eq!(turn.approval_posture(), Some(&claude(DontAsk)));
        turn.succeed();
    });
    assert_eq!(answer.status(), StatusCode::OK);
    assert!(posture(&paired.serving, session_id).await.clamped);
    paired.shutdown().await;
}

/// A Provider that takes a lower posture as it works goes on under it; the
/// Server's own Sessions are left as they were; and a ceiling raised again
/// moves nothing of itself.
#[tokio::test]
async fn a_ceiling_lowered_holds_what_works_at_once_and_one_raised_lifts_nothing() {
    let mut paired = PairedServers::start("remote-ceiling-live", timings()).await;
    let own = super::ids::own_session(&mut paired.serving).await;
    let pinned = paired
        .serving
        .ask(
            Method::POST,
            &format!("/v1/sessions/{own}/approval-posture"),
            Some(&json!({ "posture": claude(BypassPermissions) })),
        )
        .await;
    assert_eq!(pinned.status(), StatusCode::OK);
    let session_id = SessionId::new();
    let request = inheriting(&paired, session_id, BypassPermissions);
    let (mut provider, mut client) = handed_subagent(&mut paired, &request).await;
    let child = client.spawn_subagent(local_spawn("reader")).await;
    let (mut child_provider, _) = started_on_broker(&mut paired.serving.provider).await;
    assert!(!posture(&paired.serving, session_id).await.clamped);

    paired.hold(PostureCeiling::Contained).await;
    for (id, provider) in [(session_id, &mut provider), (child, &mut child_provider)] {
        assert!(comes_to_hold(&paired, id, DontAsk).await);
        let told = timeout(PROGRESS_DEADLINE, provider.next_posture_update())
            .await
            .expect("its Provider is told as it works");
        assert_eq!(told.posture, claude(DontAsk));
    }
    let users = posture(&paired.serving, own).await;
    assert_eq!(
        (users.value, users.clamped),
        (claude(BypassPermissions), false),
        "the Server's own Session is its user's"
    );

    paired.hold(PostureCeiling::Unrestricted).await;
    // Whatever the raise was to move, this has it moved by now: the two are
    // judged in turn.
    let after = super::ids::own_session(&mut paired.serving).await;
    assert_ne!(after, own);
    for id in [session_id, child] {
        let held = posture(&paired.serving, id).await;
        assert_eq!((held.value, held.clamped), (claude(DontAsk), true));
    }
    for provider in [&mut provider, &mut child_provider] {
        assert!(
            provider.try_next_interrupt().is_none(),
            "what took the lower posture works on"
        );
    }
    tell(&paired, session_id, BypassPermissions).await;
    for id in [session_id, child] {
        let held = posture(&paired.serving, id).await;
        assert_eq!(
            (held.value, held.clamped),
            (claude(BypassPermissions), false)
        );
    }
    paired.shutdown().await;
}

/// How a Provider takes a lower posture it cannot apply to the Turn at work.
#[derive(Clone, Copy, Debug)]
enum Untaken {
    /// From its next Turn, as Codex does.
    NextTurn,
    /// Not at all, as Claude may not answer.
    Failed,
}

async fn a_turn_its_provider_cannot_bring_down_is_stopped(channel: &str, untaken: Untaken) {
    let mut paired = PairedServers::start(channel, timings()).await;
    let session_id = SessionId::new();
    let request = inheriting(&paired, session_id, BypassPermissions);
    let (mut provider, _client) = handed_subagent(&mut paired, &request).await;
    provider.gate_posture_updates();

    paired.hold(PostureCeiling::Contained).await;
    let told = timeout(PROGRESS_DEADLINE, provider.next_posture_update())
        .await
        .expect("its Provider is told");
    assert_eq!(told.posture, claude(DontAsk));
    assert!(
        provider.try_next_interrupt().is_none(),
        "it is asked first whether it takes it"
    );
    match untaken {
        Untaken::NextTurn => told.next_turn(),
        Untaken::Failed => told.fail("Claude did not answer"),
    }
    timeout(PROGRESS_DEADLINE, provider.next_interrupt())
        .await
        .expect("the Turn past the ceiling is stopped at once")
        .succeed();
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    let stopped = read_until(&paired.serving, session_id, "its Turn ends", |read| {
        read.turns[0].status == TurnStatus::Interrupted
    })
    .await;
    let held = stopped.session.approval_posture.unwrap();
    assert_eq!((held.value, held.clamped), (claude(DontAsk), true));

    // Its next work begins under what it was brought down to.
    let mut more = delegation(ActId::new(), "Now the tests.", "steer");
    more["spawner_posture"] = json!({ "value": claude(BypassPermissions), "pinned": true });
    let (answer, ()) = tokio::join!(delegate(&paired.peer, session_id, &more), async {
        // Told again where it did not take it, and by now it may.
        let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
            .await
            .expect("the Delegation resumes it");
        assert_eq!(
            turn.approval_posture(),
            Some(&claude(DontAsk)),
            "{untaken:?}"
        );
        turn.succeed();
    });
    assert_eq!(answer.status(), StatusCode::OK);
    assert!(provider.try_next_interrupt().is_none());
    paired.shutdown().await;
}

#[tokio::test]
async fn a_turn_that_takes_a_lower_posture_only_from_the_next_is_stopped() {
    a_turn_its_provider_cannot_bring_down_is_stopped("remote-ceiling-next-turn", Untaken::NextTurn)
        .await;
}

#[tokio::test]
async fn a_turn_whose_provider_fails_to_take_a_lower_posture_is_stopped() {
    a_turn_its_provider_cannot_bring_down_is_stopped("remote-ceiling-failed", Untaken::Failed)
        .await;
}

/// What a Subagent here spawned in turn is stopped by itself, where it alone
/// cannot be brought down.
#[tokio::test]
async fn a_subagents_own_subagent_past_the_ceiling_is_stopped_and_its_spawner_works_on() {
    let mut paired = PairedServers::start("remote-ceiling-beneath", timings()).await;
    let session_id = SessionId::new();
    let request = inheriting(&paired, session_id, BypassPermissions);
    let (mut provider, mut client) = handed_subagent(&mut paired, &request).await;
    let child = client.spawn_subagent(local_spawn("reader")).await;
    let (mut child_provider, _) = started_on_broker(&mut paired.serving.provider).await;
    child_provider.gate_posture_updates();

    paired.hold(PostureCeiling::Routine).await;
    timeout(PROGRESS_DEADLINE, child_provider.next_posture_update())
        .await
        .expect("its Provider is told")
        .next_turn();
    timeout(PROGRESS_DEADLINE, child_provider.next_interrupt())
        .await
        .expect("its Turn is stopped")
        .succeed();
    assert!(comes_to_hold(&paired, child, AcceptEdits).await);
    assert!(comes_to_hold(&paired, session_id, AcceptEdits).await);
    assert!(provider.try_next_interrupt().is_none());
    assert_eq!(
        read_session(&paired.serving, session_id).await.turns[0].status,
        TurnStatus::Active
    );
    paired.shutdown().await;
}

/// A spawner asking for less is as it ever was: a Provider that takes it only
/// from its next Turn finishes the one at work, which no ceiling forbids.
#[tokio::test]
async fn a_spawner_asking_for_less_stops_nothing_within_the_ceiling() {
    let mut paired = PairedServers::start("remote-ceiling-within", timings()).await;
    paired.hold(PostureCeiling::Contained).await;
    let session_id = SessionId::new();
    let request = inheriting(&paired, session_id, DontAsk);
    let (mut provider, _client) = handed_subagent(&mut paired, &request).await;
    provider.gate_posture_updates();
    tokio::join!(tell(&paired, session_id, AcceptEdits), async {
        timeout(PROGRESS_DEADLINE, provider.next_posture_update())
            .await
            .expect("its Provider is told")
            .next_turn();
    });
    // The tell is answered once anything past the ceiling has been stopped.
    assert!(provider.try_next_interrupt().is_none());
    paired.shutdown().await;
}
