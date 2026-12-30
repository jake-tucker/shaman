use std::path::PathBuf;
use std::time::{Duration, Instant};

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, Approval, ApprovalId, ApprovalOutcome, ApprovalSubject,
    CommandAction, Decision, ExecutionDirectory, FileChange, FileChangeDiffSummary,
    FileChangeDiffs, FileDiff, FileDiffSummary, ModelAvailability, Origin, Remote, RemoteStatus,
    Session, SessionId, SessionReference, SessionRevision, SessionSnapshot, SessionStatus,
    SessionTimestamp, TranscriptItem, Turn, TurnId, TurnStatus, Workspace,
};

use crate::{
    approval::{self, INTERVENTION_ARMING_DELAY},
    client::ClientModel,
    commands::SemanticCommandId,
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    events::ManagedEvent,
    file_diffs::{FileChangeDiffReading, FileDiffSlot},
};

fn workspace() -> PathBuf {
    std::env::temp_dir().join("shaman-model-approval-tests")
}

fn make_snapshot(
    activities: Vec<Activity>,
    pending_approvals: Vec<ApprovalId>,
    turn_id: TurnId,
) -> SessionSnapshot {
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
        status: SessionStatus::Active,
        working_since: Some(SessionTimestamp(1_000)),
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
        title: "Approval test".to_owned(),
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
            status: TurnStatus::Active,
            started_at: Some(SessionTimestamp(1_000)),
            settled_at: None,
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
        pending_approvals,
        submitting_approvals: Vec::new(),
        pending_approvals_revision: SessionRevision(1),
        watches: Vec::new(),
        attachments: Vec::new(),
        waiting_on_subagents: None,
        running_subagents: 0,
        current_model: None,
        queued_delegations: 0,
    }
}

fn open_model(snapshot: SessionSnapshot, at: Instant) -> (ClientModel, SessionReference) {
    let mut model = ClientModel::new(Workspace::directory(workspace()));
    model
        .apply(ClientEvent::SettingsReported(Box::default()))
        .unwrap();
    let reference = SessionReference::new(Origin::Local, snapshot.session.id);
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            reference.clone(),
            at,
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: at,
        })
        .unwrap();
    (model, reference)
}

fn command_approval(turn_id: TurnId, command: &str) -> (ApprovalId, Activity) {
    let id = ApprovalId::new();
    let activity = Activity::Approval {
        id: ActivityId::new(),
        turn_id,
        approval: Approval {
            id,
            subject: ApprovalSubject::Command {
                command: command.to_owned(),
                cwd: Some(workspace().join("sub")),
                actions: vec![CommandAction::Search {
                    command: "rg foo".to_owned(),
                    query: Some("foo".to_owned()),
                    path: Some(workspace().join("src")),
                }],
            },
            reason: Some("Run tests".to_owned()),
        },
        tool_activity_id: None,
        detail_truncated: false,
        outcome: ApprovalOutcome::Pending,
        decision: None,
        follow_up_error: None,
        asked_at: Some(SessionTimestamp(1_500)),
    };
    (id, activity)
}

#[test]
fn self_presentation_sets_guard_with_nothing_selected_and_explicit_open_skips_guard() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (approval_id, activity) = command_approval(turn_id, "cargo test");
    let snapshot = make_snapshot(vec![activity], vec![approval_id], turn_id);
    let (mut model, _session) = open_model(snapshot, t0);

    // Blocked (e.g. another surface holds input) presents nothing.
    assert!(model.present_approval(true, t0).is_none());
    assert!(model.open_approval().is_none());

    // Unblocked presents with nothing chosen and arming guard active.
    assert!(model.present_approval(false, t0).is_none());
    assert!(model.open_approval().is_some());
    assert_eq!(model.approval_panel().selected(), None);
    assert!(model.is_intervention_arming(t0 + Duration::from_millis(100)));
    assert!(!model.is_intervention_arming(t0 + INTERVENTION_ARMING_DELAY));

    // Return with nothing selected submits nothing.
    let applied = model
        .apply(ClientEvent::Reader(ReaderAct::ApprovalCommand(
            SemanticCommandId::ApprovalChoose,
        )))
        .unwrap();
    assert_eq!(applied.transition, ClientTransition::Continue);

    // Dismissing hides the panel and prevents self-presentation until recalled.
    model
        .apply(ClientEvent::Reader(ReaderAct::DismissApproval))
        .unwrap();
    assert!(model.open_approval().is_none());
    assert!(
        model
            .present_approval(false, t0 + INTERVENTION_ARMING_DELAY)
            .is_none()
    );
    assert!(model.open_approval().is_none());

    // Explicit open (⌘I / Ctrl+I) recalls dismissal, selects Decision 1, and sets no guard.
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    assert!(model.open_approval().is_some());
    assert_eq!(model.approval_panel().selected(), Some(0));
    assert!(!model.is_intervention_arming(t0));
}

#[test]
fn open_intervention_cycles_through_pending_approvals_in_transcript_order() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (first_id, first) = command_approval(turn_id, "cargo check");
    let (second_id, second) = command_approval(turn_id, "cargo test");
    let snapshot = make_snapshot(vec![first, second], vec![first_id, second_id], turn_id);
    let (mut model, _) = open_model(snapshot, t0);

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    assert_eq!(model.approval_panel().id(), Some(first_id));
    assert_eq!(model.open_approval_position(), Some((1, 2)));

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    assert_eq!(model.approval_panel().id(), Some(second_id));
    assert_eq!(model.open_approval_position(), Some((2, 2)));

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    assert_eq!(model.approval_panel().id(), Some(first_id));
}

#[test]
fn each_decision_submits_and_reconciles_submission() {
    let cases = [
        (SemanticCommandId::ApprovalAccept, Decision::Accept),
        (
            SemanticCommandId::ApprovalAcceptForSession,
            Decision::AcceptForSession,
        ),
        (SemanticCommandId::ApprovalDecline, Decision::Decline),
        (
            SemanticCommandId::ApprovalDeclineAndInterrupt,
            Decision::DeclineAndInterrupt,
        ),
    ];

    for (cmd, expected) in cases {
        let t0 = Instant::now();
        let turn_id = TurnId::new();
        let (approval_id, activity) = command_approval(turn_id, "cargo test");
        let mut snapshot = make_snapshot(vec![activity], vec![approval_id], turn_id);
        let (mut model, session) = open_model(snapshot.clone(), t0);

        model
            .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
            .unwrap();
        let applied = model
            .apply(ClientEvent::Reader(ReaderAct::ApprovalCommand(cmd)))
            .unwrap();
        assert_eq!(
            applied.transition,
            ClientTransition::SubmitDecision {
                session: session.clone(),
                id: approval_id,
                decision: expected,
            }
        );
        assert!(model.approval_panel().awaits_confirmation());

        // Esc does nothing while submission awaits confirmation.
        model
            .apply(ClientEvent::Reader(ReaderAct::DismissApproval))
            .unwrap();
        assert!(model.open_approval().is_some());

        // Reconciling settled snapshot closes the panel.
        snapshot.revision = SessionRevision(2);
        snapshot.pending_approvals.clear();
        if let Activity::Approval {
            outcome, decision, ..
        } = &mut snapshot.activities[0]
        {
            *outcome = ApprovalOutcome::Decided;
            *decision = Some(expected);
        }
        model
            .apply(ClientEvent::ApprovalSubmissionReconciled {
                session,
                id: approval_id,
                snapshot: Some(Box::new(snapshot)),
                error: None,
                moment: t0 + Duration::from_secs(1),
            })
            .unwrap();
        assert!(model.open_approval().is_none());
    }
}

#[test]
fn gated_active_file_change_fetches_and_reads_proposed_diff_for_approval_and_diff_sheet() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let file_path = workspace().join("src").join("lib.rs");
    let file_change_id = ActivityId::new();
    let file_change = Activity::FileChange {
        id: file_change_id,
        turn_id,
        status: ActivityStatus::Active,
        changes: vec![FileChange::Update {
            path: file_path.clone(),
            moved_to: None,
        }],
        diff_summary: Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![FileDiffSummary::kept(file_path.clone(), 1, 1)],
        }),
    };
    let approval_id = ApprovalId::new();
    let approval_activity = Activity::Approval {
        id: ActivityId::new(),
        turn_id,
        approval: Approval {
            id: approval_id,
            subject: ApprovalSubject::FileChange {
                paths: vec![file_path.clone()],
                grant_root: None,
            },
            reason: None,
        },
        tool_activity_id: Some(file_change_id),
        detail_truncated: false,
        outcome: ApprovalOutcome::Pending,
        decision: None,
        follow_up_error: None,
        asked_at: Some(SessionTimestamp(1_500)),
    };
    let snapshot = make_snapshot(
        vec![file_change, approval_activity],
        vec![approval_id],
        turn_id,
    );
    let (mut model, session) = open_model(snapshot, t0);

    // Inline Transcript row still does not open while Active.
    let fc = &model.open().snapshot().unwrap().activities[0];
    assert!(!model.file_change_can_open(fc));

    // Presenting the Approval requests the gated File Change's proposed diff.
    let req = model
        .present_approval(false, t0)
        .expect("requests proposed diff for gated File Change");
    assert_eq!(req.activity_id, file_change_id);
    assert_eq!(req.revision, 1);
    assert!(model.open_approval_can_open_diff_sheet());

    // Delivering the diff makes it Ready for both the Approval and the Diff Sheet.
    let patch = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n";
    model
        .apply(ClientEvent::FileChangeDiffsRead {
            session,
            activity_id: file_change_id,
            revision: 1,
            result: Ok(FileChangeDiffs {
                revision: 1,
                files: vec![FileDiff {
                    path: file_path.clone(),
                    patch: patch.to_owned(),
                }],
            }),
        })
        .unwrap();

    let gated = model.open_approval_gated_file_change().unwrap();
    let reading = model.file_change_diff_reading(gated);
    assert!(matches!(
        reading,
        FileChangeDiffReading::Ready(slots)
            if matches!(slots.as_slice(), [FileDiffSlot::Kept { patch: p, .. }] if *p == patch)
    ));

    // ⌘Return / Ctrl+Return opens the Diff Sheet on that gated File Change.
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenApprovalDiffSheet))
        .unwrap();
    assert_eq!(
        model.diff_sheet().map(|sheet| sheet.selected),
        Some(file_change_id)
    );
    assert!(model.diff_sheet_selected().is_some());
}

#[test]
fn desktop_detail_lines_include_command_facts_and_relative_paths() {
    let turn_id = TurnId::new();
    let (_, activity) = command_approval(turn_id, "cargo test");
    let Activity::Approval {
        approval,
        tool_activity_id,
        ..
    } = activity
    else {
        unreachable!()
    };
    let lines = approval::desktop_detail_lines(&approval, tool_activity_id, &workspace());
    assert!(lines.contains(&"Command: cargo test".to_owned()));
    assert!(lines.contains(&"Directory: sub".to_owned()));
    assert!(lines.contains(&"Search: rg foo".to_owned()));
    assert!(lines.contains(&"Query: foo".to_owned()));
    assert!(lines.contains(&"Path: src".to_owned()));
    assert!(lines.contains(&"Reason: Run tests".to_owned()));
}

#[test]
fn stale_revision_reconciliation_unblocks_submitting_and_surfaces_error_while_live() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (approval_id, activity) = command_approval(turn_id, "cargo test");
    let stale_snapshot = make_snapshot(vec![activity], vec![approval_id], turn_id);
    let (mut model, session) = open_model(stale_snapshot.clone(), t0);

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::ApprovalCommand(
            SemanticCommandId::ApprovalAccept,
        )))
        .unwrap();
    assert!(model.approval_panel().awaits_confirmation());
    assert!(model.approval_panel().is_submitting());

    // Before the authoritative read returns, the live stream advances the Session to revision 2
    // with the Approval still Pending.
    let mut newer_snapshot = stale_snapshot.clone();
    newer_snapshot.revision = SessionRevision(2);
    model
        .apply(ClientEvent::Session {
            event: crate::events::SessionEvent::snapshot(newer_snapshot),
            moment: t0 + Duration::from_millis(50),
        })
        .unwrap();
    // Still awaiting confirmation until the authoritative read lands.
    assert!(model.approval_panel().awaits_confirmation());
    assert!(model.approval_panel().is_submitting());

    // Authoritative read returns revision 1 (older than live rev 2) with an error:
    // the panel must reconcile against the newer snapshot instead of wedging in Submitting,
    // and surface the error on the composer line.
    model
        .apply(ClientEvent::ApprovalSubmissionReconciled {
            session,
            id: approval_id,
            snapshot: Some(Box::new(stale_snapshot)),
            error: Some("Decision was not delivered. Review and retry.".to_owned()),
            moment: t0 + Duration::from_millis(100),
        })
        .unwrap();
    assert!(!model.approval_panel().awaits_confirmation());
    assert!(!model.approval_panel().is_submitting());
    assert_eq!(
        model.open().snapshot().map(|s| s.revision),
        Some(SessionRevision(2)),
        "newer snapshot is kept"
    );
    assert_eq!(
        model.composer_line(),
        Some("Decision was not delivered. Review and retry.")
    );
}

fn remote_entry(name: &str, fingerprint: &str) -> Remote {
    Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: fingerprint.to_owned(),
        ways: Vec::new(),
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    }
}

fn open_remote_model(
    remote: &str,
    fingerprint: &str,
    snapshot: SessionSnapshot,
    now: Instant,
) -> (ClientModel, SessionReference) {
    let mut model = ClientModel::new(Workspace::directory(workspace()));
    model
        .apply(ClientEvent::SettingsReported(Box::default()))
        .unwrap();
    model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![remote_entry(
                remote,
                fingerprint,
            )])),
            moment: now,
        })
        .unwrap();
    let origin = Origin::Remote(remote.to_owned());
    model
        .apply(ClientEvent::Reader(ReaderAct::MoveLanding(origin.clone())))
        .unwrap();
    let session = SessionReference::new(origin, snapshot.session.id);
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session.clone(),
            now,
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: now,
        })
        .unwrap();
    (model, session)
}

#[test]
fn remote_rename_rekeys_approval_panel_dismissals_and_in_flight_reconciliation() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (id_a, act_a) = command_approval(turn_id, "echo a");
    let (id_b, act_b) = command_approval(turn_id, "echo b");
    let snapshot_a = make_snapshot(vec![act_a.clone()], vec![id_a], turn_id);
    let (mut model, old_session) = open_remote_model("studio", "aa", snapshot_a.clone(), t0);

    // Self-present id_a and dismiss it, recording it in dismissed_interventions.
    model.present_approval(false, t0);
    assert_eq!(model.approval_panel().id(), Some(id_a));
    model
        .apply(ClientEvent::Reader(ReaderAct::DismissApproval))
        .unwrap();
    assert!(model.open_approval().is_none());

    // A new Approval id_b arrives on revision 2 -> self-presents id_b while id_a
    // remains dismissed.
    let mut snapshot_ab = snapshot_a;
    snapshot_ab.revision = SessionRevision(2);
    snapshot_ab.activities.push(act_b);
    snapshot_ab.pending_approvals.push(id_b);
    model
        .apply(ClientEvent::Session {
            event: crate::events::SessionEvent::snapshot(snapshot_ab.clone()),
            moment: t0 + Duration::from_millis(50),
        })
        .unwrap();
    model.present_approval(false, t0 + INTERVENTION_ARMING_DELAY);
    assert_eq!(model.approval_panel().id(), Some(id_b));

    let applied = model
        .apply(ClientEvent::Reader(ReaderAct::ApprovalCommand(
            SemanticCommandId::ApprovalAccept,
        )))
        .unwrap();
    assert!(matches!(
        applied.transition,
        ClientTransition::SubmitDecision { id, decision: Decision::Accept, .. } if id == id_b
    ));
    assert!(model.approval_panel().is_submitting());

    // Rename the Remote from "studio" to "desk".
    model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![remote_entry("desk", "aa")])),
            moment: t0 + Duration::from_millis(300),
        })
        .unwrap();

    let new_session =
        SessionReference::new(Origin::Remote("desk".to_owned()), old_session.session_id);
    assert_eq!(model.open().reference(), Some(&new_session));
    assert_eq!(model.approval_panel().owner(), Some(&new_session));
    assert_eq!(model.approval_panel().id(), Some(id_b));
    assert!(model.approval_panel().is_submitting());

    // In-flight reconciliation stamped with the pre-rename `old_session` still
    // resolves to `new_session` and reconciles the panel closed when decided.
    let mut decided = snapshot_ab;
    decided.revision = SessionRevision(3);
    decided.pending_approvals = vec![id_a];
    if let Activity::Approval {
        outcome, decision, ..
    } = &mut decided.activities[1]
    {
        *outcome = ApprovalOutcome::Decided;
        *decision = Some(Decision::Accept);
    }
    model
        .apply(ClientEvent::ApprovalSubmissionReconciled {
            session: old_session,
            id: id_b,
            snapshot: Some(Box::new(decided)),
            error: None,
            moment: t0 + Duration::from_millis(350),
        })
        .unwrap();
    assert!(model.open_approval().is_none());
    // id_a's dismissal was re-keyed too, so id_a does not re-present itself.
    model.present_approval(false, t0 + Duration::from_millis(400));
    assert!(model.open_approval().is_none());
}

#[test]
fn remote_removal_purges_approval_panel_guard_and_dismissals() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (id_a, act_a) = command_approval(turn_id, "echo a");
    let (id_b, act_b) = command_approval(turn_id, "echo b");
    let snapshot_a = make_snapshot(vec![act_a], vec![id_a], turn_id);
    let (mut model, session) = open_remote_model("studio", "aa", snapshot_a.clone(), t0);

    // Dismiss id_a, then let a new Approval id_b arrive and self-present (arming the guard).
    model.present_approval(false, t0);
    model
        .apply(ClientEvent::Reader(ReaderAct::DismissApproval))
        .unwrap();
    let mut snapshot_ab = snapshot_a;
    snapshot_ab.revision = SessionRevision(2);
    snapshot_ab.activities.push(act_b);
    snapshot_ab.pending_approvals.push(id_b);
    model
        .apply(ClientEvent::Session {
            event: crate::events::SessionEvent::snapshot(snapshot_ab),
            moment: t0 + Duration::from_millis(5),
        })
        .unwrap();
    model.present_approval(false, t0 + Duration::from_millis(10));
    assert!(model.open_approval().is_some());
    assert!(model.is_intervention_arming(t0 + Duration::from_millis(20)));

    // Remove the Remote.
    model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(Vec::new())),
            moment: t0 + Duration::from_millis(50),
        })
        .unwrap();

    assert!(model.open_approval().is_none());
    assert!(model.approval_panel().owner().is_none());
    assert!(!model.is_intervention_arming(t0 + Duration::from_millis(50)));
    assert!(!model.dismissed_interventions.contains_key(&session));
}

/// A remote Subagent opened from its parent's tree, the Landing left on this
/// machine's own Server, sends its decisions to the Server it lives on.
#[test]
fn a_decision_in_a_session_open_beside_the_landing_goes_to_its_own_origin() {
    let now = Instant::now();
    let turn_id = TurnId::new();
    let (approval_id, activity) = command_approval(turn_id, "cargo test");
    let snapshot = make_snapshot(vec![activity], vec![approval_id], turn_id);
    let mut model = ClientModel::new(Workspace::directory(workspace()));
    model
        .apply(ClientEvent::SettingsReported(Box::default()))
        .unwrap();
    model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![remote_entry(
                "studio",
                "studio-fp",
            )])),
            moment: now,
        })
        .unwrap();
    let session = SessionReference::new(Origin::Remote("studio".to_owned()), snapshot.session.id);
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session.clone(),
            now,
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: now,
        })
        .unwrap();
    assert_eq!(model.landing_origin(), &Origin::Local);

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    let applied = model
        .apply(ClientEvent::Reader(ReaderAct::ApprovalCommand(
            SemanticCommandId::ApprovalAccept,
        )))
        .unwrap();

    assert_eq!(
        applied.transition,
        ClientTransition::SubmitDecision {
            session,
            id: approval_id,
            decision: Decision::Accept,
        }
    );
}
