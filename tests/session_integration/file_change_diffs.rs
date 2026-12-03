//! A File Change's diffs, as a Provider reports them through the Server
//! (ADR-0085): kept beside the Activity, which says per file whether a patch
//! was kept and its counts, answered by the File Change's own route, stored
//! with the Session and deleted with it.
use crate::session_integration::support::{WorkingTurn, read_session_until, working_turn};
use crate::support::PROGRESS_DEADLINE;
use diesel::{Connection, RunQueryDsl, sql_types::BigInt};
use shaman::{
    protocol::{
        Activity, ActivityId, ActivityStatus, DiffNotKept, FileChange, FileChangeDiffSummary,
        FileChangeDiffs, FileDiff, FileDiffSummary, SessionError, SessionErrorCode, SessionId,
        SessionSnapshot, file_change_diffs_path,
    },
    provider::{
        ProviderActivityId, ProviderEvent, ProviderFileChangeStatus, ReportedDiffBody,
        ReportedFileDiff,
    },
    server::ServerConfig,
};

const NATIVE: &str = "native-file-change";

fn update(path: &str) -> FileChange {
    FileChange::Update {
        path: path.into(),
        moved_to: None,
    }
}

fn hunks(path: &str, hunks: &str) -> ReportedFileDiff {
    ReportedFileDiff {
        change: update(path),
        body: ReportedDiffBody::Hunks(hunks.to_owned()),
    }
}

fn created(path: &str, text: &str) -> ReportedFileDiff {
    ReportedFileDiff {
        change: FileChange::Add { path: path.into() },
        body: ReportedDiffBody::WholeText(text.to_owned()),
    }
}

fn started(changes: Vec<FileChange>) -> ProviderEvent {
    ProviderEvent::FileChangeStarted {
        activity_id: ProviderActivityId::new(NATIVE),
        changes,
    }
}

fn proposed(diffs: Vec<ReportedFileDiff>) -> ProviderEvent {
    ProviderEvent::FileChangeProposed {
        activity_id: ProviderActivityId::new(NATIVE),
        diffs,
    }
}

fn completed(
    status: ProviderFileChangeStatus,
    diffs: Option<Vec<ReportedFileDiff>>,
) -> ProviderEvent {
    ProviderEvent::FileChangeCompleted {
        activity_id: ProviderActivityId::new(NATIVE),
        status,
        diffs,
    }
}

/// The Session's one File Change: its id, its status and what it says of
/// its diffs.
fn the_file_change(
    snapshot: &SessionSnapshot,
) -> (ActivityId, ActivityStatus, Option<FileChangeDiffSummary>) {
    snapshot
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::FileChange {
                id,
                status,
                diff_summary,
                ..
            } => Some((*id, *status, diff_summary.clone())),
            _ => None,
        })
        .expect("the Transcript holds a File Change")
}

/// The Session once its File Change reads as `until` says.
async fn file_change_until(
    fixture: &WorkingTurn,
    session_id: SessionId,
    what: &str,
    until: impl Fn(ActivityStatus, Option<&FileChangeDiffSummary>) -> bool,
) -> (ActivityId, ActivityStatus, Option<FileChangeDiffSummary>) {
    let snapshot = read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        session_id,
        what,
        |snapshot| {
            snapshot.activities.iter().any(|activity| {
                matches!(activity, Activity::FileChange { status, diff_summary, .. }
                    if until(*status, diff_summary.as_ref()))
            })
        },
    )
    .await;
    the_file_change(&snapshot)
}

async fn ask(
    client: &reqwest::Client,
    descriptor: &shaman::protocol::RuntimeDescriptor,
    session_id: SessionId,
    activity_id: ActivityId,
) -> reqwest::Response {
    client
        .get(format!(
            "{}{}",
            descriptor.base_url,
            file_change_diffs_path(session_id, activity_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("ask for the File Change's diffs")
}

async fn diffs_of(fixture: &WorkingTurn, activity_id: ActivityId) -> FileChangeDiffs {
    let response = ask(
        &fixture.client,
        fixture.server.descriptor(),
        fixture.session_id,
        activity_id,
    )
    .await;
    assert!(response.status().is_success(), "{}", response.status());
    response.json().await.expect("the File Change's diffs")
}

fn summary(path: &str, kept: bool, added: u32, removed: u32) -> FileDiffSummary {
    if kept {
        FileDiffSummary::kept(path, added, removed)
    } else {
        FileDiffSummary::not_kept(path, added, removed)
    }
}

#[tokio::test]
async fn the_diff_proposed_is_replaced_by_the_one_made_and_answered_by_its_route() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "file-change-diffs-made").await;
    let session = &fixture.provider_session;
    session.emit(started(vec![
        update("src/lib.rs"),
        FileChange::Add {
            path: "README.md".into(),
        },
    ]));
    session.emit(proposed(vec![
        hunks("src/lib.rs", "@@ -1,2 +1,2 @@\n a\n-b\n+c\n"),
        created("README.md", "new line\n"),
    ]));

    let (activity_id, status, diffs) = file_change_until(
        &fixture,
        fixture.session_id,
        "the File Change proposes its diffs",
        |_, diffs| diffs.is_some(),
    )
    .await;
    assert_eq!(status, ActivityStatus::Active);
    assert_eq!(
        diffs,
        Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![
                summary("src/lib.rs", true, 1, 1),
                summary("README.md", true, 1, 0),
            ],
        })
    );
    assert_eq!(
        diffs_of(&fixture, activity_id).await,
        FileChangeDiffs {
            revision: 1,
            files: vec![
                FileDiff {
                    path: "src/lib.rs".into(),
                    patch: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n a\n-b\n+c\n"
                        .to_owned(),
                },
                FileDiff {
                    path: "README.md".into(),
                    patch: "--- /dev/null\n+++ b/README.md\n@@ -0,0 +1 @@\n+new line\n".to_owned(),
                },
            ],
        }
    );

    session.emit(completed(
        ProviderFileChangeStatus::Completed,
        Some(vec![
            hunks("src/lib.rs", "@@ -1,2 +1,3 @@\n a\n-b\n+c\n+d\n"),
            created("README.md", "new line\n"),
        ]),
    ));
    let (_, status, diffs) = file_change_until(
        &fixture,
        fixture.session_id,
        "the File Change is made",
        |status, _| status == ActivityStatus::Completed,
    )
    .await;
    assert_eq!(status, ActivityStatus::Completed);
    let diffs = diffs.expect("the made File Change keeps its diffs");
    assert_eq!(diffs.revision, 2, "the diffs say they changed");
    assert_eq!(diffs.files[0], summary("src/lib.rs", true, 2, 1));
    let made = diffs_of(&fixture, activity_id).await;
    assert_eq!(made.revision, 2);
    assert_eq!(
        made.files[0].patch,
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n a\n-b\n+c\n+d\n"
    );
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_declined_change_keeps_what_it_proposed_and_says_it_was_not_made() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "file-change-diffs-declined").await;
    let session = &fixture.provider_session;
    session.emit(started(vec![update("src/lib.rs")]));
    session.emit(proposed(vec![hunks("src/lib.rs", "@@ -1 +1 @@\n-a\n+b\n")]));
    session.emit(completed(
        ProviderFileChangeStatus::Failed,
        Some(vec![hunks("src/lib.rs", "@@ -1 +1,2 @@\n-a\n+b\n+c\n")]),
    ));

    let (activity_id, status, diffs) = file_change_until(
        &fixture,
        fixture.session_id,
        "the File Change settles",
        |status, _| status != ActivityStatus::Active,
    )
    .await;

    assert_eq!(status, ActivityStatus::Failed, "the change was not made");
    assert_eq!(
        diffs,
        Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![summary("src/lib.rs", true, 1, 1)],
        })
    );
    assert_eq!(
        diffs_of(&fixture, activity_id).await.files[0].patch,
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n",
        "what it proposed"
    );
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_stopped_change_keeps_what_it_proposed_and_says_it_was_not_made() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "file-change-diffs-stopped").await;
    let session = &fixture.provider_session;
    session.emit(started(vec![update("src/lib.rs")]));
    session.emit(proposed(vec![hunks("src/lib.rs", "@@ -1 +1 @@\n-a\n+b\n")]));
    session.emit(completed(
        ProviderFileChangeStatus::Interrupted,
        Some(vec![hunks("src/lib.rs", "@@ -1 +1,2 @@\n-a\n+b\n+c\n")]),
    ));

    let (activity_id, status, diffs) = file_change_until(
        &fixture,
        fixture.session_id,
        "the File Change settles",
        |status, _| status != ActivityStatus::Active,
    )
    .await;

    assert_eq!(
        status,
        ActivityStatus::Interrupted,
        "the change was stopped"
    );
    assert_eq!(diffs.map(|diffs| diffs.revision), Some(1));
    assert_eq!(
        diffs_of(&fixture, activity_id).await.files[0].patch,
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n",
        "what it proposed"
    );
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_patch_past_its_limit_is_not_kept_and_its_file_keeps_its_counts() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "file-change-diffs-too-large").await;
    let session = &fixture.provider_session;
    let large = format!("{}\n", "x".repeat(63)).repeat(4_096);
    session.emit(started(vec![
        FileChange::Add {
            path: "large.txt".into(),
        },
        FileChange::Add {
            path: "small.txt".into(),
        },
    ]));
    session.emit(proposed(vec![
        created("large.txt", &large),
        created("small.txt", "a\n"),
    ]));

    let (activity_id, _, diffs) = file_change_until(
        &fixture,
        fixture.session_id,
        "the File Change proposes its diffs",
        |_, diffs| diffs.is_some(),
    )
    .await;

    assert_eq!(
        diffs.expect("the File Change says what it kept").files,
        [
            FileDiffSummary::not_kept_because("large.txt", 4_096, 0, DiffNotKept::TooLarge),
            summary("small.txt", true, 1, 0),
        ]
    );
    let diffs = diffs_of(&fixture, activity_id).await;
    assert_eq!(
        diffs
            .files
            .iter()
            .map(|file| file.path.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        ["small.txt"]
    );
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn what_keeps_no_diff_is_answered_with_none_and_a_session_not_held_is_refused() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "file-change-diffs-none").await;
    let session = &fixture.provider_session;
    session.emit(started(vec![update("src/lib.rs")]));
    session.emit(proposed(vec![hunks(
        "src/lib.rs",
        "private prose, no hunk",
    )]));
    session.emit(completed(ProviderFileChangeStatus::Completed, None));

    let (activity_id, _, diffs) = file_change_until(
        &fixture,
        fixture.session_id,
        "the File Change is made",
        |status, _| status == ActivityStatus::Completed,
    )
    .await;

    assert_eq!(diffs, None, "a report giving no diff keeps none");
    assert_eq!(
        diffs_of(&fixture, activity_id).await,
        FileChangeDiffs::default()
    );
    assert_eq!(
        diffs_of(&fixture, ActivityId::new()).await,
        FileChangeDiffs::default(),
        "no such File Change keeps none"
    );
    let refused = ask(
        &fixture.client,
        fixture.server.descriptor(),
        SessionId::new(),
        activity_id,
    )
    .await;
    assert_eq!(refused.status(), reqwest::StatusCode::NOT_FOUND);
    let refused: SessionError = refused.json().await.unwrap();
    assert_eq!(refused.code, SessionErrorCode::SessionNotFound);
    fixture.server.shutdown().await.unwrap();
}

/// How many File Changes' diffs storage holds for `session_id`.
fn stored_diffs(state: &std::path::Path, channel: &str, session_id: SessionId) -> i64 {
    #[derive(diesel::QueryableByName)]
    struct Count {
        #[diesel(sql_type = BigInt)]
        count: i64,
    }
    let config = ServerConfig::new(state, channel).expect("configure server");
    let database = config.data_dir().join("shaman.db");
    let mut connection = diesel::SqliteConnection::establish(
        database.to_str().expect("the database path is valid UTF-8"),
    )
    .expect("open the database");
    diesel::sql_query(format!(
        "SELECT COUNT(*) AS count FROM file_change_diffs WHERE session_id = '{session_id}'"
    ))
    .get_result::<Count>(&mut connection)
    .expect("count the stored diffs")
    .count
}

#[tokio::test]
async fn diffs_are_stored_with_their_session_and_deleted_with_it() {
    let state = tempfile::tempdir().unwrap();
    let channel = "file-change-diffs-stored";
    let fixture = working_turn(state.path(), channel).await;
    let session_id = fixture.session_id;
    let session = &fixture.provider_session;
    session.emit(started(vec![update("src/lib.rs")]));
    session.emit(proposed(vec![hunks("src/lib.rs", "@@ -1 +1 @@\n-a\n+b\n")]));
    let (activity_id, _, summary) = file_change_until(
        &fixture,
        session_id,
        "the File Change proposes its diffs",
        |_, diffs| diffs.is_some(),
    )
    .await;
    let kept = diffs_of(&fixture, activity_id).await;
    fixture.server.shutdown().await.unwrap();
    assert_eq!(stored_diffs(state.path(), channel, session_id), 1);

    let (runtime, _provider) = crate::support::provider::ControlledProvider::new();
    let restarted = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), channel).expect("configure server"),
        runtime,
    )
    .await
    .expect("restart the server");
    let client = crate::support::loopback_client();
    let descriptor = restarted.descriptor().clone();
    let (_, status, restored) = the_file_change(
        &crate::session_integration::support::read_session(&descriptor, session_id).await,
    );
    assert_eq!(
        status,
        ActivityStatus::Failed,
        "the change its stopped Server left open was not made: its Turn settled as \
         failed, and with it what it left running (ADR 0039)"
    );
    assert_eq!(restored, summary, "it keeps what it proposed");
    let read = tokio::time::timeout(
        PROGRESS_DEADLINE,
        ask(&client, &descriptor, session_id, activity_id),
    )
    .await
    .expect("the route answers");
    assert!(read.status().is_success(), "{}", read.status());
    assert_eq!(
        read.json::<FileChangeDiffs>().await.unwrap(),
        kept,
        "the diffs are read from storage once the Session is read in again"
    );

    let deleted = client
        .delete(format!("{}/v1/sessions/{session_id}", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("delete the Session");
    assert!(deleted.status().is_success(), "{}", deleted.status());
    restarted.shutdown().await.unwrap();
    assert_eq!(
        stored_diffs(state.path(), channel, session_id),
        0,
        "the diffs go with their Session"
    );
}

/// The revision of the diffs storage holds for `session_id`'s one File
/// Change, where it holds any.
fn stored_revision(state: &std::path::Path, channel: &str, session_id: SessionId) -> Option<i64> {
    #[derive(diesel::QueryableByName)]
    struct Revision {
        #[diesel(sql_type = BigInt)]
        revision: i64,
    }
    let config = ServerConfig::new(state, channel).expect("configure server");
    let database = config.data_dir().join("shaman.db");
    let mut connection = diesel::SqliteConnection::establish(
        database.to_str().expect("the database path is valid UTF-8"),
    )
    .expect("open the database");
    diesel::sql_query(format!(
        "SELECT json_extract(payload, '$.revision') AS revision FROM file_change_diffs \
         WHERE session_id = '{session_id}'"
    ))
    .get_result::<Revision>(&mut connection)
    .ok()
    .map(|stored| stored.revision)
}

#[tokio::test]
async fn diffs_replaced_after_storage_took_the_proposal_are_read_back_replaced() {
    let state = tempfile::tempdir().unwrap();
    let channel = "file-change-diffs-replaced";
    let fixture = working_turn(state.path(), channel).await;
    let session_id = fixture.session_id;
    let session = &fixture.provider_session;
    session.emit(started(vec![update("src/lib.rs")]));
    session.emit(proposed(vec![hunks("src/lib.rs", "@@ -1 +1 @@\n-a\n+b\n")]));
    tokio::time::timeout(PROGRESS_DEADLINE, async {
        while stored_revision(state.path(), channel, session_id) != Some(1) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("storage takes the proposal");

    session.emit(completed(
        ProviderFileChangeStatus::Completed,
        Some(vec![hunks("src/lib.rs", "@@ -1 +1,2 @@\n-a\n+b\n+c\n")]),
    ));
    let (activity_id, _, _) = file_change_until(
        &fixture,
        session_id,
        "the File Change is made",
        |status, _| status == ActivityStatus::Completed,
    )
    .await;
    fixture.server.shutdown().await.unwrap();
    assert_eq!(
        stored_revision(state.path(), channel, session_id),
        Some(2),
        "the diffs made are written over those proposed"
    );

    let (runtime, _provider) = crate::support::provider::ControlledProvider::new();
    let restarted = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), channel).expect("configure server"),
        runtime,
    )
    .await
    .expect("restart the server");
    let client = crate::support::loopback_client();
    let descriptor = restarted.descriptor().clone();
    let (_, status, summary) = the_file_change(
        &crate::session_integration::support::read_session(&descriptor, session_id).await,
    );
    assert_eq!(status, ActivityStatus::Completed);
    assert_eq!(summary.map(|summary| summary.revision), Some(2));
    let read = ask(&client, &descriptor, session_id, activity_id).await;
    assert!(read.status().is_success(), "{}", read.status());
    let diffs = read.json::<FileChangeDiffs>().await.unwrap();
    assert_eq!(diffs.revision, 2, "the diffs the summary names");
    assert_eq!(
        diffs.files[0].patch, "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n-a\n+b\n+c\n",
        "the diff made, not the one proposed"
    );
    restarted.shutdown().await.unwrap();
}
