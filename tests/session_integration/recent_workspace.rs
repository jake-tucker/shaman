//! Where a Client with no directory of its own to begin in opens: the
//! Workspace most recently worked in on its own Server, as the desktop app
//! asks as it opens. Each test drives the Server as that Client does and
//! asserts on what the ask answers.

use std::{path::Path, sync::Arc, time::Duration};

use shaman::{
    managed_client::ManagedClient,
    protocol::{RecentWorkspaceRequest, ResolvedWorkspace, Session, WorkspaceUnavailability},
    server::{ServerConfig, ServerTimings},
    source_control::GitSourceControl,
};
use tokio::time::timeout;

use crate::session_integration::{
    failing_provider_support::{FailingProviderRuntime, spawn_with_failing_provider},
    server_support::PROGRESS_DEADLINE,
    workspace_discovery::{Gate, OpensOnDrop, StallsWithin},
    workspace_registry::{
        canonical, connected_client, landing_workspace, listed, listed_caught_up, prompt_again,
        quiet_request, repository, settled,
    },
};

/// What the Server answers a Client that opens with no directory of its own,
/// `fallback` being where it stands when there is nowhere else.
async fn opened(client: &ManagedClient, fallback: &Path) -> ResolvedWorkspace {
    client
        .recent_workspace(RecentWorkspaceRequest {
            fallback: fallback.to_owned(),
        })
        .await
        .expect("ask where a Client with no directory of its own opens")
}

/// A Session begun in `directory` and left at rest, so its Workspace is the
/// one worked in last.
async fn worked_in(client: &ManagedClient, directory: &Path) -> Session {
    let session = client
        .create_session(quiet_request(directory, "Begin"))
        .await
        .expect("create a Session")
        .session;
    settled(client, session.id).await;
    session
}

/// The Workspace a Session last changed in is where such a Client opens, in
/// the directory choosing that Workspace would stand it in — a Repository's
/// main Worktree — and work in another Workspace moves where the next one
/// opens.
#[tokio::test]
async fn a_client_with_no_directory_opens_in_the_workspace_most_recently_worked_in() {
    const CHANNEL: &str = "recent-workspace-worked-in";
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let home = tempfile::tempdir().expect("create the fallback directory");
    let notes = tempfile::tempdir().expect("create the notes Workspace");
    let drafts = tempfile::tempdir().expect("create the drafts Workspace");
    repository(drafts.path());
    let server = spawn_with_failing_provider(
        ServerConfig::new(state_dir.path(), CHANNEL).expect("configure"),
    )
    .await
    .expect("spawn server");
    let client = connected_client(state_dir.path(), CHANNEL).await;
    let noted = worked_in(&client, notes.path()).await;
    let drafted = worked_in(&client, drafts.path()).await;

    let first = opened(&client, home.path()).await;
    assert_eq!(
        (
            first.workspace.id.clone(),
            first.execution_directory.map(|directory| directory.path),
            first.checkout.map(|checkout| checkout.root),
        ),
        (
            drafted.workspace.id.clone(),
            Some(canonical(drafts.path())),
            Some(canonical(drafts.path())),
        ),
        "the Workspace worked in last is where it opens, in its main Worktree"
    );

    prompt_again(&client, noted.id).await;
    assert_eq!(
        opened(&client, home.path()).await.workspace.id,
        noted.workspace.id,
        "work in the Workspace behind moves where the next one opens"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// Where no Session has worked anywhere, such a Client opens in the
/// directory it named to fall back on — never in a Workspace the Server
/// merely knows of, which nothing says the reader last worked in.
#[tokio::test]
async fn a_client_with_no_directory_opens_in_its_fallback_where_no_workspace_was_worked_in() {
    const CHANNEL: &str = "recent-workspace-none-worked-in";
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let home = tempfile::tempdir().expect("create the fallback directory");
    let known = tempfile::tempdir().expect("create a Workspace only known of");
    let server = spawn_with_failing_provider(
        ServerConfig::new(state_dir.path(), CHANNEL).expect("configure"),
    )
    .await
    .expect("spawn server");
    let client = connected_client(state_dir.path(), CHANNEL).await;
    let described = landing_workspace(&client, known.path()).await;
    client
        .set_workspace_description(&described.id, Some(&described.path), "Only known of.")
        .await
        .expect("describe a Workspace no Session works in");
    assert_eq!(
        listed(&client)
            .await
            .into_iter()
            .map(|workspace| workspace.id)
            .collect::<Vec<_>>(),
        std::slice::from_ref(&described.id),
        "the Server knows of a Workspace no Session has worked in"
    );

    let opened = opened(&client, home.path()).await;
    assert_eq!(
        (
            opened.workspace.path.clone(),
            opened.execution_directory.map(|directory| directory.path)
        ),
        (canonical(home.path()), Some(canonical(home.path()))),
        "it opens in the directory it named"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// The Sidekick Workspace is no body of work to open in, however lately its
/// Sidekick worked: such a Client opens in the Workspace worked in before it.
#[tokio::test]
async fn a_client_with_no_directory_never_opens_in_the_sidekick_workspace() {
    const CHANNEL: &str = "recent-workspace-sidekick";
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let home = tempfile::tempdir().expect("create the fallback directory");
    let notes = tempfile::tempdir().expect("create the notes Workspace");
    let server = spawn_with_failing_provider(
        ServerConfig::new(state_dir.path(), CHANNEL).expect("configure"),
    )
    .await
    .expect("spawn server");
    let client = connected_client(state_dir.path(), CHANNEL).await;
    let noted = worked_in(&client, notes.path()).await;
    let sidekick = client
        .sidekick_workspace()
        .await
        .expect("ask for the Sidekick Workspace");
    let directory = sidekick
        .execution_directory
        .expect("the Sidekick Workspace is somewhere a Session can work")
        .path;
    worked_in(&client, &directory).await;
    assert_eq!(
        listed(&client).await[0].id,
        sidekick.workspace.id,
        "the Sidekick Workspace is the one worked in last"
    );

    assert_eq!(
        opened(&client, home.path()).await.workspace.id,
        noted.workspace.id,
        "it opens in the Workspace worked in before the Sidekick's"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// A Workspace that cannot be opened is passed over for the one worked in
/// before it, whether or not the Server has yet read that its directory is
/// gone, and where none can be opened such a Client opens in its fallback.
#[tokio::test]
async fn a_client_with_no_directory_passes_over_a_workspace_that_cannot_be_opened() {
    const CHANNEL: &str = "recent-workspace-unavailable";
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let home = tempfile::tempdir().expect("create the fallback directory");
    let holder = tempfile::tempdir().expect("create a directory for the Workspaces");
    let notes = holder.path().join("notes");
    let drafts = holder.path().join("drafts");
    let server = spawn_with_failing_provider(
        ServerConfig::new(state_dir.path(), CHANNEL).expect("configure"),
    )
    .await
    .expect("spawn server");
    let client = connected_client(state_dir.path(), CHANNEL).await;
    for directory in [&notes, &drafts] {
        std::fs::create_dir(directory).expect("create a Workspace");
    }
    let noted = worked_in(&client, &notes).await;
    worked_in(&client, &drafts).await;

    std::fs::remove_dir_all(&drafts).expect("delete the Workspace worked in last");
    assert_eq!(
        opened(&client, home.path()).await.workspace.id,
        noted.workspace.id,
        "one found gone as it is opened is passed over"
    );
    assert_eq!(
        listed_caught_up(&server, &client)
            .await
            .iter()
            .map(|workspace| workspace.unavailable)
            .collect::<Vec<_>>(),
        [Some(WorkspaceUnavailability::Gone), None],
        "the Server has read that the Workspace worked in last is gone"
    );
    assert_eq!(
        opened(&client, home.path()).await.workspace.id,
        noted.workspace.id,
        "one known to be gone is passed over"
    );

    std::fs::remove_dir_all(&notes).expect("delete the other Workspace");
    assert_eq!(
        opened(&client, home.path()).await.workspace.path,
        canonical(home.path()),
        "with none left to open, it opens in the directory it named"
    );

    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// A Workspace on a mount gone quiet holds such a Client's opening up no
/// longer than the Server waits on a reading: the ask answers with its
/// fallback, even where the Server runs on one thread, and once the reading
/// is known to be outstanding that Workspace is passed over like any other
/// that cannot be opened. Nor is a fallback on such a mount waited on: it is
/// answered as the plain directory the Client named.
#[tokio::test(flavor = "current_thread")]
async fn a_workspace_whose_reading_stalls_holds_no_opening_up() {
    const CHANNEL: &str = "recent-workspace-stalled";
    let home = tempfile::tempdir().expect("create a home");
    let home = canonical(home.path());
    let fallback = home.join("fallback");
    let notes = home.join("notes");
    let stalled = home.join("stalled");
    let stalled_fallback = stalled.join("home");
    for directory in [&fallback, &notes, &stalled, &stalled_fallback] {
        std::fs::create_dir(directory).expect("create a directory");
    }
    let gate = Arc::new(Gate::default());
    gate.open();
    let stall = OpensOnDrop(gate.clone());
    let server = crate::support::enabled_server::spawn_with_source_control(
        ServerConfig::new(home.join("state"), CHANNEL).expect("configure"),
        vec![Arc::new(FailingProviderRuntime)],
        ServerTimings::default()
            .with_checkout_observation_interval(Duration::from_secs(60 * 60))
            // What the test waits out for each directory that never answers, and
            // all a busy machine has to read one that does.
            .with_root_discovery_wait(Duration::from_millis(250)),
        Arc::new(StallsWithin {
            git: GitSourceControl::new("git"),
            stalled: stalled.clone(),
            gate: gate.clone(),
            stalled_readings: Arc::default(),
        }),
    )
    .await
    .expect("spawn server");
    let client = connected_client(&home.join("state"), CHANNEL).await;
    let noted = worked_in(&client, &notes).await;
    worked_in(&client, &stalled).await;

    gate.shut();
    let answered = timeout(PROGRESS_DEADLINE, opened(&client, &fallback))
        .await
        .expect("the ask answers though the Workspace worked in last does not");
    assert_eq!(
        answered.workspace.path, fallback,
        "what it waited on did not answer, so it opens in the directory it named"
    );
    // The wait is for every Workspace tried, so one spent on the reading still
    // outstanding would leave none for the next, however often it is asked. A
    // machine at work may take longer than that to read the next itself, which
    // answers once it has.
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let answered = opened(&client, &fallback).await;
            if answered.workspace.id == noted.workspace.id {
                return;
            }
            assert_eq!(answered.workspace.path, fallback, "it opens nowhere else");
        }
    })
    .await
    .expect("a Workspace whose reading is outstanding is passed over");

    std::fs::remove_dir_all(&notes).expect("delete the Workspace that answers");
    let answered = timeout(PROGRESS_DEADLINE, opened(&client, &stalled_fallback))
        .await
        .expect("the ask answers though the directory fallen back on does not");
    assert_eq!(
        (
            answered.workspace.path,
            answered.workspace.repository,
            answered.execution_directory.map(|directory| directory.path)
        ),
        (stalled_fallback.clone(), None, Some(stalled_fallback)),
        "a fallback that does not answer is taken as the plain directory it was named as"
    );

    drop(stall);
    drop(client);
    server.shutdown().await.expect("shut down server");
}
