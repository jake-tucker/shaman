use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};

use shaman_protocol::{
    ApprovalId, EffectiveSettings, LatestTurnStatus, NotificationEvents, Origin, QuestionnaireId,
    RemoteStatus, Session, SessionCatalogSnapshot, SessionChange, SessionCreated, SessionDeleted,
    SessionId, SessionListItem, SessionMonitoringChanged, SessionReference, SessionRevision,
    SessionSettlementChanged, SessionStandingInputs, SessionStandingInputsChanged, SessionSummary,
    SessionTimestamp, SessionUpdate, SessionWorkingChanged, SettingsSnapshot,
    SubagentInterventions, Turn, TurnId, TurnStatus, Workspace,
};

use super::{InterventionKind, NotificationCall, NotificationChange, NotificationKind};
use crate::{
    client::ClientModel,
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    events::{ManagedEvent, SessionEvent},
    fixtures::{act, apply, health, recovering, remote, root, snapshot, start},
    listing::{ListingScope, SessionListSurface},
};

const HOLD: Duration = Duration::from_millis(50);

fn workspace(name: &str) -> Workspace {
    Workspace::directory(root().join(name))
}

fn summary(id: SessionId, title: &str, rooted_in: &str) -> SessionSummary {
    let mut session = Session::for_tests(workspace(rooted_in));
    session.id = id;
    SessionSummary {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        checkout_state: None,
        session,
        title: title.to_owned(),
        title_pending: false,
        icon: None,
        settled_at: None,
        standing_inputs: SessionStandingInputs::default(),
        total_usage: None,
        own_cost: None,
        created_at: SessionTimestamp(1),
        updated_at: SessionTimestamp(1),
    }
}

fn item(summary: SessionSummary) -> SessionListItem {
    SessionListItem::Readable(Box::new(summary))
}

fn local_ref(id: SessionId) -> SessionReference {
    SessionReference::new(Origin::Local, id)
}

fn remote_ref(name: &str, id: SessionId) -> SessionReference {
    SessionReference::new(Origin::Remote(name.to_owned()), id)
}

fn connected_model(initial: Vec<SessionSummary>, now: Instant) -> ClientModel {
    let mut model = ClientModel::new(workspace("here"));
    model.set_notification_hold_delay(HOLD);
    let instance = SessionId::new();
    let applied = apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Connected(health(instance))),
            moment: now,
        },
    );
    assert!(applied.notifications.is_empty());
    let requests = model.take_notification_listing_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].origin(), &Origin::Local);
    assert_eq!(requests[0].surface(), SessionListSurface::Notifications);
    let applied = apply(
        &mut model,
        ClientEvent::SessionsListed {
            request: requests[0].clone(),
            sessions: initial.into_iter().map(item).collect(),
            moment: now,
        },
    );
    assert!(
        applied.notifications.is_empty(),
        "initial baseline at start must raise nothing"
    );
    model
}

fn lifecycle(
    model: &mut ClientModel,
    event: ManagedEvent,
    now: Instant,
) -> Vec<NotificationChange> {
    apply(
        model,
        ClientEvent::Lifecycle {
            event: Box::new(event),
            moment: now,
        },
    )
    .notifications
}

fn catalog(
    model: &mut ClientModel,
    origin: Origin,
    event: ManagedEvent,
    now: Instant,
) -> Vec<NotificationChange> {
    apply(
        model,
        ClientEvent::Catalog {
            origin,
            event: Box::new(event),
            moment: now,
        },
    )
    .notifications
}

fn flush(model: &mut ClientModel, now: Instant) -> Vec<NotificationChange> {
    apply(model, ClientEvent::NotificationHoldElapsed(now)).notifications
}

fn deliver_all_listings(
    model: &mut ClientModel,
    by_origin: &[(Origin, Vec<SessionSummary>)],
    now: Instant,
) -> Vec<NotificationChange> {
    let mut out = Vec::new();
    for request in model.take_notification_listing_requests() {
        let sessions = by_origin
            .iter()
            .find(|(origin, _)| origin == request.origin())
            .map(|(_, list)| list.iter().cloned().map(item).collect())
            .unwrap_or_default();
        out.extend(
            apply(
                model,
                ClientEvent::SessionsListed {
                    request,
                    sessions,
                    moment: now,
                },
            )
            .notifications,
        );
    }
    out
}

fn settings_snapshot(events: NotificationEvents) -> SettingsSnapshot {
    let mut settings = EffectiveSettings::default();
    settings.notifications.events = events;
    SettingsSnapshot {
        settings,
        pinned: BTreeMap::new(),
        diagnostics: Vec::new(),
    }
}

#[test]
fn needs_reader_calls_once_on_zero_to_one_and_not_for_a_second_while_owed() {
    let now = start();
    let id = SessionId::new();
    let mut model = connected_model(vec![summary(id, "Build feature", "app")], now);

    // 0 -> 1 (own Approval): called at once, no hold deadline.
    let approval_1 = ApprovalId::new();
    let mut inputs = SessionStandingInputs {
        pending_approvals: vec![approval_1],
        pending_approvals_revision: SessionRevision(1),
        ..SessionStandingInputs::default()
    };
    let changes = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: inputs.clone(),
        }),
        now,
    );
    assert_eq!(
        changes,
        vec![NotificationChange::raise(NotificationCall {
            session: local_ref(id),
            title: "Build feature".to_owned(),
            workspace: workspace("app"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Approval,
                target: local_ref(id),
                by_subagent: false,
            },
        })]
    );
    assert_eq!(
        model
            .notifications()
            .standing_for(&local_ref(id))
            .unwrap()
            .body(),
        "Needs approval"
    );
    assert!(
        model.next_notification_deadline().is_none(),
        "NeedsReader raises at once with no hold"
    );

    // 1 -> 2 (second Approval + Questionnaire while one is already owed): nothing called.
    let approval_2 = ApprovalId::new();
    let q_1 = QuestionnaireId::new();
    inputs.pending_approvals.push(approval_2);
    inputs.pending_approvals_revision = SessionRevision(2);
    inputs.pending_questionnaires.push(q_1);
    inputs.pending_questionnaires_revision = SessionRevision(2);
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
                session_id: id,
                inputs: inputs.clone(),
            }),
            now,
        )
        .is_empty()
    );

    // Answering one while another remains owed: still standing, no second call, no withdrawal.
    inputs.pending_approvals.clear();
    inputs.pending_approvals_revision = SessionRevision(3);
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
                session_id: id,
                inputs: inputs.clone(),
            }),
            now,
        )
        .is_empty()
    );
    assert!(model.notifications().standing_for(&local_ref(id)).is_some());

    // Answering the last one: withdrawn.
    inputs.pending_questionnaires.clear();
    inputs.pending_questionnaires_revision = SessionRevision(4);
    let withdrawn = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: inputs.clone(),
        }),
        now,
    );
    assert_eq!(withdrawn, vec![NotificationChange::Withdraw(local_ref(id))]);
    assert!(model.notifications().standing_for(&local_ref(id)).is_none());

    // 0 -> 1 again (Questionnaire): called anew.
    let q_2 = QuestionnaireId::new();
    inputs.pending_questionnaires = vec![q_2];
    inputs.pending_questionnaires_revision = SessionRevision(5);
    let again = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs,
        }),
        now,
    );
    assert_eq!(
        again,
        vec![NotificationChange::raise(NotificationCall {
            session: local_ref(id),
            title: "Build feature".to_owned(),
            workspace: workspace("app"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Questionnaire,
                target: local_ref(id),
                by_subagent: false,
            },
        })]
    );
    assert_eq!(
        model
            .notifications()
            .standing_for(&local_ref(id))
            .unwrap()
            .body(),
        "Has a question"
    );
}

#[test]
fn subagent_intervention_at_any_depth_speaks_for_top_level_and_targets_subagent() {
    let now = start();
    let parent = SessionId::new();
    let child = SessionId::new();
    let grandchild = SessionId::new();
    let mut model = connected_model(vec![summary(parent, "Parent work", "repo")], now);

    // Open the parent Session while window HAS attention: a Subagent's
    // Intervention STILL raises because it would open the Subagent, not the parent.
    act(&mut model, ReaderAct::OpenSession(local_ref(parent), now));
    assert!(model.notifications().has_attention());

    let inputs = SessionStandingInputs {
        subagent_interventions: vec![SubagentInterventions {
            session_id: grandchild,
            via_session_id: child,
            revision: SessionRevision(1),
            pending_questionnaires: vec![QuestionnaireId::new()],
            submitting_questionnaires: Vec::new(),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            origin: None,
            origin_fingerprint: None,
            via_origin: None,
        }],
        ..SessionStandingInputs::default()
    };
    let changes = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: parent,
            inputs,
        }),
        now,
    );
    let expected = NotificationCall {
        session: local_ref(parent),
        title: "Parent work".to_owned(),
        workspace: workspace("repo"),
        kind: NotificationKind::NeedsReader {
            intervention: InterventionKind::Questionnaire,
            target: local_ref(grandchild),
            by_subagent: true,
        },
    };
    assert_eq!(changes, vec![NotificationChange::raise(expected.clone())]);
    assert!(expected.is_subagent());
    assert_eq!(expected.target(), &local_ref(grandchild));
    assert_eq!(expected.body(), "A subagent has a question");

    // Opening the grandchild Subagent while focused withdraws it.
    let applied = act(
        &mut model,
        ReaderAct::OpenSession(local_ref(grandchild), now),
    );
    assert_eq!(
        applied.notifications,
        vec![NotificationChange::Withdraw(local_ref(parent))]
    );
}

#[test]
fn subagent_own_intervention_is_held_back_when_that_subagent_is_open_and_focused() {
    let now = start();
    let parent = SessionId::new();
    let child = SessionId::new();
    let mut model = connected_model(vec![summary(parent, "Parent", "repo")], now);
    act(&mut model, ReaderAct::OpenSession(local_ref(child), now));

    let inputs = SessionStandingInputs {
        subagent_interventions: vec![SubagentInterventions {
            session_id: child,
            via_session_id: child,
            revision: SessionRevision(1),
            pending_questionnaires: Vec::new(),
            submitting_questionnaires: Vec::new(),
            pending_approvals: vec![ApprovalId::new()],
            submitting_approvals: Vec::new(),
            origin: None,
            origin_fingerprint: None,
            via_origin: None,
        }],
        ..SessionStandingInputs::default()
    };
    let changes = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: parent,
            inputs,
        }),
        now,
    );
    assert!(
        changes.is_empty(),
        "intervention in the focused open Subagent must not raise"
    );
}

#[test]
fn failed_and_finished_are_held_for_injectable_duration_and_respect_working_and_monitoring() {
    let now = start();
    let failed_id = SessionId::new();
    let finished_id = SessionId::new();
    let with_subagent_id = SessionId::new();
    let monitoring_id = SessionId::new();

    let mut s_failed = summary(failed_id, "Failing", "app");
    s_failed.session.working_since = Some(SessionTimestamp(10));
    let mut s_finished = summary(finished_id, "Finishing", "app");
    s_finished.session.working_since = Some(SessionTimestamp(10));
    let mut s_sub = summary(with_subagent_id, "Subagent running", "app");
    s_sub.session.working_since = Some(SessionTimestamp(10));
    let mut s_mon = summary(monitoring_id, "Watching", "app");
    s_mon.session.working_since = Some(SessionTimestamp(10));

    let mut model = connected_model(vec![s_failed, s_finished, s_sub, s_mon], now);

    // 1. Failed Turn (even with a Watch left running -> Monitoring): held, then raised!
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
                session_id: failed_id,
                inputs: SessionStandingInputs {
                    latest_turn: Some(LatestTurnStatus {
                        status: TurnStatus::Failed,
                        settled_at: Some(SessionTimestamp(20)),
                    }),
                    ..SessionStandingInputs::default()
                },
            }),
            now,
        )
        .is_empty()
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: failed_id,
            working_since: None,
        }),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionMonitoringChanged(SessionMonitoringChanged {
            session_id: failed_id,
            monitoring_since: Some(SessionTimestamp(20)),
        }),
        now,
    );

    // 2. Finished Turn leaving neither Working nor Monitoring: held, then raised!
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
                session_id: finished_id,
                inputs: SessionStandingInputs {
                    latest_turn: Some(LatestTurnStatus {
                        status: TurnStatus::Completed,
                        settled_at: Some(SessionTimestamp(20)),
                    }),
                    ..SessionStandingInputs::default()
                },
            }),
            now,
        )
        .is_empty()
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: finished_id,
            working_since: None,
        }),
        now,
    );

    // 3. Completed Turn while Subagent still works (`working_since` stays Some): NOT raised!
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: with_subagent_id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );

    // 4. Completed Turn that left a Watch running (`monitoring_since: Some`): NOT raised!
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: monitoring_id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: monitoring_id,
            working_since: None,
        }),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionMonitoringChanged(SessionMonitoringChanged {
            session_id: monitoring_id,
            monitoring_since: Some(SessionTimestamp(20)),
        }),
        now,
    );

    // Before the hold elapses: nothing raised yet!
    assert_eq!(model.next_notification_deadline(), Some(now + HOLD));
    assert!(flush(&mut model, now + HOLD - Duration::from_millis(1)).is_empty());

    // At the hold deadline: Failed and Finished raise, Working and Monitoring do not!
    let raised = flush(&mut model, now + HOLD);
    assert_eq!(raised.len(), 2);
    assert!(
        raised.contains(&NotificationChange::raise(NotificationCall {
            session: local_ref(failed_id),
            title: "Failing".to_owned(),
            workspace: workspace("app"),
            kind: NotificationKind::Failed,
        }))
    );
    assert!(
        raised.contains(&NotificationChange::raise(NotificationCall {
            session: local_ref(finished_id),
            title: "Finishing".to_owned(),
            workspace: workspace("app"),
            kind: NotificationKind::Finished,
        }))
    );
    assert!(
        model
            .notifications()
            .standing_for(&local_ref(with_subagent_id))
            .is_none()
    );
    assert!(
        model
            .notifications()
            .standing_for(&local_ref(monitoring_id))
            .is_none()
    );

    // The listing asked for as those were heard says the Subagent is still at work.
    let listed = [
        (failed_id, "Failing", TurnStatus::Failed, false, true),
        (
            finished_id,
            "Finishing",
            TurnStatus::Completed,
            false,
            false,
        ),
        (
            with_subagent_id,
            "Subagent running",
            TurnStatus::Completed,
            true,
            false,
        ),
        (
            monitoring_id,
            "Watching",
            TurnStatus::Completed,
            false,
            true,
        ),
    ]
    .map(|(id, title, status, working, monitoring)| {
        let mut listed = summary(id, title, "app");
        listed.session.working_since = working.then_some(SessionTimestamp(10));
        listed.session.monitoring_since = monitoring.then_some(SessionTimestamp(20));
        listed.standing_inputs.latest_turn = Some(LatestTurnStatus {
            status,
            settled_at: Some(SessionTimestamp(20)),
        });
        listed
    });
    assert!(
        deliver_all_listings(
            &mut model,
            &[(Origin::Local, listed.to_vec())],
            now + HOLD + Duration::from_millis(50),
        )
        .is_empty()
    );

    // Later, the Subagent finishes by itself (`WorkingChanged { None }`): raises NOTHING!
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
                session_id: with_subagent_id,
                working_since: None,
            }),
            now + HOLD + Duration::from_millis(100),
        )
        .is_empty()
    );
    assert!(model.next_notification_deadline().is_none());

    // Later, the Watch ends quietly (`MonitoringChanged { None }`): raises NOTHING!
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionMonitoringChanged(SessionMonitoringChanged {
                session_id: monitoring_id,
                monitoring_since: None,
            }),
            now + HOLD + Duration::from_millis(100),
        )
        .is_empty()
    );
    assert!(model.next_notification_deadline().is_none());

    // But if a Watch wakes a Continuation that later settles Completed: DOES raise Finished!
    let later = now + HOLD + Duration::from_millis(200);
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: monitoring_id,
            working_since: Some(SessionTimestamp(50)),
        }),
        later,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: monitoring_id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(60)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        later,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: monitoring_id,
            working_since: None,
        }),
        later,
    );
    assert_eq!(
        flush(&mut model, later + HOLD),
        vec![NotificationChange::raise(NotificationCall {
            session: local_ref(monitoring_id),
            title: "Watching".to_owned(),
            workspace: workspace("app"),
            kind: NotificationKind::Finished,
        })]
    );
}

#[test]
fn nothing_is_called_for_interrupted_turn_queued_prompt_set_aside_or_remote_reachability() {
    let now = start();
    let id = SessionId::new();
    let mut s = summary(id, "Work", "app");
    s.session.working_since = Some(SessionTimestamp(10));
    let mut model = connected_model(vec![s], now);

    // Interrupted Turn -> nothing.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Interrupted,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: id,
            working_since: None,
        }),
        now,
    );
    assert!(model.next_notification_deadline().is_none());
    assert!(flush(&mut model, now + HOLD).is_empty());

    // Queued Prompt starting (Working goes Some, or stays Some across a Completed Turn): nothing.
    let t2 = now + HOLD;
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: id,
            working_since: Some(SessionTimestamp(30)),
        }),
        t2,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(35)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        t2,
    );
    // Still Working because the queued Prompt started immediately.
    assert!(flush(&mut model, t2 + HOLD).is_empty());

    // Session set aside -> nothing.
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionSettlementChanged(SessionSettlementChanged {
                session_id: id,
                settled_at: Some(SessionTimestamp(40)),
            }),
            t2 + HOLD,
        )
        .is_empty()
    );

    // Remote going Unreachable and answering again -> nothing.
    model.hold_paired_remote_catalogs(true);
    let studio = Origin::Remote("studio".to_owned());
    let remote_id = SessionId::new();
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("studio", "aa", RemoteStatus::Available)]),
        t2 + HOLD,
    );
    assert!(
        deliver_all_listings(
            &mut model,
            &[(studio.clone(), vec![summary(remote_id, "Remote work", "r")])],
            t2 + HOLD,
        )
        .is_empty()
    );
    assert!(
        catalog(
            &mut model,
            studio.clone(),
            ManagedEvent::Recovering(recovering(1)),
            t2 + HOLD,
        )
        .is_empty()
    );
    assert!(
        catalog(
            &mut model,
            studio.clone(),
            ManagedEvent::RemoteRecovered,
            t2 + HOLD,
        )
        .is_empty()
    );
    assert!(
        deliver_all_listings(
            &mut model,
            &[(studio, vec![summary(remote_id, "Remote work", "r")])],
            t2 + HOLD,
        )
        .is_empty()
    );
}

#[test]
fn open_session_is_suppressed_while_focused_and_raises_when_unfocused_even_after_own_viewed_report()
{
    let now = start();
    let open_id = SessionId::new();
    let other_id = SessionId::new();
    let mut s_open = summary(open_id, "Open session", "app");
    s_open.session.working_since = Some(SessionTimestamp(10));
    let mut s_other = summary(other_id, "Other session", "app");
    s_other.session.working_since = Some(SessionTimestamp(10));
    let mut model = connected_model(vec![s_open, s_other], now);

    // Open `open_id` and hydrate it while window HAS attention.
    let mut snap = snapshot();
    snap.session.id = open_id;
    snap.title = "Open session".to_owned();
    let turn_id = TurnId::new();
    snap.turns.push(Turn {
        id: turn_id,
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Active,
        started_at: Some(SessionTimestamp(10)),
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    });
    let next_revision = SessionRevision(snap.revision.0 + 1);
    act(&mut model, ReaderAct::OpenSession(local_ref(open_id), now));
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(snap),
            moment: now,
        },
    );

    // While focused: own Intervention on open_id is suppressed; other_id's Intervention raises!
    let approval_open = ApprovalId::new();
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
                session_id: open_id,
                inputs: SessionStandingInputs {
                    pending_approvals: vec![approval_open],
                    pending_approvals_revision: SessionRevision(1),
                    ..SessionStandingInputs::default()
                },
            }),
            now,
        )
        .is_empty()
    );
    // Clear open_id's approval.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: open_id,
            inputs: SessionStandingInputs {
                pending_approvals_revision: SessionRevision(2),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    // Other session raises while window has focus!
    let other_raised = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: other_id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(other_raised.len(), 1);

    // While focused: Turn settling Completed on open_id is suppressed!
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: open_id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                pending_approvals_revision: SessionRevision(2),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: open_id,
            working_since: None,
        }),
        now,
    );
    assert!(flush(&mut model, now + HOLD).is_empty());

    // Now the window LOSES attention (`AttentionChanged(false)`).
    let t2 = now + HOLD;
    assert!(
        apply(&mut model, ClientEvent::AttentionChanged(false))
            .notifications
            .is_empty()
    );

    // A new Turn settles Completed on the open Session while unfocused.
    // Our own Client receives the Session stream update and emits ViewSession(open_id),
    // and the Server echoes `viewed_at: Some(31)` right back on the catalog stream!
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: open_id,
            working_since: Some(SessionTimestamp(25)),
        }),
        t2,
    );
    let session_applied = apply(
        &mut model,
        ClientEvent::Session {
            event: SessionEvent::Updated(SessionUpdate {
                session_id: open_id,
                revision: next_revision,
                changes: vec![SessionChange::TurnStatusChanged {
                    turn_id,
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(30)),
                }],
            }),
            moment: t2,
        },
    );
    assert_eq!(
        session_applied.transition,
        ClientTransition::ViewSession(local_ref(open_id))
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: open_id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(30)),
                }),
                pending_approvals_revision: SessionRevision(2),
                ..SessionStandingInputs::default()
            },
        }),
        t2,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: open_id,
            working_since: None,
        }),
        t2,
    );
    // Our own ViewSession echo lands during the hold: must NOT suppress our unfocused notification!
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: open_id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(30)),
                }),
                viewed_at: Some(SessionTimestamp(31)),
                pending_approvals_revision: SessionRevision(2),
                ..SessionStandingInputs::default()
            },
        }),
        t2 + Duration::from_millis(5),
    );
    let unfocused_raised = flush(&mut model, t2 + HOLD);
    assert_eq!(
        unfocused_raised,
        vec![NotificationChange::raise(NotificationCall {
            session: local_ref(open_id),
            title: "Open session".to_owned(),
            workspace: workspace("app"),
            kind: NotificationKind::Finished,
        })]
    );

    // When the window next takes focus (`AttentionChanged(true)`), the open Session's
    // Notification is withdrawn while other_id's stays standing!
    let focus_changes = apply(&mut model, ClientEvent::AttentionChanged(true)).notifications;
    assert_eq!(
        focus_changes,
        vec![NotificationChange::Withdraw(local_ref(open_id))]
    );
    assert!(
        model
            .notifications()
            .standing_for(&local_ref(open_id))
            .is_none()
    );
    assert!(
        model
            .notifications()
            .standing_for(&local_ref(other_id))
            .is_some()
    );
}

#[test]
fn another_clients_viewed_report_cancels_held_outcome_and_withdraws_standing_calls() {
    let now = start();
    let s1 = SessionId::new();
    let s2 = SessionId::new();
    let mut model = connected_model(
        vec![summary(s1, "One", "app"), summary(s2, "Two", "app")],
        now,
    );

    // s1 settles Failed, then another Client Views s1 BEFORE the hold elapses -> cancelled!
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: s1,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Failed,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert!(model.next_notification_deadline().is_some());
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: s1,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Failed,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                viewed_at: Some(SessionTimestamp(21)),
                ..SessionStandingInputs::default()
            },
        }),
        now + Duration::from_millis(10),
    );
    assert!(model.next_notification_deadline().is_none());
    assert!(flush(&mut model, now + HOLD).is_empty());

    // s2 settles Finished, raises after hold, then another Client Views s2 -> withdrawn!
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: s2,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(30)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(flush(&mut model, now + HOLD).len(), 1);
    let withdrawn = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: s2,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(30)),
                }),
                viewed_at: Some(SessionTimestamp(35)),
                ..SessionStandingInputs::default()
            },
        }),
        now + HOLD + Duration::from_millis(10),
    );
    assert_eq!(withdrawn, vec![NotificationChange::Withdraw(local_ref(s2))]);
}

#[test]
fn deletion_withdraws_and_newer_call_replaces_older_one_per_session() {
    let now = start();
    let id = SessionId::new();
    let mut model = connected_model(vec![summary(id, "Alpha", "app")], now);

    // Raise Finished first.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(10)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(flush(&mut model, now + HOLD).len(), 1);
    assert_eq!(
        model
            .notifications()
            .standing_for(&local_ref(id))
            .unwrap()
            .kind,
        NotificationKind::Finished
    );

    // Newer NeedsReader replaces Finished in place (one stands per top-level Session).
    let replaced = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(10)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now + HOLD,
    );
    assert_eq!(
        replaced,
        vec![NotificationChange::raise(NotificationCall {
            session: local_ref(id),
            title: "Alpha".to_owned(),
            workspace: workspace("app"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Approval,
                target: local_ref(id),
                by_subagent: false,
            },
        })]
    );
    assert_eq!(model.notifications().standing().len(), 1);

    // Deleting the Session withdraws it.
    let deleted = lifecycle(
        &mut model,
        ManagedEvent::SessionDeleted(SessionDeleted { session_id: id }),
        now + HOLD,
    );
    assert_eq!(deleted, vec![NotificationChange::Withdraw(local_ref(id))]);
    assert!(model.notifications().standing().is_empty());
}

#[test]
fn at_start_nothing_is_called_and_after_reattach_only_newly_needing_reader_raises() {
    let now = start();
    let already_needs = SessionId::new();
    let newly_needs = SessionId::new();
    let failed_during_outage = SessionId::new();
    let finished_during_outage = SessionId::new();
    let answered_during_outage = SessionId::new();
    let deleted_during_outage = SessionId::new();

    // At start: Sessions already needing reader, failed, or finished raise NOTHING!
    let mut s_already = summary(already_needs, "Already needs", "app");
    s_already.standing_inputs.pending_approvals = vec![ApprovalId::new()];
    s_already.standing_inputs.pending_approvals_revision = SessionRevision(1);
    let mut s_failed = summary(failed_during_outage, "Failed", "app");
    s_failed.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Failed,
        settled_at: Some(SessionTimestamp(5)),
    });
    let mut s_finished = summary(finished_during_outage, "Finished", "app");
    s_finished.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Completed,
        settled_at: Some(SessionTimestamp(5)),
    });

    let mut model = connected_model(
        vec![
            s_already.clone(),
            summary(newly_needs, "Newly needs", "app"),
            s_failed,
            s_finished,
            summary(answered_during_outage, "Answered away", "app"),
            summary(deleted_during_outage, "Deleted away", "app"),
        ],
        now,
    );
    assert!(model.notifications().standing().is_empty());

    // Raise standing Notifications before disconnect on `answered_during_outage` and `deleted_during_outage`.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: answered_during_outage,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: deleted_during_outage,
            inputs: SessionStandingInputs {
                pending_questionnaires: vec![QuestionnaireId::new()],
                pending_questionnaires_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(model.notifications().standing().len(), 2);

    // Local Server drops and reattaches.
    assert!(lifecycle(&mut model, ManagedEvent::Recovering(recovering(1)), now).is_empty());
    let new_instance = SessionId::new();
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::Connected(health(new_instance)),
            now
        )
        .is_empty()
    );

    // Reconciled listing after reattach:
    // - `already_needs`: still owes approval -> NOT raised again.
    // - `newly_needs`: newly owes questionnaire -> RAISED!
    // - `brand_new`: created during outage, owes approval -> RAISED!
    // - `failed_during_outage`: settled a NEW failed turn while away -> NOT raised!
    // - `finished_during_outage`: settled a NEW completed turn while away -> NOT raised!
    // - `answered_during_outage`: approval answered while away -> WITHDRAWN!
    // - `deleted_during_outage`: missing from listing -> WITHDRAWN!
    let brand_new = SessionId::new();
    let mut s_newly = summary(newly_needs, "Newly needs", "app");
    s_newly.standing_inputs.pending_questionnaires = vec![QuestionnaireId::new()];
    s_newly.standing_inputs.pending_questionnaires_revision = SessionRevision(2);

    let mut s_brand_new = summary(brand_new, "Created while away", "app");
    s_brand_new.standing_inputs.pending_approvals = vec![ApprovalId::new()];
    s_brand_new.standing_inputs.pending_approvals_revision = SessionRevision(1);

    let mut s_failed_new = summary(failed_during_outage, "Failed", "app");
    s_failed_new.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Failed,
        settled_at: Some(SessionTimestamp(50)),
    });

    let mut s_finished_new = summary(finished_during_outage, "Finished", "app");
    s_finished_new.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Completed,
        settled_at: Some(SessionTimestamp(50)),
    });

    let reconciled = deliver_all_listings(
        &mut model,
        &[(
            Origin::Local,
            vec![
                s_already,
                s_newly,
                s_brand_new,
                s_failed_new,
                s_finished_new,
                summary(answered_during_outage, "Answered away", "app"),
            ],
        )],
        now + HOLD,
    );

    assert!(reconciled.contains(&NotificationChange::Withdraw(local_ref(
        answered_during_outage
    ))));
    assert!(reconciled.contains(&NotificationChange::Withdraw(local_ref(
        deleted_during_outage
    ))));
    assert!(
        reconciled.contains(&NotificationChange::raise(NotificationCall {
            session: local_ref(newly_needs),
            title: "Newly needs".to_owned(),
            workspace: workspace("app"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Questionnaire,
                target: local_ref(newly_needs),
                by_subagent: false,
            },
        }))
    );
    assert!(
        reconciled.contains(&NotificationChange::raise(NotificationCall {
            session: local_ref(brand_new),
            title: "Created while away".to_owned(),
            workspace: workspace("app"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Approval,
                target: local_ref(brand_new),
                by_subagent: false,
            },
        }))
    );
    assert_eq!(
        reconciled.len(),
        4,
        "only newly needing reader raises and answered/deleted withdraw; no outcomes: {reconciled:?}"
    );
    assert!(
        model.next_notification_deadline().is_none(),
        "no outcomes from the outage may be held"
    );
}

#[test]
fn after_remote_answers_again_only_session_newly_needing_reader_raises() {
    let now = start();
    let studio = Origin::Remote("studio".to_owned());
    let s_needs = SessionId::new();
    let s_failed = SessionId::new();

    let mut model = connected_model(Vec::new(), now);
    model.hold_paired_remote_catalogs(true);
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("studio", "aa", RemoteStatus::Available)]),
        now,
    );
    assert!(
        deliver_all_listings(
            &mut model,
            &[(
                studio.clone(),
                vec![
                    summary(s_needs, "Remote needs", "r"),
                    summary(s_failed, "Remote failed", "r"),
                ],
            )],
            now,
        )
        .is_empty()
    );

    // Remote goes Unreachable, then answers again.
    assert!(
        catalog(
            &mut model,
            studio.clone(),
            ManagedEvent::Recovering(recovering(1)),
            now,
        )
        .is_empty()
    );
    assert!(
        catalog(
            &mut model,
            studio.clone(),
            ManagedEvent::RemoteRecovered,
            now,
        )
        .is_empty()
    );
    assert!(
        catalog(
            &mut model,
            studio.clone(),
            ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
                revision: shaman_protocol::SessionCatalogRevision(1),
                session_ids: vec![s_needs, s_failed],
                checkout_states: Vec::new(),
                workspace_paths: shaman_protocol::WorkspacePaths::default(),
            }),
            now,
        )
        .is_empty()
    );

    let mut needs_after = summary(s_needs, "Remote needs", "r");
    needs_after.standing_inputs.pending_approvals = vec![ApprovalId::new()];
    needs_after.standing_inputs.pending_approvals_revision = SessionRevision(1);
    let mut failed_after = summary(s_failed, "Remote failed", "r");
    failed_after.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Failed,
        settled_at: Some(SessionTimestamp(80)),
    });

    let changes = deliver_all_listings(
        &mut model,
        &[(studio, vec![needs_after, failed_after])],
        now + HOLD,
    );
    assert_eq!(
        changes,
        vec![NotificationChange::raise(NotificationCall {
            session: remote_ref("studio", s_needs),
            title: "Remote needs".to_owned(),
            workspace: workspace("r"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Approval,
                target: remote_ref("studio", s_needs),
                by_subagent: false,
            },
        })]
    );
    assert!(model.next_notification_deadline().is_none());
}

#[test]
fn model_holds_local_whole_listing_regardless_of_sidebar_and_opt_in_holds_all_paired_remotes() {
    let now = start();
    let local_a = SessionId::new();
    let local_b = SessionId::new();
    let mut model = connected_model(
        vec![
            summary(local_a, "In workspace A", "ws-a"),
            summary(local_b, "In workspace B", "ws-b"),
        ],
        now,
    );

    // Narrow the Sidebar to ws-a, hide it (never ask Sidebar), and move the
    // Landing to a Remote.
    model.sidebar_mut().choose_scope(ListingScope::Workspace {
        origin: Origin::Local,
        workspace: workspace("ws-a"),
    });
    assert!(model.notification_catalog_origins().is_empty());

    // Push paired Remotes BEFORE asking to hold paired Remote catalogs (TUI default):
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![
            remote("studio", "aa", RemoteStatus::Available),
            remote("laptop", "bb", RemoteStatus::Unavailable),
            remote("revoked", "cc", RemoteStatus::Revoked),
        ]),
        now,
    );
    assert!(
        model.notification_catalog_origins().is_empty(),
        "without asking, the model does not hold paired Remote catalogs"
    );

    // Move the Landing to studio: Local's whole listing (including ws-b!) is
    // STILL held and calls!
    act(
        &mut model,
        ReaderAct::MoveLanding(Origin::Remote("studio".to_owned())),
    );
    let local_call = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: local_b,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(local_call.len(), 1);
    assert_eq!(
        local_call[0],
        NotificationChange::raise(NotificationCall {
            session: local_ref(local_b),
            title: "In workspace B".to_owned(),
            workspace: workspace("ws-b"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Approval,
                target: local_ref(local_b),
                by_subagent: false,
            },
        })
    );
    // And Local queued a catch-up listing request despite Landing being on
    // studio and Sidebar narrowed!
    let local_reqs = model.take_notification_listing_requests();
    assert_eq!(local_reqs.len(), 1);
    assert_eq!(local_reqs[0].origin(), &Origin::Local);
    assert_eq!(model.notifications().sessions_for(&Origin::Local).len(), 2);

    // Now ask the model to hold every paired Remote's catalog (desktop app).
    model.hold_paired_remote_catalogs(true);
    assert_eq!(
        model.notification_catalog_origins(),
        HashSet::from([
            Origin::Remote("studio".to_owned()),
            Origin::Remote("laptop".to_owned()),
        ]),
        "every paired non-Revoked Remote is held"
    );
    let remote_reqs = model.take_notification_listing_requests();
    let requested_origins: HashSet<Origin> =
        remote_reqs.iter().map(|req| req.origin().clone()).collect();
    assert_eq!(
        requested_origins,
        HashSet::from([
            Origin::Remote("studio".to_owned()),
            Origin::Remote("laptop".to_owned()),
        ])
    );

    // Deliver initial listing for laptop, then trigger an event on laptop while
    // Landing is studio.
    let laptop_id = SessionId::new();
    for req in remote_reqs {
        let sessions = if req.origin() == &Origin::Remote("laptop".to_owned()) {
            vec![item(summary(laptop_id, "Laptop job", "l"))]
        } else {
            Vec::new()
        };
        assert!(
            apply(
                &mut model,
                ClientEvent::SessionsListed {
                    request: req,
                    sessions,
                    moment: now,
                },
            )
            .notifications
            .is_empty()
        );
    }
    let laptop_call = catalog(
        &mut model,
        Origin::Remote("laptop".to_owned()),
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: laptop_id,
            inputs: SessionStandingInputs {
                pending_questionnaires: vec![QuestionnaireId::new()],
                pending_questionnaires_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(
        laptop_call,
        vec![NotificationChange::raise(NotificationCall {
            session: remote_ref("laptop", laptop_id),
            title: "Laptop job".to_owned(),
            workspace: workspace("l"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Questionnaire,
                target: remote_ref("laptop", laptop_id),
                by_subagent: false,
            },
        })]
    );

    // Renaming laptop -> desk atomically re-keys the standing Notification (Withdraw old + Raise new).
    let renamed = lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![
            remote("studio", "aa", RemoteStatus::Available),
            remote("desk", "bb", RemoteStatus::Available),
        ]),
        now,
    );
    assert_eq!(
        renamed,
        vec![
            NotificationChange::Withdraw(remote_ref("laptop", laptop_id)),
            NotificationChange::raise(NotificationCall {
                session: remote_ref("desk", laptop_id),
                title: "Laptop job".to_owned(),
                workspace: workspace("l"),
                kind: NotificationKind::NeedsReader {
                    intervention: InterventionKind::Questionnaire,
                    target: remote_ref("desk", laptop_id),
                    by_subagent: false,
                },
            }),
        ]
    );
    assert!(
        model
            .notifications()
            .standing_for(&remote_ref("desk", laptop_id))
            .is_some()
    );

    // Removing desk withdraws its standing Notification and purges its catalog.
    let removed = lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("studio", "aa", RemoteStatus::Available)]),
        now,
    );
    assert_eq!(
        removed,
        vec![NotificationChange::Withdraw(remote_ref("desk", laptop_id))]
    );
    assert!(
        model
            .notifications()
            .sessions_for(&Origin::Remote("desk".to_owned()))
            .is_empty()
    );
}

#[test]
fn notifications_events_setting_filters_and_withdraws_standing_notifications() {
    let now = start();
    let s_needs = SessionId::new();
    let s_failed = SessionId::new();
    let s_finished = SessionId::new();
    let mut model = connected_model(
        vec![
            summary(s_needs, "Needs", "app"),
            summary(s_failed, "Failed", "app"),
            summary(s_finished, "Finished", "app"),
        ],
        now,
    );

    // Under default `All`, all three raise.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: s_needs,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: s_failed,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Failed,
                    settled_at: Some(SessionTimestamp(10)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: s_finished,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(10)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(flush(&mut model, now + HOLD).len(), 2);
    assert_eq!(model.notifications().standing().len(), 3);

    // Turning to `Attention` withdraws Finished and keeps NeedsReader + Failed.
    let to_attention = lifecycle(
        &mut model,
        ManagedEvent::SettingsSnapshot(settings_snapshot(NotificationEvents::Attention)),
        now + HOLD,
    );
    assert_eq!(
        to_attention,
        vec![NotificationChange::Withdraw(local_ref(s_finished))]
    );
    assert_eq!(model.notifications().standing().len(), 2);

    // Under `Attention`, a new Finished does not raise, while Failed still does.
    let t2 = now + HOLD + Duration::from_millis(10);
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: s_finished,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        t2,
    );
    assert!(model.next_notification_deadline().is_none());

    // Turning to `None` withdraws every remaining standing Notification.
    let to_none = apply(
        &mut model,
        ClientEvent::SettingsReported(Box::new(settings_snapshot(NotificationEvents::None))),
    )
    .notifications;
    assert_eq!(to_none.len(), 2);
    assert!(to_none.contains(&NotificationChange::Withdraw(local_ref(s_needs))));
    assert!(to_none.contains(&NotificationChange::Withdraw(local_ref(s_failed))));
    assert!(model.notifications().standing().is_empty());

    // Under `None`, nothing raises (even NeedsReader).
    let s_new = SessionId::new();
    let _ = lifecycle(
        &mut model,
        ManagedEvent::SessionCreated(SessionCreated { session_id: s_new }),
        t2,
    );
    let mut s_new_summary = summary(s_new, "Silent", "app");
    s_new_summary.standing_inputs.pending_approvals = vec![ApprovalId::new()];
    s_new_summary.standing_inputs.pending_approvals_revision = SessionRevision(1);
    assert!(
        deliver_all_listings(&mut model, &[(Origin::Local, vec![s_new_summary])], t2).is_empty()
    );
}

#[test]
fn note_run_ended_reconciles_on_next_attach_and_withdraw_all_clears_standing() {
    let now = start();
    let id = SessionId::new();
    let mut model = connected_model(vec![summary(id, "Work", "app")], now);

    // Run ends, then a new Server connects.
    model.note_run_ended();
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
        now,
    );

    // Outcome landed while run was down -> must NOT raise.
    let mut s_done = summary(id, "Work", "app");
    s_done.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Completed,
        settled_at: Some(SessionTimestamp(25)),
    });
    assert!(
        deliver_all_listings(&mut model, &[(Origin::Local, vec![s_done])], now + HOLD).is_empty()
    );
    assert!(model.next_notification_deadline().is_none());

    // Now back in Live: raise an Intervention, then withdraw_all clears it cleanly.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now + HOLD,
    );
    assert_eq!(model.notifications().standing().len(), 1);
    assert_eq!(
        model.withdraw_all_notifications(),
        vec![NotificationChange::Withdraw(local_ref(id))]
    );
    assert!(model.notifications().standing().is_empty());
}

#[test]
fn viewed_by_another_client_withdraws_own_needs_reader_but_not_subagent_needs_reader() {
    let now = start();
    let own_id = SessionId::new();
    let parent_id = SessionId::new();
    let sub_id = SessionId::new();
    let mut model = connected_model(
        vec![
            summary(own_id, "Own", "app"),
            summary(parent_id, "Parent", "app"),
        ],
        now,
    );

    // Own Intervention on `own_id` and Subagent Intervention on `parent_id`.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: own_id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                viewed_at: Some(SessionTimestamp(5)),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    let sub_approval = ApprovalId::new();
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: parent_id,
            inputs: SessionStandingInputs {
                subagent_interventions: vec![SubagentInterventions {
                    session_id: sub_id,
                    via_session_id: sub_id,
                    revision: SessionRevision(1),
                    pending_questionnaires: Vec::new(),
                    submitting_questionnaires: Vec::new(),
                    pending_approvals: vec![sub_approval],
                    submitting_approvals: Vec::new(),
                    origin: None,
                    origin_fingerprint: None,
                    via_origin: None,
                }],
                viewed_at: Some(SessionTimestamp(5)),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(model.notifications().standing().len(), 2);

    // Another Client Views `own_id` -> withdraws `own_id`'s NeedsReader.
    let own_viewed = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: own_id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                viewed_at: Some(SessionTimestamp(15)),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(
        own_viewed,
        vec![NotificationChange::Withdraw(local_ref(own_id))]
    );

    // Another Client Views `parent_id` -> Subagent's Intervention still stands!
    let parent_viewed = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: parent_id,
            inputs: SessionStandingInputs {
                subagent_interventions: vec![SubagentInterventions {
                    session_id: sub_id,
                    via_session_id: sub_id,
                    revision: SessionRevision(1),
                    pending_questionnaires: Vec::new(),
                    submitting_questionnaires: Vec::new(),
                    pending_approvals: vec![sub_approval],
                    submitting_approvals: Vec::new(),
                    origin: None,
                    origin_fingerprint: None,
                    via_origin: None,
                }],
                viewed_at: Some(SessionTimestamp(15)),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert!(
        parent_viewed.is_empty(),
        "viewing the parent does not withdraw a Subagent's Intervention"
    );
    assert!(
        model
            .notifications()
            .standing_for(&local_ref(parent_id))
            .is_some()
    );
}

#[test]
fn listing_confirming_subagent_still_working_cancels_finished_before_subagent_settles() {
    let now = start();
    let id = SessionId::new();
    let mut s = summary(id, "Parent with quick subagent", "app");
    s.session.working_since = Some(SessionTimestamp(10));
    let mut model = connected_model(vec![s.clone()], now);

    // Parent Turn settles Completed while Subagent still works.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    // Catch-up listing confirms the Session is STILL Working (Subagent alive!).
    s.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Completed,
        settled_at: Some(SessionTimestamp(20)),
    });
    assert!(
        deliver_all_listings(
            &mut model,
            &[(Origin::Local, vec![s])],
            now + Duration::from_millis(5),
        )
        .is_empty()
    );
    assert!(
        model.next_notification_deadline().is_none(),
        "authoritative listing confirming Working cancels held Finished"
    );
    // Subagent finishes by itself BEFORE the original hold window elapses -> still nothing!
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
                session_id: id,
                working_since: None,
            }),
            now + Duration::from_millis(20),
        )
        .is_empty()
    );
    assert!(flush(&mut model, now + HOLD).is_empty());
}

#[test]
fn unfocused_attention_gain_withdraws_own_intervention_but_keeps_subagent_intervention() {
    let now = start();
    let parent_id = SessionId::new();
    let sub_id = SessionId::new();
    let mut model = connected_model(vec![summary(parent_id, "Parent", "app")], now);

    act(
        &mut model,
        ReaderAct::OpenSession(local_ref(parent_id), now),
    );
    apply(&mut model, ClientEvent::AttentionChanged(false));

    // Own Approval raises while unfocused.
    let raised = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: parent_id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(raised.len(), 1);

    // Gaining focus with parent open withdraws parent's own Approval.
    let withdrawn = apply(&mut model, ClientEvent::AttentionChanged(true)).notifications;
    assert_eq!(
        withdrawn,
        vec![NotificationChange::Withdraw(local_ref(parent_id))]
    );

    // Clear parent's Approval, lose focus, then raise a Subagent's Approval.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: parent_id,
            inputs: SessionStandingInputs {
                pending_approvals_revision: SessionRevision(2),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    apply(&mut model, ClientEvent::AttentionChanged(false));
    let sub_raised = lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: parent_id,
            inputs: SessionStandingInputs {
                pending_approvals_revision: SessionRevision(2),
                subagent_interventions: vec![SubagentInterventions {
                    session_id: sub_id,
                    via_session_id: sub_id,
                    revision: SessionRevision(1),
                    pending_questionnaires: Vec::new(),
                    submitting_questionnaires: Vec::new(),
                    pending_approvals: vec![ApprovalId::new()],
                    submitting_approvals: Vec::new(),
                    origin: None,
                    origin_fingerprint: None,
                    via_origin: None,
                }],
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(sub_raised.len(), 1);
    assert_eq!(
        model
            .notifications()
            .standing_for(&local_ref(parent_id))
            .unwrap()
            .body(),
        "A subagent needs approval"
    );

    // Gaining focus on the parent does NOT withdraw the Subagent's Intervention.
    assert!(
        apply(&mut model, ClientEvent::AttentionChanged(true))
            .notifications
            .is_empty()
    );
    assert!(
        model
            .notifications()
            .standing_for(&local_ref(parent_id))
            .is_some()
    );
}

#[test]
fn coalesced_remote_swap_withdraws_all_old_keys_before_raising_new_keys() {
    let now = start();
    let shared_id = SessionId::new();
    let mut model = connected_model(Vec::new(), now);
    model.hold_paired_remote_catalogs(true);
    let a = Origin::Remote("a".to_owned());
    let b = Origin::Remote("b".to_owned());
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![
            remote("a", "fp-1", RemoteStatus::Available),
            remote("b", "fp-2", RemoteStatus::Available),
        ]),
        now,
    );
    deliver_all_listings(
        &mut model,
        &[
            (a.clone(), vec![summary(shared_id, "From fp-1", "ws1")]),
            (b.clone(), vec![summary(shared_id, "From fp-2", "ws2")]),
        ],
        now,
    );
    catalog(
        &mut model,
        a.clone(),
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: shared_id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    catalog(
        &mut model,
        b.clone(),
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: shared_id,
            inputs: SessionStandingInputs {
                pending_questionnaires: vec![QuestionnaireId::new()],
                pending_questionnaires_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );

    // Swap `a <-> b` atomically.
    let changes = lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![
            remote("b", "fp-1", RemoteStatus::Available),
            remote("a", "fp-2", RemoteStatus::Available),
        ]),
        now,
    );
    assert_eq!(changes.len(), 4);
    assert!(matches!(changes[0], NotificationChange::Withdraw(_)));
    assert!(matches!(changes[1], NotificationChange::Withdraw(_)));
    assert!(matches!(changes[2], NotificationChange::Raise(_)));
    assert!(matches!(changes[3], NotificationChange::Raise(_)));
    assert_eq!(
        model
            .notifications()
            .standing_for(&remote_ref("b", shared_id))
            .unwrap()
            .title,
        "From fp-1"
    );
    assert_eq!(
        model
            .notifications()
            .standing_for(&remote_ref("a", shared_id))
            .unwrap()
            .title,
        "From fp-2"
    );
}

#[test]
fn pairing_ended_and_catalog_reconcile_deletion_withdraw_standing_notifications() {
    let now = start();
    let local_id = SessionId::new();
    let remote_id = SessionId::new();
    let studio = Origin::Remote("studio".to_owned());
    let mut model = connected_model(vec![summary(local_id, "Local", "app")], now);
    model.hold_paired_remote_catalogs(true);
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("studio", "aa", RemoteStatus::Available)]),
        now,
    );
    deliver_all_listings(
        &mut model,
        &[(studio.clone(), vec![summary(remote_id, "Remote", "r")])],
        now,
    );

    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: local_id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    catalog(
        &mut model,
        studio.clone(),
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: remote_id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );

    // Local SessionCatalogReconciled omits `local_id` -> withdraws immediately.
    let reconciled = lifecycle(
        &mut model,
        ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            revision: shaman_protocol::SessionCatalogRevision(2),
            session_ids: Vec::new(),
            checkout_states: Vec::new(),
            workspace_paths: shaman_protocol::WorkspacePaths::default(),
        }),
        now,
    );
    assert_eq!(
        reconciled,
        vec![NotificationChange::Withdraw(local_ref(local_id))]
    );

    // `studio`'s Pairing ending -> withdraws `remote_id`.
    let ended = catalog(
        &mut model,
        studio,
        ManagedEvent::RemoteFailed {
            status: shaman_protocol::RemoteStatus::Revoked,
            message: "studio ended the pairing".to_owned(),
        },
        now,
    );
    assert_eq!(
        ended,
        vec![NotificationChange::Withdraw(remote_ref(
            "studio", remote_id
        ))]
    );
}

#[test]
fn reconcile_after_outage_withdraws_viewed_failed_when_intervention_also_clears_or_is_suppressed() {
    let now = start();
    let case1_id = SessionId::new();
    let case1_sub = SessionId::new();
    let case2_id = SessionId::new();
    let case2_sub = SessionId::new();
    let mut model = connected_model(
        vec![
            summary(case1_id, "Case 1", "app"),
            summary(case2_id, "Case 2", "app"),
        ],
        now,
    );

    // Case 1: Subagent owes Approval (`prev_owed = true`), then parent Turn fails
    // and replaces standing Notification with `Failed`.
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: case1_id,
            inputs: SessionStandingInputs {
                subagent_interventions: vec![SubagentInterventions {
                    session_id: case1_sub,
                    via_session_id: case1_sub,
                    revision: SessionRevision(1),
                    pending_questionnaires: Vec::new(),
                    submitting_questionnaires: Vec::new(),
                    pending_approvals: vec![ApprovalId::new()],
                    submitting_approvals: Vec::new(),
                    origin: None,
                    origin_fingerprint: None,
                    via_origin: None,
                }],
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: case1_id,
            inputs: SessionStandingInputs {
                subagent_interventions: vec![SubagentInterventions {
                    session_id: case1_sub,
                    via_session_id: case1_sub,
                    revision: SessionRevision(1),
                    pending_questionnaires: Vec::new(),
                    submitting_questionnaires: Vec::new(),
                    pending_approvals: vec![ApprovalId::new()],
                    submitting_approvals: Vec::new(),
                    origin: None,
                    origin_fingerprint: None,
                    via_origin: None,
                }],
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Failed,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );

    // Case 2: `case2_id` settles `Failed` (`prev_owed = false`) while `case2_sub`
    // is open and focused.
    act(
        &mut model,
        ReaderAct::OpenSession(local_ref(case2_sub), now),
    );
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: case2_id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Failed,
                    settled_at: Some(SessionTimestamp(20)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(flush(&mut model, now + HOLD).len(), 2);
    assert_eq!(
        model
            .notifications()
            .standing_for(&local_ref(case1_id))
            .unwrap()
            .kind,
        NotificationKind::Failed
    );
    assert_eq!(
        model
            .notifications()
            .standing_for(&local_ref(case2_id))
            .unwrap()
            .kind,
        NotificationKind::Failed
    );

    // Outage and reattach.
    lifecycle(
        &mut model,
        ManagedEvent::Recovering(recovering(1)),
        now + HOLD,
    );
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
        now + HOLD,
    );

    // Reconciled listing:
    // - Case 1: Subagent Approval was answered (`owes_now = false`) AND another
    //   Client Viewed `case1_id` (`viewed_at = 30 >= 20`).
    // - Case 2: Another Client Viewed `case2_id` (`viewed_at = 30 >= 20`) AND
    //   `case2_sub` newly owes an Approval (suppressed because `case2_sub` is open & focused).
    let mut c1_after = summary(case1_id, "Case 1", "app");
    c1_after.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Failed,
        settled_at: Some(SessionTimestamp(20)),
    });
    c1_after.standing_inputs.viewed_at = Some(SessionTimestamp(30));

    let mut c2_after = summary(case2_id, "Case 2", "app");
    c2_after.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Failed,
        settled_at: Some(SessionTimestamp(20)),
    });
    c2_after.standing_inputs.viewed_at = Some(SessionTimestamp(30));
    c2_after.standing_inputs.subagent_interventions = vec![SubagentInterventions {
        session_id: case2_sub,
        via_session_id: case2_sub,
        revision: SessionRevision(1),
        pending_questionnaires: Vec::new(),
        submitting_questionnaires: Vec::new(),
        pending_approvals: vec![ApprovalId::new()],
        submitting_approvals: Vec::new(),
        origin: None,
        origin_fingerprint: None,
        via_origin: None,
    }];

    let reconciled = deliver_all_listings(
        &mut model,
        &[(Origin::Local, vec![c1_after, c2_after])],
        now + HOLD,
    );
    assert_eq!(reconciled.len(), 2);
    assert!(reconciled.contains(&NotificationChange::Withdraw(local_ref(case1_id))));
    assert!(reconciled.contains(&NotificationChange::Withdraw(local_ref(case2_id))));
    assert!(model.notifications().standing().is_empty());
}

#[test]
fn own_unfocused_view_cleared_on_outage_does_not_swallow_other_clients_viewed_after_recovery() {
    let now = start();
    let id = SessionId::new();
    let mut s = summary(id, "Open", "app");
    s.session.working_since = Some(SessionTimestamp(10));
    let mut model = connected_model(vec![s.clone()], now);

    // Open `id` while unfocused, and emit `ViewSession(id)` right before an outage
    // so that `ViewSession` never echoes back from the Server.
    let mut snap = snapshot();
    snap.session.id = id;
    let turn_id = TurnId::new();
    snap.turns.push(Turn {
        id: turn_id,
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Active,
        started_at: Some(SessionTimestamp(10)),
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    });
    let next_revision = SessionRevision(snap.revision.0 + 1);
    act(&mut model, ReaderAct::OpenSession(local_ref(id), now));
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(snap),
            moment: now,
        },
    );
    apply(&mut model, ClientEvent::AttentionChanged(false));

    let applied = apply(
        &mut model,
        ClientEvent::Session {
            event: SessionEvent::Updated(SessionUpdate {
                session_id: id,
                revision: next_revision,
                changes: vec![SessionChange::TurnStatusChanged {
                    turn_id,
                    status: TurnStatus::Completed,
                    settled_at: Some(SessionTimestamp(20)),
                }],
            }),
            moment: now,
        },
    );
    assert_eq!(
        applied.transition,
        ClientTransition::ViewSession(local_ref(id))
    );

    // Outage happens before the ViewSession echo arrives; then Server recovers.
    lifecycle(&mut model, ManagedEvent::Recovering(recovering(1)), now);
    lifecycle(
        &mut model,
        ManagedEvent::Connected(health(SessionId::new())),
        now,
    );
    s.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Completed,
        settled_at: Some(SessionTimestamp(20)),
    });
    deliver_all_listings(&mut model, &[(Origin::Local, vec![s])], now);

    // After recovery (still unfocused), a new Turn fails and ANOTHER Client Views it
    // during the hold. Because the stale pre-outage `own_unfocused_views` was cleared,
    // the other Client's Viewed report cancels the held outcome instead of being swallowed.
    let t2 = now + Duration::from_millis(10);
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Failed,
                    settled_at: Some(SessionTimestamp(40)),
                }),
                ..SessionStandingInputs::default()
            },
        }),
        t2,
    );
    assert!(model.next_notification_deadline().is_some());
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: id,
            inputs: SessionStandingInputs {
                latest_turn: Some(LatestTurnStatus {
                    status: TurnStatus::Failed,
                    settled_at: Some(SessionTimestamp(40)),
                }),
                viewed_at: Some(SessionTimestamp(41)),
                ..SessionStandingInputs::default()
            },
        }),
        t2 + Duration::from_millis(5),
    );
    assert!(
        model.next_notification_deadline().is_none(),
        "other Client's Viewed report after recovery must cancel held outcome"
    );
    assert!(flush(&mut model, t2 + HOLD).is_empty());
}

#[test]
fn renaming_a_remote_before_its_initial_listing_lands_requeues_listing_under_new_name() {
    let now = start();
    let mut model = connected_model(Vec::new(), now);
    model.hold_paired_remote_catalogs(true);

    // 1. Queued in `awaiting_dispatch` (not yet dispatched) when renamed `studio -> desk`.
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("studio", "aa", RemoteStatus::Available)]),
        now,
    );
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("desk", "aa", RemoteStatus::Available)]),
        now,
    );
    let reqs = model.take_notification_listing_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].origin(), &Origin::Remote("desk".to_owned()));

    // 2. Now `desk` is dispatched (in flight, NOT in `awaiting_dispatch`) when renamed
    //    `desk -> study` before the reply lands!
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("study", "aa", RemoteStatus::Available)]),
        now,
    );
    let reqs_after_inflight_rename = model.take_notification_listing_requests();
    assert_eq!(reqs_after_inflight_rename.len(), 1);
    assert_eq!(
        reqs_after_inflight_rename[0].origin(),
        &Origin::Remote("study".to_owned())
    );

    // Deliver the re-queued initial listing under `study`: transitions `study` to Live
    // (raising nothing at start), and subsequent live events raise normally!
    let remote_id = SessionId::new();
    assert!(
        apply(
            &mut model,
            ClientEvent::SessionsListed {
                request: reqs_after_inflight_rename[0].clone(),
                sessions: vec![item(summary(remote_id, "Study work", "r"))],
                moment: now,
            },
        )
        .notifications
        .is_empty()
    );
    let raised = catalog(
        &mut model,
        Origin::Remote("study".to_owned()),
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: remote_id,
            inputs: SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                pending_approvals_revision: SessionRevision(1),
                ..SessionStandingInputs::default()
            },
        }),
        now,
    );
    assert_eq!(
        raised,
        vec![NotificationChange::raise(NotificationCall {
            session: remote_ref("study", remote_id),
            title: "Study work".to_owned(),
            workspace: workspace("r"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Approval,
                target: remote_ref("study", remote_id),
                by_subagent: false,
            },
        })]
    );
}

/// The standing inputs of a Session whose remote Subagent `subagent`, on
/// the Remote its Server calls `origin` by the key `fingerprint`, waits on
/// an Approval.
fn remote_subagent_approval(
    subagent: SessionId,
    origin: &str,
    fingerprint: &str,
) -> SessionStandingInputs {
    SessionStandingInputs {
        subagent_interventions: vec![SubagentInterventions {
            session_id: subagent,
            via_session_id: subagent,
            revision: SessionRevision(1),
            pending_questionnaires: Vec::new(),
            submitting_questionnaires: Vec::new(),
            pending_approvals: vec![ApprovalId::new()],
            submitting_approvals: Vec::new(),
            origin: Some(origin.to_owned()),
            origin_fingerprint: Some(fingerprint.to_owned()),
            via_origin: Some(origin.to_owned()),
        }],
        ..SessionStandingInputs::default()
    }
}

fn owes(
    model: &mut ClientModel,
    parent: SessionId,
    inputs: SessionStandingInputs,
    now: Instant,
) -> Vec<NotificationChange> {
    lifecycle(
        model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: parent,
            inputs,
        }),
        now,
    )
}

#[test]
fn a_remote_subagents_intervention_targets_it_where_this_client_reaches_it() {
    let now = start();
    let (parent, subagent) = (SessionId::new(), SessionId::new());
    let mut model = connected_model(vec![summary(parent, "Parent work", "repo")], now);
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote(
            "atelier",
            "studio-fp",
            RemoteStatus::Available,
        )]),
        now,
    );

    let changes = owes(
        &mut model,
        parent,
        remote_subagent_approval(subagent, "studio", "studio-fp"),
        now,
    );

    let call = NotificationCall {
        session: local_ref(parent),
        title: "Parent work".to_owned(),
        workspace: workspace("repo"),
        kind: NotificationKind::NeedsReader {
            intervention: InterventionKind::Approval,
            target: remote_ref("atelier", subagent),
            by_subagent: true,
        },
    };
    assert_eq!(changes, vec![NotificationChange::raise(call.clone())]);
    assert_eq!(call.body(), "A subagent needs approval");
    assert_eq!(call.origin(), &Origin::Local);

    // Choosing it opens the remote Subagent inside its parent's tree, the
    // Landing staying on the parent's Origin.
    let applied = act(&mut model, call.open_act(now));
    assert_eq!(model.landing_origin(), &Origin::Local);
    assert_eq!(model.open().route(), Some(&remote_ref("atelier", subagent)));
    assert_eq!(model.subagent_tree_request(), Some(local_ref(parent)));
    assert_eq!(
        applied.notifications,
        vec![NotificationChange::Withdraw(local_ref(parent))]
    );
}

#[test]
fn an_unpaired_remote_subagents_intervention_opens_its_parent() {
    let now = start();
    let (parent, subagent) = (SessionId::new(), SessionId::new());
    let mut model = connected_model(vec![summary(parent, "Parent work", "repo")], now);

    let changes = owes(
        &mut model,
        parent,
        remote_subagent_approval(subagent, "vault", "vault-fp"),
        now,
    );

    let call = NotificationCall {
        session: local_ref(parent),
        title: "Parent work".to_owned(),
        workspace: workspace("repo"),
        kind: NotificationKind::NeedsReader {
            intervention: InterventionKind::Approval,
            target: local_ref(parent),
            by_subagent: true,
        },
    };
    assert_eq!(changes, vec![NotificationChange::raise(call.clone())]);
    // It opens the parent, a top-level Session, while saying a Subagent
    // asks.
    assert!(!call.is_subagent());
    assert_eq!(call.body(), "A subagent needs approval");
    assert!(matches!(
        call.open_act(now),
        ReaderAct::OpenSession(ref opened, _) if *opened == local_ref(parent)
    ));
}

#[test]
fn a_remote_subagents_intervention_is_withdrawn_while_its_remote_is_unreachable() {
    let now = start();
    let (parent, subagent) = (SessionId::new(), SessionId::new());
    let mut model = connected_model(vec![summary(parent, "Parent work", "repo")], now);
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("studio", "studio-fp", RemoteStatus::Available)]),
        now,
    );
    let inputs = remote_subagent_approval(subagent, "studio", "studio-fp");
    assert_eq!(owes(&mut model, parent, inputs.clone(), now).len(), 1);

    let studio = Origin::Remote("studio".to_owned());
    let changes = catalog(
        &mut model,
        studio.clone(),
        ManagedEvent::Recovering(recovering(1)),
        now,
    );
    assert_eq!(
        changes,
        vec![NotificationChange::Withdraw(local_ref(parent))]
    );
    assert!(
        owes(&mut model, parent, inputs.clone(), now).is_empty(),
        "nothing is raised for it while its Remote does not answer"
    );

    // Once studio answers again, what is still owed is raised again.
    let changes = catalog(&mut model, studio, ManagedEvent::RemoteRecovered, now);
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert!(matches!(
        &changes[0],
        NotificationChange::Raise(call) if call.target() == &remote_ref("studio", subagent)
    ));
}

#[test]
fn a_call_for_a_subagent_on_a_removed_remote_opens_its_parent_instead() {
    let now = start();
    let (parent, subagent) = (SessionId::new(), SessionId::new());
    let mut model = connected_model(vec![summary(parent, "Parent work", "repo")], now);
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("studio", "studio-fp", RemoteStatus::Available)]),
        now,
    );
    owes(
        &mut model,
        parent,
        remote_subagent_approval(subagent, "studio", "studio-fp"),
        now,
    );

    let changes = lifecycle(&mut model, ManagedEvent::Remotes(Vec::new()), now);

    let retargeted = NotificationCall {
        session: local_ref(parent),
        title: "Parent work".to_owned(),
        workspace: workspace("repo"),
        kind: NotificationKind::NeedsReader {
            intervention: InterventionKind::Approval,
            target: local_ref(parent),
            by_subagent: true,
        },
    };
    assert_eq!(changes, vec![NotificationChange::raise(retargeted)]);
}

#[test]
fn a_remote_going_quiet_hands_the_call_to_what_else_the_tree_still_owes() {
    let now = start();
    let (parent, remote_subagent, local_subagent) =
        (SessionId::new(), SessionId::new(), SessionId::new());
    let mut model = connected_model(vec![summary(parent, "Parent work", "repo")], now);
    lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![remote("studio", "studio-fp", RemoteStatus::Available)]),
        now,
    );
    let mut inputs = remote_subagent_approval(remote_subagent, "studio", "studio-fp");
    inputs.subagent_interventions.push(SubagentInterventions {
        session_id: local_subagent,
        via_session_id: local_subagent,
        revision: SessionRevision(1),
        pending_questionnaires: vec![QuestionnaireId::new()],
        submitting_questionnaires: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        origin: None,
        origin_fingerprint: None,
        via_origin: None,
    });
    owes(&mut model, parent, inputs, now);

    let changes = catalog(
        &mut model,
        Origin::Remote("studio".to_owned()),
        ManagedEvent::Recovering(recovering(1)),
        now,
    );

    assert_eq!(
        changes,
        vec![NotificationChange::raise(NotificationCall {
            session: local_ref(parent),
            title: "Parent work".to_owned(),
            workspace: workspace("repo"),
            kind: NotificationKind::NeedsReader {
                intervention: InterventionKind::Questionnaire,
                target: local_ref(local_subagent),
                by_subagent: true,
            },
        })]
    );
}

/// A model holding one Working Session whose Turn was heard to complete, and
/// whose hold elapsed before anything said whether it is still Working.
fn finished_before_heard_to_go_idle(now: Instant) -> (ClientModel, SessionSummary) {
    let mut listed = summary(SessionId::new(), "Finishing", "app");
    listed.session.working_since = Some(SessionTimestamp(10));
    let mut model = connected_model(vec![listed.clone()], now);
    listed.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Completed,
        settled_at: Some(SessionTimestamp(20)),
    });
    lifecycle(
        &mut model,
        ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
            session_id: listed.session.id,
            inputs: listed.standing_inputs.clone(),
        }),
        now,
    );
    assert!(
        flush(&mut model, now + HOLD).is_empty(),
        "a Subagent may be at work"
    );
    assert!(
        model.next_notification_deadline().is_none(),
        "it waits on what is heard, not on a moment"
    );
    (model, listed)
}

fn goes_idle(id: SessionId) -> ManagedEvent {
    ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
        session_id: id,
        working_since: None,
    })
}

#[test]
fn finished_is_raised_though_its_session_is_heard_to_go_idle_after_the_hold() {
    let now = start();
    let late = now + HOLD * 3;

    // Heard from the event itself.
    let (mut model, listed) = finished_before_heard_to_go_idle(now);
    let id = listed.session.id;
    let raised = vec![NotificationChange::raise(NotificationCall {
        session: local_ref(id),
        title: "Finishing".to_owned(),
        workspace: workspace("app"),
        kind: NotificationKind::Finished,
    })];
    assert!(lifecycle(&mut model, goes_idle(id), late).is_empty());
    assert_eq!(model.next_notification_deadline(), Some(late + HOLD));
    assert_eq!(flush(&mut model, late + HOLD), raised);
    assert!(model.next_notification_deadline().is_none());

    // Heard from the listing first.
    let (mut model, mut listed) = finished_before_heard_to_go_idle(now);
    let id = listed.session.id;
    listed.session.working_since = None;
    assert!(deliver_all_listings(&mut model, &[(Origin::Local, vec![listed])], late).is_empty());
    assert_eq!(model.next_notification_deadline(), Some(late + HOLD));
    assert!(lifecycle(&mut model, goes_idle(id), late).is_empty());
    let calls = flush(&mut model, late + HOLD);
    assert!(
        matches!(
            &calls[..],
            [NotificationChange::Raise(call)] if call.session == local_ref(id)
        ),
        "raised once: {calls:?}"
    );
}

#[test]
fn finished_waiting_past_its_hold_is_dropped_by_what_says_the_session_goes_on() {
    let now = start();
    let late = now + HOLD * 3;

    // A listing says a Subagent is at work.
    let (mut model, listed) = finished_before_heard_to_go_idle(now);
    let id = listed.session.id;
    assert!(deliver_all_listings(&mut model, &[(Origin::Local, vec![listed])], late).is_empty());
    assert!(lifecycle(&mut model, goes_idle(id), late).is_empty());
    assert!(model.next_notification_deadline().is_none());

    // The Session goes idle into Monitoring.
    let (mut model, listed) = finished_before_heard_to_go_idle(now);
    let id = listed.session.id;
    assert!(lifecycle(&mut model, goes_idle(id), late).is_empty());
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionMonitoringChanged(SessionMonitoringChanged {
                session_id: id,
                monitoring_since: Some(SessionTimestamp(20)),
            }),
            late,
        )
        .is_empty()
    );
    assert!(model.next_notification_deadline().is_none());
    assert!(flush(&mut model, late + HOLD).is_empty());

    // A newer Turn settles, interrupted.
    let (mut model, mut listed) = finished_before_heard_to_go_idle(now);
    let id = listed.session.id;
    listed.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Interrupted,
        settled_at: Some(SessionTimestamp(30)),
    });
    assert!(
        lifecycle(
            &mut model,
            ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged {
                session_id: id,
                inputs: listed.standing_inputs,
            }),
            late,
        )
        .is_empty()
    );
    assert!(lifecycle(&mut model, goes_idle(id), late).is_empty());
    assert!(model.next_notification_deadline().is_none());
}
