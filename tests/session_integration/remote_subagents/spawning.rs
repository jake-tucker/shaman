//! `POST /v1/brokered-subagents`: a Peer spawning a remote brokered Subagent
//! here, beneath a Session of its own, which lives here as a Subagent's
//! Session heading a tree of its own, listed nowhere, and answers a retry of
//! the same spawn as it answered the spawn.

use super::*;

#[tokio::test]
async fn a_peer_spawns_a_subagent_that_lives_here_as_its_own_listed_nowhere() {
    let mut paired = PairedServers::start("remote-spawn", timings()).await;
    let (parent, root) = (SessionId::new(), SessionId::new());
    let session_id = SessionId::new();
    let request = spawn_request(session_id, parent, root, paired.serving.workspace());

    let answer = spawned(&paired.peer, &request).await;
    assert_eq!(answer.session_id, session_id, "the Peer's own id names it");
    assert_eq!(answer.worktree, None);
    let (_, delegated) = run_spawned(&mut paired.serving.provider).await;
    let peer_name = paired
        .serving
        .peers()
        .await
        .into_iter()
        .find(|peer| peer.fingerprint == paired.peer_fingerprint)
        .expect("the Serving Server lists its Peer")
        .name;
    assert_eq!(
        delegated,
        format!(
            "Delegated to you through Shaman by the agent \"planner\" on {peer_name}.\n\n\
             Map the seams of the storage layer."
        ),
        "the Delegation reaches the Subagent's Provider naming who sent it, and from where"
    );

    let snapshot = read_session(&paired.serving, session_id).await;
    let remote_parent = snapshot
        .session
        .remote_parent
        .clone()
        .expect("the Subagent's Session names the Peer's Session it was spawned beneath");
    assert_eq!(remote_parent.peer_fingerprint, paired.peer_fingerprint);
    assert_eq!(remote_parent.parent_session_id, parent);
    assert_eq!(remote_parent.root_session_id, root);
    assert_eq!(
        remote_parent.subagent_name.as_deref(),
        Some("researcher"),
        "the Subagent keeps the name the Peer's Delegation gave it"
    );
    assert_eq!(snapshot.session.parent, None, "no Session here spawned it");
    assert!(snapshot.session.is_subagent());
    assert_eq!(snapshot.turns[0].id, answer.turn_id);

    let listed = paired
        .serving
        .ask(Method::GET, "/v1/sessions", None)
        .await
        .text()
        .await
        .expect("read the listing");
    assert!(
        !listed.contains(&session_id.to_string()),
        "a Subagent's Session is listed nowhere: {listed}"
    );

    let retried = spawned(&paired.peer, &request).await;
    assert_eq!(retried, answer, "a retry is answered as the spawn was");
    assert!(
        paired.serving.provider.try_next_start().is_none(),
        "and spawns nothing more"
    );

    paired.shutdown().await;
}

#[tokio::test]
async fn only_a_peer_spawns_one_and_none_takes_anothers() {
    let paired = PairedServers::start("remote-spawn-owner", timings()).await;
    let session_id = SessionId::new();
    let request = spawn_request(
        session_id,
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );

    let asked_locally = paired
        .serving
        .ask(Method::POST, "/v1/brokered-subagents", Some(&request))
        .await;
    assert_eq!(
        refused_with(asked_locally).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "a Client of the Serving Server spawns no remote brokered Subagent"
    );

    spawned(&paired.peer, &request).await;
    let (other, _) = paired.another_peer("remote-spawn-owner", timings()).await;
    assert_eq!(
        refused_with(spawn(&other, &request).await).await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
        "another Peer naming the same Session is refused"
    );

    other.shutdown().await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_spawn_past_the_peers_caps_or_this_servers_is_refused() {
    let paired = PairedServers::start("remote-spawn-caps", timings()).await;
    let workspace = paired.serving.workspace().to_owned();
    let mut too_deep = spawn_request(
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        &workspace,
    );
    too_deep["ancestor_depth"] = json!(2);
    too_deep["origin_max_depth"] = json!(2);
    assert_eq!(
        refused_with(spawn(&paired.peer, &too_deep).await).await,
        (StatusCode::CONFLICT, SessionErrorCode::SubagentCapReached),
        "the Subagent would stand deeper than the Peer allows"
    );

    let root = SessionId::new();
    let mut first = spawn_request(SessionId::new(), SessionId::new(), root, &workspace);
    first["origin_max_concurrent"] = json!(1);
    spawned(&paired.peer, &first).await;
    let mut second = spawn_request(SessionId::new(), SessionId::new(), root, &workspace);
    second["origin_max_concurrent"] = json!(1);
    assert_eq!(
        refused_with(spawn(&paired.peer, &second).await).await,
        (StatusCode::CONFLICT, SessionErrorCode::SubagentCapReached),
        "the Peer's tree already has as many working here as it allows"
    );
    let mut elsewhere = spawn_request(
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        &workspace,
    );
    elsewhere["origin_max_concurrent"] = json!(1);
    spawned(&paired.peer, &elsewhere).await;

    paired.shutdown().await;
}

#[tokio::test]
async fn a_spawn_naming_no_directory_this_server_reads_is_refused() {
    let paired = PairedServers::start("remote-spawn-directory", timings()).await;
    let missing = paired.serving.workspace().join("missing");
    let request = spawn_request(
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        &missing,
    );
    assert_eq!(
        refused_with(spawn(&paired.peer, &request).await).await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidWorkspace
        ),
    );
    let mut relative = request.clone();
    relative["directory"] = json!("relative/path");
    relative["session_id"] = json!(SessionId::new());
    assert_eq!(
        refused_with(spawn(&paired.peer, &relative).await).await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidWorkspace
        ),
    );

    paired.shutdown().await;
}

#[tokio::test]
async fn a_spawn_naming_a_worktree_begins_at_its_root_in_the_named_directorys_repository() {
    use crate::session_integration::repositories::git;
    use shaman::protocol::WorktreeOutcome;

    let mut paired = PairedServers::start("remote-spawn-worktree", timings()).await;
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
    let mut request = spawn_request(
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        &repository,
    );
    request["worktree"] = json!("map-seams");

    let answer = spawned(&paired.peer, &request).await;
    let worktree = answer
        .worktree
        .expect("the spawn names the Worktree it found");
    assert_eq!(worktree.name, "map-seams");
    assert_eq!(worktree.outcome, WorktreeOutcome::Created);
    assert_eq!(answer.execution_directory.path, worktree.directory);
    let start = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
        .await
        .expect("the Subagent's Provider is asked to start");
    assert_eq!(
        shaman::paths::canonical(start.execution_directory()).unwrap(),
        shaman::paths::canonical(&worktree.directory).unwrap(),
        "the Subagent begins at the Worktree's root"
    );

    paired.shutdown().await;
}

#[tokio::test]
async fn a_spawn_into_the_sidekick_workspace_or_a_bare_repositorys_root_is_refused() {
    use crate::session_integration::repositories::git;

    let paired = PairedServers::start("remote-spawn-refused-places", timings()).await;
    let sidekick: Value = paired
        .serving
        .ask(Method::POST, "/v1/workspaces/sidekick", None)
        .await
        .json()
        .await
        .expect("decode the Sidekick Workspace");
    let sidekick = std::path::PathBuf::from(
        sidekick["workspace"]["path"]
            .as_str()
            .expect("the Sidekick Workspace has a path"),
    );
    let within = sidekick.join("notes");
    std::fs::create_dir_all(&within).expect("make a directory within the Sidekick Workspace");
    for directory in [&sidekick, &within] {
        let request = spawn_request(
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            directory,
        );
        assert_eq!(
            refused_with(spawn(&paired.peer, &request).await).await,
            (
                StatusCode::CONFLICT,
                SessionErrorCode::SidekickWorkspaceSession
            ),
            "{}",
            directory.display()
        );
    }

    let bare = paired.serving.workspace().join("atlas.git");
    std::fs::create_dir_all(&bare).expect("create a bare Repository");
    git(&bare, &["init", "--bare"]);
    let request = spawn_request(SessionId::new(), SessionId::new(), SessionId::new(), &bare);
    assert_eq!(
        refused_with(spawn(&paired.peer, &request).await).await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidWorkspace
        ),
        "a bare Repository's root is no place to work without a Worktree"
    );

    paired.shutdown().await;
}

#[tokio::test]
async fn retries_of_one_spawn_racing_each_other_spawn_it_once_and_are_answered_alike() {
    let mut paired = PairedServers::start("remote-spawn-race", timings()).await;
    let request = spawn_request(
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );
    let (first, second) =
        tokio::join!(spawn(&paired.peer, &request), spawn(&paired.peer, &request));
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(second.status(), StatusCode::OK, "{:?}", second.text().await);
    let first: SpawnBrokeredSubagentResponse = first.json().await.expect("decode the answer");
    let second: SpawnBrokeredSubagentResponse = spawn(&paired.peer, &request)
        .await
        .json()
        .await
        .expect("decode the answer");
    assert_eq!(first, second);
    run_spawned(&mut paired.serving.provider).await;
    assert!(
        paired.serving.provider.try_next_start().is_none(),
        "it was spawned once"
    );

    paired.shutdown().await;
}

#[tokio::test]
async fn this_servers_own_caps_hold_a_peers_tree_where_they_are_lower_than_the_peers() {
    use shaman::protocol::SettingMutation;

    let paired = PairedServers::start("remote-spawn-own-caps", timings()).await;
    paired
        .serving
        .mutate_setting(SettingMutation::BrokerMaxConcurrentSubagents { value: Some(1) })
        .await;
    paired
        .serving
        .mutate_setting(SettingMutation::BrokerMaxDepth { value: Some(2) })
        .await;
    let workspace = paired.serving.workspace().to_owned();

    let mut too_deep = spawn_request(
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        &workspace,
    );
    too_deep["ancestor_depth"] = json!(2);
    too_deep["origin_max_depth"] = json!(5);
    assert_eq!(
        refused_with(spawn(&paired.peer, &too_deep).await).await,
        (StatusCode::CONFLICT, SessionErrorCode::SubagentCapReached),
        "the Subagent would stand deeper than this Server allows, though the Peer allows it"
    );

    let root = SessionId::new();
    let mut first = spawn_request(SessionId::new(), SessionId::new(), root, &workspace);
    first["origin_max_concurrent"] = json!(5);
    spawned(&paired.peer, &first).await;
    let mut second = spawn_request(SessionId::new(), SessionId::new(), root, &workspace);
    second["origin_max_concurrent"] = json!(5);
    assert_eq!(
        refused_with(spawn(&paired.peer, &second).await).await,
        (StatusCode::CONFLICT, SessionErrorCode::SubagentCapReached),
        "the tree has as many working here as this Server allows, though the Peer allows more"
    );

    paired.shutdown().await;
}
