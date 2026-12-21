//! The open Session as it lands, with no Server and no runtime: a route
//! chosen, a Session's stream's events in, and what each came to and what the
//! model reads afterward out.

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, ExecutionDirectory, MoveLocation, Outlook, SessionChange,
    SessionDeleted, SessionId, SessionReference, SessionRevision, SessionSnapshot,
    SessionTimestamp, SessionUpdate, TranscriptItem, Turn, TurnId, TurnStatus, Workspace,
};

use super::ClientModel;
use crate::{
    events::{ManagedEvent, SessionEvent},
    fixtures::{recovering, root, snapshot},
    session::{Hydrated, MoveFailure},
};

fn update(snapshot: &SessionSnapshot, changes: Vec<SessionChange>) -> SessionUpdate {
    SessionUpdate {
        session_id: snapshot.session.id,
        revision: SessionRevision(snapshot.revision.0 + 1),
        changes,
    }
}

fn turn(status: TurnStatus) -> Turn {
    Turn {
        id: TurnId::new(),
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status,
        started_at: Some(SessionTimestamp(1_000)),
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    }
}

fn directory(name: &str) -> ExecutionDirectory {
    ExecutionDirectory {
        path: root().join(name),
    }
}

/// A model standing in the fixtures' Workspace, which has heard nothing yet.
fn model() -> ClientModel {
    ClientModel::new(Workspace::directory(root().to_path_buf()))
}

/// A model whose main view has `session` open and hydrated.
fn open_on(session: &SessionSnapshot) -> ClientModel {
    let mut model = model();
    model.open_route(
        model.in_outlook(session.session.id),
        std::time::Instant::now(),
    );
    model.unblock_session_events();
    model
        .take_session_event(SessionEvent::snapshot(session.clone()))
        .expect("a snapshot lands");
    model
}

#[test]
fn a_route_is_open_and_loading_until_its_snapshot_hydrates_it() {
    let session = snapshot();
    let target = SessionReference::new(Outlook::Local, session.session.id);
    let mut model = model();

    model.open_route(target.clone(), std::time::Instant::now());
    assert_eq!(model.open().route(), Some(&target));
    assert!(model.open().is_loading());
    assert!(model.open().events_blocked());
    assert!(model.open().projection().is_none());

    // What the stream left behind sends lands nowhere until the target
    // attaches.
    let passed = model
        .take_session_event(SessionEvent::snapshot(session.clone()))
        .expect("a blocked event is passed over");
    assert!(!passed.landed);
    assert!(model.open().is_loading());

    model.unblock_session_events();
    assert!(!model.open().events_blocked());
    let taken = model
        .take_session_event(SessionEvent::snapshot(session))
        .expect("a snapshot lands");
    assert!(taken.landed);
    assert_eq!(
        taken.hydrated,
        Some(Hydrated {
            reference: target.clone(),
            replaced_another: true,
        })
    );
    assert!(taken.agent_selection_changed);
    assert!(!taken.turn_began);
    assert!(!model.open().is_loading());
    assert_eq!(model.open().reference(), Some(&target));
}

#[test]
fn a_failed_attach_keeps_the_route_and_says_why_until_another_route_opens() {
    let session = snapshot();
    let target = SessionReference::new(Outlook::Local, session.session.id);
    let mut model = model();
    model.open_route(target.clone(), std::time::Instant::now());

    model.fail_opening("it is gone");
    assert_eq!(
        model.open().opening_error(),
        Some("Could not load session: it is gone")
    );
    assert_eq!(model.open().route(), Some(&target));
    assert!(model.open().settled_route().is_none());

    model.open_route(target.clone(), std::time::Instant::now());
    assert!(model.open().opening_error().is_none());
    assert_eq!(model.open().settled_route(), Some(&target));

    assert!(model.leave_route());
    assert!(model.open().route().is_none());
    assert!(!model.leave_route());
}

#[test]
fn a_snapshot_of_the_session_already_open_replaces_none_and_says_it_was_viewed() {
    let session = snapshot();
    let mut model = open_on(&session);

    let taken = model
        .take_session_event(SessionEvent::snapshot(session.clone()))
        .expect("a snapshot lands");

    assert_eq!(
        taken.hydrated.map(|hydrated| hydrated.replaced_another),
        Some(false)
    );
    assert_eq!(
        taken.viewed,
        Some(SessionReference::new(Outlook::Local, session.session.id))
    );
}

#[test]
fn an_update_that_settles_a_turn_lands_and_says_the_session_was_viewed() {
    let session = snapshot();
    let mut model = open_on(&session);

    let began = model
        .take_session_event(SessionEvent::Updated(update(
            &session,
            vec![SessionChange::TurnAdded {
                turn: turn(TurnStatus::Active),
            }],
        )))
        .expect("the update lands");
    assert!(began.landed);
    assert!(began.turn_began);
    assert!(began.viewed.is_none());

    let settled = model
        .take_session_event(SessionEvent::Updated(SessionUpdate {
            session_id: session.session.id,
            revision: SessionRevision(session.revision.0 + 2),
            changes: vec![SessionChange::TurnAdded {
                turn: turn(TurnStatus::Completed),
            }],
        }))
        .expect("the update lands");
    assert_eq!(
        settled.viewed,
        Some(SessionReference::new(Outlook::Local, session.session.id))
    );
    assert_eq!(
        model.open().snapshot().map(|open| open.turns.len()),
        Some(2)
    );
}

#[test]
fn an_update_the_session_already_holds_moves_nothing() {
    let session = snapshot();
    let mut model = open_on(&session);

    let stale = model
        .take_session_event(SessionEvent::Updated(SessionUpdate {
            session_id: session.session.id,
            revision: session.revision,
            changes: vec![SessionChange::TurnAdded {
                turn: turn(TurnStatus::Active),
            }],
        }))
        .expect("a stale update is passed over");

    assert!(!stale.landed);
    assert!(!stale.turn_began);
    assert_eq!(
        model.open().snapshot().map(|open| open.turns.len()),
        Some(0)
    );
}

#[test]
fn an_update_before_any_snapshot_is_refused() {
    let session = snapshot();
    let mut model = model();
    model.open_route(
        model.in_outlook(session.session.id),
        std::time::Instant::now(),
    );
    model.unblock_session_events();

    assert!(
        model
            .take_session_event(SessionEvent::Updated(update(&session, Vec::new())))
            .is_err()
    );
}

#[test]
fn a_move_says_the_workspace_it_left() {
    let session = snapshot();
    let mut model = open_on(&session);
    let elsewhere = Workspace::directory(root().join("elsewhere"));

    let moved = model
        .take_session_event(SessionEvent::Updated(update(
            &session,
            vec![SessionChange::Moved {
                execution_directory: directory("elsewhere"),
                workspace: elsewhere.clone(),
                checkout: None,
            }],
        )))
        .expect("the Move lands");

    assert_eq!(
        moved.left_workspace,
        Some(session.session.workspace.id.clone())
    );
    assert_eq!(
        model
            .open()
            .snapshot()
            .map(|open| open.session.workspace.id.clone()),
        Some(elsewhere.id)
    );
}

#[test]
fn a_move_that_failed_as_it_settled_says_where_it_was_going_and_why() {
    let mut session = snapshot();
    let activity_id = ActivityId::new();
    let from = MoveLocation {
        execution_directory: directory("here"),
        branch: None,
    };
    let to = MoveLocation {
        execution_directory: directory("further"),
        branch: None,
    };
    session.activities.push(Activity::Move {
        id: activity_id,
        status: ActivityStatus::Active,
        from: from.clone(),
        to: to.clone(),
        error: None,
        new_worktree: false,
        to_checkout: None,
        settled_at: None,
    });
    session
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    let mut model = open_on(&session);

    let failed = model
        .take_session_event(SessionEvent::Updated(update(
            &session,
            vec![SessionChange::MoveSettled {
                activity_id,
                status: ActivityStatus::Failed,
                from,
                to,
                error: Some("the directory is gone".to_owned()),
            }],
        )))
        .expect("the settle lands");

    let further = root().join("further");
    assert!(failed.landed);
    assert_eq!(
        failed.move_failed,
        Some(MoveFailure {
            destination: further.clone(),
            error: Some("the directory is gone".to_owned()),
        })
    );
    assert_eq!(failed.moves_settled_to, [further]);
}

#[test]
fn a_snapshot_standing_elsewhere_than_the_session_did_says_it_moved_while_the_stream_was_down() {
    let session = snapshot();
    let mut model = open_on(&session);
    let mut moved = session.clone();
    moved.session.workspace = Workspace::directory(root().join("elsewhere"));
    moved.session.execution_directory = directory("elsewhere");

    let taken = model
        .take_session_event(SessionEvent::snapshot(moved))
        .expect("the snapshot lands");

    assert_eq!(taken.left_workspace, Some(session.session.workspace.id));
}

#[test]
fn a_subagents_session_open_reports_nothing_viewed() {
    let mut session = snapshot();
    session.session.parent = Some(SessionId::new());
    let mut model = open_on(&session);

    let taken = model
        .take_session_event(SessionEvent::snapshot(session))
        .expect("the snapshot lands");

    assert!(taken.landed);
    assert!(taken.viewed.is_none());
}

#[test]
fn an_update_passing_over_an_unknown_change_says_so_whether_or_not_it_lands() {
    let session = snapshot();
    let mut model = open_on(&session);

    let stale = model
        .take_session_event(SessionEvent::Updated(SessionUpdate {
            session_id: session.session.id,
            revision: session.revision,
            changes: vec![SessionChange::Unknown],
        }))
        .expect("a stale update is passed over");

    assert!(!stale.landed);
    assert!(stale.passed_over_a_change);
}

#[test]
fn a_deleted_session_is_remembered_on_its_origin_alone() {
    let mut model = model();
    let session_id = SessionId::new();
    let studio = Outlook::Remote("studio".to_owned());

    model.take_departure(
        &studio,
        &ManagedEvent::SessionDeleted(SessionDeleted { session_id }),
    );

    assert!(model.has_departed(&SessionReference::new(studio, session_id)));
    assert!(!model.has_departed(&SessionReference::new(Outlook::Local, session_id)));
}

#[test]
fn the_remote_turned_toward_is_unreachable_once_its_loss_is_presented() {
    let mut model = model();
    let studio = Outlook::Remote("studio".to_owned());
    model.turn_to(studio.clone());

    model.take_origin_reachability(&studio, &ManagedEvent::Recovering(recovering(3)));
    assert!(model.unreachable_remote().is_none());

    model.present_recovery(&studio);
    assert_eq!(
        model
            .unreachable_remote()
            .map(|remote| (remote.name, remote.recovery.attempt)),
        Some(("studio", 3))
    );

    // The local Server's loss is the whole frame's, never the banner's.
    model.turn_to(Outlook::Local);
    model.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));
    model.present_recovery(&Outlook::Local);
    assert!(model.unreachable_remote().is_none());
    assert!(model.connection().local_loss_presented());
}

#[test]
fn a_settings_snapshot_is_the_whole_truth_and_hands_back_its_diagnostics() {
    use shaman_protocol::{
        GroupPosture, SettingsDiagnostic, SettingsDiagnosticSeverity, SettingsSnapshot,
    };

    let mut model = model();
    assert!(!model.settings_received());
    assert!(model.settings_diagnostics().is_empty());

    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.transcript.groups = GroupPosture::Off;
    snapshot
        .pinned
        .insert("transcript.groups".to_owned(), root().join("settings.toml"));
    let expected_diagnostic = SettingsDiagnostic {
        severity: SettingsDiagnosticSeverity::Warning,
        file: root().join("settings.toml"),
        key: None,
        message: "unknown key".to_owned(),
    };
    snapshot.diagnostics.push(expected_diagnostic.clone());

    let (diagnostics, _) = model.take_settings(snapshot);

    assert!(model.settings_received());
    assert_eq!(model.settings().transcript.groups, GroupPosture::Off);
    assert_eq!(model.pinned_settings(), ["transcript.groups"]);
    assert!(model.is_pinned("transcript.groups"));
    assert!(!model.is_pinned("appearance.mode"));
    assert_eq!(
        model.pinned_document("transcript.groups"),
        Some(root().join("settings.toml").as_path())
    );
    assert_eq!(model.pinned_document("appearance.mode"), None);
    assert_eq!(diagnostics, vec![expected_diagnostic.clone()]);
    assert_eq!(
        model.settings_diagnostics(),
        std::slice::from_ref(&expected_diagnostic)
    );
    // Reattaching (run ending and reconnecting before the fresh snapshot lands)
    // retains the last known diagnostics until the Server pushes a replacement.
    model.note_run_ended();
    assert_eq!(
        model.settings_diagnostics(),
        std::slice::from_ref(&expected_diagnostic)
    );

    // The next snapshot replaces the last whole, pins and diagnostics included.
    model.take_settings(SettingsSnapshot::default());
    assert_ne!(model.settings().transcript.groups, GroupPosture::Off);
    assert!(model.pinned_settings().is_empty());
    assert!(!model.is_pinned("transcript.groups"));
    assert_eq!(model.pinned_document("transcript.groups"), None);
    assert!(model.settings_diagnostics().is_empty());
}

#[test]
fn a_turn_settled_by_a_status_change_says_the_session_was_viewed() {
    let mut session = snapshot();
    let active = turn(TurnStatus::Active);
    let turn_id = active.id;
    session.turns.push(active);
    let mut model = open_on(&session);

    let settled = model
        .take_session_event(SessionEvent::Updated(update(
            &session,
            vec![SessionChange::TurnStatusChanged {
                turn_id,
                status: TurnStatus::Completed,
                settled_at: Some(SessionTimestamp(2_000)),
            }],
        )))
        .expect("the settle lands");

    assert!(settled.landed);
    assert!(!settled.turn_began);
    assert_eq!(
        settled.viewed,
        Some(SessionReference::new(Outlook::Local, session.session.id))
    );
}

#[test]
fn what_the_stream_sends_while_blocked_leaves_a_hydrated_session_as_it_stood() {
    let session = snapshot();
    let mut model = open_on(&session);
    model.block_session_events();

    let passed = model
        .take_session_event(SessionEvent::Updated(update(
            &session,
            vec![SessionChange::TurnAdded {
                turn: turn(TurnStatus::Completed),
            }],
        )))
        .expect("a blocked event is passed over");

    assert!(!passed.landed);
    assert!(passed.viewed.is_none());
    assert!(!passed.turn_began);
    assert_eq!(
        model.open().snapshot().map(|open| open.turns.len()),
        Some(0)
    );
    assert_eq!(
        model.open().snapshot().map(|open| open.revision),
        Some(session.revision)
    );
}

#[test]
fn an_update_changing_the_agent_selection_says_so_and_one_that_does_not_is_silent() {
    use shaman_protocol::{AgentSelection, ModelId, ProviderId};

    let session = snapshot();
    let mut model = open_on(&session);
    let selection = AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-5"),
        options: Vec::new(),
    };

    let changed = model
        .take_session_event(SessionEvent::Updated(update(
            &session,
            vec![SessionChange::AgentSelectionChanged {
                selection: selection.clone(),
            }],
        )))
        .expect("the change lands");
    assert!(changed.agent_selection_changed);
    assert_eq!(
        model
            .open()
            .snapshot()
            .and_then(|open| open.session.agent_selection.clone()),
        Some(selection)
    );

    let unrelated = model
        .take_session_event(SessionEvent::Updated(SessionUpdate {
            session_id: session.session.id,
            revision: SessionRevision(session.revision.0 + 2),
            changes: vec![SessionChange::TitleChanged {
                title: "Renamed".to_owned(),
                title_pending: false,
                icon: None,
            }],
        }))
        .expect("the retitle lands");
    assert!(unrelated.landed);
    assert!(!unrelated.agent_selection_changed);
}

/// A second Session than `snapshot()`'s, on `origin`.
fn another_on(origin: Outlook) -> SessionReference {
    SessionReference::new(origin, SessionId::new())
}

#[test]
fn a_session_landing_as_the_main_views_is_held_as_a_view_at_the_posture_in_force() {
    use shaman_protocol::{FoldPosture, GroupPosture, SettingsSnapshot};

    let mut model = model();
    let mut settings = SettingsSnapshot::default();
    settings.settings.transcript.default_fold_posture = FoldPosture::Expanded;
    settings.settings.transcript.groups = GroupPosture::Expanded;
    model.take_settings(settings);
    let session = snapshot();
    let reference = model.in_outlook(session.session.id);
    assert!(model.view(&reference).is_none());

    model.open_route(reference.clone(), std::time::Instant::now());
    model.unblock_session_events();
    model
        .take_session_event(SessionEvent::snapshot(session))
        .expect("a snapshot lands");

    let view = model
        .view(&reference)
        .expect("the open Session is held as a view");
    let activity = ActivityId::new();
    assert!(!view.is_folded(activity));
    assert!(!view.is_collapsed(activity));
}

#[test]
fn a_turn_beginning_refolds_the_open_views_turns_and_no_other_views() {
    let session = snapshot();
    let mut model = open_on(&session);
    let open = model.in_outlook(session.session.id);
    let held = another_on(Outlook::Local);
    let elsewhere = another_on(Outlook::Remote("studio".to_owned()));
    let opened_turn = TurnId::new();
    for view in [&open, &held, &elsewhere] {
        model.hold_view(view.clone()).expand_turn(opened_turn);
    }

    model
        .take_session_event(SessionEvent::Updated(update(
            &session,
            vec![SessionChange::TurnAdded {
                turn: turn(TurnStatus::Active),
            }],
        )))
        .expect("the Turn lands");

    let folded = |reference: &SessionReference| {
        model
            .view(reference)
            .expect("the view is held")
            .is_turn_folded(opened_turn)
    };
    assert!(
        folded(&open),
        "the open view folds back the Turn it had opened"
    );
    assert!(
        !folded(&held),
        "another view this Client holds is left as it was"
    );
    assert!(!folded(&elsewhere), "and so is a view on another Origin");
}

#[test]
fn each_held_view_keeps_its_own_disclosure_and_is_let_go_of_alone() {
    let mut model = model();
    let (first, second) = (another_on(Outlook::Local), another_on(Outlook::Local));
    let group = ActivityId::new();

    model.hold_view(first.clone()).expand_group(group);
    model.hold_view(second.clone());
    // Holding a view already held keeps what the reader did in it.
    model.hold_view(first.clone());

    assert!(!model.view(&first).expect("held").is_collapsed(group));
    assert!(model.view(&second).expect("held").is_collapsed(group));

    model.drop_view(&first);
    assert!(model.view(&first).is_none());
    assert!(model.view(&second).is_some());
}

#[test]
fn settings_that_stop_commands_growing_take_every_held_views_growth_back() {
    use shaman_protocol::{CommandAutoExpand, SettingsSnapshot};

    let mut model = model();
    let mut growing = SettingsSnapshot::default();
    growing.settings.transcript.command_auto_expand = CommandAutoExpand::AfterMillis(500);
    model.take_settings(growing.clone());
    let views = [
        another_on(Outlook::Local),
        another_on(Outlook::Local),
        another_on(Outlook::Remote("studio".to_owned())),
    ];
    let (grown, set_by_hand) = (ActivityId::new(), ActivityId::new());
    for view in &views {
        let view = model.hold_view(view.clone());
        view.auto_promote(grown);
        view.expand_activity(set_by_hand);
    }

    // Settings that still grow Commands leave every promotion standing.
    model.take_settings(growing);
    for view in &views {
        assert!(!model.view(view).expect("held").can_auto_promote(grown));
    }

    model.take_settings(SettingsSnapshot::default());
    for view in &views {
        let folds = model.view(view).expect("held");
        assert!(folds.can_auto_promote(grown), "the growth is taken back");
        assert!(
            !folds.is_folded(set_by_hand),
            "and what the reader set stands"
        );
    }
}

#[test]
fn changing_default_fold_posture_refolds_every_held_view_and_drops_manual_folds() {
    use shaman_protocol::{FoldPosture, GroupPosture, SettingsSnapshot};

    use crate::{
        entrance::ClientEvent,
        transcript::{FoldStep, RowKey, UnitKey},
    };

    let mut session = snapshot();
    let active_turn = turn(TurnStatus::Active);
    let command_id = ActivityId::new();
    session.turns.push(active_turn.clone());
    session.activities.push(Activity::Command {
        id: command_id,
        turn_id: active_turn.id,
        status: ActivityStatus::Completed,
        command: "cargo test".to_owned(),
        cwd: None,
        output: "line 1\nline 2\n".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
        read: None,
    });
    session.transcript.push(TranscriptItem::Activity {
        activity_id: command_id,
    });

    let mut model = open_on(&session);
    // Turn grouping off so the open Session's command stands as its own row.
    let mut ungrouped = SettingsSnapshot::default();
    ungrouped.settings.transcript.compact_progress = false;
    ungrouped.settings.transcript.groups = GroupPosture::Off;
    model
        .apply(ClientEvent::SettingsReported(Box::new(ungrouped.clone())))
        .expect("apply ungrouped settings");

    let open = model.in_outlook(session.session.id);
    let parked_local = another_on(Outlook::Local);
    let parked_remote = another_on(Outlook::Remote("studio".to_owned()));
    let all_views = [open.clone(), parked_local.clone(), parked_remote.clone()];

    let (folded_by_hand, expanded_by_hand, opened_group, opened_turn) = (
        ActivityId::new(),
        ActivityId::new(),
        ActivityId::new(),
        TurnId::new(),
    );
    for reference in &all_views {
        let view = model.hold_view(reference.clone());
        view.fold_activity(folded_by_hand);
        view.expand_activity(expanded_by_hand);
        view.expand_group(opened_group);
        view.expand_turn(opened_turn);
    }

    // Prime the open Transcript's row cache under Folded.
    let row_before = model
        .transcript_rows()
        .expect("open Session rows")
        .rows()
        .iter()
        .find(|row| row.key == RowKey::Unit(UnitKey::Activity(command_id)))
        .copied()
        .expect("command row present");
    assert_eq!(
        model.fold_step(&session.activities[0]),
        FoldStep::Folded,
        "command starts folded"
    );

    // Changing defaultFoldPosture to Expanded refolds every held view at once.
    let mut expanded = ungrouped.clone();
    expanded.settings.transcript.default_fold_posture = FoldPosture::Expanded;
    model
        .apply(ClientEvent::SettingsReported(Box::new(expanded.clone())))
        .expect("apply expanded fold posture");

    for reference in &all_views {
        let view = model.view(reference).expect("view still held");
        assert!(
            view.fold_posture_is_open(),
            "view {reference:?} refolded to expanded posture"
        );
        assert!(
            !view.is_folded(folded_by_hand),
            "manual fold in {reference:?} was dropped"
        );
        assert!(
            !view.is_folded(command_id),
            "untouched activity in {reference:?} is expanded"
        );
        assert!(
            !view.is_collapsed(opened_group),
            "unchanged Group axis in {reference:?} keeps its manual expand"
        );
        assert!(
            !view.is_turn_folded(opened_turn),
            "Turn Fold axis in {reference:?} is left alone"
        );
    }
    assert_eq!(model.fold_step(&session.activities[0]), FoldStep::Expanded);
    let row_expanded = model
        .transcript_rows()
        .expect("open Session rows")
        .rows()
        .iter()
        .find(|row| row.key == RowKey::Unit(UnitKey::Activity(command_id)))
        .copied()
        .expect("command row present");
    assert_ne!(
        row_expanded.revision, row_before.revision,
        "open Transcript row revision advances so cached drawings redraw expanded"
    );

    // Make fresh manual overrides under Expanded, then switch back to Folded
    // through the lifecycle stream.
    for reference in &all_views {
        let view = model.view(reference).expect("view held");
        view.fold_activity(command_id);
        view.expand_activity(expanded_by_hand);
    }
    let mut folded = expanded;
    folded.settings.transcript.default_fold_posture = FoldPosture::Folded;
    model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::SettingsSnapshot(folded)),
            moment: crate::fixtures::moment(),
        })
        .expect("apply folded posture over lifecycle stream");

    for reference in &all_views {
        let view = model.view(reference).expect("view still held");
        assert!(
            !view.fold_posture_is_open(),
            "view {reference:?} refolded to folded posture"
        );
        assert!(
            view.is_folded(expanded_by_hand),
            "manual expand in {reference:?} was dropped"
        );
        assert!(view.is_folded(command_id));
    }
    let row_refolded = model
        .transcript_rows()
        .expect("open Session rows")
        .rows()
        .iter()
        .find(|row| row.key == RowKey::Unit(UnitKey::Activity(command_id)))
        .copied()
        .expect("command row present");
    assert_ne!(
        row_refolded.revision, row_expanded.revision,
        "open Transcript row revision advances again on refolding back"
    );
}

#[test]
fn changing_transcript_groups_refolds_every_held_view_and_moves_the_plan_stamp() {
    use shaman_protocol::{GroupPosture, SettingsSnapshot};

    use crate::{
        entrance::ClientEvent,
        transcript::{RowKey, UnitKey},
    };

    let mut session = snapshot();
    let active_turn = turn(TurnStatus::Active);
    let first_cmd = ActivityId::new();
    let second_cmd = ActivityId::new();
    session.turns.push(active_turn.clone());
    for (id, cmd) in [(first_cmd, "cargo check"), (second_cmd, "cargo test")] {
        session.activities.push(Activity::Command {
            id,
            turn_id: active_turn.id,
            status: ActivityStatus::Completed,
            command: cmd.to_owned(),
            cwd: None,
            output: "ok\n".to_owned(),
            output_truncated: false,
            exit_status: Some(0),
            read: None,
        });
        session
            .transcript
            .push(TranscriptItem::Activity { activity_id: id });
    }

    let mut model = open_on(&session);
    let mut detailed = SettingsSnapshot::default();
    detailed.settings.transcript.compact_progress = false;
    model
        .apply(ClientEvent::SettingsReported(Box::new(detailed.clone())))
        .unwrap();
    let open = model.in_outlook(session.session.id);
    let parked_local = another_on(Outlook::Local);
    let parked_remote = another_on(Outlook::Remote("studio".to_owned()));
    let all_views = [open.clone(), parked_local.clone(), parked_remote.clone()];

    let (other_group, manual_activity) = (ActivityId::new(), ActivityId::new());
    for reference in &all_views {
        let view = model.hold_view(reference.clone());
        view.expand_group(other_group);
        view.expand_activity(manual_activity);
    }

    // Prime the planner & rows cache under default Collapsed grouping.
    let collapsed_keys: Vec<RowKey> = model
        .transcript_rows()
        .expect("open Session rows")
        .rows()
        .iter()
        .map(|row| row.key)
        .collect();
    assert_eq!(
        collapsed_keys,
        vec![RowKey::Unit(UnitKey::Group(first_cmd))],
        "collapsed Group stands as its single header row"
    );

    // Switch transcript.groups to Expanded: every held view expands its Groups
    // and the open Transcript immediately projects the Group's members.
    let mut expanded = detailed.clone();
    expanded.settings.transcript.groups = GroupPosture::Expanded;
    model
        .apply(ClientEvent::SettingsReported(Box::new(expanded)))
        .expect("apply expanded groups");

    for reference in &all_views {
        let view = model.view(reference).expect("view held");
        assert!(
            view.group_posture_is_open(),
            "view {reference:?} refolded groups to expanded"
        );
        assert!(!view.is_collapsed(first_cmd));
        assert!(!view.is_collapsed(other_group));
        assert!(
            !view.is_folded(manual_activity),
            "unchanged Fold axis in {reference:?} keeps its manual expand"
        );
    }
    let expanded_keys: Vec<RowKey> = model
        .transcript_rows()
        .expect("open Session rows")
        .rows()
        .iter()
        .map(|row| row.key)
        .collect();
    assert_eq!(
        expanded_keys,
        vec![
            RowKey::Unit(UnitKey::Group(first_cmd)),
            RowKey::Unit(UnitKey::Activity(first_cmd)),
            RowKey::Unit(UnitKey::Activity(second_cmd)),
        ],
        "open Transcript immediately plans the expanded Group's members"
    );

    // Manually collapse first_cmd in every view, then switch to Off and back
    // to Collapsed: Off lays out standalone rows, and returning to Collapsed
    // gives up any earlier manual overrides.
    for reference in &all_views {
        model
            .view(reference)
            .expect("held")
            .expand_group(other_group);
        model
            .view(reference)
            .expect("held")
            .collapse_group(first_cmd);
    }
    let mut off = detailed.clone();
    off.settings.transcript.groups = GroupPosture::Off;
    model
        .apply(ClientEvent::SettingsReported(Box::new(off)))
        .expect("apply groups off");
    let off_keys: Vec<RowKey> = model
        .transcript_rows()
        .expect("open Session rows")
        .rows()
        .iter()
        .map(|row| row.key)
        .collect();
    assert_eq!(
        off_keys,
        vec![
            RowKey::Unit(UnitKey::Activity(first_cmd)),
            RowKey::Unit(UnitKey::Activity(second_cmd)),
        ],
        "groups off lays out each command as its own row"
    );

    let mut collapsed = detailed;
    collapsed.settings.transcript.groups = GroupPosture::Collapsed;
    model
        .apply(ClientEvent::SettingsReported(Box::new(collapsed)))
        .expect("apply groups collapsed");
    for reference in &all_views {
        let view = model.view(reference).expect("view held");
        assert!(!view.group_posture_is_open());
        assert!(
            view.is_collapsed(first_cmd) && view.is_collapsed(other_group),
            "manual Group overrides in {reference:?} were dropped"
        );
    }
    let regrouped_keys: Vec<RowKey> = model
        .transcript_rows()
        .expect("open Session rows")
        .rows()
        .iter()
        .map(|row| row.key)
        .collect();
    assert_eq!(
        regrouped_keys,
        vec![RowKey::Unit(UnitKey::Group(first_cmd))],
        "returning to Collapsed folds every Group back to its header"
    );
}

#[test]
fn unchanged_fold_settings_leave_manual_folds_and_groups_intact() {
    use shaman_protocol::{AppearanceMode, SettingsSnapshot, SidebarRowDensity};

    use crate::entrance::ClientEvent;

    let session = snapshot();
    let mut model = open_on(&session);
    let open = model.in_outlook(session.session.id);
    let parked_local = another_on(Outlook::Local);
    let parked_remote = another_on(Outlook::Remote("studio".to_owned()));
    let all_views = [open, parked_local, parked_remote];

    let (activity, group) = (ActivityId::new(), ActivityId::new());
    for reference in &all_views {
        let view = model.hold_view(reference.clone());
        view.expand_activity(activity);
        view.expand_group(group);
    }

    // Changing unrelated Settings (appearance.mode, sidebar.rowDensity) does
    // not disturb manual folds or Group overrides in any held view.
    let mut unrelated = SettingsSnapshot::default();
    unrelated.settings.appearance.mode = AppearanceMode::Dark;
    unrelated.settings.sidebar.row_density = SidebarRowDensity::Compact;
    model
        .apply(ClientEvent::SettingsReported(Box::new(unrelated.clone())))
        .expect("apply unrelated settings");

    // Re-reporting identical Settings on reconnect does not disturb them either.
    model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::SettingsSnapshot(unrelated)),
            moment: crate::fixtures::moment(),
        })
        .expect("re-report identical settings");

    for reference in &all_views {
        let view = model.view(reference).expect("view held");
        assert!(
            !view.is_folded(activity),
            "manual Activity expand in {reference:?} survived unchanged fold Settings"
        );
        assert!(
            !view.is_collapsed(group),
            "manual Group expand in {reference:?} survived unchanged fold Settings"
        );
    }
}

#[test]
fn settings_reported_expanding_default_fold_posture_requests_newly_displayed_file_diffs() {
    use shaman_protocol::{
        FileChange, FileChangeDiffSummary, FileDiffSummary, FoldPosture, GroupPosture,
        SettingsSnapshot,
    };

    use crate::entrance::ClientEvent;

    let mut session = snapshot();
    let active_turn = turn(TurnStatus::Active);
    let edit_id = ActivityId::new();
    session.turns.push(active_turn.clone());
    session.activities.push(Activity::FileChange {
        id: edit_id,
        turn_id: active_turn.id,
        status: ActivityStatus::Completed,
        changes: vec![FileChange::Update {
            path: root().join("src/lib.rs"),
            moved_to: None,
        }],
        diff_summary: Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![FileDiffSummary::kept(root().join("src/lib.rs"), 3, 1)],
        }),
    });
    session.transcript.push(TranscriptItem::Activity {
        activity_id: edit_id,
    });

    let mut model = open_on(&session);
    let mut expanded = SettingsSnapshot::default();
    expanded.settings.transcript.groups = GroupPosture::Off;
    expanded.settings.transcript.default_fold_posture = FoldPosture::Expanded;
    let applied = model
        .apply(ClientEvent::SettingsReported(Box::new(expanded)))
        .expect("apply expanded posture via SettingsReported");

    assert_eq!(
        applied.file_change_diffs.len(),
        1,
        "expanding defaultFoldPosture via SettingsReported fetches the newly displayed diff"
    );
    assert_eq!(applied.file_change_diffs[0].activity_id, edit_id);
}

#[test]
fn a_snapshot_landing_again_keeps_what_the_reader_opened_in_its_view() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    let (activity, group) = (ActivityId::new(), ActivityId::new());
    let view = model.view(&reference).expect("the open Session is held");
    view.expand_activity(activity);
    view.expand_group(group);

    let taken = model
        .take_session_event(SessionEvent::snapshot(session))
        .expect("the snapshot lands");

    assert_eq!(
        taken.hydrated.map(|hydrated| hydrated.replaced_another),
        Some(false)
    );
    let view = model.view(&reference).expect("still held");
    assert!(!view.is_folded(activity));
    assert!(!view.is_collapsed(group));
}

/// The model with the Session `session` on its way open at the tests' moment.
fn opening(session: &SessionSnapshot) -> (ClientModel, SessionReference) {
    let mut model = crate::fixtures::model();
    let target = model.in_outlook(session.session.id);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(target.clone(), crate::fixtures::moment()),
    );
    (model, target)
}

fn elapse(model: &mut ClientModel, after: std::time::Duration) {
    crate::fixtures::apply(
        model,
        crate::entrance::ClientEvent::OpeningLoadingDelayElapsed(crate::fixtures::start() + after),
    );
}

#[test]
fn a_session_on_its_way_says_nothing_for_its_quiet_time_then_that_it_is_loading() {
    use std::time::Duration;

    use crate::session::OpeningLoading;

    let session = snapshot();
    let (mut model, _) = opening(&session);
    let start = crate::fixtures::start();
    let until = start + super::OPENING_LOADING_DELAY;
    assert_eq!(model.open().loading(), OpeningLoading::QuietUntil(until));
    assert_eq!(
        model.open().loading_deadline(),
        Some(until),
        "what the runtime wakes the Client at"
    );
    assert!(
        !model
            .open()
            .says_loading_at(start + Duration::from_millis(299))
    );
    assert!(
        model.open().says_loading_at(until),
        "a Client drawing by its own clock"
    );

    // A wake ahead of its time changes nothing; one at it, the Session says so.
    elapse(&mut model, Duration::from_millis(200));
    assert_eq!(model.open().loading(), OpeningLoading::QuietUntil(until));
    elapse(&mut model, Duration::from_millis(300));
    assert_eq!(model.open().loading(), OpeningLoading::Said);
    assert_eq!(
        model.open().loading_deadline(),
        None,
        "nothing more to wake for"
    );

    // It arrives: nothing to say.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(model.open().loading(), OpeningLoading::Quiet);
}

#[test]
fn a_session_that_fails_to_open_is_left_or_whose_server_shuts_down_says_nothing_of_loading() {
    use crate::session::OpeningLoading;

    let session = snapshot();
    let (mut model, _) = opening(&session);
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttachFailed(crate::session::AttachFailure::other(
            "gone",
        )),
    );
    assert_eq!(model.open().loading(), OpeningLoading::Quiet);

    let (mut model, _) = opening(&session);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::Command(crate::entrance::SemanticSessionCommand::on_view(
            crate::commands::SemanticCommandId::SessionNew,
        )),
    );
    assert_eq!(
        model.open().loading(),
        OpeningLoading::Quiet,
        "left for the Landing"
    );

    let (mut model, _) = opening(&session);
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::ServerShutdown(
                shaman_protocol::ServerShutdown {
                    instance_id: SessionId::new().as_uuid(),
                    reason: shaman_protocol::ShutdownReason::Manual,
                },
            )),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(
        model.open().loading(),
        OpeningLoading::Quiet,
        "its Server shut down"
    );

    // Set to wait out nothing, as a test of a Client's asks.
    let mut model = crate::fixtures::model();
    model.set_opening_loading_delay(std::time::Duration::ZERO);
    let target = model.in_outlook(session.session.id);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(target, crate::fixtures::moment()),
    );
    assert_eq!(
        model.open().loading_deadline(),
        Some(crate::fixtures::start())
    );
}

fn studio_origin() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

fn studio_catalog(model: &mut ClientModel, event: ManagedEvent) -> crate::entrance::Applied {
    crate::fixtures::apply(
        model,
        crate::entrance::ClientEvent::Catalog {
            origin: studio_origin(),
            event: Box::new(event),
            moment: crate::fixtures::moment(),
        },
    )
}

fn studio_recovering(model: &mut ClientModel) {
    studio_catalog(
        model,
        ManagedEvent::Recovering(crate::events::RecoveryStatus {
            attempt: 1,
            retry_in: std::time::Duration::from_secs(5),
            unreachable: None,
        }),
    );
}

/// The Peers are this machine's own Server's whichever way the Client is
/// turned, each listing whole in place of the last.
#[test]
fn the_peers_this_machines_server_tells_are_held_as_it_last_told_them() {
    use shaman_protocol::{Peer, PeerCapability, StatedGrant};

    let peer = |name: &str, connected| Peer {
        id: format!("{name}-fp"),
        fingerprint: format!("{name}-fp"),
        name: name.to_owned(),
        behind: false,
        connected,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        paired_at: None,
        last_seen_at: None,
        grant: StatedGrant {
            capabilities: Some(vec![PeerCapability::SessionsRead]),
            posture_ceiling: None,
        },
        identity: None,
        network_sharing: Default::default(),
    };
    let mut model = crate::fixtures::model();
    assert!(model.peers().is_empty());
    for told in [
        vec![peer("laptop", false), peer("phone", true)],
        vec![peer("laptop", true)],
        Vec::new(),
    ] {
        crate::fixtures::apply(
            &mut model,
            crate::entrance::ClientEvent::Lifecycle {
                event: Box::new(ManagedEvent::Peers(told.clone())),
                moment: crate::fixtures::moment(),
            },
        );
        assert_eq!(model.peers(), told);
    }
}

#[test]
fn a_working_turn_is_stilled_and_offers_no_interrupt_while_its_remote_is_unreachable() {
    use crate::keys::InterruptStage;
    use crate::working::WorkingState;
    use shaman_protocol::{Remote, RemoteStatus, SessionStatus, SessionTimestamp};

    let mut model = crate::fixtures::model();
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "studio-fp".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }])),
            moment: crate::fixtures::moment(),
        },
    );
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    let mut session = snapshot();
    session.session.status = SessionStatus::Active;
    session.session.working_since = Some(SessionTimestamp(5_000));
    session.turns.push(turn(TurnStatus::Active));
    let reference = model.in_outlook(session.session.id);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(reference, crate::fixtures::moment()),
    );
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: crate::fixtures::moment(),
        },
    );

    // Live while studio answers: counts elapsed time and offers Esc to interrupt.
    let live = model.working_indicator().expect("live working indicator");
    assert_eq!(live.state, WorkingState::Working);
    assert_eq!(live.since, Some(SessionTimestamp(5_000)));
    assert!(!live.is_stilled());
    assert_eq!(live.label(), "Working");
    assert_eq!(
        model.working_indicator_interrupt(),
        Some(InterruptStage::Ready)
    );

    // Arm Esc before studio stops answering so we also prove the arming disarms on loss.
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::RequestInterrupt(crate::fixtures::moment()),
    );
    assert!(model.interrupt_armed());
    assert_eq!(
        model.working_indicator_interrupt(),
        Some(InterruptStage::Armed)
    );

    // studio stops answering: stilled, stops counting, disarms and offers no interrupt.
    studio_recovering(&mut model);
    let stilled = model
        .working_indicator()
        .expect("stilled working indicator");
    assert_eq!(stilled.state, WorkingState::Working);
    assert_eq!(stilled.since, None);
    assert!(stilled.is_stilled());
    assert_eq!(stilled.label(), "Working when studio last answered");
    assert_eq!(model.working_indicator_interrupt(), None);
    assert!(!model.interrupt_armed());
    assert_eq!(model.interrupt_target(), None);

    // RequestInterrupt arms nothing while stilled.
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::RequestInterrupt(crate::fixtures::moment()),
    );
    assert!(!model.interrupt_armed());
    assert_eq!(model.working_indicator_interrupt(), None);

    // Renaming the Remote while Unreachable updates the stilled label in place.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![Remote {
                edit_revision: Default::default(),
                name: "desk".to_owned(),
                fingerprint: "studio-fp".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }])),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(
        model
            .working_indicator()
            .expect("stilled under new name")
            .label(),
        "Working when desk last answered"
    );

    // Answering again restores elapsed counting and interrupt guidance.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Catalog {
            origin: Outlook::Remote("desk".to_owned()),
            event: Box::new(ManagedEvent::RemoteRecovered),
            moment: crate::fixtures::moment(),
        },
    );
    let restored = model.working_indicator().expect("restored indicator");
    assert!(!restored.is_stilled());
    assert_eq!(restored.since, Some(SessionTimestamp(5_000)));
    assert_eq!(restored.label(), "Working");
    assert_eq!(
        model.working_indicator_interrupt(),
        Some(InterruptStage::Ready)
    );
}

#[test]
fn a_subagent_intervention_notice_is_held_while_its_remote_is_unreachable_and_returns_on_recovery()
{
    use crate::client::SubagentInterventionCounts;
    use shaman_protocol::{ApprovalId, QuestionnaireId, SubagentInterventions};

    let mut model = crate::fixtures::model();
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    let mut session = snapshot();
    let child_id = SessionId::new();
    session.subagent_interventions = vec![SubagentInterventions {
        session_id: child_id,
        via_session_id: child_id,
        revision: SessionRevision(1),
        pending_questionnaires: vec![QuestionnaireId::new()],
        submitting_questionnaires: Vec::new(),
        pending_approvals: vec![ApprovalId::new(), ApprovalId::new()],
        submitting_approvals: Vec::new(),
        origin: None,
        origin_fingerprint: None,
        via_origin: None,
    }];
    let reference = model.in_outlook(session.session.id);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(reference, crate::fixtures::moment()),
    );
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: crate::fixtures::moment(),
        },
    );

    assert!(!model.interventions_are_held());
    assert_eq!(
        model.subagent_intervention_counts(),
        Some(SubagentInterventionCounts {
            questionnaires: 1,
            approvals: 2,
        })
    );

    studio_recovering(&mut model);
    assert!(model.interventions_are_held());
    assert_eq!(model.subagent_intervention_counts(), None);

    studio_catalog(&mut model, ManagedEvent::RemoteRecovered);
    assert!(!model.interventions_are_held());
    assert_eq!(
        model.subagent_intervention_counts(),
        Some(SubagentInterventionCounts {
            questionnaires: 1,
            approvals: 2,
        })
    );
}

#[test]
fn opening_an_unheld_session_of_an_unreachable_remote_waits_and_opens_on_recovery() {
    use crate::session::{AttachFailure, OpeningLoading};
    use shaman_protocol::SessionCatalogSnapshot;

    let mut model = crate::fixtures::model();
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    studio_recovering(&mut model);

    // Opening a Session we do not hold while studio is Unreachable waits instead of showing Loading.
    let session = snapshot();
    let target = model.in_outlook(session.session.id);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(target.clone(), crate::fixtures::moment()),
    );
    assert_eq!(model.open().route(), Some(&target));
    assert_eq!(model.open().opening_error(), None);
    assert_eq!(model.open().loading(), OpeningLoading::Quiet);
    assert_eq!(model.open().loading_deadline(), None);
    assert_eq!(model.open().waiting_for_remote(), Some("studio"));
    assert_eq!(
        model.open().waiting_for_remote_message().as_deref(),
        Some("studio is unreachable. This session opens when it answers.")
    );

    // The in-flight attach failing because studio is unreachable keeps waiting without an error.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttachFailed(AttachFailure::remote_unreachable(
            "Session stream is unavailable",
        )),
    );
    assert_eq!(model.open().opening_error(), None);
    assert_eq!(model.open().waiting_for_remote(), Some("studio"));

    // When studio answers (reconciled catalog followed by RemoteRecovered), reattach is asked once.
    let reconciled = studio_catalog(
        &mut model,
        ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            session_ids: vec![session.session.id],
            workspace_paths: shaman_protocol::WorkspacePaths::default(),
            revision: shaman_protocol::SessionCatalogRevision(1),
            checkout_states: Vec::new(),
        }),
    );
    assert_eq!(reconciled.reattach, Some(target.clone()));
    assert_eq!(model.open().waiting_for_remote(), None);
    let recovered = studio_catalog(&mut model, ManagedEvent::RemoteRecovered);
    assert_eq!(
        recovered.reattach, None,
        "a back-to-back RemoteRecovered does not restart the attach already triggered"
    );

    // The reattach succeeds and hydrates the Session.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(model.open().reference(), Some(&target));
    assert_eq!(model.open().waiting_for_remote(), None);
    assert_eq!(model.open().opening_error(), None);
}

#[test]
fn leaving_a_waiting_session_before_its_remote_answers_does_not_open_it_on_recovery() {
    use crate::session::AttachFailure;

    let mut model = crate::fixtures::model();
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    let target = model.in_outlook(SessionId::new());
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(target, crate::fixtures::moment()),
    );
    // Attach fails as unreachable even before the catalog stream notices.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttachFailed(AttachFailure::remote_unreachable(
            "Session stream is unavailable",
        )),
    );
    assert_eq!(model.open().waiting_for_remote(), Some("studio"));

    // The reader leaves for the Landing before studio answers.
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::Command(crate::entrance::SemanticSessionCommand::on_view(
            crate::commands::SemanticCommandId::SessionNew,
        )),
    );
    assert_eq!(model.open().route(), None);
    assert_eq!(model.open().waiting_for_remote(), None);

    // studio answering does not pull the reader back.
    let recovered = studio_catalog(&mut model, ManagedEvent::RemoteRecovered);
    assert_eq!(recovered.reattach, None);
    assert_eq!(model.open().route(), None);
}

#[test]
fn a_waiting_session_that_the_remote_reports_missing_fails_normally_instead_of_waiting() {
    use crate::session::AttachFailure;

    let mut model = crate::fixtures::model();
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    let target = model.in_outlook(SessionId::new());
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(target.clone(), crate::fixtures::moment()),
    );
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttachFailed(AttachFailure {
            error: "Session not found".to_owned(),
            session_not_found: true,
            remote_unreachable: false,
        }),
    );

    assert_eq!(model.open().route(), Some(&target));
    assert_eq!(model.open().waiting_for_remote(), None);
    assert_eq!(
        model.open().opening_error(),
        Some("Could not load session: Session not found")
    );
}

#[test]
fn a_non_recoverable_attach_failure_while_remote_is_unreachable_fails_instead_of_waiting() {
    use crate::session::AttachFailure;

    let mut model = crate::fixtures::model();
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    studio_recovering(&mut model);
    let target = model.in_outlook(SessionId::new());
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(target.clone(), crate::fixtures::moment()),
    );
    assert_eq!(model.open().waiting_for_remote(), Some("studio"));

    // A non-recoverable refusal (e.g. revoked Pairing) arriving while studio is still marked
    // Unreachable must fail opening rather than being swallowed into waiting.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttachFailed(AttachFailure::other(
            "Remote revoked this pairing",
        )),
    );

    assert_eq!(model.open().route(), Some(&target));
    assert_eq!(model.open().waiting_for_remote(), None);
    assert_eq!(
        model.open().opening_error(),
        Some("Could not load session: Remote revoked this pairing")
    );
}

#[test]
fn local_working_sessions_counts_only_this_machines_working_sessions_whatever_the_outlook() {
    use shaman_protocol::{SessionListItem, SessionStatus, SessionSummary};

    let mut model = crate::fixtures::model();
    assert_eq!(model.local_working_sessions(), 0);

    let listed = |working: bool| {
        let mut session = snapshot().session;
        if working {
            session.status = SessionStatus::Active;
            session.working_since = Some(SessionTimestamp(1_000));
        }
        SessionListItem::Readable(Box::new(SessionSummary {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            checkout_state: None,
            session,
            title: "Task".to_owned(),
            title_pending: false,
            icon: None,
            settled_at: None,
            standing_inputs: Default::default(),
            total_usage: None,
            own_cost: None,
            created_at: SessionTimestamp(1_000),
            updated_at: SessionTimestamp(1_000),
        }))
    };

    // Load two working Sessions and one idle Session on Outlook::Local.
    let local_working_a = listed(true);
    let local_working_b = listed(true);
    let local_idle = listed(false);
    let local_working_a_id = local_working_a.id();
    model.sidebar_mut().ask_for_sessions();
    let requests = model.sidebar_mut().take_listing_requests();
    model.sidebar_mut().load(
        &requests[0],
        vec![local_working_a, local_working_b, local_idle],
    );
    assert_eq!(model.local_working_sessions(), 2);

    // Turn Outlook to a Remote with its own working Sessions: count stays at Local's 2.
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    model.sidebar_mut().adopt_outlook(studio_origin(), true);
    let remote_requests = model.sidebar_mut().take_listing_requests();
    model
        .sidebar_mut()
        .load(&remote_requests[0], vec![listed(true), listed(true)]);
    assert_eq!(
        model.local_working_sessions(),
        2,
        "working Sessions on a Remote are never counted for this machine's Server"
    );

    // Open one of the local working Sessions with a settled snapshot: the fresher snapshot wins.
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(Outlook::Local),
    );
    let mut settled_snapshot = snapshot();
    settled_snapshot.session.id = local_working_a_id;
    settled_snapshot.session.status = SessionStatus::Idle;
    settled_snapshot.session.working_since = None;
    let reference = SessionReference::new(Outlook::Local, local_working_a_id);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(reference, crate::fixtures::moment()),
    );
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionAttached {
            snapshot: Box::new(settled_snapshot),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(model.local_working_sessions(), 1);
}

#[test]
fn local_working_sessions_tracks_finished_and_newly_created_local_sessions_while_outlook_is_remote()
{
    use shaman_protocol::{SessionListItem, SessionStatus, SessionSummary, SessionWorkingChanged};

    let mut model = crate::fixtures::model();
    let mut existing = snapshot().session;
    existing.status = SessionStatus::Active;
    existing.working_since = Some(SessionTimestamp(1_000));
    let existing_id = existing.id;

    model.sidebar_mut().ask_for_sessions();
    let requests = model.sidebar_mut().take_listing_requests();
    model.sidebar_mut().load(
        &requests[0],
        vec![SessionListItem::Readable(Box::new(SessionSummary {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            checkout_state: None,
            session: existing,
            title: "Already listed".to_owned(),
            title_pending: false,
            icon: None,
            settled_at: None,
            standing_inputs: Default::default(),
            total_usage: None,
            own_cost: None,
            created_at: SessionTimestamp(1_000),
            updated_at: SessionTimestamp(1_000),
        }))],
    );
    assert_eq!(model.local_working_sessions(), 1);

    // Turn Outlook to a Remote.
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    model.sidebar_mut().adopt_outlook(studio_origin(), true);

    // c1: The listed local Session finishes via SessionWorkingChanged { working_since: None }.
    // Its stale `status == SessionStatus::Active` on the listed row must NOT keep it counted.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
                session_id: existing_id,
                working_since: None,
            })),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(
        model.local_working_sessions(),
        0,
        "a listed local Session whose working_since cleared is no longer counted"
    );

    // c4: A brand-new (unlisted) local Session starts working while Outlook is turned to a Remote.
    let newly_created = SessionId::new();
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
                session_id: newly_created,
                working_since: Some(SessionTimestamp(2_000)),
            })),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(
        model.local_working_sessions(),
        1,
        "a newly created local Session working while Outlook is Remote must be counted"
    );

    // When that unlisted local Session finishes, the count drops back to 0.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
                session_id: newly_created,
                working_since: None,
            })),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(model.local_working_sessions(), 0);

    // Deleting a working unlisted local Session also clears it from the count.
    let deleted_working = SessionId::new();
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
                session_id: deleted_working,
                working_since: Some(SessionTimestamp(3_000)),
            })),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(model.local_working_sessions(), 1);
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::SessionDeleted(SessionDeleted {
                session_id: deleted_working,
            })),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(model.local_working_sessions(), 0);
}

#[test]
fn local_working_sessions_clears_listed_and_unlisted_working_rows_when_local_server_is_replaced_under_remote_outlook()
 {
    use shaman_protocol::{SessionListItem, SessionStatus, SessionSummary, SessionWorkingChanged};

    let mut model = crate::fixtures::model();
    // Establish initial local Server instance.
    let first_instance = SessionId::new();
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Connected(crate::fixtures::health(
                first_instance,
            ))),
            moment: crate::fixtures::moment(),
        },
    );

    // Load a listed working Session on Outlook::Local.
    let mut listed_session = snapshot().session;
    listed_session.status = SessionStatus::Active;
    listed_session.working_since = Some(SessionTimestamp(1_000));
    model.sidebar_mut().ask_for_sessions();
    let requests = model.sidebar_mut().take_listing_requests();
    model.sidebar_mut().load(
        &requests[0],
        vec![SessionListItem::Readable(Box::new(SessionSummary {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            checkout_state: None,
            session: listed_session,
            title: "Working before restart".to_owned(),
            title_pending: false,
            icon: None,
            settled_at: None,
            standing_inputs: Default::default(),
            total_usage: None,
            own_cost: None,
            created_at: SessionTimestamp(1_000),
            updated_at: SessionTimestamp(1_000),
        }))],
    );

    // Turn Outlook to a Remote and also have a brand-new unlisted local Session working.
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    model.sidebar_mut().adopt_outlook(studio_origin(), true);
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
                session_id: SessionId::new(),
                working_since: Some(SessionTimestamp(2_000)),
            })),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(model.local_working_sessions(), 2);

    // Local Server is replaced (restarted or crashed) while Outlook remains Remote:
    // neither the cached listed row nor the unlisted working Session survives a Server stop.
    let second_instance = SessionId::new();
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Connected(crate::fixtures::health(
                second_instance,
            ))),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(
        model.local_working_sessions(),
        0,
        "replacing the local Server under a Remote Outlook must clear both listed and unlisted local working Sessions"
    );
}

#[test]
fn refused_act_inside_grace_presents_recovery_keeps_draft_and_clears_silently_on_recovery() {
    use crate::commands::SemanticCommandId;
    use crate::entrance::ClientTransition;
    use crate::keys::ComposerAct;
    use shaman_protocol::PromptDelivery;

    let mut model = crate::fixtures::model();
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio_origin()),
    );
    studio_recovering(&mut model);
    assert!(
        model.unreachable_remote().is_none(),
        "still inside 1s grace"
    );

    // Composer button is disabled Send even on Landing toward an Unreachable Remote.
    let button = model.composer_button();
    assert_eq!(button.act, ComposerAct::Send);
    assert!(!button.enabled);

    // Submitting a Prompt inside grace keeps the draft, sends nothing, and reveals the line at once.
    crate::fixtures::write(&mut model, "keep this draft");
    let applied = crate::fixtures::submit(&mut model, PromptDelivery::Steer);
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert!(model.provisional().is_none());
    assert_eq!(
        model.drafts().text(&model.draft_in_view()),
        "keep this draft"
    );
    assert_eq!(
        model.unreachable_remote().map(|remote| remote.name),
        Some("studio"),
        "refused submit inside grace immediately reveals the standing line"
    );

    // Refusing an Origin-reaching command offered to the Client sets the refusal on the composer line, while a
    // TUI-only command (such as `/connect`) is skipped for Desktop so its client-ownership sentence stands instead.
    assert_eq!(
        model.refuse_command_if_unreachable(
            SemanticCommandId::ConnectOpen,
            shaman_protocol::ClientKind::Desktop,
        ),
        None,
        "TUI-only ConnectOpen is skipped by Desktop unreachable refusal"
    );
    assert_eq!(
        model.refuse_slash_if_unreachable("/connect", shaman_protocol::ClientKind::Desktop),
        None,
        "TUI-only /connect is skipped by Desktop unreachable refusal"
    );
    // MetricsShow reaches Origin and is offered to Desktop, so an unreachable Remote refuses it.
    assert_eq!(
        model.refuse_command_if_unreachable(
            SemanticCommandId::MetricsShow,
            shaman_protocol::ClientKind::Desktop,
        ),
        Some("studio is unreachable; this waits until it answers".to_owned()),
    );
    let refusal = model
        .refuse_command_if_unreachable(
            SemanticCommandId::WorkspaceList,
            shaman_protocol::ClientKind::Desktop,
        )
        .expect("WorkspaceList reaches Origin");
    assert_eq!(
        refusal,
        "studio is unreachable; this waits until it answers"
    );
    assert_eq!(model.composer_line(), Some(refusal.as_str()));

    studio_catalog(&mut model, ManagedEvent::RemoteRecovered);
    assert!(model.unreachable_remote().is_none());
    assert_eq!(
        model.composer_line(),
        None,
        "unreachable refusal clears silently when studio answers"
    );
}

#[test]
fn a_provisional_beginning_caught_by_unreachable_remote_waits_and_retries_automatically_once() {
    use crate::entrance::{ClientEvent, ClientTransition, ReaderAct};
    use crate::submission::{ClaimState, creation_stopped_answering};
    use shaman_protocol::{PromptDelivery, Remote, RemoteStatus, SessionErrorCode};

    let mut model = crate::fixtures::model();
    crate::fixtures::apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "studio-fp".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }])),
            moment: crate::fixtures::moment(),
        },
    );
    crate::fixtures::act(&mut model, ReaderAct::TurnOutlook(studio_origin()));
    crate::fixtures::write(&mut model, "Begin on studio");
    let submitted = crate::fixtures::submit(&mut model, PromptDelivery::Steer);
    let (first_attempt, first_request) = match submitted.transition {
        ClientTransition::CreateSession { attempt, request } => (attempt, request),
        other => panic!("expected CreateSession, got {other:?}"),
    };
    assert!(first_request.session_id.is_some());

    // Remote stops answering while creation is in flight.
    studio_recovering(&mut model);
    let claim = model.provisional().expect("Provisional Session stays");
    assert_eq!(
        claim.state(),
        &ClaimState::WaitingForRemote {
            remote: "studio".to_owned(),
            auto_retried: false,
        }
    );
    assert_eq!(
        creation_stopped_answering(claim.waiting_for_remote().unwrap()),
        "studio stopped answering before this session began."
    );
    assert!(!claim.can_manual_retry());
    assert!(model.working_indicator().is_none());

    // Late HTTP failure for the same creation leaves WaitingForRemote intact.
    crate::fixtures::apply(
        &mut model,
        ClientEvent::SessionCreationFailed {
            attempt: first_attempt,
            prompt_id: first_request.prompt.id,
            code: Some(SessionErrorCode::PairingConnectionFailed),
            error: "connection reset".to_owned(),
        },
    );
    assert_eq!(
        model.provisional().unwrap().waiting_for_remote(),
        Some("studio")
    );

    // Renaming studio while waiting updates the waiting Remote's name in place.
    crate::fixtures::apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![Remote {
                edit_revision: Default::default(),
                name: "desk".to_owned(),
                fingerprint: "studio-fp".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }])),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(
        model.provisional().unwrap().waiting_for_remote(),
        Some("desk")
    );

    // First recovery: Client automatically asks the exact same CreateSession again once.
    let recovered = crate::fixtures::apply(
        &mut model,
        ClientEvent::Catalog {
            origin: Outlook::Remote("desk".to_owned()),
            event: Box::new(ManagedEvent::RemoteRecovered),
            moment: crate::fixtures::moment(),
        },
    );
    let (retried_attempt, retried_request) = match recovered.transition {
        ClientTransition::CreateSession { attempt, request } => (attempt, request),
        other => panic!("expected automatic CreateSession retry, got {other:?}"),
    };
    assert_ne!(
        retried_attempt, first_attempt,
        "auto-retry allocates a distinct CreationAttempt"
    );
    assert_eq!(retried_request.session_id, first_request.session_id);
    assert_eq!(retried_request.prompt.id, first_request.prompt.id);
    assert!(model.provisional().unwrap().auto_retried());

    // A delayed failure from attempt #1 arriving while auto-retry attempt #2 is in flight
    // must be ignored rather than aborting or reverting attempt #2.
    let stale = crate::fixtures::apply(
        &mut model,
        ClientEvent::SessionCreationFailed {
            attempt: first_attempt,
            prompt_id: first_request.prompt.id,
            code: Some(SessionErrorCode::PairingOutcomeUnknown),
            error: "stale failure from attempt 1".to_owned(),
        },
    );
    assert!(!stale.answered, "stale failure from attempt #1 is ignored");
    assert!(
        matches!(
            model.provisional().unwrap().state(),
            ClaimState::Claimed { .. }
        ),
        "auto-retry attempt #2 remains active in Claimed state"
    );
    assert_eq!(
        model.current_creation_attempt(),
        Some(retried_attempt),
        "attempt #2 stays the awaited creation attempt"
    );

    // Second interruption during the automatic retry: stays WaitingForRemote with auto_retried = true,
    // and recovering a second time does NOT auto-retry again (manual Try again becomes available).
    crate::fixtures::apply(
        &mut model,
        ClientEvent::Catalog {
            origin: Outlook::Remote("desk".to_owned()),
            event: Box::new(ManagedEvent::Recovering(crate::events::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_secs(1),
                unreachable: None,
            })),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(
        model.provisional().unwrap().state(),
        &ClaimState::WaitingForRemote {
            remote: "desk".to_owned(),
            auto_retried: true,
        }
    );
    let second_recovery = crate::fixtures::apply(
        &mut model,
        ClientEvent::Catalog {
            origin: Outlook::Remote("desk".to_owned()),
            event: Box::new(ManagedEvent::RemoteRecovered),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(
        second_recovery.transition,
        ClientTransition::Continue,
        "Client asks again by itself only once"
    );
    assert!(model.provisional().unwrap().can_manual_retry());
    let manual = crate::fixtures::act(
        &mut model,
        ReaderAct::RetryClaim {
            landing: crate::fixtures::landing(),
        },
    );
    assert!(matches!(
        manual.transition,
        ClientTransition::CreateSession { .. }
    ));
}

#[test]
fn hydrated_open_remote_session_requests_resubscribe_when_its_remote_answers() {
    use crate::entrance::{ClientEvent, ReaderAct};

    let mut model = crate::fixtures::model();
    crate::fixtures::act(&mut model, ReaderAct::TurnOutlook(studio_origin()));
    let session = snapshot();
    let reference = model.in_outlook(session.session.id);
    crate::fixtures::act(
        &mut model,
        ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );
    crate::fixtures::apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: crate::fixtures::moment(),
        },
    );

    studio_recovering(&mut model);
    let recovered = crate::fixtures::apply(
        &mut model,
        ClientEvent::Catalog {
            origin: studio_origin(),
            event: Box::new(ManagedEvent::RemoteRecovered),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(recovered.resubscribe, Some(reference));
}

#[test]
fn two_clients_follow_renames_and_forget_absent_access_on_reattachment() {
    use crate::fixtures::{apply, health, model, moment, paired};
    let mut clients = [model(), model()];
    let first = SessionId::new();
    let second = SessionId::new();
    for client in &mut clients {
        let hear = |client: &mut ClientModel, event| {
            apply(
                client,
                crate::entrance::ClientEvent::Lifecycle {
                    event: Box::new(event),
                    moment: moment(),
                },
            );
        };
        hear(client, ManagedEvent::Connected(health(first)));
        hear(client, ManagedEvent::OwnFingerprint("local".into()));
        hear(
            client,
            ManagedEvent::InviteStanding(shaman_protocol::InviteStanding {
                bound: vec![],
                serial: 1,
                ..Default::default()
            }),
        );
        for name in ["desk", "studio"] {
            hear(client, ManagedEvent::Remotes(vec![paired(name, "key")]));
            assert_eq!(client.remotes().listed(), &[paired(name, "key")]);
        }
        hear(client, ManagedEvent::Remotes(vec![]));
        assert!(client.remotes().listed().is_empty());
        hear(client, ManagedEvent::Recovering(recovering(1)));
        hear(client, ManagedEvent::Connected(health(second)));
        assert_eq!(client.access_reading().invite.serial, 0);
        assert!(
            client
                .access_reading()
                .outstanding(crate::access::OfferRoute::Terminal)
                .is_empty()
        );
        assert!(!client.access_reading().ready);
        hear(client, ManagedEvent::Remotes(vec![]));
        hear(client, ManagedEvent::Peers(vec![]));
        assert_eq!(client.remotes().own_fingerprint(), None);
        assert!(client.peers().is_empty());
        assert!(client.remotes().listed().is_empty());
    }
}

#[test]
fn relay_answers_match_the_request_and_attachment_even_when_an_address_is_reused() {
    use crate::fixtures::{apply, health, model, moment, paired};
    use crate::relays::{Answer, Operation, Outcome};
    use shaman_protocol::{Relay, RelayListing, RelayRemoval, RelayState, Way};
    let mut client = model();
    let first = SessionId::new();
    let address = "https://relay.example";
    let entry = Relay {
        address: address.into(),
        state: RelayState::LoginNeeded,
        unreachable: None,
        account: None,
        login: None,
        serve_through: false,
        login_needed_notice: None,
        pinned_in: None,
    };
    let hear = |client: &mut ClientModel, event| {
        apply(
            client,
            crate::entrance::ClientEvent::Lifecycle {
                event: Box::new(event),
                moment: moment(),
            },
        );
    };
    let list = |revision, relays| {
        ManagedEvent::Relays(RelayListing {
            instance: first.as_uuid(),
            revision,
            relays,
        })
    };
    hear(&mut client, ManagedEvent::Connected(health(first)));
    hear(&mut client, list(1, vec![entry.clone()]));
    assert!(client.review_relay_removal(address).is_none());
    let mut remote = paired("desk", "desk-id");
    remote.ways = vec![Way::Relay(address.into())];
    hear(&mut client, ManagedEvent::Remotes(vec![remote]));
    assert!(client.access_reading().entries.review.is_none());
    assert!(client.review_relay_removal(address).is_none());
    let op = client.review_relay_removal(address).unwrap();
    client.ask_relay(op, 1);
    let old = client.take_relay_request().unwrap();
    hear(&mut client, list(2, vec![]));
    hear(&mut client, list(3, vec![entry.clone()]));
    assert!(!client.access_reading().entries.busy());
    assert!(client.review_relay_removal(address).is_none());
    let late = Answer {
        ticket: old.ticket,
        outcome: Outcome::Removed(Ok(RelayRemoval {
            address: address.into(),
            acknowledged: true,
            held_login: false,
            address_unusable: false,
        })),
    };
    assert!(client.take_relay_answer(late).is_none());
    assert!(client.access_reading().entries.review.is_some());
    hear(&mut client, list(4, vec![]));
    let add = client.relay_addition(address).unwrap();
    client.ask_relay(add, 2);
    let old = client.take_relay_request().unwrap();
    hear(&mut client, ManagedEvent::Recovering(recovering(1)));
    assert!(!client.access_reading().entries.busy());
    assert!(client.access_reading().relays.is_none());
    assert!(client.access_reading().entries.notice.is_empty());
    let second = SessionId::new();
    hear(&mut client, ManagedEvent::Connected(health(second)));
    hear(&mut client, list(500, vec![entry.clone()]));
    assert!(
        client.access_reading().relays.is_none(),
        "a late push cannot revive the old run"
    );
    client.ask_relay(Operation::List, 3);
    let new = client.take_relay_request().unwrap();
    assert_ne!(new.ticket.instance, old.ticket.instance);
    assert!(
        client
            .take_relay_answer(Answer {
                ticket: old.ticket,
                outcome: Outcome::Added(Ok(Box::new(entry)), None)
            })
            .is_none()
    );
    assert!(client.access_reading().entries.busy());
    assert!(client.access_reading().entries.notice.is_empty());
    assert!(
        client
            .take_relay_answer(Answer {
                ticket: new.ticket,
                outcome: Outcome::List(Err("offline".into()))
            })
            .is_some()
    );
    assert_eq!(client.access_reading().entries.notice, "offline");
}

#[test]
fn private_pair_argument_in_a_restricted_composer_leaves_the_other_client_and_draft_alone() {
    use crate::{draft::DraftKey, invite::Review};
    let mut first = model();
    let second = model();
    let ordinary = DraftKey::Landing;
    let restricted = ordinary.clone().commands();
    first
        .drafts_mut()
        .draft_mut(ordinary.clone())
        .replace(0..0, "unfinished");
    let pasted = format!("/pair shaman-v2-private{}", " ".repeat(32768));
    first
        .drafts_mut()
        .draft_mut(restricted.clone())
        .insert_paste(0..0, &pasted)
        .unwrap();
    assert!(first.intercept_invite(restricted.clone()));
    assert!(matches!(
        first.invite_review(),
        Some(Review::Error(crate::invite::TOO_LONG))
    ));
    assert!(first.drafts().text(&restricted).is_empty());
    assert_eq!(first.drafts().text(&ordinary), "unfinished");
    assert!(second.invite_review().is_none());
    assert!(second.drafts().text(&restricted).is_empty());
}

#[test]
fn invite_verification_rejects_stale_answers_and_releases_changed_and_expired_reviews() {
    use crate::invite::{ReviewLease, VerificationAnswer as Answer, Verified};
    use shaman_protocol::{
        InviteVerification, PeerGrantPreset, PrepareInviteRequest, PreparedInvite,
    };
    struct Lease;
    impl ReviewLease for Lease {}
    let mut client = model();
    let mut other = model();
    let request = || PrepareInviteRequest {
        invite: "private".into(),
        ways: vec![],
    };
    let reply = |id| {
        Answer::Prepared(
            id,
            Box::new(Ok(Verified {
                lease: std::sync::Arc::new(Lease),
                review: InviteVerification {
                    reference: uuid::Uuid::new_v4(),
                    replaces_offer: false,
                    previous: vec![],
                    terms: PreparedInvite {
                        hostname: "studio".into(),
                        fingerprint: "issuer".into(),
                        grant: PeerGrantPreset::Operate.grant().into(),
                        serving_share: None,
                        supports_network_sharing_review: false,
                        retained_identity: false,
                        existing_local_share: None,
                        initial_local_share: false,
                    },
                },
            })),
        )
    };
    let abandoned = client
        .verify_request(request(), "issuer".into(), "studio".into())
        .id;
    client.close_invite();
    let id = client
        .verify_request(request(), "issuer".into(), "studio".into())
        .id;
    assert!(other.receive_verification(reply(id)).is_none());
    assert!(client.receive_verification(reply(abandoned)).is_none());
    assert!(client.receive_verification(reply(id)).unwrap().is_ok());
    assert!(
        client
            .receive_verification(Answer::Expired(abandoned))
            .is_none()
    );
    client.observe_review(&[crate::fixtures::paired("studio", "namesake")]);
    assert!(client.verified_invite().is_some());
    client.observe_review(&[crate::fixtures::paired("different", "issuer")]);
    assert!(client.verified_invite().is_none());
    let id = client
        .verify_request(request(), "issuer".into(), "studio".into())
        .id;
    client.receive_verification(reply(id));
    client.receive_verification(Answer::Expired(id));
    assert!(client.verified_invite().is_none());
    assert!(client.receive_verification(reply(id)).is_none());

    let hear = |client: &mut ClientModel, event| {
        crate::fixtures::apply(
            client,
            crate::entrance::ClientEvent::Lifecycle {
                event: Box::new(event),
                moment: crate::fixtures::moment(),
            },
        );
    };
    let id = client
        .verify_request(request(), "issuer".into(), "studio".into())
        .id;
    hear(
        &mut client,
        ManagedEvent::OwnFingerprint("new-local".into()),
    );
    assert!(client.receive_verification(reply(id)).is_none());
    let mut remote = crate::fixtures::paired("studio", "issuer");
    remote.capabilities = Some(vec![]);
    let id = client
        .verify_request(request(), "issuer".into(), "studio".into())
        .id;
    hear(&mut client, ManagedEvent::Remotes(vec![remote.clone()]));
    assert!(client.receive_verification(reply(id)).is_none());
    let id = client
        .verify_request(request(), "issuer".into(), "studio".into())
        .id;
    assert!(client.receive_verification(reply(id)).unwrap().is_err());
    let id = client
        .verify_request(request(), "issuer".into(), "studio".into())
        .id;
    let Answer::Prepared(_, mut result) = reply(id) else {
        unreachable!()
    };
    let review = &mut result.as_mut().as_mut().unwrap().review;
    review.previous.push(remote);
    review.terms.grant = Default::default();
    assert!(
        client
            .receive_verification(Answer::Prepared(id, result))
            .unwrap()
            .is_ok()
    );
    assert!(
        client
            .verification_lines("studio")
            .join(" ")
            .contains("cannot be compared")
    );
    let mut offers = shaman_protocol::PairBackOffers::default();
    offers.made.push(shaman_protocol::MadeOffer {
        id: uuid::Uuid::new_v4(),
        remote: "studio".into(),
        made_at: shaman_protocol::SessionTimestamp::now(),
        withdrawn: false,
        held_up: None,
        grant: None,
        network_sharing: None,
    });
    hear(&mut client, ManagedEvent::PairBack(offers));
    assert!(client.verified_invite().is_none());
    assert_eq!(
        client.verification_error(),
        Some(crate::invite::REVIEW_CHANGED)
    );
}

#[test]
fn reverse_offer_requires_a_current_way_and_a_deliberate_choice() {
    use crate::invite::{PairCommand, ReverseAccess};
    let mut client = verified_pairing_draft(false);
    assert!(!client.offer_selected());
    client.settings.serving.enabled = true;
    client.access_reading.running = Some(false);
    assert_eq!(client.reverse_access(), Some(ReverseAccess::ServingOff));
    client.access_reading.running = Some(true);
    assert_eq!(client.reverse_access(), Some(ReverseAccess::NoWay));
    client.toggle_offer();
    assert!(!client.offer_selected());
    client.hear_serving_listener(shaman_protocol::ListenerState::Open {
        address: "0.0.0.0:1234".parse().unwrap(),
    });
    client
        .settings
        .serving
        .hostnames
        .push("desk.example".into());
    client.toggle_offer();
    assert!(client.offer_selected());
    let mut offered = client.clone();
    client.access_reading.running = Some(false);
    assert!(client.pair_draft().is_none());
    client.toggle_offer();
    let Some(PairCommand::Confirm(one)) = client.pair_draft() else {
        panic!()
    };
    assert!(!one.1.pair_back);
    let Some(PairCommand::Confirm(both)) = offered.pair_draft() else {
        panic!()
    };
    assert!(both.1.pair_back);
    let remote = crate::fixtures::paired("studio", "issuer");
    offered.finish_pairing(
        both.0.review.reference,
        Ok(&shaman_protocol::InviteCompletion::Saved(remote)),
    );
    assert!(offered.paired_remote().is_some());
    let result = offered.composer_line().unwrap();
    assert!(result.starts_with("Paired with studio"));
    assert!(result.contains("Waiting for an answer"));
    assert_eq!(offered.outlook(), &shaman_protocol::Outlook::Local);
}
#[test]
fn paused_inbound_access_suppresses_an_offer_even_under_another_name() {
    let mut client = verified_pairing_draft(false);
    client.peers.push(shaman_protocol::Peer {
        id: "peer".into(),
        fingerprint: "issuer".into(),
        name: "another".into(),
        behind: false,
        connected: false,
        saved_grant: None,
        grant_revision: 0,
        active_paths: vec![],
        paired_at: None,
        last_seen_at: None,
        grant: shaman_protocol::PeerGrant::new([], shaman_protocol::PostureCeiling::Ask).into(),
        identity: None,
        network_sharing: Default::default(),
    });
    assert_eq!(
        client.reverse_access(),
        Some(crate::invite::ReverseAccess::Existing)
    );
    client.toggle_offer();
    assert!(!client.offer_selected());
}

fn verified_pairing_draft(replace: bool) -> ClientModel {
    use crate::invite::{ReviewLease, VerificationAnswer, Verified};
    use shaman_protocol::{InvitePreview, InviteVerification, PreparedInvite};
    struct Lease;
    impl ReviewLease for Lease {}
    let mut client = model();
    let previous: Vec<_> = replace
        .then(|| crate::fixtures::paired("studio", "issuer"))
        .into_iter()
        .collect();
    crate::fixtures::apply(
        &mut client,
        crate::entrance::ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(previous.clone())),
            moment: crate::fixtures::moment(),
        },
    );
    client.review_preview(
        "private".into(),
        InvitePreview {
            hostname: "studio".into(),
            fingerprint: "issuer".into(),
            ways: vec![],
            reaches_here: false,
        },
    );
    assert!(client.pair_draft().is_none());
    let ask = client.verify_draft().unwrap();
    let review = InviteVerification {
        reference: uuid::Uuid::new_v4(),
        previous,
        replaces_offer: false,
        terms: PreparedInvite {
            hostname: "studio".into(),
            fingerprint: "issuer".into(),
            grant: Default::default(),
            serving_share: None,
            supports_network_sharing_review: false,
            retained_identity: replace,
            existing_local_share: None,
            initial_local_share: false,
        },
    };
    client.receive_verification(VerificationAnswer::Prepared(
        ask.id,
        Box::new(Ok(Verified {
            review,
            lease: std::sync::Arc::new(Lease),
        })),
    ));
    client
}

#[test]
fn pairing_progress_takes_one_confirmation_and_only_its_own_result() {
    use crate::invite::PairCommand;
    use shaman_protocol::InviteCompletion;
    for (replace, label) in [(false, "Pair"), (true, "Pair again")] {
        let mut client = verified_pairing_draft(replace);
        assert_eq!(client.pair_label(), Some(label));
        let id = client.verified_invite().unwrap().review.reference;
        let Some(PairCommand::Confirm(input)) = client.pair_draft() else {
            panic!("expected confirmation")
        };
        assert_eq!(input.1.name.as_deref(), Some("studio"));
        assert!(!input.1.pair_back);
        assert!(client.confirm_pairing(input.1).is_none());
        let failed = InviteCompletion::RetrySaving(crate::fixtures::paired("studio", "issuer"));
        assert!(!client.finish_pairing(uuid::Uuid::new_v4(), Ok(&failed)));
        assert!(client.pairing().busy());
        assert!(client.finish_pairing(id, Ok(&failed)));
        assert!(matches!(client.retry_pairing_save(),Some(PairCommand::Save(key,_)) if key==id));
        assert!(client.retry_pairing_save().is_none());
        client.finish_pairing(id, Ok(&failed));
        client.close_invite();
        assert!(client.retry_pairing_save().is_none());
    }
}

#[test]
fn pairing_progress_discards_retry_and_pending_on_disconnect_and_does_not_reopen() {
    use shaman_protocol::InviteCompletion;
    for pending in [true, false] {
        let mut client = verified_pairing_draft(false);
        let id = client.pair_draft().unwrap().reference();
        client.show_pairing_progress();
        let failed = InviteCompletion::RetrySaving(crate::fixtures::paired("studio", "issuer"));
        if !pending {
            client.finish_pairing(id, Ok(&failed));
            assert!(client.pairing().needs_save());
        }
        crate::fixtures::apply(
            &mut client,
            crate::entrance::ClientEvent::Lifecycle {
                event: Box::new(ManagedEvent::Connecting),
                moment: crate::fixtures::moment(),
            },
        );
        assert!(!client.pairing().busy());
        assert!(!client.pairing().needs_save());
        assert!(!client.finish_pairing(id, Ok(&failed)));
        assert!(client.invite_review().is_none());
    }
}

#[test]
fn pairing_draft_survives_recoverable_refusal_but_dismissal_drops_retry() {
    let mut client = verified_pairing_draft(false);
    let id = client.pair_draft().unwrap().reference();
    client.show_pairing_progress();
    client.finish_pairing(
        id,
        Err(&shaman_protocol::SessionError::new(
            shaman_protocol::SessionErrorCode::RemoteNameConflict,
            "Changed",
        )),
    );
    assert_eq!(client.verification_error(), Some("Changed"));
    client.leave_verification();
    assert_eq!(client.verify_draft().unwrap().prepare.invite.0, "private");
    let mut client = verified_pairing_draft(false);
    let id = client.pair_draft().unwrap().reference();
    client.open_invite_entry();
    client.finish_pairing(
        id,
        Ok(&shaman_protocol::InviteCompletion::RetrySaving(
            crate::fixtures::paired("studio", "issuer"),
        )),
    );
    assert!(client.retry_pairing_save().is_none());
    assert!(matches!(
        client.invite_review(),
        Some(crate::invite::Review::Entry)
    ));
}
