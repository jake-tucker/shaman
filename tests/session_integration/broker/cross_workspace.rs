//! `spawn_subagent` naming a `directory` (ADR 0042, ADR 0095): the Subagent
//! works in another directory of this Server's — another Workspace, a
//! Worktree of another Repository, or one of a bare Repository's — read as a
//! Move reads its destination, and its row in the delegating Transcript names
//! that Workspace where it is not the delegating Agent's own. No directory
//! within the Sidekick Workspace is taken, however it is spelled, and a
//! Sidekick, whose own Workspace is in no Repository, names a Worktree of a
//! Repository through the directory it gives.
//!
//! Each test acts as the MCP client a Provider harness is, as the rest of the
//! Broker suite does, against real temporary directories and Repositories.

use std::path::PathBuf;

use super::agent_moves::{canonical, commit, repository, the_user_asks_to_move};
use super::sidekick::{sidekick_directory, start_sidekick};
use super::subagent_worktrees::{Spawning, in_worktree};
use super::*;
use crate::session_integration::repositories::git;

const NAME: &str = "impl-965";

/// `spawn_subagent`'s arguments for a Codex Researcher working in
/// `directory`.
fn in_directory(directory: &Path) -> Value {
    let mut arguments = researcher("codex", "gpt-5.5", json!({}));
    arguments["directory"] = json!(directory);
    arguments
}

/// `spawn_subagent`'s arguments for a Codex Researcher working in the
/// Worktree `name` of the Repository `directory` lies in.
fn in_worktree_of(directory: &Path, name: &str) -> Value {
    let mut arguments = in_worktree(name);
    arguments["directory"] = json!(directory);
    arguments
}

/// The Subagent rows in `session_id`'s Transcript, in the order they stood.
async fn subagent_rows(descriptor: &RuntimeDescriptor, session_id: SessionId) -> Vec<Activity> {
    read_session(descriptor, session_id)
        .await
        .activities
        .into_iter()
        .filter(|activity| matches!(activity, Activity::Subagent { .. }))
        .collect()
}

/// The Workspace the row standing for `subagent` names, as it stood.
fn named_workspace(rows: &[Activity], subagent: SessionId) -> Option<PathBuf> {
    rows.iter()
        .find_map(|row| match row {
            Activity::Subagent {
                session_id,
                workspace_path,
                ..
            } if *session_id == subagent => Some(workspace_path.clone()),
            _ => None,
        })
        .expect("the Subagent stands as a row")
}

/// A directory of its own beside the fixtures, read canonically.
fn another_directory(root: &tempfile::TempDir, name: &str) -> PathBuf {
    let directory = root.path().join(name);
    std::fs::create_dir_all(&directory).expect("create another directory");
    canonical(&directory)
}

/// A Subagent spawned with a `directory` works there, in the Workspace it
/// lies in: its Provider starts there, the spawn answers it, its Session and
/// its entry in the tree work there, and the row standing for it in the
/// delegating Transcript names that Workspace. One spawned where its caller
/// works names none. The row keeps what it named as it stood, so the
/// Subagent Moving afterwards changes it no more than it changes a row naming
/// none, while the tree follows the Move.
#[tokio::test]
async fn a_subagent_spawned_in_another_directory_works_there_and_its_row_names_that_workspace() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let elsewhere = tempfile::tempdir().expect("create another Workspace");
    let mut spawning = Spawning::begin(state_dir.path(), "broker-cross-workspace", None).await;
    let descriptor = spawning.descriptor.clone();
    let notes = another_directory(&elsewhere, "notes");

    let answer = spawning
        .client
        .call_tool("spawn_subagent", in_directory(&notes))
        .await;
    assert_ne!(answer["isError"], json!(true), "{answer}");
    let answer = answer["structuredContent"].clone();
    assert_eq!(answer["directory"], json!(notes), "{answer}");
    assert_eq!(
        answer.get("origin"),
        None,
        "a Subagent on this server names no Remote"
    );
    let away: SessionId =
        serde_json::from_value(answer["session_id"].clone()).expect("a session_id");
    let away_provider = spawning.child_starts_in(&notes).await;

    let here = spawning
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let main = spawning.main.clone();
    let _here_provider = spawning.child_starts_in(&main).await;

    let away_session = read_session(&descriptor, away).await.session;
    assert_eq!(away_session.execution_directory.path, notes);
    assert_eq!(away_session.workspace.path, notes);
    let rows = subagent_rows(&descriptor, spawning.caller).await;
    assert_eq!(
        named_workspace(&rows, away),
        Some(notes.clone()),
        "the row names the Workspace the Subagent works in"
    );
    assert_eq!(
        named_workspace(&rows, here),
        None,
        "a row of one working where its caller does names none"
    );

    let (tree, mut updates) =
        crate::session_integration::subagent_tree::open_tree(&descriptor, spawning.caller).await;
    let entry = tree
        .subagents
        .iter()
        .find(|entry| entry.session_id == away)
        .expect("the Subagent stands in the tree");
    assert_eq!(entry.workspace_path, notes);
    assert!(entry.brokered);
    assert_eq!(entry.provider, Some(ProviderId::new("codex")));
    let mut revision = tree.revision;

    let drafts = another_directory(&elsewhere, "drafts");
    // The Move applies once the stretch its Delegation began settles.
    the_user_asks_to_move(&descriptor, away, &drafts).await;
    away_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let changes = changes_until(&mut updates, &mut revision, |change| {
        matches!(
            change,
            SubagentTreeChange::SubagentWorkspaceChanged { session_id, .. } if *session_id == away
        )
    })
    .await;
    assert!(
        matches!(
            changes.last(),
            Some(SubagentTreeChange::SubagentWorkspaceChanged { workspace_path, .. })
                if *workspace_path == drafts
        ),
        "the tree follows a Subagent's Move into another Workspace: {changes:?}"
    );
    let rows = subagent_rows(&descriptor, spawning.caller).await;
    assert_eq!(
        named_workspace(&rows, away),
        Some(notes),
        "while its row names the Workspace it worked in as the row stood"
    );

    let user =
        super::sidekick::workspaces::connected_client(state_dir.path(), "broker-cross-workspace")
            .await;
    let drafts_workspace = read_session(&descriptor, away).await.session.workspace;
    user.set_workspace_icon(&drafts_workspace.id, "dev-rust")
        .await
        .expect("the user chooses the Workspace's Icon");
    let changes = changes_until(&mut updates, &mut revision, |change| {
        matches!(
            change,
            SubagentTreeChange::SubagentWorkspaceChanged {
                session_id,
                workspace_icon: Some(_),
                ..
            } if *session_id == away
        )
    })
    .await;
    assert!(
        matches!(
            changes.last(),
            Some(SubagentTreeChange::SubagentWorkspaceChanged { workspace_icon: Some(icon), .. })
                if icon == "dev-rust"
        ),
        "and its Workspace's Icon changing: {changes:?}"
    );

    spawning.shutdown().await;
}

/// A Worktree named beside a `directory` is a Worktree of the Repository that
/// directory lies in, made from the commit it stands at, whatever Repository
/// the caller works in; and a bare Repository's root, where nothing works but
/// in a Worktree, is taken only with one.
#[tokio::test]
async fn a_worktree_named_beside_a_directory_is_one_of_that_directorys_repository() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixtures = tempfile::tempdir().expect("create the fixtures' root");
    let mut spawning =
        Spawning::begin(state_dir.path(), "broker-cross-workspace-worktree", None).await;
    let other = fixtures.path().join("other");
    repository(&other);
    commit(&other, "the other Repository's own");
    let other = canonical(&other);

    let answer = spawning
        .client
        .call_tool("spawn_subagent", in_worktree_of(&other, NAME))
        .await;
    assert_ne!(answer["isError"], json!(true), "{answer}");
    let worktree = other.join(".worktrees").join(NAME);
    assert_eq!(
        answer["structuredContent"]["worktree"]["outcome"],
        json!("created"),
        "{answer}"
    );
    assert_eq!(
        answer["structuredContent"]["worktree"]["directory"],
        json!(worktree)
    );
    assert_eq!(answer["structuredContent"]["directory"], json!(worktree));
    let _child = spawning.child_starts_in(&worktree).await;
    assert!(
        !spawning.main.join(".worktrees").exists(),
        "nothing is made in the caller's own Repository"
    );

    git(fixtures.path(), &["clone", "--bare", "other", "bare.git"]);
    let bare = canonical(&fixtures.path().join("bare.git"));
    let refused = spawning
        .client
        .refusal("spawn_subagent", in_directory(&bare))
        .await;
    assert!(
        refused.contains("bare repository") && refused.ends_with("Nothing was spawned."),
        "{refused}"
    );
    let answer = spawning
        .client
        .call_tool("spawn_subagent", in_worktree_of(&bare, "bare-work"))
        .await;
    assert_ne!(answer["isError"], json!(true), "{answer}");
    assert_eq!(
        answer["structuredContent"]["worktree"]["outcome"],
        json!("created"),
        "a bare Repository's root is taken with a Worktree: {answer}"
    );
    let made = PathBuf::from(
        answer["structuredContent"]["worktree"]["directory"]
            .as_str()
            .expect("the Worktree's directory"),
    );
    let _bare_child = spawning.child_starts_in(&made).await;

    spawning.shutdown().await;
}

/// A directory that cannot be had for a Subagent is refused saying why, and
/// nothing is spawned: a relative path, one where nothing stands, and the
/// Sidekick Workspace, anything within it, and either reached another way.
#[tokio::test]
async fn no_directory_a_subagent_cannot_work_in_is_taken() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixtures = tempfile::tempdir().expect("create the fixtures' root");
    let mut spawning =
        Spawning::begin(state_dir.path(), "broker-cross-workspace-refusals", None).await;
    let sidekick = sidekick_directory(&spawning.descriptor).await;
    let within = sidekick.join("notes").join("deep");
    std::fs::create_dir_all(&within).expect("make a directory within the Sidekick Workspace");

    let relative = spawning
        .client
        .refusal(
            "spawn_subagent",
            in_directory(Path::new("relative").join("path").as_path()),
        )
        .await;
    assert!(relative.contains("is relative"), "{relative}");
    let missing = spawning
        .client
        .refusal(
            "spawn_subagent",
            in_directory(&fixtures.path().join("nowhere")),
        )
        .await;
    assert!(
        missing.contains("No directory Shaman can read stands at"),
        "{missing}"
    );
    let sheltered = vec![sidekick.clone(), within.clone()];
    #[cfg(unix)]
    let sheltered = {
        let link = fixtures.path().join("into-the-sidekick");
        std::os::unix::fs::symlink(&within, &link).expect("link into the Sidekick Workspace");
        let mut sheltered = sheltered;
        sheltered.push(link);
        sheltered
    };
    for directory in sheltered {
        let refused = spawning
            .client
            .refusal("spawn_subagent", in_directory(&directory))
            .await;
        assert!(
            refused.contains("lies within the sidekick workspace")
                && refused.ends_with("Nothing was spawned."),
            "{} is refused: {refused}",
            directory.display()
        );
    }
    assert!(
        spawning.hosted.codex.try_next_start().is_none(),
        "no Subagent's Provider was started"
    );
    assert!(
        subagent_rows(&spawning.descriptor, spawning.caller)
            .await
            .is_empty(),
        "and no row stands for one"
    );

    spawning.shutdown().await;
}

/// A Sidekick works in the Sidekick Workspace, which is in no Repository: a
/// Worktree it names alone is refused, saying to name a directory of the
/// Repository beside it, and one it names beside such a directory is made
/// there, its Subagent working in it.
#[tokio::test]
async fn a_sidekick_names_a_worktree_of_a_repository_through_its_directory() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixtures = tempfile::tempdir().expect("create the fixtures' root");
    let mut hosted = host_providers(state_dir.path(), "broker-sidekick-worktree", None).await;
    let descriptor = hosted.server.descriptor().clone();
    let (sidekick_id, mut sidekick, _sidekick_provider) =
        start_sidekick(&descriptor, &mut hosted.claude).await;
    let atlas = fixtures.path().join("atlas");
    repository(&atlas);
    let atlas = canonical(&atlas);

    let refused = sidekick.refusal("spawn_subagent", in_worktree(NAME)).await;
    assert!(
        refused.contains(
            "give `directory`, a directory of the repository the worktree is to be \
             made in, beside `worktree`"
        ),
        "{refused}"
    );

    let answer = sidekick
        .call_tool("spawn_subagent", in_worktree_of(&atlas, NAME))
        .await;
    assert_ne!(answer["isError"], json!(true), "{answer}");
    let worktree = atlas.join(".worktrees").join(NAME);
    assert_eq!(
        answer["structuredContent"]["worktree"]["directory"],
        json!(worktree)
    );
    let start = next_start(&mut hosted.codex).await;
    assert_eq!(start.execution_directory(), worktree);
    let child: SessionId =
        serde_json::from_value(answer["structuredContent"]["session_id"].clone())
            .expect("a session_id");
    assert_eq!(
        named_workspace(&subagent_rows(&descriptor, sidekick_id).await, child),
        Some(atlas),
        "the Sidekick's row names the Workspace its Subagent works in"
    );

    hosted.server.shutdown().await.expect("shut down server");
}

/// No Session Moves anywhere within the Sidekick Workspace, as no Subagent is
/// spawned there: a Sidekick Moving a Subagent of its own — which it may Move
/// anywhere else — is refused a directory within it, however it is reached.
#[tokio::test]
async fn no_subagent_moves_where_it_could_not_be_spawned() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixtures = tempfile::tempdir().expect("create the fixtures' root");
    let mut hosted = host_providers(state_dir.path(), "broker-sidekick-move-guard", None).await;
    let descriptor = hosted.server.descriptor().clone();
    let (_sidekick_id, mut sidekick, _sidekick_provider) =
        start_sidekick(&descriptor, &mut hosted.claude).await;
    let notes = another_directory(&fixtures, "notes");
    let within = sidekick_directory(&descriptor).await.join("drafts");
    std::fs::create_dir_all(&within).expect("make a directory within the Sidekick Workspace");

    let answer = sidekick
        .call_tool("spawn_subagent", in_directory(&notes))
        .await;
    assert_ne!(answer["isError"], json!(true), "{answer}");
    let child: SessionId =
        serde_json::from_value(answer["structuredContent"]["session_id"].clone())
            .expect("a session_id");
    next_start(&mut hosted.codex).await;

    let refused = sidekick
        .refusal(
            "move_session",
            json!({ "session_id": child, "directory": within }),
        )
        .await;
    assert!(refused.contains("Sidekick Workspace"), "{refused}");
    assert_eq!(
        read_session(&descriptor, child)
            .await
            .session
            .execution_directory
            .path,
        notes,
        "and it stays where it works"
    );

    hosted.server.shutdown().await.expect("shut down server");
}

/// A Worktree a Subagent was made of another Repository than its parent
/// works in is Reclaimed as the parent's deletion takes it, as one of the
/// parent's own Repository would be: every Repository the deleted tree
/// worked in is looked at, once what ran there has stopped.
#[tokio::test]
async fn deleting_a_session_reclaims_the_worktree_its_subagent_worked_in_of_another_repository() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixtures = tempfile::tempdir().expect("create the fixtures' root");
    let plain = fixtures.path().join("plain");
    std::fs::create_dir_all(&plain).expect("create a directory in no Repository");
    let plain = canonical(&plain);
    let other = fixtures.path().join("other");
    repository(&other);
    commit(&other, "the other Repository's own");
    let other = canonical(&other);
    // No scheduled pass reclaims anything here: the deletion's own does.
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-cross-workspace-reclaim",
        None,
        shaman::server::ServerTimings::default().without_scheduled_worktree_reclaim(),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let (caller, handoff, mut caller_provider) = start_session(
        &descriptor,
        &mut hosted.claude,
        &plain,
        default_selection(&claude_models()),
    )
    .await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    let answer = client
        .call_tool("spawn_subagent", in_worktree_of(&other, NAME))
        .await;
    assert_ne!(answer["isError"], json!(true), "{answer}");
    let worktree = other.join(".worktrees").join(NAME);
    let start = next_start(&mut hosted.codex).await;
    let mut child = start.succeed(AgentIdentity {
        agent: AgentId::new("codex-agent"),
        selection: default_selection(&codex_models()),
    });
    timeout(PROGRESS_DEADLINE, child.next_turn())
        .await
        .expect("the Delegation reaches the Subagent's Provider")
        .succeed();
    child
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    timeout(PROGRESS_DEADLINE, caller_provider.next_steer())
        .await
        .expect("the Subagent's Report reaches the caller's working Turn")
        .succeed();
    caller_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    assert!(worktree.is_dir(), "the Subagent works in its Worktree");

    timeout(PROGRESS_DEADLINE, async {
        loop {
            let deleted = crate::support::loopback_client()
                .delete(format!("{}/v1/sessions/{caller}", descriptor.base_url))
                .bearer_auth(&descriptor.token)
                .send()
                .await
                .expect("ask to delete the Session");
            if deleted.status() == reqwest::StatusCode::NO_CONTENT {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the settled Session is deleted");
    timeout(PROGRESS_DEADLINE, async {
        while worktree.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the Subagent's Worktree of the other Repository is reclaimed");

    hosted.server.shutdown().await.expect("shut down server");
}
