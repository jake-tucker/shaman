//! The Approval Posture a remote brokered Subagent inherits from the Session
//! that spawned it (ADR-0036): told its Remote as soon as it changes while
//! the Subagent is followed, told again once its Remote answers after
//! missing a change, and carried by the next Delegation to one no longer
//! followed.

use shaman::protocol::{ApprovalPosture, ClaudePermissionMode, UpdateApprovalPostureRequest};

use super::*;

pub(super) fn claude_posture(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

/// Pins `posture` on `session_id` on `server`, as its Client does.
pub(super) async fn pin(server: &HostedServer, session_id: SessionId, posture: ApprovalPosture) {
    let response = server
        .ask(
            Method::POST,
            &format!("/v1/sessions/{session_id}/approval-posture"),
            Some(
                &serde_json::to_value(UpdateApprovalPostureRequest {
                    posture: Some(posture),
                })
                .expect("a posture request serializes"),
            ),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "the pin is accepted");
}

/// Reads the remote Subagent `session_id` on the Serving Server until it
/// acts under `posture`.
pub(super) async fn remote_posture_becomes(
    paired: &PairedServers,
    session_id: SessionId,
    posture: &ApprovalPosture,
    what: &str,
) {
    read_until(&paired.serving, session_id, what, |snapshot| {
        snapshot
            .session
            .approval_posture
            .as_ref()
            .is_some_and(|held| held.value == *posture)
    })
    .await;
}

#[tokio::test]
async fn a_posture_pinned_on_the_parent_is_told_a_followed_remote_subagent_at_once() {
    let mut paired = PairedServers::start("remote-delegation-posture-live", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, _provider) = working_remote(&mut paired, &mut delegating).await;

    let bypass = claude_posture(ClaudePermissionMode::BypassPermissions);
    pin(&paired.peer, delegating.caller, bypass.clone()).await;

    remote_posture_becomes(
        &paired,
        session_id,
        &bypass,
        "the remote Subagent inherits the posture pinned on its parent",
    )
    .await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_posture_pinned_while_the_remote_did_not_answer_is_told_it_once_it_answers() {
    let mut paired = PairedServers::start("remote-delegation-posture-resync", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, _provider) = working_remote(&mut paired, &mut delegating).await;

    paired.serving.route_mut().set_online(false).await;
    let dont_ask = claude_posture(ClaudePermissionMode::DontAsk);
    pin(&paired.peer, delegating.caller, dont_ask.clone()).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    paired.serving.route_mut().set_online(true).await;

    remote_posture_becomes(
        &paired,
        session_id,
        &dont_ask,
        "the remote Subagent is told the posture it missed once its Remote answers",
    )
    .await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_delegation_to_a_remote_subagent_no_longer_followed_carries_the_posture_it_inherits_now()
{
    let mut paired = PairedServers::start("remote-delegation-posture-resume", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    complete(&provider).await;
    steered_reports(&mut delegating.caller_provider).await;
    // Settled, with no one watching its tree, it is followed no longer.
    until_unfollowed(&paired).await;

    let accept = claude_posture(ClaudePermissionMode::AcceptEdits);
    pin(&paired.peer, delegating.caller, accept.clone()).await;
    let sent = delegating
        .client
        .send_to_subagent(session_id, "Carry on.")
        .await;
    assert_eq!(sent["delivered"], json!("resumed"), "{sent}");
    let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the resume reaches the Subagent's Provider");
    assert_eq!(
        turn.approval_posture(),
        Some(&accept),
        "the resume runs under it"
    );
    turn.succeed();
    remote_posture_becomes(
        &paired,
        session_id,
        &accept,
        "the resumed remote Subagent holds the posture its parent holds now",
    )
    .await;
    paired.shutdown().await;
}
