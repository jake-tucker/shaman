use std::path::PathBuf;
use std::time::Duration;

use rune::Runtime;
use shaman_client_model::client::ClientModel;
use shaman_client_model::entrance::ClientEvent;
use shaman_client_model::listing::{SessionListRequest, SessionListSurface};
use shaman_client_model::notifications::{InterventionKind, NotificationCall, NotificationKind};
use shaman_client_runtime::{Replies, RuntimeEvent, RuntimeRequest};
use shaman_managed_client::channel::Channel;
use shaman_managed_client::{ManagedEvent, RecoveryStatus};
use shaman_protocol::{
    ApprovalId, LatestTurnStatus, NotificationEvents, Outlook, PathStyle, QuestionnaireId,
    RemoteStatus, Session, SessionDeleted, SessionId, SessionListItem, SessionMonitoringChanged,
    SessionReference, SessionRevision, SessionStandingInputs, SessionStandingInputsChanged,
    SessionTimestamp, SubagentInterventions, TurnStatus, Workspace, WorkspacePaths,
};

use super::*;
use crate::fixtures;
use crate::os::{NotificationPress, NotificationRecord, Recorded, RecordingNotifications};
use crate::run::{Ask, Desktop};
use crate::testing::{
    NOW, Opened, Opening, absolute_root, asked, hand, land, running, server, settings_as,
};
use crate::window::Window;

/// Drains replies, returning every `Notification`-surface `ListSessions` request alongside the last `Wants`.
fn drain_notification_listings(
    replies: &mut Replies<Desktop>,
) -> (
    Vec<SessionListRequest>,
    Option<shaman_client_runtime::Wants>,
) {
    let mut requests = Vec::new();
    let mut last_wants = None;
    while let Some(reply) = replies.ready() {
        if reply.wants.is_some() {
            last_wants = reply.wants;
        }
        for ask in reply.asks {
            match ask {
                Ask::Runtime(RuntimeRequest::ListSessions(request))
                    if request.surface() == SessionListSurface::Notifications =>
                {
                    requests.push(request);
                }
                Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins {
                    requests: batch, ..
                }) => {
                    for request in batch {
                        if request.surface() == SessionListSurface::Notifications {
                            requests.push(request);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    (requests, last_wants)
}

/// Opens a headless window attached to a local Server with a zero-delay outcome hold so tests never wait on
/// production-scale timers, and answers the initial notification baseline listing with `initial`.
fn attached_window(initial: Vec<SessionListItem>) -> (Runtime<Window>, Replies<Desktop>, Recorded) {
    let Opened {
        mut rt, recorded, ..
    } = Opening::new().open();
    rt.update(|window, _| {
        window
            .model
            .set_notification_hold_delay(Duration::from_millis(0));
    });
    let mut replies = running(&mut rt);
    let (requests, _) = drain_notification_listings(&mut replies);
    let local_request = requests
        .into_iter()
        .find(|request| *request.outlook() == Outlook::Local)
        .expect("initial local Notifications listing requested on connect");
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request: local_request,
            sessions: initial,
        },
    );
    let _ = asked(&mut replies);
    (rt, replies, recorded)
}

fn session_in(name: &str) -> Session {
    let mut session = fixtures::session();
    session.workspace = Workspace::directory(absolute_root().join(name));
    session
}

fn standing_event(session_id: SessionId, inputs: SessionStandingInputs) -> ManagedEvent {
    ManagedEvent::SessionStandingInputsChanged(SessionStandingInputsChanged { session_id, inputs })
}

fn subagent_intervention(
    session_id: SessionId,
    approvals: Vec<ApprovalId>,
    questionnaires: Vec<QuestionnaireId>,
) -> SubagentInterventions {
    SubagentInterventions {
        session_id,
        via_session_id: session_id,
        revision: SessionRevision(1),
        pending_approvals: approvals,
        submitting_approvals: Vec::new(),
        pending_questionnaires: questionnaires,
        submitting_questionnaires: Vec::new(),
        origin: None,
        origin_fingerprint: None,
        via_origin: None,
    }
}

fn settled_turn(status: TurnStatus, at: u64) -> LatestTurnStatus {
    LatestTurnStatus {
        status,
        settled_at: Some(SessionTimestamp(at)),
    }
}

#[test]
fn all_six_notification_bodies_and_second_line_words() {
    let local_id = SessionId::new();
    let subagent_id = SessionId::new();
    let local_ref = SessionReference::new(Outlook::Local, local_id);
    let subagent_ref = SessionReference::new(Outlook::Local, subagent_id);
    let workspace = Workspace::directory(absolute_root().join("shaman"));

    let mut model = ClientModel::new(workspace.clone());
    let sidekick_dir = absolute_root().join("sidekick-data");
    let local_paths = WorkspacePaths::default().with_sidekick_workspace(&sidekick_dir);
    let _ = model.apply(ClientEvent::Lifecycle {
        event: Box::new(ManagedEvent::Connected(
            shaman_protocol::Health::new(
                shaman_protocol::ServerIdentity {
                    instance_id: uuid::Uuid::nil(),
                    pid: 1,
                    protocol_version: shaman_protocol::PROTOCOL_VERSION,
                    build_identity: "test".to_owned(),
                },
                shaman_protocol::LifecycleState::Ready,
            )
            .with_workspace_paths(local_paths),
        )),
        moment: std::time::Instant::now(),
    });

    let cases = [
        (
            NotificationKind::NeedsReader {
                intervention: InterventionKind::Approval,
                target: local_ref.clone(),
                by_subagent: false,
            },
            "Needs approval\nshaman",
        ),
        (
            NotificationKind::NeedsReader {
                intervention: InterventionKind::Questionnaire,
                target: local_ref.clone(),
                by_subagent: false,
            },
            "Has a question\nshaman",
        ),
        (
            NotificationKind::NeedsReader {
                intervention: InterventionKind::Approval,
                target: subagent_ref.clone(),
                by_subagent: true,
            },
            "A subagent needs approval\nshaman",
        ),
        (
            NotificationKind::NeedsReader {
                intervention: InterventionKind::Questionnaire,
                target: subagent_ref.clone(),
                by_subagent: true,
            },
            "A subagent has a question\nshaman",
        ),
        (NotificationKind::Failed, "Failed\nshaman"),
        (NotificationKind::Finished, "Finished\nshaman"),
    ];
    for (kind, expected_body) in cases {
        let call = NotificationCall {
            session: local_ref.clone(),
            title: "Fix notifications".to_owned(),
            workspace: workspace.clone(),
            kind,
        };
        let place = format_place(model.checkouts_and_paths(), &call);
        let os = format_notification(&call, &place);
        assert_eq!(os.id, notification_id(&local_ref));
        assert_eq!(os.title, "Fix notifications");
        assert_eq!(os.body, expected_body);
    }

    // Sidekick workspace names itself "Sidekick".
    let sidekick_call = NotificationCall {
        session: local_ref.clone(),
        title: "Daily check".to_owned(),
        workspace: Workspace::directory(sidekick_dir),
        kind: NotificationKind::Finished,
    };
    assert_eq!(
        format_place(model.checkouts_and_paths(), &sidekick_call),
        "Sidekick"
    );
    assert_eq!(
        format_notification(
            &sidekick_call,
            &format_place(model.checkouts_and_paths(), &sidekick_call),
        )
        .body,
        "Finished\nSidekick"
    );

    // Remote Session precedes its Workspace name with "<remote> › ".
    let studio = Outlook::Remote("studio".to_owned());
    let remote_ref = SessionReference::new(studio.clone(), SessionId::new());
    let remote_call = NotificationCall {
        session: remote_ref.clone(),
        title: "Build release".to_owned(),
        workspace: Workspace::directory(PathBuf::from("/srv/work/shaman")),
        kind: NotificationKind::Failed,
    };
    let remote_place = format_place(model.checkouts_and_paths(), &remote_call);
    assert_eq!(remote_place, "studio › shaman");
    assert_eq!(
        format_notification(&remote_call, &remote_place).body,
        "Failed\nstudio › shaman"
    );

    // Cross-OS Windows Remote path uses the Remote's Windows path syntax.
    let winbox = Outlook::Remote("winbox".to_owned());
    let _ = model.apply(ClientEvent::Catalog {
        origin: winbox.clone(),
        event: Box::new(ManagedEvent::Connected(
            shaman_protocol::Health::new(
                shaman_protocol::ServerIdentity {
                    instance_id: uuid::Uuid::nil(),
                    pid: 2,
                    protocol_version: shaman_protocol::PROTOCOL_VERSION,
                    build_identity: "test".to_owned(),
                },
                shaman_protocol::LifecycleState::Ready,
            )
            .with_workspace_paths(WorkspacePaths {
                style: PathStyle::Windows,
                home: Some(r"C:\Users\dev".to_owned()),
                sidekick_workspace: None,
            }),
        )),
        moment: std::time::Instant::now(),
    });
    let win_call = NotificationCall {
        session: SessionReference::new(winbox, SessionId::new()),
        title: "Port runner".to_owned(),
        workspace: Workspace::directory(PathBuf::from(r"C:\work\api")),
        kind: NotificationKind::Finished,
    };
    assert_eq!(
        format_place(model.checkouts_and_paths(), &win_call),
        "winbox › api"
    );
}

#[test]
fn replacement_and_withdrawals_through_window_and_recording_stand_in() {
    let alpha = session_in("shaman");
    let beta = session_in("docs");
    let alpha_ref = SessionReference::new(Outlook::Local, alpha.id);
    let beta_ref = SessionReference::new(Outlook::Local, beta.id);

    let (mut rt, mut replies, recorded) = attached_window(vec![
        fixtures::listed_at(&alpha, "Alpha work", SessionTimestamp(NOW)),
        fixtures::listed_at(&beta, "Beta work", SessionTimestamp(NOW)),
    ]);

    // Initial baseline raises nothing.
    assert!(recorded.notifications.standing().is_empty());

    // 1. Alpha needs approval -> raises immediately with exact words.
    let mut inputs = SessionStandingInputs {
        pending_approvals: vec![ApprovalId::new()],
        ..SessionStandingInputs::default()
    };
    land(&mut rt, server(standing_event(alpha.id, inputs.clone())));
    assert_eq!(
        recorded.notifications.standing(),
        [OsNotification {
            id: notification_id(&alpha_ref),
            title: "Alpha work".to_owned(),
            body: "Needs approval\nshaman".to_owned(),
        }]
    );

    // 2. A second Intervention arriving while one is already owed does not re-post.
    recorded.notifications.clear_events();
    inputs.pending_questionnaires.push(QuestionnaireId::new());
    land(&mut rt, server(standing_event(alpha.id, inputs.clone())));
    assert!(recorded.notifications.events().is_empty());

    // 3. Answering both Interventions withdraws the standing Notification.
    inputs.pending_approvals.clear();
    inputs.pending_questionnaires.clear();
    land(&mut rt, server(standing_event(alpha.id, inputs.clone())));
    assert!(recorded.notifications.standing().is_empty());
    assert_eq!(
        recorded.notifications.events(),
        [NotificationRecord::Removed(vec![notification_id(
            &alpha_ref
        )])]
    );

    // 4. Failed Turn raises after hold; then a new Approval replaces it under the SAME id.
    inputs.latest_turn = Some(settled_turn(TurnStatus::Failed, NOW + 10));
    land(&mut rt, server(standing_event(alpha.id, inputs.clone())));
    let (_, wants) = drain_notification_listings(&mut replies);
    assert!(
        wants.and_then(|w| w.notification_hold).is_some(),
        "outcome hold deadline is exported through Wants"
    );
    assert!(
        recorded.notifications.standing().is_empty(),
        "Failed waits for NotificationHoldElapsed before raising"
    );
    hand(&mut rt, RuntimeEvent::NotificationHoldElapsed);
    assert_eq!(
        recorded.notifications.standing(),
        [OsNotification {
            id: notification_id(&alpha_ref),
            title: "Alpha work".to_owned(),
            body: "Failed\nshaman".to_owned(),
        }]
    );

    inputs.pending_approvals.push(ApprovalId::new());
    land(&mut rt, server(standing_event(alpha.id, inputs.clone())));
    assert_eq!(
        recorded.notifications.standing(),
        [OsNotification {
            id: notification_id(&alpha_ref),
            title: "Alpha work".to_owned(),
            body: "Needs approval\nshaman".to_owned(),
        }],
        "newer Notification replaces older under the same Session id"
    );

    // 5. Another Client Viewing alpha withdraws it.
    inputs.pending_approvals.clear();
    inputs.viewed_at = Some(SessionTimestamp(NOW + 20));
    land(&mut rt, server(standing_event(alpha.id, inputs)));
    assert!(recorded.notifications.standing().is_empty());

    // 6. Deleting beta withdraws beta's standing Notification.
    land(
        &mut rt,
        server(standing_event(
            beta.id,
            SessionStandingInputs {
                pending_questionnaires: vec![QuestionnaireId::new()],
                ..SessionStandingInputs::default()
            },
        )),
    );
    assert_eq!(recorded.notifications.standing().len(), 1);
    assert_eq!(
        recorded.notifications.standing()[0].body,
        "Has a question\ndocs"
    );
    land(
        &mut rt,
        server(ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: beta.id,
        })),
    );
    assert!(recorded.notifications.standing().is_empty());

    // 7. Quitting the app (`withdraw_all` / `WithdrawOnDrop`) withdraws every standing Notification.
    let alpha_again = SessionStandingInputs {
        pending_approvals: vec![ApprovalId::new()],
        ..SessionStandingInputs::default()
    };
    land(&mut rt, server(standing_event(alpha.id, alpha_again)));
    assert_eq!(recorded.notifications.standing().len(), 1);
    {
        let _guard = rt.state.services.notifications.withdraw_on_drop();
    }
    assert!(
        recorded.notifications.standing().is_empty(),
        "dropping the quit guard withdraws every standing Notification"
    );
    let _ = beta_ref;
}

#[test]
fn notifications_events_setting_all_attention_and_none() {
    let approval_session = session_in("shaman");
    let failed_session = session_in("shaman");
    let finished_session = session_in("shaman");

    let (mut rt, mut replies, recorded) = attached_window(vec![
        fixtures::listed_at(&approval_session, "Approval task", SessionTimestamp(NOW)),
        fixtures::listed_at(&failed_session, "Failed task", SessionTimestamp(NOW)),
        fixtures::listed_at(&finished_session, "Finished task", SessionTimestamp(NOW)),
    ]);

    // Default `all` raises all three.
    land(
        &mut rt,
        server(standing_event(
            approval_session.id,
            SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                ..SessionStandingInputs::default()
            },
        )),
    );
    land(
        &mut rt,
        server(standing_event(
            failed_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Failed, NOW + 10)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    land(
        &mut rt,
        server(standing_event(
            finished_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 10)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    let _ = asked(&mut replies);
    hand(&mut rt, RuntimeEvent::NotificationHoldElapsed);
    assert_eq!(recorded.notifications.standing().len(), 3);

    // Turning to `attention` withdraws each "Finished" and keeps Approval + Failed.
    land(
        &mut rt,
        settings_as(|settings| settings.notifications.events = NotificationEvents::Attention),
    );
    let standing = recorded.notifications.standing();
    assert_eq!(standing.len(), 2);
    assert!(
        standing
            .iter()
            .all(|item| !item.body.starts_with("Finished")),
        "Finished was withdrawn under attention: {standing:?}"
    );

    // A new Finished under `attention` does not raise.
    land(
        &mut rt,
        server(standing_event(
            finished_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 20)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    hand(&mut rt, RuntimeEvent::NotificationHoldElapsed);
    assert_eq!(recorded.notifications.standing().len(), 2);

    // Turning to `none` withdraws every standing Notification.
    land(
        &mut rt,
        settings_as(|settings| settings.notifications.events = NotificationEvents::None),
    );
    assert!(recorded.notifications.standing().is_empty());

    // Under `none`, nothing raises.
    land(
        &mut rt,
        server(standing_event(
            failed_session.id,
            SessionStandingInputs {
                pending_questionnaires: vec![QuestionnaireId::new()],
                ..SessionStandingInputs::default()
            },
        )),
    );
    assert!(recorded.notifications.standing().is_empty());
}

#[test]
fn focus_and_attention_rules_through_rune_on_focus() {
    let open_session = session_in("shaman");
    let other_session = session_in("shaman");
    let subagent_id = SessionId::new();
    let open_ref = SessionReference::new(Outlook::Local, open_session.id);

    let (mut rt, mut replies, recorded) = attached_window(vec![
        fixtures::listed_at(&open_session, "Open session", SessionTimestamp(NOW)),
        fixtures::listed_at(&other_session, "Other session", SessionTimestamp(NOW)),
    ]);

    // Open `open_session` while window is focused.
    let snapshot = fixtures::snapshot(&open_session, "Open session");
    rt.update(move |window, _| fixtures::open(window, snapshot));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Focused window: open Session settling raises NOTHING.
    land(
        &mut rt,
        server(standing_event(
            open_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 10)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    hand(&mut rt, RuntimeEvent::NotificationHoldElapsed);
    assert!(recorded.notifications.standing().is_empty());

    // Focused window: a Subagent's Intervention beneath the open parent Session STILL raises!
    land(
        &mut rt,
        server(standing_event(
            open_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 10)),
                subagent_interventions: vec![subagent_intervention(
                    subagent_id,
                    vec![ApprovalId::new()],
                    Vec::new(),
                )],
                ..SessionStandingInputs::default()
            },
        )),
    );
    assert_eq!(
        recorded.notifications.standing(),
        [OsNotification {
            id: notification_id(&open_ref),
            title: "Open session".to_owned(),
            body: "A subagent needs approval\nshaman".to_owned(),
        }]
    );

    // Clear Subagent intervention (with a newer revision, as the Server reports).
    let mut cleared_subagent = subagent_intervention(subagent_id, Vec::new(), Vec::new());
    cleared_subagent.revision = SessionRevision(2);
    land(
        &mut rt,
        server(standing_event(
            open_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 10)),
                subagent_interventions: vec![cleared_subagent],
                ..SessionStandingInputs::default()
            },
        )),
    );
    assert!(recorded.notifications.standing().is_empty());

    // Unfocus the window via Rune's `window_focus(false)` -> `App::on_focus` -> `AttentionChanged(false)`.
    rt.window_focus(false);
    rt.frame(0.0);
    assert!(!rt.state.model.notifications().has_attention());

    // Unfocused: open Session raises like any other, AND another Session raises too.
    land(
        &mut rt,
        server(standing_event(
            open_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 20)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    land(
        &mut rt,
        server(standing_event(
            other_session.id,
            SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                ..SessionStandingInputs::default()
            },
        )),
    );
    hand(&mut rt, RuntimeEvent::NotificationHoldElapsed);
    assert_eq!(recorded.notifications.standing().len(), 2);
    assert!(
        recorded
            .notifications
            .standing_by_id(&notification_id(&open_ref))
            .is_some()
    );

    // Regaining focus via `window_focus(true)` withdraws the open Session's Notification and leaves the other standing.
    rt.window_focus(true);
    rt.frame(0.0);
    assert!(rt.state.model.notifications().has_attention());
    assert!(
        recorded
            .notifications
            .standing_by_id(&notification_id(&open_ref))
            .is_none(),
        "regaining focus withdraws the open Session's Notification"
    );
    assert_eq!(
        recorded.notifications.standing().len(),
        1,
        "other Session's Notification stays standing"
    );
}

#[test]
fn monitoring_suppresses_finished_but_not_failed_and_viewed_during_hold_suppresses_outcome() {
    let monitored = session_in("shaman");
    let viewed = session_in("shaman");
    let (mut rt, _replies, recorded) = attached_window(vec![
        fixtures::listed_at(&monitored, "Watched work", SessionTimestamp(NOW)),
        fixtures::listed_at(&viewed, "Viewed elsewhere", SessionTimestamp(NOW)),
    ]);

    // Turn finishes while Monitoring -> no "Finished".
    land(
        &mut rt,
        server(ManagedEvent::SessionMonitoringChanged(
            SessionMonitoringChanged {
                session_id: monitored.id,
                monitoring_since: Some(SessionTimestamp(NOW + 5)),
            },
        )),
    );
    land(
        &mut rt,
        server(standing_event(
            monitored.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 10)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    hand(&mut rt, RuntimeEvent::NotificationHoldElapsed);
    assert!(recorded.notifications.standing().is_empty());

    // Turn fails while Monitoring -> "Failed" still raises!
    land(
        &mut rt,
        server(standing_event(
            monitored.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Failed, NOW + 15)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    hand(&mut rt, RuntimeEvent::NotificationHoldElapsed);
    assert_eq!(recorded.notifications.standing().len(), 1);
    assert_eq!(recorded.notifications.standing()[0].body, "Failed\nshaman");

    // Viewed during hold suppresses outcome.
    land(
        &mut rt,
        server(standing_event(
            viewed.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 20)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    land(
        &mut rt,
        server(standing_event(
            viewed.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 20)),
                viewed_at: Some(SessionTimestamp(NOW + 21)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    hand(&mut rt, RuntimeEvent::NotificationHoldElapsed);
    assert_eq!(
        recorded.notifications.standing().len(),
        1,
        "Viewed during hold suppressed Finished"
    );
}

#[test]
fn paired_remotes_are_always_held_and_raise_under_local_outlook_and_rename() {
    let (mut rt, mut replies, recorded) = attached_window(Vec::new());
    assert!(
        rt.state
            .model
            .notifications()
            .holds_paired_remote_catalogs(),
        "desktop always holds every paired Remote's catalog"
    );

    // Pair two Remotes while Outlook stays Local and Sidebar stays in a local scope.
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![
            fixtures::remote("studio", "aa", RemoteStatus::Available),
            fixtures::remote("revoked", "bb", RemoteStatus::Revoked),
        ])),
    );
    let studio = Outlook::Remote("studio".to_owned());
    let revoked = Outlook::Remote("revoked".to_owned());
    assert!(rt.state.catalog_origins().contains(&studio));
    assert!(!rt.state.catalog_origins().contains(&revoked));

    let (requests, _) = drain_notification_listings(&mut replies);
    let studio_req = requests
        .into_iter()
        .find(|req| *req.outlook() == studio)
        .expect("initial Notifications listing asked for paired Remote");

    let remote_session = session_in("backend");
    let remote_ref = SessionReference::new(studio.clone(), remote_session.id);
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request: studio_req,
            sessions: vec![fixtures::listed_at(
                &remote_session,
                "Deploy check",
                SessionTimestamp(NOW),
            )],
        },
    );
    assert!(recorded.notifications.standing().is_empty());

    // Live catalog event on `studio` raises even while Outlook is `Local`.
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: standing_event(
                remote_session.id,
                SessionStandingInputs {
                    pending_approvals: vec![ApprovalId::new()],
                    ..SessionStandingInputs::default()
                },
            ),
        },
    );
    assert_eq!(
        recorded.notifications.standing(),
        [OsNotification {
            id: notification_id(&remote_ref),
            title: "Deploy check".to_owned(),
            body: "Needs approval\nstudio › backend".to_owned(),
        }]
    );

    // Renaming `studio` -> `desk` withdraws old id and raises new id with `"desk › backend"`.
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "desk",
            "aa",
            RemoteStatus::Available,
        )])),
    );
    let desk = Outlook::Remote("desk".to_owned());
    let desk_ref = SessionReference::new(desk.clone(), remote_session.id);
    assert_eq!(
        recorded.notifications.standing(),
        [OsNotification {
            id: notification_id(&desk_ref),
            title: "Deploy check".to_owned(),
            body: "Needs approval\ndesk › backend".to_owned(),
        }]
    );

    // Revoking `desk` withdraws its standing Notification.
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "desk",
            "aa",
            RemoteStatus::Revoked,
        )])),
    );
    assert!(recorded.notifications.standing().is_empty());
}

#[test]
fn press_opens_subagent_or_top_level_turns_remote_outlook_closes_overlays_and_ignores_withdrawn() {
    let parent = session_in("shaman");
    let other = session_in("shaman");
    let subagent_id = SessionId::new();
    let parent_ref = SessionReference::new(Outlook::Local, parent.id);
    let subagent_ref = SessionReference::new(Outlook::Local, subagent_id);
    let other_ref = SessionReference::new(Outlook::Local, other.id);

    let (mut rt, mut replies, recorded) = attached_window(vec![
        fixtures::listed_at(&parent, "Parent session", SessionTimestamp(NOW)),
        fixtures::listed_at(&other, "Other session", SessionTimestamp(NOW)),
    ]);

    // Open `other` and open a Diff Sheet, Workspace Picker, Subagent Picker, non-busy Restart dialog, and Sidebar menu.
    let mut snap = fixtures::snapshot(&other, "Other session");
    let turn = fixtures::turn(TurnStatus::Completed);
    let edit_id = fixtures::act(&mut snap, fixtures::edit(turn.id, "src/lib.rs"));
    snap.turns.push(turn);
    rt.update(move |window, _| {
        fixtures::open(window, snap);
        fixtures::deliver_edit_diff(window, edit_id, "src/lib.rs");
        window.open_diff_sheet(edit_id);
        window.open_workspace_picker();
        window.sidebar.choosing_scope = true;
        window.open_restart_dialog();
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Raise a Subagent Questionnaire under `parent`.
    land(
        &mut rt,
        server(standing_event(
            parent.id,
            SessionStandingInputs {
                subagent_interventions: vec![subagent_intervention(
                    subagent_id,
                    Vec::new(),
                    vec![QuestionnaireId::new()],
                )],
                ..SessionStandingInputs::default()
            },
        )),
    );
    let parent_notif_id = notification_id(&parent_ref);
    assert_eq!(
        recorded
            .notifications
            .standing_by_id(&parent_notif_id)
            .unwrap()
            .body,
        "A subagent has a question\nshaman"
    );

    // Press the Notification (with a Linux activation token) -> brings window forward, closes every overlay, and opens
    // the Subagent's own Session via `Attach` (NOT `ViewAndAttach`).
    let press_id = parent_notif_id.clone();
    rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id: press_id,
            activation_token: Some("xdg-token-42".to_owned()),
        });
    });
    rt.frame(0.0);
    assert_eq!(*recorded.brought_forward.borrow(), 1);
    assert_eq!(
        recorded.activation_tokens.borrow().as_slice(),
        [Some("xdg-token-42".to_owned())]
    );
    assert!(rt.state.model.diff_sheet().is_none());
    assert!(!rt.state.has_picker_open());
    assert!(!rt.state.restart_dialog_open());
    assert!(!rt.state.sidebar.choosing_scope);
    assert_eq!(rt.state.model.open().route(), Some(&subagent_ref));
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::Attach(reference)) if *reference == subagent_ref
        )),
        "Subagent Notification opens via Attach, not ViewAndAttach: {asks:?}"
    );
    assert!(
        !asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(reference)) if *reference == subagent_ref
        )),
        "Subagent Notification never sends ViewAndAttach: {asks:?}"
    );
    // Opening the Subagent while focused withdrew the standing Notification.
    assert!(recorded.notifications.standing().is_empty());

    // A press that races a withdrawal opens NOTHING.
    let stale_id = parent_notif_id.clone();
    rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id: stale_id,
            activation_token: None,
        });
    });
    rt.frame(0.0);
    assert_eq!(*recorded.brought_forward.borrow(), 1);
    assert_eq!(rt.state.model.open().route(), Some(&subagent_ref));
    assert!(asked(&mut replies).is_empty());

    // Pair a Remote `studio`, raise a Notification for a Remote Subagent, and press it: turns Outlook to `studio` and
    // opens the Remote Subagent!
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "aa",
            RemoteStatus::Available,
        )])),
    );
    let studio = Outlook::Remote("studio".to_owned());
    let (requests, _) = drain_notification_listings(&mut replies);
    let studio_req = requests
        .into_iter()
        .find(|req| *req.outlook() == studio)
        .expect("studio baseline requested");
    let remote_root = session_in("api");
    let remote_sub_id = SessionId::new();
    let remote_root_ref = SessionReference::new(studio.clone(), remote_root.id);
    let remote_sub_ref = SessionReference::new(studio.clone(), remote_sub_id);
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request: studio_req,
            sessions: vec![fixtures::listed_at(
                &remote_root,
                "Remote job",
                SessionTimestamp(NOW),
            )],
        },
    );
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: standing_event(
                remote_root.id,
                SessionStandingInputs {
                    subagent_interventions: vec![subagent_intervention(
                        remote_sub_id,
                        vec![ApprovalId::new()],
                        Vec::new(),
                    )],
                    ..SessionStandingInputs::default()
                },
            ),
        },
    );
    let _ = asked(&mut replies);
    let remote_notif_id = notification_id(&remote_root_ref);
    rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id: remote_notif_id,
            activation_token: None,
        });
    });
    rt.frame(0.0);
    assert_eq!(rt.state.model.outlook(), &studio);
    assert_eq!(rt.state.model.open().route(), Some(&remote_sub_ref));
    let asks = asked(&mut replies);
    assert!(asks.iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::TurnOutlook { catalog_origins })
            if catalog_origins.contains(&studio)
    )));
    assert!(asks.iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::Attach(reference)) if *reference == remote_sub_ref
    )));

    // Under the reconnect overlay, pressing a standing Notification ONLY brings the window forward.
    land(
        &mut rt,
        server(standing_event(
            other.id,
            SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                ..SessionStandingInputs::default()
            },
        )),
    );
    land(
        &mut rt,
        server(ManagedEvent::Recovering(RecoveryStatus {
            attempt: 1,
            retry_in: Duration::from_millis(50),
            unreachable: None,
        })),
    );
    hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));
    let _ = asked(&mut replies);
    let other_notif_id = notification_id(&other_ref);
    let before_forward = *recorded.brought_forward.borrow();
    rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id: other_notif_id,
            activation_token: None,
        });
    });
    rt.frame(0.0);
    assert_eq!(*recorded.brought_forward.borrow(), before_forward + 1);
    assert_eq!(
        rt.state.model.open().route(),
        Some(&remote_sub_ref),
        "reconnect overlay prevents switching Sessions on press"
    );
}

#[test]
fn platform_identities_and_linux_first_frame_deferral() {
    let release = Channel::new("release").unwrap();
    let debug = Channel::new("debug").unwrap();
    let custom = Channel::new("work").unwrap();
    let exe_dir = absolute_root().join("Shaman");
    let exe = exe_dir.join("shaman-desktop.exe");

    // Windows: per-Channel id and name, with `app-icon-256.png` beside the executable.
    assert_eq!(
        identity(Platform::Windows, &release, Some(&exe)),
        NotificationIdentity {
            id: "ai.shaman.desktop".to_owned(),
            name: "Shaman".to_owned(),
            icon: Some(exe_dir.join(WINDOWS_TOAST_ICON)),
        }
    );
    assert_eq!(
        identity(Platform::Windows, &debug, Some(&exe)),
        NotificationIdentity {
            id: "ai.shaman.desktop.debug".to_owned(),
            name: "Shaman · debug".to_owned(),
            icon: Some(exe_dir.join(WINDOWS_TOAST_ICON)),
        }
    );
    assert_eq!(
        identity(Platform::Windows, &custom, Some(&exe)),
        NotificationIdentity {
            id: "ai.shaman.desktop.work".to_owned(),
            name: "Shaman · work".to_owned(),
            icon: Some(exe_dir.join(WINDOWS_TOAST_ICON)),
        }
    );

    // Linux & macOS: no Windows IconUri.
    assert_eq!(
        identity(Platform::Linux, &release, Some(&exe)),
        NotificationIdentity {
            id: "ai.shaman.desktop".to_owned(),
            name: "Shaman".to_owned(),
            icon: None,
        }
    );
    assert_eq!(identity(Platform::Mac, &release, Some(&exe)).icon, None);

    // Linux deferral: zero OS calls before `mark_ready()`, then flushes only still-standing notifications.
    let (backend, recorded) = RecordingNotifications::new();
    let poster = NotificationPoster::new(Box::new(backend), true);
    let win_id = identity(Platform::Windows, &release, Some(&exe));
    poster.register(&win_id).unwrap();
    assert_eq!(recorded.registered(), [win_id]);
    let id_a = SessionReference::new(Outlook::Local, SessionId::new());
    let id_b = SessionReference::new(Outlook::Local, SessionId::new());
    let call_a = NotificationCall {
        session: id_a.clone(),
        title: "A".to_owned(),
        workspace: Workspace::directory(absolute_root().join("shaman")),
        kind: NotificationKind::Failed,
    };
    let call_b = NotificationCall {
        session: id_b.clone(),
        title: "B".to_owned(),
        workspace: Workspace::directory(absolute_root().join("shaman")),
        kind: NotificationKind::Finished,
    };

    poster.apply_changes(
        &[
            NotificationChange::raise(call_a),
            NotificationChange::raise(call_b),
            NotificationChange::Withdraw(id_a),
        ],
        |_| "shaman".to_owned(),
    );
    assert!(
        recorded.events().is_empty(),
        "no OS notification call is made before the first frame"
    );

    poster.mark_ready();
    assert_eq!(
        recorded.standing(),
        [OsNotification {
            id: notification_id(&id_b),
            title: "B".to_owned(),
            body: "Finished\nshaman".to_owned(),
        }]
    );
    assert_eq!(recorded.events().len(), 1);

    // Quitting withdraws B.
    assert_eq!(poster.withdraw_all(), 1);
    assert!(recorded.standing().is_empty());

    // A deferred poster that quits before `mark_ready()` never calls `remove`.
    let (backend2, recorded2) = RecordingNotifications::new();
    let poster2 = NotificationPoster::new(Box::new(backend2), true);
    poster2.apply_changes(
        &[NotificationChange::raise(NotificationCall {
            session: id_b,
            title: "B".to_owned(),
            workspace: Workspace::directory(absolute_root().join("shaman")),
            kind: NotificationKind::Finished,
        })],
        |_| "shaman".to_owned(),
    );
    assert_eq!(poster2.withdraw_all(), 0);
    assert!(recorded2.events().is_empty());
}

#[test]
fn two_models_sharing_one_poster_hold_one_notification_for_the_same_session() {
    let (backend, recorded) = RecordingNotifications::new();
    let poster = NotificationPoster::new(Box::new(backend), false);

    let session = session_in("shaman");
    let session_ref = SessionReference::new(Outlook::Local, session.id);

    let open_shared = || {
        let Opened { mut rt, .. } = Opening::new()
            .with_poster(poster.clone(), recorded.clone())
            .open();
        let mut replies = running(&mut rt);
        let (requests, _) = drain_notification_listings(&mut replies);
        let local_req = requests
            .into_iter()
            .find(|r| *r.outlook() == Outlook::Local)
            .unwrap();
        hand(
            &mut rt,
            RuntimeEvent::SessionsListed {
                request: local_req,
                sessions: vec![fixtures::listed_at(
                    &session,
                    "Shared session",
                    SessionTimestamp(NOW),
                )],
            },
        );
        (rt, replies)
    };

    let (mut rt_one, _r1) = open_shared();
    let (mut rt_two, _r2) = open_shared();

    let approval = standing_event(
        session.id,
        SessionStandingInputs {
            pending_approvals: vec![ApprovalId::new()],
            ..SessionStandingInputs::default()
        },
    );
    land(&mut rt_one, server(approval.clone()));
    land(&mut rt_two, server(approval));

    // Stand-in holds exactly ONE Notification and received only ONE post (no duplicate flicker).
    assert_eq!(
        recorded.standing(),
        [OsNotification {
            id: notification_id(&session_ref),
            title: "Shared session".to_owned(),
            body: "Needs approval\nshaman".to_owned(),
        }]
    );
    assert_eq!(recorded.events().len(), 1);
}

#[test]
fn fast_exit_hook_withdraws_every_standing_notification() {
    // Ensure `withdraw_for_fast_exit` matches the `fn()` signature `rune::fast_exit` requires.
    let _hook: fn() = withdraw_for_fast_exit;

    let (backend, recorded) = RecordingNotifications::new();
    let poster = NotificationPoster::new(Box::new(backend), false);
    let slot = FastExitSlot::new();
    slot.install(poster.clone());

    let first = SessionReference::new(Outlook::Local, SessionId::new());
    let second = SessionReference::new(Outlook::Remote("studio".to_owned()), SessionId::new());
    poster.apply_changes(
        &[
            NotificationChange::raise(NotificationCall {
                session: first.clone(),
                title: "First".to_owned(),
                workspace: Workspace::directory(absolute_root().join("shaman")),
                kind: NotificationKind::Failed,
            }),
            NotificationChange::raise(NotificationCall {
                session: second.clone(),
                title: "Second".to_owned(),
                workspace: Workspace::directory(absolute_root().join("api")),
                kind: NotificationKind::Finished,
            }),
        ],
        |_| "shaman".to_owned(),
    );
    assert_eq!(recorded.standing().len(), 2);

    // Invoking the fast-exit teardown withdraws every standing Notification before `_exit` / `TerminateProcess`.
    assert_eq!(slot.withdraw(), 2);
    assert!(recorded.standing().is_empty());
    // A second invocation (e.g., if `WithdrawOnDrop` also ran on an orderly exit) is a no-op.
    assert_eq!(slot.withdraw(), 0);
}

#[test]
fn focus_regain_before_notification_press_still_closes_standing_sheet_and_picker() {
    use shaman_client_model::keys::KeySurface;

    let open_session = session_in("shaman");
    let open_ref = SessionReference::new(Outlook::Local, open_session.id);
    let notif_id = notification_id(&open_ref);

    let (mut rt, mut replies, recorded) = attached_window(vec![fixtures::listed_at(
        &open_session,
        "Open session",
        SessionTimestamp(NOW),
    )]);

    // Open `open_session` with a Diff Sheet and Workspace Picker standing over it, then unfocus the window.
    let mut snap = fixtures::snapshot(&open_session, "Open session");
    let turn = fixtures::turn(TurnStatus::Completed);
    let edit_id = fixtures::act(&mut snap, fixtures::edit(turn.id, "src/lib.rs"));
    snap.turns.push(turn);
    rt.update(move |window, _| {
        fixtures::open(window, snap);
        fixtures::deliver_edit_diff(window, edit_id, "src/lib.rs");
        window.open_diff_sheet(edit_id);
        window.open_workspace_picker();
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    rt.window_focus(false);
    rt.frame(0.0);

    // The open Session finishes while unfocused -> Notification stands.
    land(
        &mut rt,
        server(standing_event(
            open_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 10)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    hand(&mut rt, RuntimeEvent::NotificationHoldElapsed);
    assert!(recorded.notifications.standing_by_id(&notif_id).is_some());

    // Simulate macOS delivering `windowDidBecomeKey` (`on_focus(true)`) BEFORE `didReceiveNotificationResponse`:
    // the OS notification is withdrawn on focus, yet the arriving press still closes the Diff Sheet & Picker and
    // reconciles keyboard focus cleanly back to the composer.
    rt.window_focus(true);
    rt.frame(0.0);
    assert!(recorded.notifications.standing().is_empty());
    assert!(rt.state.model.diff_sheet().is_some());
    assert!(rt.state.has_picker_open());

    let press_id = notif_id.clone();
    rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id: press_id,
            activation_token: None,
        });
    });
    rt.frame(0.0);
    assert_eq!(*recorded.brought_forward.borrow(), 1);
    assert!(rt.state.model.diff_sheet().is_none());
    assert!(!rt.state.has_picker_open());
    assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
    assert!(rt.state.composer.focused);

    // A second press after the focus-withdrawal cache was consumed is ignored (does not close newly opened sheets).
    rt.update(move |window, _| window.open_diff_sheet(edit_id));
    rt.frame(0.0);
    assert!(rt.state.model.diff_sheet().is_some());
    let press_id_again = notif_id.clone();
    rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id: press_id_again,
            activation_token: None,
        });
    });
    rt.frame(0.0);
    assert!(
        rt.state.model.diff_sheet().is_some(),
        "stale press after focus-withdrawal cache was consumed does nothing"
    );

    // An external withdrawal (e.g. Intervention answered) still prevents a racing press from closing sheets.
    rt.window_focus(false);
    rt.frame(0.0);
    land(
        &mut rt,
        server(standing_event(
            open_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 10)),
                pending_approvals: vec![ApprovalId::new()],
                ..SessionStandingInputs::default()
            },
        )),
    );
    assert!(recorded.notifications.standing_by_id(&notif_id).is_some());
    land(
        &mut rt,
        server(standing_event(
            open_session.id,
            SessionStandingInputs {
                latest_turn: Some(settled_turn(TurnStatus::Completed, NOW + 10)),
                ..SessionStandingInputs::default()
            },
        )),
    );
    assert!(recorded.notifications.standing().is_empty());
    rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id: notif_id,
            activation_token: None,
        });
    });
    rt.frame(0.0);
    assert!(
        rt.state.model.diff_sheet().is_some(),
        "press racing an external withdrawal does not touch sheets"
    );
}

#[test]
fn revoking_the_last_paired_remote_emits_empty_reconcile_catalog_origins() {
    let (mut rt, mut replies, recorded) = attached_window(Vec::new());
    let studio = Outlook::Remote("studio".to_owned());

    // Pair one Remote `studio` and establish its notification baseline.
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "aa",
            RemoteStatus::Available,
        )])),
    );
    assert!(rt.state.catalog_origins().contains(&studio));
    let (requests, _) = drain_notification_listings(&mut replies);
    let studio_req = requests
        .into_iter()
        .find(|req| *req.outlook() == studio)
        .expect("initial listing requested for studio");
    let remote_session = session_in("api");
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request: studio_req,
            sessions: vec![fixtures::listed_at(
                &remote_session,
                "Studio task",
                SessionTimestamp(NOW),
            )],
        },
    );
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: standing_event(
                remote_session.id,
                SessionStandingInputs {
                    pending_approvals: vec![ApprovalId::new()],
                    ..SessionStandingInputs::default()
                },
            ),
        },
    );
    assert_eq!(recorded.notifications.standing().len(), 1);
    let _ = asked(&mut replies);

    // Revoke the ONLY paired Remote (same name & fingerprint -> `RemotesChanged::is_empty()` is true):
    // `catalog_origins` shrinks from `{studio}` to `{}` so `ReconcileCatalogOrigins` MUST be emitted with an empty
    // set to close `studio`'s catalog stream, and `studio`'s standing Notification is withdrawn.
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "aa",
            RemoteStatus::Revoked,
        )])),
    );
    assert!(rt.state.catalog_origins().is_empty());
    assert!(recorded.notifications.standing().is_empty());
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ReconcileCatalogOrigins { catalog_origins, .. })
                if catalog_origins.is_empty()
        )),
        "revoking the last paired Remote must reconcile catalog origins to empty: {asks:?}"
    );
}

#[test]
fn pressing_notification_closes_command_palette_and_opens_target_session() {
    let current = session_in("shaman");
    let target = session_in("api");
    let current_ref = SessionReference::new(Outlook::Local, current.id);
    let target_ref = SessionReference::new(Outlook::Local, target.id);
    let (mut rt, mut replies, recorded) = attached_window(vec![
        fixtures::listed_at(&current, "Current work", SessionTimestamp(NOW)),
        fixtures::listed_at(&target, "API work", SessionTimestamp(NOW)),
    ]);

    rt.update(|window, _| window.open_session(current_ref.clone()));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: current_ref,
            snapshot: Box::new(fixtures::snapshot(&current, "Current work")),
        },
    );
    let _ = asked(&mut replies);

    // Raise a standing OS Notification for `target`.
    land(
        &mut rt,
        server(standing_event(
            target.id,
            SessionStandingInputs {
                pending_approvals: vec![ApprovalId::new()],
                ..SessionStandingInputs::default()
            },
        )),
    );
    let notif_id = notification_id(&target_ref);
    assert!(recorded.notifications.standing_by_id(&notif_id).is_some());

    // Open the Command Palette and type a query into it.
    rt.update(|window, _| {
        assert!(window.open_palette());
        window.palette.search = rune::TextEdit::new("settings");
        window.palette.search.focused = true;
        window.model.command_palette_mut().set_query("settings");
    });
    rt.frame(0.0);
    assert!(rt.state.model.command_palette().is_open());
    assert!(rt.state.palette.return_to.is_some());
    assert!(crate::testing::find(&rt, crate::palette::PALETTE_PANEL_KEY).is_some());

    // Pressing the OS Notification closes the Command Palette, resets its search & return target, and opens `target`.
    rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id: notif_id,
            activation_token: None,
        });
    });
    rt.frame(0.0);
    assert!(
        !rt.state.model.command_palette().is_open(),
        "OS Notification press must close the Command Palette"
    );
    assert!(rt.state.palette.return_to.is_none());
    assert!(rt.state.palette.search.text.is_empty());
    assert!(!rt.state.palette.search.focused);
    assert!(crate::testing::find(&rt, crate::palette::PALETTE_PANEL_KEY).is_none());
    assert_eq!(rt.state.model.open().route(), Some(&target_ref));
    assert!(
        rt.state.composer.focused,
        "composer must hold focus on the opened target Session after closing the palette"
    );
}

/// What `parent`'s Server says waits in its tree: an Approval its Subagent `subagent` asks for on the Remote it
/// names `origin`, keyed by `fingerprint`.
fn remote_subagent_approval(
    parent: SessionId,
    subagent: SessionId,
    origin: &str,
    fingerprint: &str,
) -> ManagedEvent {
    let mut intervention = subagent_intervention(subagent, vec![ApprovalId::new()], Vec::new());
    intervention.origin = Some(origin.to_owned());
    intervention.origin_fingerprint = Some(fingerprint.to_owned());
    intervention.via_origin = Some(origin.to_owned());
    standing_event(
        parent,
        SessionStandingInputs {
            subagent_interventions: vec![intervention],
            ..SessionStandingInputs::default()
        },
    )
}

fn press_notification(rt: &mut Runtime<Window>, id: String) {
    rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id,
            activation_token: None,
        });
    });
    rt.frame(0.0);
}

#[test]
fn a_remote_subagents_intervention_opens_it_inside_its_parents_tree_with_the_outlook_on_the_parents_origin()
 {
    let parent = session_in("shaman");
    let subagent = SessionId::new();
    let parent_ref = SessionReference::new(Outlook::Local, parent.id);
    let studio = Outlook::Remote("studio".to_owned());
    let subagent_ref = SessionReference::new(studio.clone(), subagent);
    let (mut rt, mut replies, recorded) = attached_window(vec![fixtures::listed_at(
        &parent,
        "Parent session",
        SessionTimestamp(NOW),
    )]);
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "studio-fp",
            RemoteStatus::Available,
        )])),
    );
    // The reader looks into studio, away from the parent's Origin.
    rt.update({
        let studio = studio.clone();
        move |window, _| window.turn_outlook(studio)
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    land(
        &mut rt,
        server(remote_subagent_approval(
            parent.id,
            subagent,
            "studio",
            "studio-fp",
        )),
    );
    let id = notification_id(&parent_ref);
    assert_eq!(
        recorded.notifications.standing_by_id(&id).unwrap().body,
        "A subagent needs approval\nshaman",
        "raised under the parent on this machine, never under studio"
    );

    press_notification(&mut rt, id);

    assert_eq!(
        rt.state.model.outlook(),
        &Outlook::Local,
        "the Outlook turns to the parent's Origin, not the subagent's"
    );
    assert_eq!(rt.state.model.open().route(), Some(&subagent_ref));
    assert_eq!(
        rt.state.model.subagent_tree_request(),
        Some(parent_ref),
        "the subagent opens inside its parent's tree"
    );
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::Attach(reference)) if *reference == subagent_ref
        )),
        "the subagent is attached where it lives: {asks:?}"
    );
}

#[test]
fn an_unpaired_remote_subagents_intervention_opens_its_parent() {
    let parent = session_in("shaman");
    let parent_ref = SessionReference::new(Outlook::Local, parent.id);
    let (mut rt, mut replies, recorded) = attached_window(vec![fixtures::listed_at(
        &parent,
        "Parent session",
        SessionTimestamp(NOW),
    )]);

    land(
        &mut rt,
        server(remote_subagent_approval(
            parent.id,
            SessionId::new(),
            "attic",
            "attic-fp",
        )),
    );
    let id = notification_id(&parent_ref);
    assert_eq!(
        recorded.notifications.standing_by_id(&id).unwrap().body,
        "A subagent needs approval\nshaman"
    );

    press_notification(&mut rt, id);

    assert_eq!(rt.state.model.outlook(), &Outlook::Local);
    assert_eq!(rt.state.model.open().route(), Some(&parent_ref));
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(reference)) if *reference == parent_ref
        )),
        "the parent opens as itself: {asks:?}"
    );
}

#[test]
fn a_remote_subagents_notification_is_withdrawn_while_its_remote_is_unreachable_and_retargeted_quietly_when_its_pairing_ends()
 {
    let parent = session_in("shaman");
    let subagent = SessionId::new();
    let parent_ref = SessionReference::new(Outlook::Local, parent.id);
    let studio = Outlook::Remote("studio".to_owned());
    let (mut rt, mut replies, recorded) = attached_window(vec![fixtures::listed_at(
        &parent,
        "Parent session",
        SessionTimestamp(NOW),
    )]);
    let paired = ManagedEvent::Remotes(vec![fixtures::remote(
        "studio",
        "studio-fp",
        RemoteStatus::Available,
    )]);
    land(&mut rt, server(paired));
    let raised = remote_subagent_approval(parent.id, subagent, "studio", "studio-fp");
    land(&mut rt, server(raised.clone()));
    let id = notification_id(&parent_ref);
    assert!(recorded.notifications.standing_by_id(&id).is_some());

    // studio stops answering: the Notification is withdrawn until it answers again.
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            }),
        },
    );
    assert!(
        recorded.notifications.standing_by_id(&id).is_none(),
        "withdrawn while studio does not answer"
    );
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: ManagedEvent::RemoteRecovered,
        },
    );
    assert!(
        recorded.notifications.standing_by_id(&id).is_some(),
        "raised again once studio answers"
    );
    let _ = asked(&mut replies);

    // The Pairing with studio ends: the call standing for its Subagent opens the parent instead, without alerting the
    // reader a second time.
    let posted_before = recorded.notifications.events().len();
    land(&mut rt, server(ManagedEvent::Remotes(Vec::new())));
    assert_eq!(
        recorded.notifications.events().len(),
        posted_before,
        "nothing is posted again for the same words"
    );
    assert!(recorded.notifications.standing_by_id(&id).is_some());
    press_notification(&mut rt, id);
    assert_eq!(rt.state.model.open().route(), Some(&parent_ref));
}
