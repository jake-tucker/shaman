//! Spawning a brokered Subagent on a Remote: the Subagent the Remote spawns,
//! the row standing for it in the delegating Transcript, what the Agent is
//! answered, and the Report it is given as the Subagent's work settles.

use super::*;

#[tokio::test]
async fn a_spawn_naming_a_remote_spawns_the_subagent_there_and_stands_a_row_naming_the_remote() {
    let mut paired = PairedServers::start("remote-delegation-spawn", timings()).await;
    let remote = the_remote(&paired).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let directory = paired.serving.workspace().to_owned();

    let answer = spawn_remote(&mut delegating, &directory).await;
    let (_, delivered) = run_spawned(&mut paired.serving.provider).await;

    let session_id: SessionId =
        serde_json::from_value(answer["session_id"].clone()).expect("a session_id");
    assert_eq!(answer["origin"], json!(REMOTE), "{answer}");
    assert!(
        answer.get("worktree").is_none(),
        "a spawn naming no worktree answers none: {answer}"
    );
    assert!(
        delivered.ends_with("Map the seams of the storage layer."),
        "{delivered}"
    );
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the delegating Transcript holds the remote Subagent's row",
        |snapshot| !rows_for(snapshot, session_id).is_empty(),
    )
    .await;
    let Activity::Subagent {
        status,
        origin,
        origin_fingerprint,
        brokered,
        workspace_path,
        name,
        description,
        ..
    } = rows_for(&parent, session_id)[0]
    else {
        unreachable!()
    };
    assert_eq!(*status, ActivityStatus::Active);
    assert_eq!(origin.as_deref(), Some(REMOTE));
    assert_eq!(
        origin_fingerprint.as_deref(),
        Some(remote.fingerprint.as_str())
    );
    assert!(*brokered);
    assert!(
        workspace_path.is_some(),
        "a remote row names where it works"
    );
    assert_eq!(name, "Researcher");
    assert_eq!(description, "Map the seams");
    assert!(
        parent.session.working_since.is_some(),
        "the parent works while its remote Subagent does"
    );
    assert!(
        read_session(&paired.serving, session_id)
            .await
            .session
            .remote_parent
            .is_some(),
        "the Subagent lives on the Remote"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_remote_subagents_settled_stretch_settles_its_row_and_reports_naming_the_remote() {
    let mut paired = PairedServers::start("remote-delegation-report", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;

    write_agent_message(&provider, "The seams are mapped.").await;
    complete(&provider).await;

    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("on the remote \"studio\""), "{report}");
    assert!(report.contains("completed"), "{report}");
    assert!(report.contains("The seams are mapped."), "{report}");
    assert!(report.contains(&session_id.to_string()), "{report}");
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the remote Subagent's row settles completed",
        |snapshot| {
            latest_row_status(snapshot, session_id)
                .is_some_and(|(status, _)| status == ActivityStatus::Completed)
        },
    )
    .await;
    assert!(
        latest_row_status(&parent, session_id)
            .and_then(|(_, duration)| duration)
            .is_some(),
        "a settled remote row says how long it worked"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_spawn_the_remote_refuses_is_refused_in_its_words_and_stands_no_row() {
    let mut paired = PairedServers::start("remote-delegation-spawn-refused", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let missing = paired.serving.workspace().join("missing");

    let refused = delegating
        .client
        .refusal("spawn_subagent", remote_researcher(&missing))
        .await;

    assert!(
        refused.contains("No directory Shaman can read"),
        "{refused}"
    );
    assert!(refused.contains("Nothing was spawned."), "{refused}");
    let parent = read_session(&paired.peer, delegating.caller).await;
    assert!(
        !parent
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::Subagent { .. })),
        "a refused spawn stands no row"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_remote_lists_its_own_sidekick_workspace_to_a_sidekick_here_as_the_sidekicks() {
    let mut paired = PairedServers::start("remote-delegation-their-sidekick", timings()).await;
    // A Session works in the Remote's own Sidekick Workspace, so it lists it.
    let _theirs = sidekick(&mut paired.serving).await;
    let resolved: shaman::protocol::ResolvedWorkspace = paired
        .serving
        .ask(Method::POST, "/v1/workspaces/sidekick", None)
        .await
        .json()
        .await
        .expect("decode the Sidekick Workspace");
    let mut ours = sidekick(&mut paired.peer).await;

    let listing = ours
        .client
        .call_tool("list_workspaces", json!({ "origin": REMOTE }))
        .await;
    assert_ne!(listing["isError"], json!(true), "{listing}");
    let rows = listing["structuredContent"]["workspaces"]
        .as_array()
        .expect("the Remote lists its Workspaces")
        .clone();
    let marked = rows
        .iter()
        .filter(|row| row["sidekick"] == json!(true))
        .collect::<Vec<_>>();
    let [theirs] = marked.as_slice() else {
        panic!("one Workspace is the Remote's Sidekick Workspace: {rows:?}");
    };
    assert_eq!(
        theirs["workspace_id"],
        json!(resolved.workspace.id),
        "{theirs}"
    );
    assert!(
        rows.iter()
            .filter(|row| row["workspace_id"] != json!(resolved.workspace.id))
            .all(|row| row.get("sidekick").is_none()),
        "no other Workspace says it is one: {rows:?}"
    );
    paired.shutdown().await;
}
