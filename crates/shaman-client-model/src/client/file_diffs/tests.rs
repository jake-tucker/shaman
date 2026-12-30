use std::path::PathBuf;
use std::time::{Duration, Instant};

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, DiffNotKept, ExecutionDirectory, FileChange,
    FileChangeDiffSummary, FileChangeDiffs, FileDiff, FileDiffSummary, GroupPosture,
    ModelAvailability, Origin, Session, SessionId, SessionReference, SessionRevision,
    SessionSnapshot, SessionStatus, SessionTimestamp, SettingsSnapshot, TranscriptItem, Turn,
    TurnId, TurnStatus, Workspace,
};

use crate::{
    client::ClientModel,
    entrance::{ClientEvent, ReaderAct},
    events::{ManagedEvent, RecoveryStatus, SessionEvent},
    file_diffs::{
        COULD_NOT_LOAD_DIFF, DiffLayout, FileChangeDiffFailure, FileChangeDiffReading,
        FileChangeDiffRequest, FileDiffSlot, TOO_LARGE_TO_SHOW, remote_unreachable_diff,
    },
    transcript::RowKey,
    view::{FoldDisclosure, PressedUnit},
};

fn workspace() -> PathBuf {
    std::env::temp_dir().join("shaman-model-diff-tests")
}

fn model_with_snapshot(
    origin: Origin,
    snapshot: SessionSnapshot,
) -> (ClientModel, SessionReference) {
    let mut model = ClientModel::new(Workspace::directory(workspace()));
    let mut settings = SettingsSnapshot::default();
    settings.settings.transcript.compact_progress = false;
    settings.settings.transcript.groups = GroupPosture::Off;
    model
        .apply(ClientEvent::SettingsReported(Box::new(settings)))
        .unwrap();
    if origin != Origin::Local {
        model
            .apply(ClientEvent::Reader(ReaderAct::MoveLanding(origin.clone())))
            .unwrap();
    }
    let reference = SessionReference::new(origin, snapshot.session.id);
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            reference.clone(),
            Instant::now(),
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: Instant::now(),
        })
        .unwrap();
    (model, reference)
}

fn make_snapshot(activities: Vec<Activity>, turn_id: TurnId) -> SessionSnapshot {
    let session = Session {
        pending_move: None,
        checkout: None,
        context_fill: None,
        prompt_cache: None,
        id: SessionId::new(),
        execution_directory: ExecutionDirectory { path: workspace() },
        workspace: Workspace::directory(workspace()),
        agent_selection: None,
        agent_selection_availability: ModelAvailability::Available,
        approval_posture: None,
        status: SessionStatus::Idle,
        working_since: None,
        monitoring_since: None,
        parent: None,
        remote_parent: None,
    };
    let transcript = activities
        .iter()
        .map(|activity| TranscriptItem::Activity {
            activity_id: activity.id(),
        })
        .collect();
    SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: "Diff test".to_owned(),
        title_pending: false,
        icon: None,
        session,
        revision: SessionRevision(1),
        prompts: Vec::new(),
        turns: vec![Turn {
            id: turn_id,
            prompt_id: None,
            compaction_requested: None,
            agent: None,
            status: TurnStatus::Completed,
            started_at: Some(SessionTimestamp(1_000)),
            settled_at: Some(SessionTimestamp(2_000)),
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        }],
        messages: Vec::new(),
        activities,
        transcript,
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: SessionRevision(0),
        watches: Vec::new(),
        attachments: Vec::new(),
        waiting_on_subagents: None,
        running_subagents: 0,
        current_model: None,
        queued_delegations: 0,
    }
}

fn file_change(
    turn_id: TurnId,
    status: ActivityStatus,
    path: &str,
    summary: Option<FileChangeDiffSummary>,
) -> Activity {
    Activity::FileChange {
        id: ActivityId::new(),
        turn_id,
        status,
        changes: vec![FileChange::Update {
            path: workspace().join(path),
            moved_to: None,
        }],
        diff_summary: summary,
    }
}

fn kept_summary(path: &str, revision: u32) -> FileChangeDiffSummary {
    FileChangeDiffSummary {
        revision,
        files: vec![FileDiffSummary::kept(workspace().join(path), 1, 1)],
    }
}

fn sample_diffs(path: &str, revision: u32, patch: &str) -> FileChangeDiffs {
    FileChangeDiffs {
        revision,
        files: vec![FileDiff {
            path: workspace().join(path),
            patch: patch.to_owned(),
        }],
    }
}

fn press_open(
    model: &mut ClientModel,
    activity_id: ActivityId,
    folded: bool,
) -> Vec<FileChangeDiffRequest> {
    let fold = FoldDisclosure::Binary { folded };
    model
        .apply(ClientEvent::Reader(ReaderAct::Press(
            PressedUnit::Activity {
                activity_id,
                fold,
                press: fold.header_press(),
            },
        )))
        .unwrap()
        .file_change_diffs
}

#[test]
fn opening_a_file_change_fetches_once_keeps_it_for_the_session_and_refetches_on_revision_change() {
    let turn_id = TurnId::new();
    let edit = file_change(
        turn_id,
        ActivityStatus::Completed,
        "src/lib.rs",
        Some(kept_summary("src/lib.rs", 1)),
    );
    let edit_id = edit.id();
    let other = Activity::Command {
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        command: "cargo test".to_owned(),
        cwd: None,
        output: "ok\n".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
        read: None,
    };
    let other_id = other.id();
    let mut snapshot = make_snapshot(vec![other, edit], turn_id);
    snapshot.turns[0].status = TurnStatus::Active;
    let (mut model, session) = model_with_snapshot(Origin::Local, snapshot);

    // Opening in place asks for the diff once.
    let asks = press_open(&mut model, edit_id, true);
    assert_eq!(
        asks,
        [FileChangeDiffRequest {
            session: session.clone(),
            activity_id: edit_id,
            revision: 1,
        }]
    );
    let edit_ref = model
        .open()
        .snapshot()
        .unwrap()
        .activities
        .iter()
        .find(|a| a.id() == edit_id)
        .unwrap();
    assert_eq!(
        model.file_change_diff_reading(edit_ref),
        FileChangeDiffReading::Loading
    );

    // Snapshot of row revisions before the diff lands.
    let before: Vec<(RowKey, _)> = model
        .transcript_rows()
        .unwrap()
        .rows()
        .iter()
        .map(|row| (row.key, row.revision))
        .collect();

    // The Server answers.
    let patch_v1 = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n";
    let follow = model
        .apply(ClientEvent::FileChangeDiffsRead {
            session: session.clone(),
            activity_id: edit_id,
            revision: 1,
            result: Ok(sample_diffs("src/lib.rs", 1, patch_v1)),
        })
        .unwrap();
    assert!(follow.file_change_diffs.is_empty());

    // Only the File Change row's revision moved, not the other Activity's.
    let after: Vec<(RowKey, _)> = model
        .transcript_rows()
        .unwrap()
        .rows()
        .iter()
        .map(|row| (row.key, row.revision))
        .collect();
    assert_eq!(before[0], after[0], "the other Activity did not move");
    assert_ne!(before[1], after[1], "the File Change row moved");

    // Shutting and reopening, or opening in the Diff Sheet, asks nothing again.
    assert!(press_open(&mut model, edit_id, false).is_empty());
    assert!(press_open(&mut model, edit_id, true).is_empty());
    let sheet_asks = model
        .apply(ClientEvent::Reader(ReaderAct::OpenDiffSheet(edit_id)))
        .unwrap()
        .file_change_diffs;
    assert!(sheet_asks.is_empty(), "already cached for this Session");
    assert_eq!(
        model
            .diff_sheet_side_list()
            .iter()
            .map(|a| a.id())
            .collect::<Vec<_>>(),
        [other_id, edit_id]
    );

    // When a newer snapshot arrives saying the Activity's diffs moved to revision 2,
    // it is invalidated and asked for again.
    let mut updated_snapshot = model.open().snapshot().unwrap().clone();
    updated_snapshot.revision = SessionRevision(2);
    for activity in &mut updated_snapshot.activities {
        if let Activity::FileChange {
            id, diff_summary, ..
        } = activity
            && *id == edit_id
        {
            *diff_summary = Some(kept_summary("src/lib.rs", 2));
        }
    }
    let refetched = model
        .apply(ClientEvent::Session {
            event: SessionEvent::snapshot(updated_snapshot),
            moment: Instant::now(),
        })
        .unwrap()
        .file_change_diffs;
    assert_eq!(
        refetched,
        [FileChangeDiffRequest {
            session: session.clone(),
            activity_id: edit_id,
            revision: 2,
        }]
    );

    // Leaving the Session clears the cached diffs and closes the Diff Sheet.
    model
        .apply(ClientEvent::Reader(ReaderAct::Command(
            crate::entrance::SemanticSessionCommand::on_view(
                crate::commands::SemanticCommandId::SessionNew,
            ),
        )))
        .unwrap();
    assert!(model.diff_sheet().is_none());
}

#[test]
fn unreachable_remote_waits_and_auto_loads_when_it_answers_while_other_failures_offer_retry() {
    let turn_id = TurnId::new();
    let edit = file_change(
        turn_id,
        ActivityStatus::Completed,
        "src/app.rs",
        Some(kept_summary("src/app.rs", 1)),
    );
    let edit_id = edit.id();
    let snapshot = make_snapshot(vec![edit], turn_id);
    let studio = Origin::Remote("studio".to_owned());
    let (mut model, session) = model_with_snapshot(studio.clone(), snapshot);

    // Remote becomes unreachable.
    model
        .apply(ClientEvent::Catalog {
            origin: studio.clone(),
            event: Box::new(ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            })),
            moment: Instant::now(),
        })
        .unwrap();

    // Opening the Diff Sheet still opens, asks nothing yet, and reads the unreachable message.
    let asks = model
        .apply(ClientEvent::Reader(ReaderAct::OpenDiffSheet(edit_id)))
        .unwrap()
        .file_change_diffs;
    assert!(asks.is_empty());
    assert!(model.diff_sheet().is_some());
    let activity = model.diff_sheet_selected().unwrap();
    assert_eq!(
        model.file_change_diff_reading(activity),
        FileChangeDiffReading::Unreachable { remote: "studio" }
    );
    assert_eq!(
        remote_unreachable_diff("studio"),
        "studio is unreachable. This diff loads when it answers."
    );

    // When studio answers again, the diff loads by itself.
    let recovered = model
        .apply(ClientEvent::Catalog {
            origin: studio.clone(),
            event: Box::new(ManagedEvent::RemoteRecovered),
            moment: Instant::now(),
        })
        .unwrap()
        .file_change_diffs;
    assert_eq!(
        recovered,
        [FileChangeDiffRequest {
            session: session.clone(),
            activity_id: edit_id,
            revision: 1,
        }]
    );

    // Any other failure reads "Couldn't load this diff." and RetryFileChangeDiff asks again.
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session: session.clone(),
            activity_id: edit_id,
            revision: 1,
            result: Err(FileChangeDiffFailure::Failed("500 internal error".into())),
        })
        .unwrap();
    assert_eq!(
        model.file_change_diff_reading(model.diff_sheet_selected().unwrap()),
        FileChangeDiffReading::Failed
    );
    assert_eq!(COULD_NOT_LOAD_DIFF, "Couldn't load this diff.");

    let retried = model
        .apply(ClientEvent::Reader(ReaderAct::RetryFileChangeDiff(edit_id)))
        .unwrap()
        .file_change_diffs;
    assert_eq!(
        retried,
        [FileChangeDiffRequest {
            session: session.clone(),
            activity_id: edit_id,
            revision: 1,
        }]
    );

    // Once loaded, the diff stays readable even if studio becomes unreachable again.
    let patch = "--- a/src/app.rs\n+++ b/src/app.rs\n@@ -1 +1 @@\n-a\n+b\n";
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session,
            activity_id: edit_id,
            revision: 1,
            result: Ok(sample_diffs("src/app.rs", 1, patch)),
        })
        .unwrap();
    model
        .apply(ClientEvent::Catalog {
            origin: studio,
            event: Box::new(ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            })),
            moment: Instant::now(),
        })
        .unwrap();
    assert!(matches!(
        model.file_change_diff_reading(model.diff_sheet_selected().unwrap()),
        FileChangeDiffReading::Ready(_)
    ));
}

#[test]
fn too_large_working_and_pre_route_remote_readings_hold() {
    let turn_id = TurnId::new();
    let too_large = file_change(
        turn_id,
        ActivityStatus::Completed,
        "big.rs",
        Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![FileDiffSummary::not_kept_because(
                workspace().join("big.rs"),
                5000,
                0,
                DiffNotKept::TooLarge,
            )],
        }),
    );
    let too_large_id = too_large.id();
    let working = file_change(
        turn_id,
        ActivityStatus::Active,
        "wip.rs",
        Some(kept_summary("wip.rs", 1)),
    );
    let working_id = working.id();
    let pre_route = file_change(
        turn_id,
        ActivityStatus::Completed,
        "old.rs",
        Some(kept_summary("old.rs", 1)),
    );
    let pre_route_id = pre_route.id();
    let snapshot = make_snapshot(vec![too_large, working, pre_route], turn_id);
    let (mut model, session) = model_with_snapshot(Origin::Local, snapshot);

    // Too large opens without fetching and reads TooLarge.
    let asks = press_open(&mut model, too_large_id, true);
    assert!(asks.is_empty(), "nothing kept to fetch");
    let big = model
        .open()
        .snapshot()
        .unwrap()
        .activities
        .iter()
        .find(|a| a.id() == too_large_id)
        .unwrap();
    assert!(model.file_change_can_open(big));
    assert!(matches!(
        model.file_change_diff_reading(big),
        FileChangeDiffReading::Ready(ref slots) if matches!(slots.as_slice(), [FileDiffSlot::TooLarge { .. }])
    ));
    assert_eq!(TOO_LARGE_TO_SHOW, "Too large to show");

    // Working File Change cannot open and reads NoDiff.
    let wip = model
        .open()
        .snapshot()
        .unwrap()
        .activities
        .iter()
        .find(|a| a.id() == working_id)
        .unwrap();
    assert!(!model.file_change_can_open(wip));
    assert_eq!(
        model.file_change_diff_reading(wip),
        FileChangeDiffReading::NoDiff
    );

    // A Remote from before the route answering FileChangeDiffs::default() reads as no diff.
    let asks = press_open(&mut model, pre_route_id, true);
    assert_eq!(asks.len(), 1);
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session,
            activity_id: pre_route_id,
            revision: 1,
            result: Ok(FileChangeDiffs::default()),
        })
        .unwrap();
    let old = model
        .open()
        .snapshot()
        .unwrap()
        .activities
        .iter()
        .find(|a| a.id() == pre_route_id)
        .unwrap();
    assert!(!model.file_change_can_open(old));
    assert_eq!(
        model.file_change_diff_reading(old),
        FileChangeDiffReading::NoDiff
    );
}

#[test]
fn diff_sheet_steps_through_the_turns_activities_and_remembers_layout() {
    let turn_id = TurnId::new();
    let first = Activity::Command {
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        command: "cargo check".to_owned(),
        cwd: None,
        output: "Finished\n".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
        read: None,
    };
    let second = file_change(
        turn_id,
        ActivityStatus::Completed,
        "a.rs",
        Some(kept_summary("a.rs", 1)),
    );
    let third = file_change(
        turn_id,
        ActivityStatus::Completed,
        "b.rs",
        Some(kept_summary("b.rs", 1)),
    );
    let (id1, id2, id3) = (first.id(), second.id(), third.id());
    let snapshot = make_snapshot(vec![first, second, third], turn_id);
    let (mut model, session) = model_with_snapshot(Origin::Local, snapshot);

    let asks = model
        .apply(ClientEvent::Reader(ReaderAct::OpenDiffSheet(id2)))
        .unwrap()
        .file_change_diffs;
    assert_eq!(asks.len(), 1);
    assert_eq!(model.diff_sheet().unwrap().selected, id2);
    assert_eq!(model.diff_sheet().unwrap().layout, DiffLayout::SideBySide);

    // Step down reaches third and fetches its diff.
    let asks = model
        .apply(ClientEvent::Reader(ReaderAct::StepDiffSheet(1)))
        .unwrap()
        .file_change_diffs;
    assert_eq!(model.diff_sheet().unwrap().selected, id3);
    assert_eq!(
        asks,
        [FileChangeDiffRequest {
            session,
            activity_id: id3,
            revision: 1,
        }]
    );
    // Clamped at the end.
    assert!(
        model
            .apply(ClientEvent::Reader(ReaderAct::StepDiffSheet(1)))
            .unwrap()
            .file_change_diffs
            .is_empty()
    );
    assert_eq!(model.diff_sheet().unwrap().selected, id3);

    // Step up twice reaches first (a command, fetches no diff).
    model
        .apply(ClientEvent::Reader(ReaderAct::StepDiffSheet(-1)))
        .unwrap();
    assert_eq!(model.diff_sheet().unwrap().selected, id2);
    let asks = model
        .apply(ClientEvent::Reader(ReaderAct::StepDiffSheet(-1)))
        .unwrap()
        .file_change_diffs;
    assert_eq!(model.diff_sheet().unwrap().selected, id1);
    assert!(asks.is_empty());

    // Switch layout to Unified and verify it persists across close/reopen.
    model
        .apply(ClientEvent::Reader(ReaderAct::SetDiffSheetLayout(
            DiffLayout::Unified,
        )))
        .unwrap();
    assert_eq!(model.diff_sheet().unwrap().layout, DiffLayout::Unified);
    model
        .apply(ClientEvent::Reader(ReaderAct::CloseDiffSheet))
        .unwrap();
    assert!(model.diff_sheet().is_none());
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenDiffSheet(id2)))
        .unwrap();
    assert_eq!(model.diff_sheet().unwrap().layout, DiffLayout::Unified);
}

#[test]
fn out_of_order_stale_diff_response_does_not_evict_newer_in_flight_or_loaded_revision() {
    let turn_id = TurnId::new();
    let edit = file_change(
        turn_id,
        ActivityStatus::Completed,
        "src/lib.rs",
        Some(kept_summary("src/lib.rs", 1)),
    );
    let edit_id = edit.id();
    let mut snapshot = make_snapshot(vec![edit], turn_id);
    snapshot.turns[0].status = TurnStatus::Active;
    let (mut model, session) = model_with_snapshot(Origin::Local, snapshot.clone());

    // Open at rev 1 -> rev 1 in flight.
    let asks = press_open(&mut model, edit_id, true);
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].revision, 1);

    // Snapshot moves to rev 2 while rev 1 is still in flight -> rev 2 now in flight.
    snapshot.revision = SessionRevision(2);
    if let Activity::FileChange { diff_summary, .. } = &mut snapshot.activities[0] {
        *diff_summary = Some(kept_summary("src/lib.rs", 2));
    }
    let asks_v2 = model
        .apply(ClientEvent::Session {
            event: SessionEvent::Snapshot(Box::new(snapshot)),
            moment: Instant::now(),
        })
        .unwrap()
        .file_change_diffs;
    assert_eq!(
        asks_v2,
        [FileChangeDiffRequest {
            session: session.clone(),
            activity_id: edit_id,
            revision: 2,
        }]
    );

    // Late rev 1 response arrives while rev 2 is in flight -> ignored, no duplicate fetch.
    let patch_v1 = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n";
    let dup = model
        .apply(ClientEvent::FileChangeDiffsRead {
            session: session.clone(),
            activity_id: edit_id,
            revision: 1,
            result: Ok(sample_diffs("src/lib.rs", 1, patch_v1)),
        })
        .unwrap()
        .file_change_diffs;
    assert!(
        dup.is_empty(),
        "stale rev 1 must not trigger a duplicate rev 2 fetch while rev 2 is in flight"
    );
    let activity = &model.open().snapshot().unwrap().activities[0];
    assert_eq!(
        model.file_change_diff_reading(activity),
        FileChangeDiffReading::Loading
    );

    // Rev 2 response arrives -> Loaded(v2).
    let patch_v2 = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+c\n";
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session: session.clone(),
            activity_id: edit_id,
            revision: 2,
            result: Ok(sample_diffs("src/lib.rs", 2, patch_v2)),
        })
        .unwrap();
    let activity = &model.open().snapshot().unwrap().activities[0];
    assert!(matches!(
        model.file_change_diff_reading(activity),
        FileChangeDiffReading::Ready(slots)
            if matches!(slots.as_slice(), [FileDiffSlot::Kept { patch, .. }] if *patch == patch_v2)
    ));

    // Another late rev 1 response arrives after rev 2 is already loaded -> must NOT evict Loaded(v2).
    let after_loaded = model
        .apply(ClientEvent::FileChangeDiffsRead {
            session,
            activity_id: edit_id,
            revision: 1,
            result: Ok(sample_diffs("src/lib.rs", 1, patch_v1)),
        })
        .unwrap()
        .file_change_diffs;
    assert!(
        after_loaded.is_empty(),
        "stale rev 1 must not trigger a refetch when rev 2 is already loaded"
    );
    let activity = &model.open().snapshot().unwrap().activities[0];
    assert!(matches!(
        model.file_change_diff_reading(activity),
        FileChangeDiffReading::Ready(slots)
            if matches!(slots.as_slice(), [FileDiffSlot::Kept { patch, .. }] if *patch == patch_v2)
    ));
}

#[test]
fn reconcile_fetches_expanded_file_changes_after_switch_back_expanded_posture_active_settle_and_too_large_to_kept()
 {
    // 1. Session A -> Session B -> Session A when a File Change was left expanded.
    let turn_a = TurnId::new();
    let edit_a = file_change(
        turn_a,
        ActivityStatus::Completed,
        "src/a.rs",
        Some(kept_summary("src/a.rs", 1)),
    );
    let edit_a_id = edit_a.id();
    let mut snap_a = make_snapshot(vec![edit_a], turn_a);
    snap_a.turns[0].status = TurnStatus::Active;
    let (mut model, session_a) = model_with_snapshot(Origin::Local, snap_a.clone());

    let asks = press_open(&mut model, edit_a_id, true);
    assert_eq!(asks.len(), 1);
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session: session_a.clone(),
            activity_id: edit_a_id,
            revision: 1,
            result: Ok(sample_diffs(
                "src/a.rs",
                1,
                "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-a\n+b\n",
            )),
        })
        .unwrap();

    // Switch to Session B (clears Session A's cached diffs).
    let turn_b = TurnId::new();
    let snap_b = make_snapshot(Vec::new(), turn_b);
    let session_b = SessionReference::new(Origin::Local, snap_b.session.id);
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session_b,
            Instant::now(),
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snap_b),
            moment: Instant::now(),
        })
        .unwrap();

    // Switch back to Session A: edit_a is still expanded in Session A's view, so SessionAttached
    // must immediately request its diffs rather than leaving it stuck on Loading.
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session_a.clone(),
            Instant::now(),
        )))
        .unwrap();
    let asks = model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snap_a),
            moment: Instant::now(),
        })
        .unwrap()
        .file_change_diffs;
    assert_eq!(
        asks,
        [FileChangeDiffRequest {
            session: session_a,
            activity_id: edit_a_id,
            revision: 1,
        }]
    );

    // 2. Opening a Session with transcript.defaultFoldPosture = Expanded fetches settled File Changes.
    let mut expanded_model = ClientModel::new(Workspace::directory(workspace()));
    let mut settings = SettingsSnapshot::default();
    settings.settings.transcript.groups = GroupPosture::Off;
    settings.settings.transcript.default_fold_posture = shaman_protocol::FoldPosture::Expanded;
    expanded_model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::SettingsSnapshot(settings)),
            moment: Instant::now(),
        })
        .unwrap();
    let turn_e = TurnId::new();
    let edit_e = file_change(
        turn_e,
        ActivityStatus::Completed,
        "src/e.rs",
        Some(kept_summary("src/e.rs", 1)),
    );
    let edit_e_id = edit_e.id();
    let active_e = file_change(
        turn_e,
        ActivityStatus::Active,
        "src/working.rs",
        Some(kept_summary("src/working.rs", 1)),
    );
    let active_e_id = active_e.id();
    let too_large_e = file_change(
        turn_e,
        ActivityStatus::Completed,
        "src/big.rs",
        Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![FileDiffSummary::not_kept_because(
                workspace().join("src/big.rs"),
                500,
                0,
                DiffNotKept::TooLarge,
            )],
        }),
    );
    let too_large_e_id = too_large_e.id();
    let mut snap_e = make_snapshot(vec![edit_e, active_e, too_large_e], turn_e);
    snap_e.turns[0].status = TurnStatus::Active;
    let session_e = SessionReference::new(Origin::Local, snap_e.session.id);
    expanded_model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session_e.clone(),
            Instant::now(),
        )))
        .unwrap();
    let asks = expanded_model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snap_e.clone()),
            moment: Instant::now(),
        })
        .unwrap()
        .file_change_diffs;
    assert_eq!(
        asks,
        [FileChangeDiffRequest {
            session: session_e.clone(),
            activity_id: edit_e_id,
            revision: 1,
        }],
        "only the settled kept File Change is fetched on attach under expanded posture"
    );

    // 3. Active File Change completes under expanded posture, and 4. TooLarge (rev 1) moves to Kept (rev 2).
    snap_e.revision = SessionRevision(2);
    if let Activity::FileChange { status, .. } = &mut snap_e.activities[1] {
        *status = ActivityStatus::Completed;
    }
    if let Activity::FileChange { diff_summary, .. } = &mut snap_e.activities[2] {
        *diff_summary = Some(kept_summary("src/big.rs", 2));
    }
    let asks = expanded_model
        .apply(ClientEvent::Session {
            event: SessionEvent::Snapshot(Box::new(snap_e)),
            moment: Instant::now(),
        })
        .unwrap()
        .file_change_diffs;
    assert_eq!(
        asks,
        [
            FileChangeDiffRequest {
                session: session_e.clone(),
                activity_id: active_e_id,
                revision: 1,
            },
            FileChangeDiffRequest {
                session: session_e,
                activity_id: too_large_e_id,
                revision: 2,
            },
        ]
    );
}

#[test]
fn renaming_a_remote_preserves_cached_in_flight_and_waiting_file_change_diffs() {
    let turn_id = TurnId::new();
    let loaded_edit = file_change(
        turn_id,
        ActivityStatus::Completed,
        "src/loaded.rs",
        Some(kept_summary("src/loaded.rs", 1)),
    );
    let in_flight_edit = file_change(
        turn_id,
        ActivityStatus::Completed,
        "src/in_flight.rs",
        Some(kept_summary("src/in_flight.rs", 1)),
    );
    let waiting_edit = file_change(
        turn_id,
        ActivityStatus::Completed,
        "src/waiting.rs",
        Some(kept_summary("src/waiting.rs", 1)),
    );
    let loaded_id = loaded_edit.id();
    let in_flight_id = in_flight_edit.id();
    let waiting_id = waiting_edit.id();
    let snapshot = make_snapshot(vec![loaded_edit, in_flight_edit, waiting_edit], turn_id);
    let studio = Origin::Remote("studio".to_owned());
    let desk = Origin::Remote("desk".to_owned());
    let (mut model, old_session) = model_with_snapshot(studio.clone(), snapshot);
    let remote = |name: &str| shaman_protocol::Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: "fp-studio".to_owned(),
        ways: Vec::new(),
        status: shaman_protocol::RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![remote("studio")])),
            moment: Instant::now(),
        })
        .unwrap();

    // Load one diff and leave a second one in flight.
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenDiffSheet(loaded_id)))
        .unwrap();
    let loaded_patch = "--- a/src/loaded.rs\n+++ b/src/loaded.rs\n@@ -1 +1 @@\n-a\n+b\n";
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session: old_session.clone(),
            activity_id: loaded_id,
            revision: 1,
            result: Ok(sample_diffs("src/loaded.rs", 1, loaded_patch)),
        })
        .unwrap();
    let in_flight_asks = model
        .apply(ClientEvent::Reader(ReaderAct::SelectDiffSheetActivity(
            in_flight_id,
        )))
        .unwrap()
        .file_change_diffs;
    assert_eq!(in_flight_asks.len(), 1);

    // Mark studio unreachable and request a third diff so it waits on the Remote.
    model
        .apply(ClientEvent::Catalog {
            origin: studio.clone(),
            event: Box::new(ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            })),
            moment: Instant::now(),
        })
        .unwrap();
    let waiting_asks = model
        .apply(ClientEvent::Reader(ReaderAct::SelectDiffSheetActivity(
            waiting_id,
        )))
        .unwrap()
        .file_change_diffs;
    assert!(waiting_asks.is_empty());
    let waiting_version_before = model.file_change_diff_version(waiting_id);

    // Rename studio -> desk.
    model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![remote("desk")])),
            moment: Instant::now(),
        })
        .unwrap();
    let renamed_session = SessionReference {
        origin: desk.clone(),
        session_id: old_session.session_id,
    };

    // 1. The already-loaded diff stays cached without re-fetching.
    let reselect_asks = model
        .apply(ClientEvent::Reader(ReaderAct::SelectDiffSheetActivity(
            loaded_id,
        )))
        .unwrap()
        .file_change_diffs;
    assert!(
        reselect_asks.is_empty(),
        "already-loaded diff stays cached across rename"
    );
    assert!(matches!(
        model.file_change_diff_reading(model.diff_sheet_selected().unwrap()),
        FileChangeDiffReading::Ready(_)
    ));

    // 2. The in-flight diff stamped with the old Remote name is accepted under the new one.
    let in_flight_patch = "--- a/src/in_flight.rs\n+++ b/src/in_flight.rs\n@@ -1 +1 @@\n-x\n+y\n";
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session: old_session,
            activity_id: in_flight_id,
            revision: 1,
            result: Ok(sample_diffs("src/in_flight.rs", 1, in_flight_patch)),
        })
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::SelectDiffSheetActivity(
            in_flight_id,
        )))
        .unwrap();
    assert!(matches!(
        model.file_change_diff_reading(model.diff_sheet_selected().unwrap()),
        FileChangeDiffReading::Ready(_)
    ));

    // 3. The waiting diff updates its displayed Remote name, bumps its version, and retries on recovery.
    model
        .apply(ClientEvent::Reader(ReaderAct::SelectDiffSheetActivity(
            waiting_id,
        )))
        .unwrap();
    assert_eq!(
        model.file_change_diff_reading(model.diff_sheet_selected().unwrap()),
        FileChangeDiffReading::Unreachable { remote: "desk" }
    );
    assert!(model.file_change_diff_version(waiting_id) > waiting_version_before);
    let recovered = model
        .apply(ClientEvent::Catalog {
            origin: desk,
            event: Box::new(ManagedEvent::RemoteRecovered),
            moment: Instant::now(),
        })
        .unwrap()
        .file_change_diffs;
    assert_eq!(
        recovered,
        [FileChangeDiffRequest {
            session: renamed_session,
            activity_id: waiting_id,
            revision: 1,
        }]
    );
}

#[test]
fn changed_files_reading_is_ready_empty_on_landing_awaiting_while_opening_and_derived_once_hydrated()
 {
    use crate::changes::ChangesReading;

    let mut model = ClientModel::new(Workspace::directory(workspace()));
    assert_eq!(model.changed_files(), ChangesReading::Ready(Vec::new()));

    let session_ref = SessionReference::new(Origin::Local, SessionId::new());
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session_ref.clone(),
            Instant::now(),
        )))
        .unwrap();
    assert_eq!(model.changed_files(), ChangesReading::AwaitingTranscript);

    let turn_id = TurnId::new();
    let edit = file_change(
        turn_id,
        ActivityStatus::Completed,
        "src/lib.rs",
        Some(kept_summary("src/lib.rs", 1)),
    );
    let mut snapshot = make_snapshot(vec![edit], turn_id);
    snapshot.session.id = session_ref.session_id;
    snapshot.turns[0].status = TurnStatus::Completed;
    snapshot.turns[0].settled_at = Some(SessionTimestamp(5_000));
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: Instant::now(),
        })
        .unwrap();

    let ChangesReading::Ready(files) = model.changed_files() else {
        panic!("expected ready reading");
    };
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file_name, "lib.rs");
    assert!(files[0].can_open);
}

#[test]
fn file_history_diff_sheet_opens_steps_filters_multi_file_changes_and_follows_rename() {
    use std::path::Path;

    use crate::file_diffs::DiffSheetSource;

    let mut model = ClientModel::new(Workspace::directory(workspace()));
    let session_ref = SessionReference::new(Origin::Local, SessionId::new());
    let t1 = TurnId::new();
    let t2 = TurnId::new();
    let mut snapshot = make_snapshot(Vec::new(), t1);
    snapshot.session.id = session_ref.session_id;
    snapshot.turns[0].status = TurnStatus::Completed;
    snapshot.turns[0].started_at = Some(SessionTimestamp(1_000));
    snapshot.turns[0].settled_at = Some(SessionTimestamp(2_000));
    snapshot.turns.push(Turn {
        id: t2,
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Completed,
        started_at: Some(SessionTimestamp(3_000)),
        settled_at: Some(SessionTimestamp(4_000)),
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    });

    let a_path = workspace().join("src/a.rs");
    let b_path = workspace().join("src/b.rs");
    let other_path = workspace().join("src/other.rs");
    let plain_path = workspace().join("src/plain.rs");

    let first_id = ActivityId::new();
    snapshot.activities.push(Activity::FileChange {
        id: first_id,
        turn_id: t1,
        status: ActivityStatus::Completed,
        changes: vec![
            FileChange::Add {
                path: a_path.clone(),
            },
            FileChange::Update {
                path: other_path.clone(),
                moved_to: None,
            },
        ],
        diff_summary: Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![
                FileDiffSummary::kept(a_path.clone(), 10, 0),
                FileDiffSummary::kept(other_path.clone(), 1, 1),
            ],
        }),
    });
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: first_id,
    });

    let second_id = ActivityId::new();
    snapshot.activities.push(Activity::FileChange {
        id: second_id,
        turn_id: t2,
        status: ActivityStatus::Completed,
        changes: vec![FileChange::Update {
            path: a_path.clone(),
            moved_to: None,
        }],
        diff_summary: Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![FileDiffSummary::not_kept_because(
                a_path.clone(),
                400,
                50,
                DiffNotKept::TooLarge,
            )],
        }),
    });
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: second_id,
    });

    let plain = file_change(t2, ActivityStatus::Completed, "src/plain.rs", None);
    let plain_id = plain.id();
    snapshot.activities.push(plain);
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: plain_id,
    });

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session_ref.clone(),
            Instant::now(),
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot.clone()),
            moment: Instant::now(),
        })
        .unwrap();

    // Non-openable entry refuses to open the sheet.
    let asks = model
        .apply(ClientEvent::Reader(ReaderAct::OpenFileDiffSheet(
            plain_path,
        )))
        .unwrap()
        .file_change_diffs;
    assert!(asks.is_empty());
    assert!(model.diff_sheet().is_none());

    // Opening src/a.rs opens on its latest File Change (second_id, TooLarge), with history newest first.
    let asks = model
        .apply(ClientEvent::Reader(ReaderAct::OpenFileDiffSheet(
            a_path.clone(),
        )))
        .unwrap()
        .file_change_diffs;
    assert!(asks.is_empty(), "TooLarge needs no fetch");
    assert_eq!(
        model.diff_sheet().map(|s| (&s.source, s.selected)),
        Some((&DiffSheetSource::File(a_path.clone()), second_id))
    );
    assert_eq!(
        model
            .diff_sheet_side_list()
            .into_iter()
            .map(Activity::id)
            .collect::<Vec<_>>(),
        [second_id, first_id]
    );
    assert!(matches!(
        model.file_change_diff_reading_for_file(
            model.diff_sheet_selected().unwrap(),
            Path::new(&a_path)
        ),
        FileChangeDiffReading::Ready(slots) if matches!(slots.as_slice(), [FileDiffSlot::TooLarge { .. }])
    ));

    // Stepping down moves to the earlier File Change (first_id) and requests its diffs.
    let step_asks = model
        .apply(ClientEvent::Reader(ReaderAct::StepDiffSheet(1)))
        .unwrap()
        .file_change_diffs;
    assert_eq!(step_asks.len(), 1);
    assert_eq!(step_asks[0].activity_id, first_id);

    // Deliver both files of first_id; reading_for_file returns ONLY src/a.rs.
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session: session_ref,
            activity_id: first_id,
            revision: 1,
            result: Ok(FileChangeDiffs {
                revision: 1,
                files: vec![
                    FileDiff {
                        path: a_path.clone(),
                        patch: "--- /dev/null\n+++ b/src/a.rs\n@@ -0,0 +1 @@\n+hi\n".to_owned(),
                    },
                    FileDiff {
                        path: other_path,
                        patch: "--- a/src/other.rs\n+++ b/src/other.rs\n@@ -1 +1 @@\n-x\n+y\n"
                            .to_owned(),
                    },
                ],
            }),
        })
        .unwrap();
    let reading =
        model.file_change_diff_reading_for_file(model.diff_sheet_selected().unwrap(), &a_path);
    let FileChangeDiffReading::Ready(slots) = reading else {
        panic!("expected Ready, got {reading:?}");
    };
    assert_eq!(slots.len(), 1);
    assert!(matches!(
        &slots[0],
        FileDiffSlot::Kept { summary, .. } if summary.path() == a_path.as_path()
    ));

    // A later rename of src/a.rs -> src/b.rs keeps the open sheet attached to the renamed file.
    let rename_id = ActivityId::new();
    snapshot.revision = SessionRevision(2);
    snapshot.activities.push(Activity::FileChange {
        id: rename_id,
        turn_id: t2,
        status: ActivityStatus::Completed,
        changes: vec![FileChange::Update {
            path: a_path.clone(),
            moved_to: Some(b_path.clone()),
        }],
        diff_summary: Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![FileDiffSummary::kept(a_path, 0, 0)],
        }),
    });
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: rename_id,
    });
    model
        .apply(ClientEvent::Session {
            event: SessionEvent::Snapshot(Box::new(snapshot)),
            moment: Instant::now(),
        })
        .unwrap();
    assert_eq!(
        model.diff_sheet().map(|s| (&s.source, s.selected)),
        Some((&DiffSheetSource::File(b_path), first_id))
    );
}

#[test]
fn reveal_activity_closes_diff_sheet_and_opens_hiding_turn_fold_and_group() {
    use crate::transcript::{RowKey, TranscriptUnit, UnitKey};

    let mut model = ClientModel::new(Workspace::directory(workspace()));
    let session_ref = SessionReference::new(Origin::Local, SessionId::new());
    let turn_id = TurnId::new();
    // Adjacent Command + FileChange in a settled Turn -> hidden behind BOTH Turn Fold AND collapsed Work Group!
    let cmd_id = ActivityId::new();
    let cmd = Activity::Command {
        id: cmd_id,
        turn_id,
        status: ActivityStatus::Completed,
        command: "cargo check".to_owned(),
        cwd: None,
        output: "ok".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
        read: None,
    };
    let edit = file_change(
        turn_id,
        ActivityStatus::Completed,
        "src/lib.rs",
        Some(kept_summary("src/lib.rs", 1)),
    );
    let edit_id = edit.id();
    let mut snapshot = make_snapshot(vec![cmd, edit], turn_id);
    snapshot.session.id = session_ref.session_id;
    snapshot.turns[0].status = TurnStatus::Completed;
    snapshot.turns[0].settled_at = Some(SessionTimestamp(5_000));

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session_ref,
            Instant::now(),
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: Instant::now(),
        })
        .unwrap();

    // Open the Diff Sheet first.
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenFileDiffSheet(
            workspace().join("src/lib.rs"),
        )))
        .unwrap();
    assert!(model.diff_sheet().is_some());

    // Before reveal: Turn Fold is shut, so edit_id does not appear in any Transcript row.
    let visible_before = model.transcript_rows().unwrap().len();
    assert_eq!(visible_before, 1, "only the shut Turn Fold marker row");

    // Reveal opens BOTH the Turn Fold AND the Work Group, closes the sheet, and reports keys.
    let applied = model
        .apply(ClientEvent::Reader(ReaderAct::RevealActivity(edit_id)))
        .unwrap();
    assert!(
        model.diff_sheet().is_none(),
        "RevealActivity closes the sheet"
    );
    let revealed = applied.revealed_activity.expect("revealed row keys");
    assert_eq!(revealed.row_key, RowKey::Unit(UnitKey::TurnFold(turn_id)));
    assert_eq!(revealed.unit_key, UnitKey::Activity(edit_id));

    // Verify edit_id is now present as a GroupMember inside the disclosed Turn Fold row!
    let has_edit = model
        .read_transcript_row(0, |units| {
            units.iter().any(|unit| {
                matches!(
                    unit,
                    TranscriptUnit::TurnMember(inner)
                        if matches!(inner.as_ref(), TranscriptUnit::GroupMember(a) if a.id() == edit_id)
                )
            })
        })
        .unwrap_or(false);
    assert!(
        has_edit,
        "Turn Fold and Work Group both opened to disclose edit_id"
    );
}

#[test]
fn reading_for_file_resolves_rename_summary_keyed_under_moved_to() {
    let mut model = ClientModel::new(Workspace::directory(workspace()));
    let session_ref = SessionReference::new(Origin::Local, SessionId::new());
    let turn_id = TurnId::new();
    let old_path = workspace().join("src").join("old.rs");
    let new_path = workspace().join("src").join("new.rs");

    let rename_id = ActivityId::new();
    let rename = Activity::FileChange {
        id: rename_id,
        turn_id,
        status: ActivityStatus::Completed,
        changes: vec![FileChange::Update {
            path: old_path.clone(),
            moved_to: Some(new_path.clone()),
        }],
        diff_summary: Some(FileChangeDiffSummary {
            revision: 1,
            // Provider keyed the diff summary and patch under the destination path.
            files: vec![FileDiffSummary::kept(new_path.clone(), 2, 1)],
        }),
    };
    let mut snapshot = make_snapshot(vec![rename], turn_id);
    snapshot.session.id = session_ref.session_id;
    snapshot.turns[0].status = TurnStatus::Completed;

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session_ref.clone(),
            Instant::now(),
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: Instant::now(),
        })
        .unwrap();

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenFileDiffSheet(
            new_path.clone(),
        )))
        .unwrap();
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session: session_ref,
            activity_id: rename_id,
            revision: 1,
            result: Ok(FileChangeDiffs {
                revision: 1,
                files: vec![FileDiff {
                    path: new_path.clone(),
                    patch: "--- a/src/old.rs\n+++ b/src/new.rs\n@@ -1 +1 @@\n-a\n+b\n".to_owned(),
                }],
            }),
        })
        .unwrap();

    let activity = model.diff_sheet_selected().expect("selected rename");
    // Querying by `path_in_activity` (old_path) must still find the summary & patch keyed under moved_to.
    let reading = model.file_change_diff_reading_for_file(activity, &old_path);
    assert!(
        matches!(
            reading,
            FileChangeDiffReading::Ready(ref slots)
                if matches!(slots.as_slice(), [FileDiffSlot::Kept { summary, .. }] if summary.path() == new_path.as_path())
        ),
        "expected Kept slot via moved_to fallback, got {reading:?}"
    );
}

/// A remote Subagent opened from its parent's tree, which leaves the Landing on
/// this machine's own Server, asks its diffs of the Server it lives on, and
/// waits on that Server alone.
#[test]
fn a_session_open_beside_the_landing_asks_its_diffs_of_its_own_origin() {
    let turn_id = TurnId::new();
    let edit = file_change(
        turn_id,
        ActivityStatus::Completed,
        "src/lib.rs",
        Some(kept_summary("src/lib.rs", 1)),
    );
    let activity_id = edit.id();
    let snapshot = make_snapshot(vec![edit], turn_id);
    let studio = Origin::Remote("studio".to_owned());
    let (mut model, _) = model_with_snapshot(Origin::Local, make_snapshot(Vec::new(), turn_id));
    let reference = SessionReference::new(studio.clone(), snapshot.session.id);
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            reference.clone(),
            Instant::now(),
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: Instant::now(),
        })
        .unwrap();
    assert_eq!(model.landing_origin(), &Origin::Local);

    let asked = press_open(&mut model, activity_id, true);

    assert_eq!(
        asked
            .iter()
            .map(|request| &request.session)
            .collect::<Vec<_>>(),
        vec![&reference]
    );
}
