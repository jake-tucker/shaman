//! A promotion ("Steer now") of a queued Prompt in a Remote's Session is
//! carried out by the Remote, over the Pairing, exactly as that Server
//! carries out its own (#810): its Provider is asked to steer with the
//! Prompt at once, and a refusal reaches the Peer under the answer the
//! Remote gave.
use super::*;
use shaman::{
    managed_client::OriginClient,
    protocol::{
        AdmitPromptRequest, AgentIdentity, AgentSelection, CreateSessionRequest, InitialPrompt,
        ModelId, Prompt, PromptDelivery, PromptId, PromptStatus, ProviderId, SessionError,
        SessionErrorCode, SessionId,
    },
    provider::ProviderEvent,
};

fn prompt(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.into(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    }
}

async fn queue(remote: &OriginClient, session_id: SessionId, text: &str) -> Prompt {
    remote
        .admit_prompt(
            session_id,
            AdmitPromptRequest {
                prompt: prompt(text),
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect("queue a Prompt through the Remote")
}

#[tokio::test]
async fn a_prompt_promoted_in_a_remotes_session_steers_its_working_turn_at_once() {
    let (runtime, mut provider) = provider_support::ControlledProvider::new();
    let pair = paired_servers_with_runtime("remote-promotion", false, Some(runtime)).await;
    let workspace = tempfile::tempdir().unwrap();
    let remote = pair
        .connecting_client
        .for_origin(Origin::Remote("workstation".to_owned()));
    let session_id = pair
        .serving_client
        .for_origin(Origin::Local)
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: prompt("Keep working"),
            approval_posture: None,
        })
        .await
        .expect("create the Session")
        .session
        .id;
    let mut connection = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Provider starts")
        .succeed(AgentIdentity {
            agent: shaman::protocol::AgentId::new("remote-promotion"),
            selection: AgentSelection {
                provider: ProviderId::new("controlled"),
                model: ModelId::new("test"),
                options: Vec::new(),
            },
        });
    timeout(PROGRESS_DEADLINE, connection.next_turn())
        .await
        .expect("the Turn reaches the Provider")
        .succeed();

    let queued = queue(&remote, session_id, "Steer now, from the Peer").await;
    let promoted = remote
        .promote_prompt(session_id, queued.id)
        .await
        .expect("promote the queued Prompt through the Remote");
    assert_eq!(
        (promoted.delivery, promoted.status),
        (PromptDelivery::Steer, PromptStatus::Pending),
        "the Remote answers as it always has"
    );
    let steer = timeout(PROGRESS_DEADLINE, connection.next_steer())
        .await
        .expect("the Remote's Provider is asked to steer at once");
    assert_eq!(steer.prompt(), "Steer now, from the Peer");
    steer.succeed();
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = remote.read_session(session_id).await.unwrap();
            if snapshot
                .prompts
                .iter()
                .any(|read| read.id == queued.id && read.status == PromptStatus::Delivered)
            {
                let turn = snapshot.turns[0].id;
                assert!(snapshot.messages.iter().any(|message| {
                    message.turn_id == turn && message.content == "Steer now, from the Peer"
                }));
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the Peer reads the promoted Prompt delivered in the Turn it steered");

    // One the Remote refuses reaches the Peer under the Remote's answer, and
    // stays queued there.
    let gone = queue(&remote, session_id, "Cancelled before it is promoted").await;
    remote
        .cancel_prompt(session_id, gone.id)
        .await
        .expect("cancel the queued Prompt");
    let refused = remote
        .promote_prompt(session_id, gone.id)
        .await
        .expect_err("a Prompt no longer waiting is not promoted");
    assert_eq!(
        refused
            .downcast_ref::<SessionError>()
            .expect("the refusal is the Remote's")
            .code,
        SessionErrorCode::PromptNotPending
    );

    connection.emit(ProviderEvent::TurnCompleted);
    drop(connection);
    pair.shutdown().await;
}

fn git(directory: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Shaman Test")
        .env("GIT_AUTHOR_EMAIL", "shaman@example.invalid")
        .env("GIT_COMMITTER_NAME", "Shaman Test")
        .env("GIT_COMMITTER_EMAIL", "shaman@example.invalid")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A refusal newly reachable on the route, the one an admission gives a
/// steer into a Worktree recreated under a working Agent, reaches a Peer
/// through the Pairing as the Remote gave it, and the Prompt stays queued
/// there.
#[tokio::test]
async fn a_promotion_a_remote_refuses_as_its_admission_would_reaches_the_peer_as_it_was_given() {
    let (runtime, mut provider) = provider_support::ControlledProvider::new();
    let pair = paired_servers_with_runtime("remote-promotion-refused", false, Some(runtime)).await;
    let root = tempfile::tempdir().unwrap();
    let root_path = shaman::paths::canonical(root.path()).unwrap();
    let main = root_path.join("main");
    let linked = root_path.join("linked");
    std::fs::create_dir(&main).unwrap();
    git(&main, &["init", "-b", "main"]);
    git(
        &main,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    git(
        &main,
        &["worktree", "add", "-b", "topic", linked.to_str().unwrap()],
    );
    let remote = pair
        .connecting_client
        .for_origin(Origin::Remote("workstation".to_owned()));
    let session_id = pair
        .serving_client
        .for_origin(Origin::Local)
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: linked.clone(),
            },
            prompt: prompt("Keep working"),
            approval_posture: None,
        })
        .await
        .expect("create the Session")
        .session
        .id;
    let mut connection = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Provider starts")
        .succeed(AgentIdentity {
            agent: shaman::protocol::AgentId::new("remote-promotion"),
            selection: AgentSelection {
                provider: ProviderId::new("controlled"),
                model: ModelId::new("test"),
                options: Vec::new(),
            },
        });
    timeout(PROGRESS_DEADLINE, connection.next_turn())
        .await
        .expect("the Turn reaches the Provider")
        .succeed();
    let queued = queue(&remote, session_id, "Promote me into a recreated Worktree").await;

    std::fs::remove_dir_all(&linked).unwrap();
    let refused = remote
        .promote_prompt(session_id, queued.id)
        .await
        .expect_err("the Remote refuses the promotion");
    let refusal = refused
        .downcast_ref::<SessionError>()
        .expect("the refusal is the Remote's");
    assert_eq!(refusal.code, SessionErrorCode::InvalidWorkspace);
    assert!(
        refusal
            .message
            .contains("recreated while this Agent is still Working"),
        "{}",
        refusal.message
    );
    let kept = remote
        .read_session(session_id)
        .await
        .unwrap()
        .prompts
        .into_iter()
        .find(|read| read.id == queued.id)
        .expect("the Remote holds the Prompt");
    assert_eq!(
        (kept.delivery, kept.status),
        (PromptDelivery::Queue, PromptStatus::Pending),
        "the refused Prompt stays queued"
    );
    assert!(
        connection.try_next_steer().is_none(),
        "the Remote's Provider is asked nothing"
    );

    connection.emit(ProviderEvent::TurnCompleted);
    drop(connection);
    pair.shutdown().await;
}
