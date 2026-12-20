//! What a Peer may name in what it asks of the Serving Server: the Sessions
//! above a remote brokered Subagent, and those delegating to it, are the
//! Peer's own, never a Session of the Serving Server's — nor the Subagent
//! itself — so nothing it asks can have a Report held for, or wake, a Session
//! of the Serving Server's own; and an Approval Posture of a kind the Serving
//! Server does not know is refused as one it is too old for.

use shaman::protocol::{ActId, CreateSessionRequest, ExecutionDirectory, InitialPrompt, PromptId};

use super::*;

/// A top-level Session of the Serving Server's own, its first Turn begun.
pub(super) async fn own_session(server: &mut HostedServer) -> SessionId {
    let created = crate::session_integration::support::create_session(
        &server.descriptor(),
        &CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            preparation_id: None,
            agent_selection: Some(haiku()),
            execution_directory: ExecutionDirectory {
                path: server.workspace().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Look around.".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            session_id: None,
            approval_posture: None,
        },
    )
    .await
    .session
    .id;
    // Its Turn is taken up, as its Provider would.
    run_spawned(&mut server.provider).await;
    created
}

#[tokio::test]
async fn a_spawn_naming_a_session_of_the_serving_servers_own_above_it_is_refused() {
    let mut paired = PairedServers::start("remote-ids-spawn", timings()).await;
    let own = own_session(&mut paired.serving).await;
    let workspace = paired.serving.workspace().to_owned();

    let session_id = SessionId::new();
    for (parent, root, what) in [
        (
            own,
            SessionId::new(),
            "a parent of the Serving Server's own",
        ),
        (SessionId::new(), own, "a root of the Serving Server's own"),
        (
            session_id,
            SessionId::new(),
            "the Subagent as its own parent",
        ),
        (SessionId::new(), session_id, "the Subagent as its own root"),
    ] {
        let request = spawn_request(session_id, parent, root, &workspace);
        assert_eq!(
            refused_with(spawn(&paired.peer, &request).await).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                SessionErrorCode::InvalidCommand
            ),
            "{what}"
        );
    }
    let taking = spawn_request(own, SessionId::new(), SessionId::new(), &workspace);
    assert_eq!(
        refused_with(spawn(&paired.peer, &taking).await).await,
        (StatusCode::CONFLICT, SessionErrorCode::NotOwningPeer),
        "nor may it take a Session of the Serving Server's own as the Subagent"
    );
    let none = paired
        .serving
        .ask(Method::GET, &format!("/v1/sessions/{session_id}"), None)
        .await;
    assert_eq!(none.status(), StatusCode::NOT_FOUND, "nothing was spawned");

    paired.shutdown().await;
}

#[tokio::test]
async fn a_delegation_naming_a_session_of_the_serving_servers_own_as_delegating_is_refused() {
    let mut paired = PairedServers::start("remote-ids-delegation", timings()).await;
    let (session_id, provider) = working_subagent(&mut paired).await;
    complete(&provider).await;
    read_until(
        &paired.serving,
        session_id,
        "its stretch settles",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;
    let own = own_session(&mut paired.serving).await;

    for (delegator, what) in [
        (own, "a Session of the Serving Server's own"),
        (session_id, "the Subagent itself"),
    ] {
        let mut request = delegation(ActId::new(), "Now the tests.", "steer");
        request["delegator_session_id"] = json!(delegator);
        assert_eq!(
            refused_with(delegate(&paired.peer, session_id, &request).await).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                SessionErrorCode::InvalidCommand
            ),
            "{what}"
        );
    }
    assert_eq!(
        read_session(&paired.serving, session_id).await.turns.len(),
        1,
        "nothing was delivered"
    );

    paired.shutdown().await;
}

#[tokio::test]
async fn a_posture_of_a_kind_the_serving_server_does_not_know_is_refused_wherever_it_is_sent() {
    let mut paired = PairedServers::start("remote-ids-posture", timings()).await;
    let newer = json!({ "value": { "provider": "something_newer" }, "pinned": true });
    let mut request = spawn_request(
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );
    request["spawner_posture"] = newer.clone();
    assert_eq!(
        refused_with(spawn(&paired.peer, &request).await).await,
        (StatusCode::BAD_REQUEST, SessionErrorCode::ServerTooOld),
    );

    let (session_id, _provider) = working_subagent(&mut paired).await;
    let mut sent = delegation(ActId::new(), "Also the docs.", "queue");
    sent["spawner_posture"] = newer;
    assert_eq!(
        refused_with(delegate(&paired.peer, session_id, &sent).await).await,
        (StatusCode::BAD_REQUEST, SessionErrorCode::ServerTooOld),
    );

    paired.shutdown().await;
}
