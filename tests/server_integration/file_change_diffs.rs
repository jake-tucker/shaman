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
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Edit the file".into(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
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
        let patches = client
            .file_change_diffs(session_id, activity_id)
            .await
            .unwrap_or_else(|error| panic!("{way}: {error:#}"));
        assert_eq!(patches, expected, "{way}");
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
