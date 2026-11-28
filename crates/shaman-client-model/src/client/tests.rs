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
    session::Hydrated,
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

/// A model whose main view has `session` open and hydrated.
fn open_on(session: &SessionSnapshot) -> ClientModel {
    let mut model = ClientModel::default();
    model.open_route(model.in_outlook(session.session.id));
    model.unblock_session_events();
    model
        .land_session(SessionEvent::snapshot(session.clone()))
        .expect("a snapshot lands");
    model
}

#[test]
fn a_route_is_open_and_loading_until_its_snapshot_hydrates_it() {
    let session = snapshot();
    let target = SessionReference::new(Outlook::Local, session.session.id);
    let mut model = ClientModel::default();

    model.open_route(target.clone());
    assert_eq!(model.open().route(), Some(&target));
    assert!(model.open().is_loading());
    assert!(model.open().projection().is_none());

    // What the stream left behind sends lands nowhere until the target
    // attaches.
    let passed = model
        .land_session(SessionEvent::snapshot(session.clone()))
        .expect("a blocked event is passed over");
    assert!(!passed.landed);
    assert!(model.open().is_loading());

    model.unblock_session_events();
    let landing = model
        .land_session(SessionEvent::snapshot(session))
        .expect("a snapshot lands");
    assert!(landing.landed);
    assert_eq!(
        landing.hydrated,
        Some(Hydrated {
            reference: target.clone(),
            replaced_another: true,
        })
    );
    assert!(landing.agent_selection_changed);
    assert!(!landing.turn_began);
    assert!(!model.open().is_loading());
    assert_eq!(model.open().reference(), Some(&target));
    assert!(model.holds_open(&target));
}

#[test]
fn a_failed_attach_keeps_the_route_and_says_why_until_another_route_opens() {
    let session = snapshot();
    let target = SessionReference::new(Outlook::Local, session.session.id);
    let mut model = ClientModel::default();
    model.open_route(target.clone());

    model.fail_opening("it is gone");
    assert_eq!(
        model.open().opening_error(),
        Some("Could not load session: it is gone")
    );
    assert_eq!(model.open().route(), Some(&target));
    assert!(model.open().settled_route().is_none());

    model.open_route(target.clone());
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

    let landing = model
        .land_session(SessionEvent::snapshot(session.clone()))
        .expect("a snapshot lands");

    assert_eq!(
        landing.hydrated.map(|hydrated| hydrated.replaced_another),
        Some(false)
    );
    assert_eq!(
        landing.viewed,
        Some(SessionReference::new(Outlook::Local, session.session.id))
    );
}

#[test]
fn an_update_that_settles_a_turn_lands_and_says_the_session_was_viewed() {
    let session = snapshot();
    let mut model = open_on(&session);

    let began = model
        .land_session(SessionEvent::Updated(update(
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
        .land_session(SessionEvent::Updated(SessionUpdate {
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
        .land_session(SessionEvent::Updated(SessionUpdate {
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
    let mut model = ClientModel::default();
    model.open_route(model.in_outlook(session.session.id));
    model.unblock_session_events();

    assert!(
        model
            .land_session(SessionEvent::Updated(update(&session, Vec::new())))
            .is_err()
    );
}

#[test]
fn a_move_says_the_workspace_it_left() {
    let session = snapshot();
    let mut model = open_on(&session);
    let elsewhere = Workspace::directory(root().join("elsewhere"));

    let moved = model
        .land_session(SessionEvent::Updated(update(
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
        .land_session(SessionEvent::Updated(update(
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
        Some((further.clone(), Some("the directory is gone".to_owned())))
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

    let landing = model
        .land_session(SessionEvent::snapshot(moved))
        .expect("the snapshot lands");

    assert_eq!(landing.left_workspace, Some(session.session.workspace.id));
}

#[test]
fn a_subagents_session_open_reports_nothing_viewed() {
    let mut session = snapshot();
    session.session.parent = Some(SessionId::new());
    let mut model = open_on(&session);

    let landing = model
        .land_session(SessionEvent::snapshot(session))
        .expect("the snapshot lands");

    assert!(landing.landed);
    assert!(landing.viewed.is_none());
}

#[test]
fn an_update_passing_over_an_unknown_change_says_so_whether_or_not_it_lands() {
    let session = snapshot();
    let mut model = open_on(&session);

    let stale = model
        .land_session(SessionEvent::Updated(SessionUpdate {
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
    let mut model = ClientModel::default();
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
    let mut model = ClientModel::default();
    let studio = Outlook::Remote("studio".to_owned());
    model.turn_to(studio.clone());

    model.take_origin_reachability(&studio, &ManagedEvent::Recovering(recovering(3)));
    assert!(model.unreachable_remote().is_none());

    model.present_recovery(&studio);
    assert_eq!(
        model
            .unreachable_remote()
            .map(|(name, status)| (name, status.attempt)),
        Some(("studio", 3))
    );

    // The local Server's loss is the whole frame's, never the banner's.
    model.turn_to(Outlook::Local);
    model.take_lifecycle(&ManagedEvent::Recovering(recovering(1)));
    model.present_recovery(&Outlook::Local);
    assert!(model.unreachable_remote().is_none());
    assert!(model.connection().local_loss_presented());
}

#[test]
fn a_settings_snapshot_is_the_whole_truth_and_hands_back_its_diagnostics() {
    use shaman_protocol::{
        GroupPosture, SettingsDiagnostic, SettingsDiagnosticSeverity, SettingsSnapshot,
    };

    let mut model = ClientModel::default();
    assert!(!model.settings_received());

    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.transcript.groups = GroupPosture::Off;
    snapshot
        .pinned
        .insert("transcript.groups".to_owned(), root().join("settings.toml"));
    snapshot.diagnostics.push(SettingsDiagnostic {
        severity: SettingsDiagnosticSeverity::Warning,
        file: root().join("settings.toml"),
        key: None,
        message: "unknown key".to_owned(),
    });

    let diagnostics = model.take_settings(snapshot);

    assert!(model.settings_received());
    assert_eq!(model.settings().transcript.groups, GroupPosture::Off);
    assert_eq!(model.pinned_settings(), ["transcript.groups"]);
    assert_eq!(diagnostics.len(), 1);

    // The next snapshot replaces the last whole, pins and all.
    model.take_settings(SettingsSnapshot::default());
    assert_ne!(model.settings().transcript.groups, GroupPosture::Off);
    assert!(model.pinned_settings().is_empty());
}
