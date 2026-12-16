//! A pull request's Watch wakes its Session's Agent to a Turn of its own
//! under the Session's posture (ADR-0111), so a Peer has a Session watch one
//! only as it would have it take a Prompt (ADR-0107).

use super::*;

/// A Peer held to `routine` has no Session of the user's here, at work past
/// that, watch a pull request for it, and nothing is watched or linked; the
/// user here is refused nothing of the kind.
#[tokio::test]
async fn a_peer_has_no_session_past_its_ceiling_watch_a_pull_request() {
    let mut paired = PairedServers::start("peer-ceiling-watch", ServerTimings::default()).await;
    let (session_id, _provider) = users_own(&mut paired, BypassPermissions).await;
    paired.hold(PostureCeiling::Routine).await;
    let path = format!("/v1/sessions/{session_id}/pull-requests/watch");
    let watching = json!({
        "pull_request": {
            "forge": "github", "host": "github.com", "repository": "acme/widget", "number": 7,
        },
        "until": "checks",
    });

    refused_past(
        ask(&paired, Method::PUT, &path, Some(&watching)).await,
        "routine",
    )
    .await;
    let workflow = format!("/v1/sessions/{session_id}/watches");
    refused_past(
        ask(
            &paired,
            Method::PUT,
            &workflow,
            Some(&json!({
                "url": "https://github.com/acme/widget/actions/runs/65"
            })),
        )
        .await,
        "routine",
    )
    .await;
    let after = read(&paired.serving, session_id).await;
    assert!(after.linked_pull_requests.is_empty(), "{after:?}");

    // The user here is judged by no ceiling: what follows is the Forge's to
    // answer, which none here does.
    let users = paired
        .serving
        .ask(Method::PUT, &path, Some(&watching))
        .await;
    assert_ne!(
        users
            .headers()
            .get("x-shaman-error-code")
            .map(|code| code.to_str().unwrap()),
        Some("peer_posture_ceiling_exceeded")
    );
    paired.shutdown().await;
}
