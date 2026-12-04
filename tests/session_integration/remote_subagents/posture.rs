//! A remote brokered Subagent's Approval Posture: derived from its spawner's
//! on the Peer by ADR-0036's table as it spawns, and taken up again — by it
//! and everything beneath it here — whenever its owning Peer says the
//! spawner's has changed.

use shaman::protocol::{ApprovalPosture, ClaudePermissionMode};

use super::*;

fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

#[tokio::test]
async fn a_subagent_takes_its_spawners_posture_as_it_spawns_and_as_its_peer_changes_it() {
    let mut paired = PairedServers::start("remote-posture", timings()).await;
    let session_id = SessionId::new();
    let mut request = spawn_request(
        session_id,
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );
    request["spawner_posture"] = json!({
        "value": claude(ClaudePermissionMode::AcceptEdits),
        "pinned": true,
    });
    spawned(&paired.peer, &request).await;
    let start = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
        .await
        .expect("the Subagent's Provider is asked to start");
    assert_eq!(
        start.approval_posture(),
        Some(&claude(ClaudePermissionMode::AcceptEdits)),
        "it starts under its spawner's posture, on the same Provider verbatim"
    );
    let mut session = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: haiku(),
    });
    timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("the Delegation reaches the Subagent's Provider")
        .succeed();

    let updated = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::PUT,
            &format!("/v1/sessions/{session_id}/remote-parent-posture"),
            Some(&json!({
                "spawner_posture": {
                    "value": claude(ClaudePermissionMode::BypassPermissions),
                    "pinned": true,
                }
            })),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::NO_CONTENT);
    let snapshot = read_until(
        &paired.serving,
        session_id,
        "it takes up the new posture",
        |snapshot| {
            snapshot
                .session
                .approval_posture
                .as_ref()
                .map(|posture| &posture.value)
                == Some(&claude(ClaudePermissionMode::BypassPermissions))
        },
    )
    .await;
    assert!(
        snapshot
            .session
            .approval_posture
            .is_some_and(|posture| posture.pinned)
    );

    let (other, _) = paired.another_peer("remote-posture", timings()).await;
    let refused = other
        .ask_remote(
            REMOTE,
            Method::PUT,
            &format!("/v1/sessions/{session_id}/remote-parent-posture"),
            Some(&json!({})),
        )
        .await;
    assert_eq!(
        refused_with(refused).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
    );

    other.shutdown().await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_posture_the_peer_sets_reaches_the_subagents_own_subagents_here() {
    let mut paired = PairedServers::start("remote-posture-cascade", timings()).await;
    let session_id = SessionId::new();
    let mut request = spawn_request(
        session_id,
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );
    request["spawner_posture"] = json!({
        "value": claude(ClaudePermissionMode::AcceptEdits),
        "pinned": true,
    });
    let (_provider, mut client) = handed_subagent(&mut paired, &request).await;
    let child = client.spawn_subagent(local_spawn("reader")).await;
    let (_child_provider, _) = started_on_broker(&mut paired.serving.provider).await;
    read_until(
        &paired.serving,
        child,
        "its Subagent inherits its posture",
        |snapshot| {
            snapshot
                .session
                .approval_posture
                .as_ref()
                .map(|posture| &posture.value)
                == Some(&claude(ClaudePermissionMode::AcceptEdits))
        },
    )
    .await;

    let updated = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::PUT,
            &format!("/v1/sessions/{session_id}/remote-parent-posture"),
            Some(&json!({
                "spawner_posture": {
                    "value": claude(ClaudePermissionMode::DontAsk),
                    "pinned": true,
                }
            })),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::NO_CONTENT);
    read_until(
        &paired.serving,
        child,
        "the new posture reaches its Subagent",
        |snapshot| {
            snapshot
                .session
                .approval_posture
                .as_ref()
                .map(|posture| &posture.value)
                == Some(&claude(ClaudePermissionMode::DontAsk))
        },
    )
    .await;

    paired.shutdown().await;
}

#[tokio::test]
async fn an_idle_subagent_resumed_takes_the_posture_its_spawner_holds_now() {
    let mut paired = PairedServers::start("remote-posture-resume", timings()).await;
    let (session_id, mut provider) = working_subagent(&mut paired).await;
    complete(&provider).await;
    read_until(
        &paired.serving,
        session_id,
        "its stretch settles",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;

    let mut request = delegation(shaman::protocol::ActId::new(), "Now the tests.", "steer");
    request["spawner_posture"] = json!({
        "value": claude(ClaudePermissionMode::BypassPermissions),
        "pinned": false,
    });
    let (answer, ()) = tokio::join!(delegate(&paired.peer, session_id, &request), async {
        timeout(PROGRESS_DEADLINE, provider.next_turn())
            .await
            .expect("the Delegation resumes the Subagent")
            .succeed();
    });
    assert_eq!(answer.status(), StatusCode::OK);
    let snapshot = read_session(&paired.serving, session_id).await;
    let posture = snapshot
        .session
        .approval_posture
        .expect("it holds a posture");
    assert_eq!(
        posture.value,
        claude(ClaudePermissionMode::BypassPermissions)
    );
    assert!(!posture.pinned);

    paired.shutdown().await;
}

#[tokio::test]
async fn neither_this_servers_user_nor_its_settings_move_a_peers_subagents_posture() {
    use shaman::protocol::SettingMutation;

    let mut paired = PairedServers::start("remote-posture-held", timings()).await;
    let session_id = SessionId::new();
    let mut request = spawn_request(
        session_id,
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );
    request["spawner_posture"] = json!({
        "value": claude(ClaudePermissionMode::AcceptEdits),
        "pinned": false,
    });
    let (_provider, _client) = handed_subagent(&mut paired, &request).await;
    let held = |snapshot: &SessionSnapshot| {
        snapshot
            .session
            .approval_posture
            .as_ref()
            .map(|posture| posture.value.clone())
    };
    assert_eq!(
        held(&read_session(&paired.serving, session_id).await),
        Some(claude(ClaudePermissionMode::AcceptEdits))
    );

    let changed = paired
        .serving
        .ask(
            Method::POST,
            &format!("/v1/sessions/{session_id}/approval-posture"),
            Some(&json!({ "posture": claude(ClaudePermissionMode::DontAsk) })),
        )
        .await;
    assert!(
        changed.status().is_client_error(),
        "the user here sets no posture a Peer's spawner hands down: {}",
        changed.status()
    );

    // A top-level Session here follows the setting; the Peer's Subagent
    // does not.
    let own = super::ids::own_session(&mut paired.serving).await;
    paired
        .serving
        .mutate_setting(SettingMutation::ProviderClaudePermissionMode {
            value: Some(ClaudePermissionMode::DontAsk),
        })
        .await;
    read_until(
        &paired.serving,
        own,
        "a top-level Session here follows the setting",
        |snapshot| held(snapshot) == Some(claude(ClaudePermissionMode::DontAsk)),
    )
    .await;
    assert_eq!(
        held(&read_session(&paired.serving, session_id).await),
        Some(claude(ClaudePermissionMode::AcceptEdits)),
        "the Peer's Subagent keeps what its spawner handed down"
    );

    paired.shutdown().await;
}
