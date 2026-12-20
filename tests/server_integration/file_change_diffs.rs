//! A File Change's diffs are asked of the Server holding its Session, and a
//! Client turned toward a Remote is answered by the Remote, over the
//! Pairing, exactly as that Server answers its own (ADR-0085).
use super::*;
use shaman::{
    managed_client::OutlookClient,
    protocol::{
        Activity, ActivityId, AgentIdentity, AgentSelection, CreateSessionRequest, FileChangeDiffs,
        InitialPrompt, ModelId, PromptId, ProviderId, SessionId, file_change_diffs_path,
    },
    provider::{ProviderActivityId, ProviderEvent, ReportedDiffBody, ReportedFileDiff},
};

#[tokio::test]
async fn a_file_changes_diffs_are_answered_locally_and_through_a_remote_alike() {
    let (runtime, mut provider) = provider_support::ControlledProvider::new();
    let pair = paired_servers_with_runtime("file-change-diffs", false, Some(runtime)).await;
    let workspace = tempfile::tempdir().unwrap();
    let local = pair.serving_client.outlook(Outlook::Local);
    let remote = pair
        .connecting_client
        .outlook(Outlook::Remote("workstation".to_owned()));
    let session_id = local
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Edit the file".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create the Session")
        .session
        .id;
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Provider starts");
    let connection = start.succeed(AgentIdentity {
        agent: shaman::protocol::AgentId::new("file-change-diffs"),
        selection: AgentSelection {
            provider: ProviderId::new("controlled"),
            model: ModelId::new("test"),
            options: Vec::new(),
        },
    });
    let mut connection = connection;
    timeout(PROGRESS_DEADLINE, connection.next_turn())
        .await
        .expect("the Turn reaches the Provider")
        .succeed();
    let native = ProviderActivityId::new("native-file-change");
    connection.emit(ProviderEvent::FileChangeStarted {
        activity_id: native.clone(),
        changes: vec![shaman::protocol::FileChange::Add {
            path: "README.md".into(),
        }],
    });
    connection
        .emit_and_wait_until_observed(ProviderEvent::FileChangeProposed {
            activity_id: native,
            diffs: vec![ReportedFileDiff {
                change: shaman::protocol::FileChange::Add {
                    path: "README.md".into(),
                },
                body: ReportedDiffBody::WholeText("new line\n".to_owned()),
            }],
        })
        .await;
    let activity_id = file_change_with_diffs(&local, session_id).await;
    let expected = FileChangeDiffs {
        revision: 1,
        files: vec![shaman::protocol::FileDiff {
            path: "README.md".into(),
            patch: "--- /dev/null\n+++ b/README.md\n@@ -0,0 +1 @@\n+new line\n".to_owned(),
        }],
    };

    for (way, client) in [("locally", &local), ("through a Remote", &remote)] {
        assert_eq!(
            file_change_with_diffs(client, session_id).await,
            activity_id,
            "{way}: the Activity says it keeps diffs"
        );
        let diffs = client
            .file_change_diffs(session_id, activity_id)
            .await
            .unwrap_or_else(|error| panic!("{way}: {error:#}"));
        assert_eq!(diffs, expected, "{way}");
    }

    // A Serving Server answers a route it lacks with a bare not-found, as one
    // from before this route answers it, and that is what reaches a Client
    // through the Remote's proxy: which the Client reads as no diffs.
    let descriptor = pair.connecting.descriptor();
    let lacking = support::loopback_client()
        .get(format!(
            "{}/v1/remotes/workstation{}/from-a-later-build",
            descriptor.base_url,
            file_change_diffs_path(session_id, activity_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("ask the Remote for a route it lacks");
    assert_eq!(lacking.status(), reqwest::StatusCode::NOT_FOUND);
    let body = lacking.bytes().await.unwrap();
    assert!(
        serde_json::from_slice::<shaman::protocol::SessionError>(&body).is_err(),
        "a route the Serving Server lacks is answered saying nothing: {body:?}"
    );

    drop(connection);
    pair.shutdown().await;
}

#[tokio::test]
async fn a_remote_stopping_mid_answer_fails_the_diff_ask_cleanly() {
    let (runtime, mut provider) = provider_support::ControlledProvider::new();
    let mut pair =
        paired_servers_with_runtime("file-change-diffs-mid-answer", false, Some(runtime)).await;
    let workspace = tempfile::tempdir().unwrap();
    let local = pair.serving_client.outlook(Outlook::Local);
    let remote = pair
        .connecting_client
        .outlook(Outlook::Remote("workstation".to_owned()));
    let session_id = local
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Write a large file".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create the Session")
        .session
        .id;
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Provider starts");
    let mut connection = start.succeed(AgentIdentity {
        agent: shaman::protocol::AgentId::new("file-change-diffs"),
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

    // Build a ~160 KiB kept patch so the diff response spans many TCP chunks.
    let large_body: String = (0..1_600)
        .map(|i| format!("pub const LINE_{i:04}: &str = \"{}\";\n", "x".repeat(64)))
        .collect();
    let native = ProviderActivityId::new("native-large-file-change");
    connection.emit(ProviderEvent::FileChangeStarted {
        activity_id: native.clone(),
        changes: vec![shaman::protocol::FileChange::Add {
            path: "large.rs".into(),
        }],
    });
    connection
        .emit_and_wait_until_observed(ProviderEvent::FileChangeCompleted {
            activity_id: native,
            status: shaman::provider::ProviderFileChangeStatus::Completed,
            diffs: Some(vec![ReportedFileDiff {
                change: shaman::protocol::FileChange::Add {
                    path: "large.rs".into(),
                },
                body: ReportedDiffBody::WholeText(large_body),
            }]),
        })
        .await;
    connection
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;

    let activity_id = file_change_with_diffs(&remote, session_id).await;
    // Let any catalog traffic settle before arming the mid-answer cut.
    pair.wire
        .wait_until_answers_stop(Duration::from_millis(50))
        .await;

    // Arm a mid-answer cut after the first 2 KiB of the diff answer, ask the Remote for the diff,
    // and shut down the Serving Server once the answer has started and been cut mid-flight.
    pair.wire.cut_mid_answer_after(2048);
    let serving = pair.serving;
    let serving_client = pair.serving_client;
    let ask_future = remote.file_change_diffs(session_id, activity_id);
    let cut_and_stop = async {
        pair.wire.wait_for_mid_answer_cut().await;
        drop(connection);
        drop(serving_client);
        serving.shutdown().await.expect("stop Serving Server");
    };

    let (result, ()) = timeout(PROGRESS_DEADLINE, async {
        tokio::join!(ask_future, cut_and_stop)
    })
    .await
    .expect("asking a diff of a Remote that stops mid-answer settles promptly");

    assert!(
        result.is_err(),
        "a Remote stopping mid-answer must fail the diff ask rather than return truncated or empty diffs: {result:?}"
    );

    // Asking again once the Remote has stopped reports it unreachable rather than hanging or
    // returning empty diffs.
    let after_stop = timeout(
        PROGRESS_DEADLINE,
        remote.file_change_diffs(session_id, activity_id),
    )
    .await
    .expect("asking after the Remote stopped fails promptly")
    .expect_err("asking a stopped Remote for diffs fails");
    assert_eq!(
        pairing_error_code(&after_stop),
        SessionErrorCode::PairingConnectionFailed,
        "after the Remote stops, asking its diff reports the Pairing connection failed: {after_stop:#}"
    );

    drop(remote);
    drop(local);
    drop(pair.connecting_client);
    pair.connecting
        .shutdown()
        .await
        .expect("stop connecting Server");
}

/// The File Change of `session_id`, once its Activity says it keeps diffs.
async fn file_change_with_diffs(client: &OutlookClient, session_id: SessionId) -> ActivityId {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = client.read_session(session_id).await.expect("read Session");
            if let Some(id) = snapshot
                .activities
                .iter()
                .find_map(|activity| match activity {
                    Activity::FileChange {
                        id,
                        diff_summary: Some(_),
                        ..
                    } => Some(*id),
                    _ => None,
                })
            {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the File Change keeps its diffs")
}
