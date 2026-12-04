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
