//! Who may ask what of a remote brokered Subagent (ADR-0095): any Client of
//! the Serving Server, and any Peer, may see it, follow its Session and stop
//! it; only the Peer that spawned it may read its brokered reading, send it
//! work, set its inherited posture, follow its brokered events or delete it;
//! and it Moves for that Peer and for the Serving Server's own user alone.

use shaman::protocol::SubagentTreeSnapshot;

use super::*;

#[tokio::test]
async fn another_peer_sees_and_stops_a_subagent_it_does_not_own_but_asks_nothing_owned() {
    let mut paired = PairedServers::start("remote-access", timings()).await;
    let (session_id, mut provider) = working_subagent(&mut paired).await;
    let (other, _) = paired.another_peer("remote-access", timings()).await;

    let seen = other
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{session_id}"),
            None,
        )
        .await;
    assert_eq!(seen.status(), StatusCode::OK, "another Peer sees it");
    let tree = other
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{session_id}/subagent-tree"),
            None,
        )
        .await;
    assert_eq!(tree.status(), StatusCode::OK);
    let snapshot = first_tree_snapshot(tree).await;
    assert_eq!(snapshot.top_level.session_id, session_id);
    assert_eq!(
        snapshot
            .top_level
            .remote_parent
            .as_ref()
            .map(|parent| parent.peer_fingerprint.as_str()),
        Some(paired.peer_fingerprint.as_str()),
        "its tree here is headed by it, naming the Peer that spawned it"
    );

    assert_eq!(
        refused_with(brokered_reading(&other, session_id).await).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "another Peer reads no brokered reading of it"
    );
    assert_eq!(
        refused_with(brokered_reading_locally(&paired.serving, session_id).await).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "nor does a Client of the Serving Server"
    );
    let deleted = other
        .ask_remote(
            REMOTE,
            Method::DELETE,
            &format!("/v1/sessions/{session_id}"),
            None,
        )
        .await;
    assert_eq!(
        refused_with(deleted).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "another Peer deletes none of it"
    );
    let moved = other
        .ask_remote(
            REMOTE,
            Method::POST,
            &format!("/v1/sessions/{session_id}/move"),
            Some(&json!({ "destination": { "path": paired.serving.workspace() } })),
        )
        .await;
    assert_eq!(
        refused_with(moved).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "nor Moves it"
    );
    let deleted_locally = paired
        .serving
        .ask(Method::DELETE, &format!("/v1/sessions/{session_id}"), None)
        .await;
    assert_eq!(
        refused_with(deleted_locally).await,
        (StatusCode::CONFLICT, SessionErrorCode::SubagentSession),
        "and a Client of the Serving Server deletes it only with its parent"
    );

    let interrupt = format!("/v1/sessions/{session_id}/interrupt");
    let (stopped, ()) = tokio::join!(
        other.ask_remote(REMOTE, Method::POST, &interrupt, None),
        async {
            timeout(PROGRESS_DEADLINE, provider.next_interrupt())
                .await
                .expect("another Peer's stop reaches the Subagent's Provider")
                .succeed();
        }
    );
    assert!(stopped.status().is_success(), "{:?}", stopped.status());

    other.shutdown().await;
    paired.shutdown().await;
}

#[tokio::test]
async fn the_owning_peer_deletes_its_subagent_whatever_still_works_in_it() {
    let mut paired = PairedServers::start("remote-delete", timings()).await;
    let (session_id, _provider) = working_subagent(&mut paired).await;

    let deleted = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::DELETE,
            &format!("/v1/sessions/{session_id}"),
            None,
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    let gone = paired
        .serving
        .ask(Method::GET, &format!("/v1/sessions/{session_id}"), None)
        .await;
    assert_eq!(
        gone.status(),
        StatusCode::NOT_FOUND,
        "nothing of it is left"
    );

    paired.shutdown().await;
}

/// How a Client of `server` asks the brokered reading of `session_id`.
async fn brokered_reading_locally(
    server: &HostedServer,
    session_id: SessionId,
) -> reqwest::Response {
    server
        .ask(
            Method::GET,
            &format!("/v1/sessions/{session_id}/brokered-reading"),
            None,
        )
        .await
}

/// The snapshot a Subagent tree stream opens with.
async fn first_tree_snapshot(response: reqwest::Response) -> SubagentTreeSnapshot {
    use eventsource_stream::Eventsource;
    use futures_util::StreamExt;
    let mut events = response.bytes_stream().eventsource();
    let event = timeout(PROGRESS_DEADLINE, events.next())
        .await
        .expect("the tree stream opens")
        .expect("the tree stream holds an event")
        .expect("the event reads");
    serde_json::from_str(&event.data).expect("the stream opens with the tree")
}

#[tokio::test]
async fn another_peer_answers_what_a_subagent_it_does_not_own_asks() {
    use shaman::protocol::{
        Approval, ApprovalId, ApprovalSubject, Decision, Question, Questionnaire, QuestionnaireId,
    };

    let mut paired = PairedServers::start("remote-access-answers", timings()).await;
    let (session_id, mut provider) = working_subagent(&mut paired).await;
    let (other, _) = paired
        .another_peer("remote-access-answers", timings())
        .await;
    let approval = Approval {
        id: ApprovalId::new(),
        subject: ApprovalSubject::Command {
            command: "cargo nextest run".into(),
            cwd: None,
            actions: Vec::new(),
        },
        reason: None,
    };
    provider
        .emit_and_wait_until_observed(ProviderEvent::ApprovalRequested {
            approval: approval.clone(),
            tool_activity_id: None,
        })
        .await;
    let decided = other
        .ask_remote(
            REMOTE,
            Method::POST,
            &format!(
                "/v1/sessions/{session_id}/approvals/{}/decision",
                approval.id
            ),
            Some(&serde_json::to_value(Decision::Accept).unwrap()),
        )
        .await;
    assert_eq!(decided.status(), StatusCode::NO_CONTENT);
    let (decided_id, decision) = timeout(PROGRESS_DEADLINE, provider.next_decision())
        .await
        .expect("another Peer's Decision reaches the Subagent's Provider");
    assert_eq!((decided_id, decision), (approval.id, Decision::Accept));

    let questionnaire = Questionnaire {
        id: QuestionnaireId::new(),
        questions: vec![Question {
            id: "target".into(),
            title: None,
            text: "Which target?".into(),
            choices: Vec::new(),
            multiple: false,
            freeform: true,
            combine_freeform: false,
            secret: false,
            required: false,
        }],
    };
    provider
        .emit_and_wait_until_observed(ProviderEvent::QuestionnaireRequested {
            questionnaire: questionnaire.clone(),
        })
        .await;
    let answered = other
        .ask_remote(
            REMOTE,
            Method::POST,
            &format!(
                "/v1/sessions/{session_id}/questionnaires/{}",
                questionnaire.id
            ),
            Some(&json!({ "kind": "decline" })),
        )
        .await;
    assert!(answered.status().is_success(), "{:?}", answered.status());
    let (answered_id, _) = timeout(PROGRESS_DEADLINE, provider.next_questionnaire_submission())
        .await
        .expect("another Peer's answer reaches the Subagent's Provider");
    assert_eq!(answered_id, questionnaire.id);

    other.shutdown().await;
    paired.shutdown().await;
}

#[tokio::test]
async fn the_serving_servers_own_user_moves_a_subagent_but_neither_prompts_nor_settles_it() {
    use shaman::protocol::{MoveDestination, MoveSessionRequest, PromptDelivery};

    let mut paired = PairedServers::start("remote-access-local", timings()).await;
    let (session_id, _provider) = working_subagent(&mut paired).await;
    let elsewhere = paired.serving.workspace().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("make another directory");

    let moved = paired
        .serving
        .ask(
            Method::POST,
            &format!("/v1/sessions/{session_id}/move"),
            Some(
                &serde_json::to_value(MoveSessionRequest {
                    destination: MoveDestination::Directory { path: elsewhere },
                })
                .unwrap(),
            ),
        )
        .await;
    assert_eq!(
        moved.status(),
        StatusCode::OK,
        "the Serving Server's own user Moves it: {:?}",
        moved.text().await
    );

    let prompted = paired
        .serving
        .ask(
            Method::POST,
            &format!("/v1/sessions/{session_id}/prompts"),
            Some(&json!({
                "prompt": {
                    "id": shaman::protocol::PromptId::new(),
                    "text": "Do something else.",
                    "skill_invocations": [],
                },
                "delivery": PromptDelivery::Queue,
            })),
        )
        .await;
    assert_eq!(
        refused_with(prompted).await,
        (StatusCode::CONFLICT, SessionErrorCode::SubagentSession),
        "a Subagent takes no Prompt of its own"
    );
    let settled = paired
        .serving
        .ask(
            Method::POST,
            &format!("/v1/sessions/{session_id}/settlement"),
            Some(&json!({ "settled": true })),
        )
        .await;
    assert_eq!(
        refused_with(settled).await,
        (StatusCode::CONFLICT, SessionErrorCode::SubagentSession),
        "nor is it set aside on its own"
    );

    paired.shutdown().await;
}

#[tokio::test]
async fn the_owning_peers_delete_takes_the_tree_beneath_and_reclaims_its_managed_worktree() {
    use crate::session_integration::repositories::git;

    let mut paired = PairedServers::start("remote-access-cascade", timings()).await;
    let repository = paired.serving.workspace().join("atlas");
    std::fs::create_dir_all(&repository).expect("create a Repository");
    git(&repository, &["init", "-b", "main"]);
    git(
        &repository,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    let session_id = SessionId::new();
    let request = spawn_request(session_id, SessionId::new(), SessionId::new(), &repository);
    let (_provider, mut client) = handed_subagent(&mut paired, &request).await;
    let mut spawn = local_spawn("reader");
    spawn["worktree"] = json!("read-tests");
    let answer = client.call_tool("spawn_subagent", spawn).await;
    assert_ne!(answer["isError"], json!(true), "{answer}");
    let child: SessionId =
        serde_json::from_value(answer["structuredContent"]["session_id"].clone())
            .expect("the answer names the Subagent");
    let worktree = std::path::PathBuf::from(
        answer["structuredContent"]["worktree"]["directory"]
            .as_str()
            .expect("the answer names the Worktree"),
    );
    let (_child_provider, _) = started_on_broker(&mut paired.serving.provider).await;
    assert!(worktree.exists());

    let deleted = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::DELETE,
            &format!("/v1/sessions/{session_id}"),
            None,
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    until_gone(
        &paired.serving,
        child,
        "the Subagent beneath it goes with it",
    )
    .await;
    timeout(PROGRESS_DEADLINE, async {
        while worktree.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the Managed Worktree no Session references now is reclaimed");

    paired.shutdown().await;
}
