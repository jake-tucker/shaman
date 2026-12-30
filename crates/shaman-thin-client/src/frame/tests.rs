//! The frame for each state an open Session's foot draws: the bar Working
//! and Monitoring, the composer steering, queuing and Unreachable, and the
//! Prompts queued and being sent, and the Intervention presented or waiting
//! behind "Review". A real Serving Server is read in `shaman-served-tests`'s `tests/thin_client/session.rs`.

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, Approval, ApprovalId, ApprovalOutcome, ApprovalSubject,
    Prompt, PromptOrder, SessionId, SessionStatus, SkillId, SkillInvocation, TextSpan,
    TranscriptItem, Turn, TurnStatus, WatchSummary, WorkspacePaths,
};

use shaman_client_model::remote_access::RemoteAccess;

use super::*;
use crate::tree::{SubagentName, fixtures::desk_and_lab};

pub(super) fn listed(origin: Option<&str>) -> Listed {
    Listed {
        remote: "desk".to_owned(),
        origin: origin.map(str::to_owned),
        access: RemoteAccess::new(origin.unwrap_or("the server"), None),
        paths: WorkspacePaths::default(),
        title: Some("Tidy the build".to_owned()),
        workspace: None,
        branch: None,
        providers: crate::providers::UNCATALOGUED.clone(),
        checkouts: Vec::new(),
    }
}

pub(super) fn snapshot() -> SessionSnapshot {
    shaman_client::testing::session_snapshot(SessionId::new(), 1)
}

pub(super) fn working() -> SessionSnapshot {
    let mut snapshot = snapshot();
    snapshot.session.status = SessionStatus::Active;
    snapshot.session.working_since = Some(SessionTimestamp(90_000));
    snapshot
}

pub(super) fn prompt(text: &str, delivery: PromptDelivery, order: u64) -> Prompt {
    Prompt {
        id: PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery,
        admission_order: PromptOrder(order),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    }
}

fn framed(snapshot: &SessionSnapshot, local: &Local, unreachable: bool) -> SessionFrame {
    frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed(None)),
        Some(snapshot),
        None,
        local,
        unreachable.then_some(Cut::Unreachable),
        &InTree::default(),
    )
}

#[test]
fn a_working_session_has_a_bar_saying_so_since_it_began_with_stop_and_a_composer_that_steers() {
    let frame = framed(&working(), &Local::default(), false);
    assert_eq!(
        frame.bar,
        Some(Bar {
            kind: BarKind::Working,
            words: "Working".to_owned(),
            since: Some(UNIX_EPOCH + Duration::from_secs(90)),
            watching: None,
            stop: Some("Stop".to_owned()),
            review: None,
        })
    );
    assert_eq!(
        frame.composer,
        Some(Composer {
            placeholder: "Steer, or hold send to queue".to_owned(),
            queue: Some("Queue for after this turn".to_owned()),
            unreachable: None,
            note: None,
            above_ceiling: None,
            can_send: true,
        })
    );
}

#[test]
fn refreshing_single_session_shows_refreshing_session_freezes_elapsed_hides_intervention_and_disables_actions()
 {
    let mut snapshot = approving(ApprovalId::new());
    snapshot
        .prompts
        .push(prompt("queued follow-up", PromptDelivery::Queue, 1));

    let refreshing = frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed(Some("Desk"))),
        Some(&snapshot),
        None,
        &Local::default(),
        Some(Cut::Refreshing),
        &InTree::default(),
    );
    let composer = refreshing.composer.expect("composer stays visible");
    assert_eq!(composer.unreachable.as_deref(), Some("Refreshing session"));
    assert!(!composer.can_send, "Send is disabled while refreshing");
    let bar = refreshing.bar.expect("bar stays visible");
    assert_eq!(bar.since, None, "elapsed time is frozen while refreshing");
    assert_eq!(bar.stop, None, "Stop is disabled while refreshing");
    assert_eq!(
        refreshing.intervention, None,
        "interventions are hidden while stream state is stale"
    );
    assert_eq!(
        refreshing.watch_controls, None,
        "watch actions are hidden while refreshing"
    );
    assert_eq!(refreshing.queued.len(), 1);
    assert_eq!(refreshing.queued[0].steer_now, None);
    assert_eq!(refreshing.queued[0].cancel, None);

    // Silent restoration once the fresh snapshot clears Cut::Refreshing:
    let restored = frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed(Some("Desk"))),
        Some(&snapshot),
        None,
        &Local::default(),
        None,
        &InTree::default(),
    );
    let restored_composer = restored.composer.expect("composer");
    assert_eq!(restored_composer.unreachable, None);
    assert!(restored_composer.can_send);
    let restored_bar = restored.bar.expect("bar");
    assert!(restored_bar.since.is_some());
    assert_eq!(restored_bar.stop.as_deref(), Some("Stop"));
    assert!(restored.intervention.is_some());
    assert!(restored.watch_controls.is_some());
    assert_eq!(restored.queued[0].cancel.as_deref(), Some("Cancel"));
}

#[test]
fn interrupted_and_reconnecting_freeze_elapsed_hide_intervention_and_disable_stale_actions() {
    let mut snapshot = approving(ApprovalId::new());
    snapshot
        .prompts
        .push(prompt("queued follow-up", PromptDelivery::Queue, 1));

    // Quiet < 1 s interruption: no banner/notice yet, but stale controls are
    // frozen/hidden/disabled immediately while composer stays visible for drafts.
    let interrupted = frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed(Some("Desk"))),
        Some(&snapshot),
        None,
        &Local::default(),
        Some(Cut::Interrupted),
        &InTree::default(),
    );
    let composer = interrupted.composer.expect("composer stays visible");
    assert_eq!(
        composer.unreachable, None,
        "quiet < 1 s interruption shows no banner"
    );
    assert!(!composer.can_send, "Send is disabled immediately");
    let bar = interrupted.bar.expect("bar stays visible");
    assert_eq!(bar.since, None, "elapsed time freezes immediately");
    assert_eq!(bar.stop, None, "Stop is disabled immediately");
    assert_eq!(interrupted.intervention, None, "intervention hidden");
    assert_eq!(interrupted.watch_controls, None, "watch controls hidden");
    assert_eq!(interrupted.queued[0].steer_now, None);
    assert_eq!(interrupted.queued[0].cancel, None);

    // 1..3 s subdued Reconnecting state: shows "Reconnecting" (no capitalization
    // of domain terms) and keeps all stale protections.
    let reconnecting = frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed(Some("Desk"))),
        Some(&snapshot),
        None,
        &Local::default(),
        Some(Cut::Reconnecting),
        &InTree::default(),
    );
    let recon_composer = reconnecting.composer.expect("composer stays visible");
    assert_eq!(recon_composer.unreachable.as_deref(), Some("Reconnecting"));
    assert!(!recon_composer.can_send, "Send stays disabled");
    let recon_bar = reconnecting.bar.expect("bar stays visible");
    assert_eq!(recon_bar.since, None);
    assert_eq!(recon_bar.stop, None);
    assert_eq!(reconnecting.intervention, None);
    assert_eq!(reconnecting.watch_controls, None);
    assert_eq!(reconnecting.queued[0].cancel, None);

    // >= 3 s Unreachable state: shows "Desk unreachable" and keeps composer
    // visible for draft editing while disabling stale Send/Stop/queued actions.
    let unreachable = frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed(Some("Desk"))),
        Some(&snapshot),
        None,
        &Local::default(),
        Some(Cut::Unreachable),
        &InTree::default(),
    );
    let unreach_composer = unreachable.composer.expect("composer stays visible");
    assert_eq!(
        unreach_composer.unreachable.as_deref(),
        Some("Desk is unreachable. Nothing sent goes anywhere until it answers.")
    );
    assert!(!unreach_composer.can_send);
    let unreach_bar = unreachable.bar.expect("bar stays visible");
    assert_eq!(unreach_bar.since, None);
    assert_eq!(unreach_bar.stop, None);
    assert_eq!(unreachable.intervention, None);
    assert_eq!(unreachable.queued[0].cancel, None);
}

#[test]
fn subagent_screen_shows_reconnecting_unreachable_behind_and_refreshing_notices() {
    let mut subagent = approving(ApprovalId::new());
    subagent.session.parent = Some(SessionId::new());
    let tree = InTree {
        subagent: true,
        ..InTree::default()
    };
    let build = |cut: Option<Cut>| {
        frame_of(
            Reaching {
                remote: "desk-key",
                pairings: &Pairings::default(),
            },
            Some(&listed(Some("Desk"))),
            Some(&subagent),
            None,
            &Local::default(),
            cut,
            &tree,
        )
    };

    // Quiet < 1 s interruption shows no banner while freezing stale actions.
    let interrupted = build(Some(Cut::Interrupted));
    assert_eq!(interrupted.composer, None);
    assert_eq!(interrupted.withheld, None);
    assert_eq!(interrupted.bar.as_ref().and_then(|b| b.since), None);
    assert_eq!(
        interrupted.bar.as_ref().and_then(|b| b.stop.as_deref()),
        None
    );
    assert_eq!(interrupted.intervention, None);

    // 1..3 s Reconnecting notice.
    let reconnecting = build(Some(Cut::Reconnecting));
    assert_eq!(reconnecting.composer, None);
    assert_eq!(reconnecting.withheld.as_deref(), Some("Reconnecting"));

    // >= 3 s Unreachable notice MUST stay visible on subagent screens!
    let unreachable = build(Some(Cut::Unreachable));
    assert_eq!(unreachable.composer, None);
    assert_eq!(
        unreachable.withheld.as_deref(),
        Some("Desk is unreachable. Nothing sent goes anywhere until it answers.")
    );
    assert_eq!(
        unreachable.bar.as_ref().and_then(|b| b.stop.as_deref()),
        None
    );

    // Version mismatch (`Cut::Behind`) MUST also stay visible on subagent screens!
    let behind = build(Some(Cut::Behind(Behind::App)));
    assert_eq!(behind.composer, None);
    assert_eq!(
        behind.withheld.as_deref(),
        Some(
            "Desk no longer works with an app as old as this one: update the app. Nothing sent goes anywhere until then."
        )
    );

    // Lone silent stream refreshing notice.
    let refreshing = build(Some(Cut::Refreshing));
    assert_eq!(refreshing.composer, None);
    assert_eq!(refreshing.withheld.as_deref(), Some("Refreshing session"));
}

/// `snapshot`, its Agent on the ACP Provider "gemini".
fn on_gemini(mut snapshot: SessionSnapshot) -> SessionSnapshot {
    snapshot.session.agent_selection = Some(shaman_protocol::AgentSelection {
        provider: shaman_protocol::ProviderId::new("gemini"),
        model: shaman_protocol::ModelId::new("gemini-3-pro"),
        options: Vec::new(),
    });
    snapshot
}

/// What the listing knows of a Session on a Remote whose catalog says
/// "gemini" takes no steer.
fn listed_on_gemini() -> Listed {
    Listed {
        providers: crate::providers::Providers::acp(
            "gemini",
            "Gemini CLI",
            shaman_protocol::ProviderCapabilities {
                supports_steer: false,
                ..shaman_protocol::ProviderCapabilities::default()
            },
        ),
        ..listed(None)
    }
}

fn framed_on_gemini(snapshot: &SessionSnapshot) -> SessionFrame {
    frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed_on_gemini()),
        Some(snapshot),
        None,
        &Local::default(),
        None,
        &InTree::default(),
    )
}

#[test]
fn a_turn_working_on_a_provider_that_takes_no_steer_queues_what_is_sent_and_offers_no_steer() {
    let listed = listed_on_gemini();
    assert_eq!(
        delivery(&listed, Some(&on_gemini(working()))),
        PromptDelivery::Queue
    );
    assert_eq!(
        delivery(&listed, Some(&on_gemini(snapshot()))),
        PromptDelivery::Steer,
        "with no Turn working a send begins one"
    );
    assert_eq!(
        delivery(&listed, Some(&working())),
        PromptDelivery::Steer,
        "a Provider its catalog says nothing of steers, as its Server answers for itself"
    );
    assert_eq!(delivery(&listed, None), PromptDelivery::Steer);

    let mut snapshot = on_gemini(working());
    let queued = prompt("Then tidy the docs", PromptDelivery::Queue, 1);
    snapshot.prompts = vec![queued.clone()];
    let frame = framed_on_gemini(&snapshot);
    assert_eq!(
        frame.composer,
        Some(Composer {
            placeholder: "Queue for after this turn".to_owned(),
            queue: None,
            unreachable: None,
            note: None,
            above_ceiling: None,
            can_send: true,
        }),
        "send itself queues, so holding it offers nothing"
    );
    assert_eq!(
        frame.queued,
        [QueuedPrompt {
            prompt: queued.id.to_string(),
            text: "Then tidy the docs".to_owned(),
            note: None,
            label: "Queued".to_owned(),
            steer_now: None,
            cancel: Some("Cancel".to_owned()),
        }]
    );
    assert_eq!(
        frame.bar.and_then(|bar| bar.stop).as_deref(),
        Some("Stop"),
        "it stops as any Turn does"
    );
}

#[test]
fn a_prompt_queued_on_a_provider_that_takes_no_steer_offers_no_steer_with_no_turn_working() {
    let mut snapshot = on_gemini(snapshot());
    let queued = prompt("Then tidy the docs", PromptDelivery::Queue, 1);
    snapshot.prompts = vec![queued];
    let frame = framed_on_gemini(&snapshot);
    assert_eq!(
        frame
            .composer
            .map(|composer| composer.placeholder)
            .as_deref(),
        Some("Message")
    );
    let [queued] = frame.queued.as_slice() else {
        panic!("one queued: {:?}", frame.queued);
    };
    assert_eq!(queued.steer_now, None);
    assert_eq!(queued.cancel.as_deref(), Some("Cancel"));
}

#[test]
fn a_monitoring_session_names_its_watch_or_counts_them() {
    let mut monitoring = snapshot();
    monitoring.session.monitoring_since = Some(SessionTimestamp(30_000));
    monitoring.watches = vec![WatchSummary {
        description: "the nightly backup".to_owned(),
        started_at: SessionTimestamp(30_000),
        kind: shaman_protocol::WatchKind::Provider,
        subagent: false,
    }];
    let bar = framed(&monitoring, &Local::default(), false)
        .bar
        .expect("a bar");
    assert_eq!(bar.kind, BarKind::Monitoring);
    assert_eq!(bar.words, "Monitoring");
    assert_eq!(bar.since, Some(UNIX_EPOCH + Duration::from_secs(30)));
    assert_eq!(bar.watching.as_deref(), Some("the nightly backup"));
    assert_eq!(bar.stop.as_deref(), Some("Stop"));

    monitoring.watches.push(WatchSummary {
        description: "the deploy".to_owned(),
        started_at: SessionTimestamp(31_000),
        kind: shaman_protocol::WatchKind::Provider,
        subagent: false,
    });
    assert_eq!(
        framed(&monitoring, &Local::default(), false)
            .bar
            .and_then(|bar| bar.watching)
            .as_deref(),
        Some("2 watches")
    );

    // Where the Watches left are its Subagents', it waits for those, and Stop
    // still stops what holds it.
    monitoring.running_subagents = 1;
    assert_eq!(
        framed(&monitoring, &Local::default(), false)
            .bar
            .and_then(|bar| bar.watching)
            .as_deref(),
        Some("2 watches · 1 subagent")
    );
    monitoring.watches.clear();
    let bar = framed(&monitoring, &Local::default(), false)
        .bar
        .expect("a bar");
    assert_eq!(bar.kind, BarKind::Monitoring);
    assert_eq!(bar.words, "Waiting for 1 subagent");
    assert_eq!(bar.watching, None);
    assert_eq!(bar.stop.as_deref(), Some("Stop"));
}

#[test]
fn an_idle_session_has_no_bar_and_a_composer_that_offers_no_queue() {
    let frame = framed(&snapshot(), &Local::default(), false);
    assert_eq!(frame.bar, None);
    let composer = frame.composer.expect("a composer");
    assert_eq!(composer.placeholder, "Message");
    assert_eq!(composer.queue, None);
}

#[test]
fn on_an_unreachable_origin_the_composer_says_nothing_sent_goes_anywhere_until_it_answers() {
    let one = frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed(None)),
        Some(&snapshot()),
        None,
        &Local::default(),
        Some(Cut::Unreachable),
        &InTree::default(),
    );
    assert_eq!(
        one.composer
            .and_then(|composer| composer.unreachable)
            .as_deref(),
        Some("The server is unreachable. Nothing sent goes anywhere until it answers.")
    );
    let named = frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed(Some("desk"))),
        Some(&snapshot()),
        None,
        &Local::default(),
        Some(Cut::Unreachable),
        &InTree::default(),
    );
    assert_eq!(
        named
            .composer
            .and_then(|composer| composer.unreachable)
            .as_deref(),
        Some("desk is unreachable. Nothing sent goes anywhere until it answers."),
        "named where the phone names Origins"
    );
}

#[test]
fn a_subagents_session_and_one_gone_have_no_composer() {
    let mut subagent = working();
    subagent.session.parent = Some(SessionId::new());
    let frame = framed(&subagent, &Local::default(), false);
    assert_eq!(frame.composer, None);
    assert!(frame.bar.is_some(), "its bar stands alone");

    let gone = frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed(None)),
        Some(&working()),
        Some(&Gone {
            why: "This session no longer exists".to_owned(),
            stepped_back: false,
        }),
        &Local::default(),
        None,
        &InTree::default(),
    );
    assert_eq!(
        (gone.composer, gone.bar, gone.title.as_str()),
        (None, None, "Tidy the build")
    );
}

#[test]
fn queued_prompts_stand_oldest_first_with_steer_now_and_cancel_then_those_being_queued() {
    let mut snapshot = working();
    let mut skilled = prompt("$review this", PromptDelivery::Queue, 3);
    skilled.skill_invocations = vec![SkillInvocation {
        skill_id: SkillId::new("review"),
        name: "review".to_owned(),
        scope: None,
        span: TextSpan { start: 0, end: 7 },
    }];
    let first = prompt("Then tidy the docs", PromptDelivery::Queue, 2);
    let steering = prompt("Steer it", PromptDelivery::Steer, 1);
    let mut delivered = prompt("Already said", PromptDelivery::Queue, 0);
    delivered.status = PromptStatus::Delivered;
    snapshot.prompts = vec![skilled.clone(), steering, first.clone(), delivered];
    let local = Local {
        outgoing: vec![
            Outgoing {
                id: PromptId::new(),
                text: "And the changelog".to_owned(),
                delivery: PromptDelivery::Queue,
                answered: false,
            },
            Outgoing {
                id: PromptId::new(),
                text: "Steering, being sent".to_owned(),
                delivery: PromptDelivery::Steer,
                answered: false,
            },
        ],
        ..Local::default()
    };

    let queued = framed(&snapshot, &local, false).queued;
    let read = queued
        .iter()
        .map(|queued| {
            (
                queued.text.as_str(),
                queued.label.as_str(),
                queued.steer_now.is_some() && queued.cancel.is_some(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        read,
        [
            ("Then tidy the docs", "Queued", true),
            ("$review this", "Queued", true),
            ("And the changelog", "Sending", false),
        ]
    );
    assert_eq!(queued[0].prompt, first.id.to_string());
    assert_eq!(prompt_referenced(&queued[0].prompt), Some(first.id));
    assert_eq!(queued[0].steer_now.as_deref(), Some("Steer now"));
    assert_eq!(queued[0].cancel.as_deref(), Some("Cancel"));
    assert_eq!(queued[1].note.as_deref(), Some("review"));
}

#[test]
fn a_prompt_being_sent_stands_at_the_foot_marked_as_sending_until_its_server_holds_it() {
    let id = PromptId::new();
    let mut local = Local {
        outgoing: vec![Outgoing {
            id,
            text: "Steer it".to_owned(),
            delivery: PromptDelivery::Steer,
            answered: false,
        }],
        ..Local::default()
    };
    let items = with_outgoing(Vec::new(), &local);
    assert_eq!(
        items,
        [ConversationItem {
            id: prompt_item_id(id),
            kind: ItemKind::UserMessage {
                text: "Steer it".to_owned(),
                note: None,
                sending: true,
            },
        }]
    );
    local.outgoing[0].answered = true;
    assert!(matches!(
        &with_outgoing(Vec::new(), &local)[0].kind,
        ItemKind::UserMessage { sending: false, .. }
    ));

    let mut snapshot = working();
    assert!(!local.held_by(&snapshot), "not yet held");
    let mut held = prompt("Steer it", PromptDelivery::Steer, 1);
    held.id = id;
    snapshot.prompts.push(held);
    assert!(local.held_by(&snapshot));
    assert!(
        local.outgoing.is_empty(),
        "held, it stands as the Server says"
    );
}

#[test]
fn a_send_that_went_unanswered_leaves_a_note_beneath_the_composer() {
    let local = Local {
        outgoing: Vec::new(),
        note: Some(MAY_HAVE_BEEN_SENT.to_owned()),
        ..Local::default()
    };
    assert_eq!(
        framed(&snapshot(), &local, false)
            .composer
            .and_then(|composer| composer.note)
            .as_deref(),
        Some(MAY_HAVE_BEEN_SENT)
    );
}

/// A working Session whose Turn waits on the Approval `id` names.
pub(super) fn approving(id: ApprovalId) -> SessionSnapshot {
    let mut snapshot = working();
    let mut turn = Turn::unprompted(None);
    turn.status = TurnStatus::Active;
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let activity_id = ActivityId::new();
    snapshot.activities.push(Activity::Approval {
        id: activity_id,
        turn_id,
        approval: Approval {
            id,
            subject: ApprovalSubject::Command {
                command: "cargo build".to_owned(),
                cwd: None,
                actions: Vec::new(),
            },
            reason: None,
        },
        tool_activity_id: None,
        detail_truncated: false,
        outcome: ApprovalOutcome::Pending,
        decision: None,
        follow_up_error: None,
        asked_at: None,
    });
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    // What the Server says is pending, as it derives it.
    let revision = snapshot.revision;
    shaman_protocol::session_projection::close_revision(&mut snapshot, revision);
    snapshot
}

#[test]
fn a_pending_approval_presents_itself_over_the_working_bar() {
    let id = ApprovalId::new();
    let frame = framed(&approving(id), &Local::default(), false);
    let Some(Intervention::Approval { approval }) = frame.intervention else {
        panic!("an Approval presented");
    };
    assert_eq!(approval.reference, id.to_string());
    assert_eq!(frame.bar.map(|bar| bar.kind), Some(BarKind::Working));
}

#[test]
fn an_approval_dismissed_waits_behind_an_orange_bar_whose_review_brings_it_back() {
    let id = ApprovalId::new();
    let snapshot = approving(id);
    let mut local = Local::default();
    local.reconcile(&snapshot);
    local.dismiss();
    let frame = framed(&snapshot, &local, false);
    assert_eq!(frame.intervention, None);
    assert_eq!(
        frame.bar,
        Some(Bar {
            kind: BarKind::Waiting,
            words: "Approval waiting".to_owned(),
            since: None,
            watching: None,
            stop: Some("Stop".to_owned()),
            review: Some(Review {
                label: "Review".to_owned(),
                opens: ReviewOpens::Interventions,
            }),
        })
    );

    local.dismissed.clear();
    assert!(
        framed(&snapshot, &local, false).intervention.is_some(),
        "reviewed, it presents itself again"
    );
}

#[test]
fn a_dismissal_takes_in_only_what_was_pending_as_the_session_last_read() {
    let first = ApprovalId::new();
    let mut local = Local::default();
    local.reconcile(&approving(first));
    local.dismiss();
    assert_eq!(
        local.dismissed,
        HashSet::from([intervention::InterventionId::Approval(first)])
    );
}

#[test]
fn on_an_unreachable_origin_an_approval_waits_out_of_sight_with_nothing_to_review() {
    let frame = framed(&approving(ApprovalId::new()), &Local::default(), true);
    assert_eq!(frame.intervention, None);
    let bar = frame.bar.expect("a bar");
    assert_eq!(bar.kind, BarKind::Waiting);
    assert_eq!(bar.words, "Approval waiting");
    assert_eq!(bar.review, None);
}

fn subagent_row(name: &str, status: ActivityStatus) -> Activity {
    Activity::Subagent {
        id: shaman_protocol::ActivityId::new(),
        turn_id: shaman_protocol::TurnId::new(),
        status,
        name: name.to_owned(),
        description: String::new(),
        model: None,
        session_id: SessionId::new(),
        brokered: false,
        duration_ms: None,
        delegated_at: None,
        origin: None,
        origin_fingerprint: None,
        workspace_path: None,
    }
}

#[test]
fn after_a_turn_settles_with_subagents_working_the_bar_counts_those_it_waits_for() {
    let mut waiting = working();
    waiting.session.status = SessionStatus::Idle;
    waiting.activities = vec![
        subagent_row("Explorer", ActivityStatus::Active),
        subagent_row("Writer", ActivityStatus::Completed),
    ];
    waiting.running_subagents = 1;
    let bar = framed(&waiting, &Local::default(), false)
        .bar
        .expect("a bar");
    assert_eq!(bar.words, "Waiting for 1 subagent");
    assert_eq!(bar.kind, BarKind::Working);
    assert_eq!(bar.stop.as_deref(), Some("Stop"), "Stop there stops them");

    waiting
        .activities
        .push(subagent_row("Reviewer", ActivityStatus::Active));
    waiting.running_subagents = 2;
    assert_eq!(
        framed(&waiting, &Local::default(), false)
            .bar
            .map(|bar| bar.words)
            .as_deref(),
        Some("Waiting for 2 subagents")
    );

    // While its Turn works of its own, it is Working.
    waiting.session.status = SessionStatus::Active;
    assert_eq!(
        framed(&waiting, &Local::default(), false)
            .bar
            .map(|bar| bar.words)
            .as_deref(),
        Some("Working")
    );
}

#[test]
fn a_subagents_session_is_named_by_the_subagent_and_offers_stop_only_where_it_stops_alone() {
    let mut subagent = working();
    subagent.session.parent = Some(SessionId::new());
    let in_tree = |stoppable: bool| InTree {
        button: Some(TreeButton {
            working: Some("1".to_owned()),
            label: "1 subagent, 1 working".to_owned(),
            title: "Subagents".to_owned(),
        }),
        subagent: true,
        named: Some("Explorer · haiku".to_owned()),
        title: Some("Find what held the lock".to_owned()),
        stoppable,
        names: Vec::new(),
        ..InTree::default()
    };
    let frame = |snapshot: Option<&SessionSnapshot>, stoppable: bool| {
        frame_of(
            Reaching {
                remote: "desk-key",
                pairings: &Pairings::default(),
            }, // No listing carries a Subagent's Session.
            Some(&Listed {
                title: None,
                ..listed(None)
            }),
            snapshot,
            None,
            &Local::default(),
            None,
            &in_tree(stoppable),
        )
    };
    let stops = frame(Some(&subagent), true);
    assert_eq!(stops.place, "Explorer · haiku");
    assert_eq!(stops.tree, in_tree(true).button);
    assert_eq!(stops.bar.and_then(|bar| bar.stop).as_deref(), Some("Stop"));
    let cannot = frame(Some(&subagent), false);
    assert_eq!(
        cannot.bar.expect("its bar").stop,
        None,
        "and nothing says why"
    );
    assert_eq!(cannot.composer, None);

    // Known from its tree before it has been read, it takes no Prompt, and
    // is titled by what it was asked.
    let unread = frame(None, false);
    assert_eq!(unread.composer, None);
    assert_eq!(unread.title, "Find what held the lock");

    // Its Watches it stops whatever its Provider can do.
    let mut monitoring = snapshot();
    monitoring.session.parent = Some(SessionId::new());
    monitoring.session.monitoring_since = Some(SessionTimestamp(30_000));
    assert_eq!(
        frame(Some(&monitoring), false)
            .bar
            .and_then(|bar| bar.stop)
            .as_deref(),
        Some("Stop")
    );
}

#[test]
fn a_session_no_listing_carries_takes_no_prompt_until_it_is_read_as_a_top_level_one() {
    let unlisted = Listed {
        title: None,
        ..listed(None)
    };
    let frame = |snapshot: Option<&SessionSnapshot>| {
        frame_of(
            Reaching {
                remote: "desk-key",
                pairings: &Pairings::default(),
            },
            Some(&unlisted),
            snapshot,
            None,
            &Local::default(),
            None,
            &InTree::default(),
        )
    };
    assert_eq!(frame(None).composer, None, "pushed from a subagent's row");
    assert!(
        frame(Some(&snapshot())).composer.is_some(),
        "read as top-level"
    );
    assert!(
        framed(&snapshot(), &Local::default(), false)
            .composer
            .is_some()
            && frame_of(
                Reaching {
                    remote: "desk-key",
                    pairings: &Pairings::default()
                },
                Some(&listed(None)),
                None,
                None,
                &Local::default(),
                None,
                &InTree::default()
            )
            .composer
            .is_some(),
        "one the listing carries takes Prompts from the first"
    );
}

#[test]
fn a_questionnaire_dismissed_waits_behind_an_orange_bar_saying_so() {
    let mut snapshot = working();
    let mut turn = Turn::unprompted(None);
    turn.status = TurnStatus::Active;
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let activity_id = ActivityId::new();
    snapshot.activities.push(Activity::Questionnaire {
        id: activity_id,
        turn_id,
        questionnaire: shaman_protocol::Questionnaire {
            id: shaman_protocol::QuestionnaireId::new(),
            questions: Vec::new(),
        },
        outcome: shaman_protocol::QuestionnaireOutcome::Pending,
        answer: None,
        author: None,
        asked_at: None,
        settled_at: None,
    });
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    let mut local = Local::default();
    local.reconcile(&snapshot);
    assert!(matches!(
        framed(&snapshot, &local, false).intervention,
        Some(Intervention::Questionnaire { .. })
    ));
    local.dismiss();
    let frame = framed(&snapshot, &local, false);
    assert_eq!(frame.intervention, None);
    let bar = frame.bar.expect("a bar");
    assert_eq!(bar.kind, BarKind::Waiting);
    assert_eq!(bar.words, "Questionnaire waiting");
    assert_eq!(
        bar.review,
        Some(Review {
            label: "Review".to_owned(),
            opens: ReviewOpens::Interventions,
        })
    );
}

#[test]
fn the_frame_lists_every_intervention_still_waiting_presented_dismissed_or_out_of_sight() {
    let id = ApprovalId::new();
    let snapshot = approving(id);
    let mut local = Local::default();
    local.reconcile(&snapshot);
    assert_eq!(
        framed(&snapshot, &local, false).waiting,
        [id.to_string()],
        "presented"
    );
    local.dismiss();
    assert_eq!(
        framed(&snapshot, &local, false).waiting,
        [id.to_string()],
        "dismissed"
    );
    assert_eq!(
        framed(&snapshot, &local, true).waiting,
        [id.to_string()],
        "out of sight on an Unreachable Origin"
    );
    assert!(
        framed(&working(), &Local::default(), false)
            .waiting
            .is_empty(),
        "answered, it is listed no more"
    );
}

/// `snapshot`, with the Intervention of each of `owed` waiting in the
/// Subagent whose Session is its first, reached through its own Subagent
/// the second: Approvals and Questionnaires as many as it says.
fn with_beneath(
    mut snapshot: SessionSnapshot,
    owed: &[(SessionId, SessionId, usize, usize)],
) -> SessionSnapshot {
    snapshot.subagent_interventions = owed
        .iter()
        .map(|(session_id, via_session_id, approvals, questionnaires)| {
            shaman_protocol::SubagentInterventions {
                session_id: *session_id,
                via_session_id: *via_session_id,
                revision: shaman_protocol::SessionRevision(3),
                pending_questionnaires: (0..*questionnaires)
                    .map(|_| shaman_protocol::QuestionnaireId::new())
                    .collect(),
                submitting_questionnaires: Vec::new(),
                pending_approvals: (0..*approvals).map(|_| ApprovalId::new()).collect(),
                submitting_approvals: Vec::new(),
                origin: None,
                origin_fingerprint: None,
                via_origin: None,
            }
        })
        .collect();
    snapshot
}

/// A working Session whose Agent delegated to the Subagent `name`, and that
/// Subagent's Session.
fn delegating(name: &str) -> (SessionSnapshot, SessionId) {
    let mut snapshot = working();
    let row = subagent_row(name, ActivityStatus::Active);
    let Activity::Subagent { session_id, .. } = &row else {
        unreachable!("a Subagent's row");
    };
    let session_id = *session_id;
    snapshot.activities.push(row);
    (snapshot, session_id)
}

fn review(opens: ReviewOpens) -> Option<Review> {
    Some(Review {
        label: "Review".to_owned(),
        opens,
    })
}

#[test]
fn a_subagents_intervention_presents_no_sheet_and_the_bar_names_it_with_review_pushing_its_session()
{
    let (snapshot, explorer) = delegating("Explorer");
    let said = |approvals, questionnaires| {
        let frame = framed(
            &with_beneath(
                snapshot.clone(),
                &[(explorer, explorer, approvals, questionnaires)],
            ),
            &Local::default(),
            false,
        );
        assert_eq!(frame.intervention, None, "it is not this Session's own");
        assert!(frame.waiting.is_empty(), "nor among its own");
        frame.bar.expect("a bar")
    };
    let bar = said(1, 0);
    assert_eq!(
        bar,
        Bar {
            kind: BarKind::Waiting,
            words: "Explorer needs approval".to_owned(),
            since: None,
            watching: None,
            stop: Some("Stop".to_owned()),
            review: review(ReviewOpens::Session {
                session: format!("desk-key/{explorer}")
            }),
        }
    );
    assert_eq!(said(0, 1).words, "Explorer needs an answer");
    assert_eq!(said(2, 0).words, "Explorer needs approval");
    assert_eq!(said(1, 1).words, "Explorer needs you");

    // Answered, the bar is the work's again.
    let answered = framed(
        &with_beneath(snapshot.clone(), &[(explorer, explorer, 0, 0)]),
        &Local::default(),
        false,
    );
    assert_eq!(answered.bar.map(|bar| bar.kind), Some(BarKind::Working));
}

#[test]
fn one_waiting_deeper_down_is_named_as_its_tree_names_it_and_pushed_itself() {
    let (snapshot, explorer) = delegating("Explorer");
    let grepper = SessionId::new();
    let in_tree = InTree {
        names: vec![
            SubagentName {
                opens: format!("desk-key/{explorer}"),
                name: "Explorer".to_owned(),
            },
            SubagentName {
                opens: format!("desk-key/{grepper}"),
                name: "Grepper".to_owned(),
            },
        ],
        ..InTree::default()
    };
    let snapshot = with_beneath(snapshot, &[(grepper, explorer, 0, 1)]);
    let frame = |in_tree: &InTree| {
        frame_of(
            Reaching {
                remote: "desk-key",
                pairings: &Pairings::default(),
            },
            Some(&listed(None)),
            Some(&snapshot),
            None,
            &Local::default(),
            None,
            in_tree,
        )
        .bar
        .expect("a bar")
    };
    let bar = frame(&in_tree);
    assert_eq!(bar.words, "Grepper needs an answer");
    assert_eq!(
        bar.review,
        review(ReviewOpens::Session {
            session: format!("desk-key/{grepper}")
        })
    );
    assert_eq!(
        frame(&InTree::default()).words,
        "A subagent needs an answer",
        "before the tree that names it is read"
    );
}

#[test]
fn several_subagents_waiting_are_counted_and_review_opens_the_tree() {
    let (snapshot, explorer) = delegating("Explorer");
    let grepper = SessionId::new();
    let frame = framed(
        &with_beneath(
            snapshot,
            &[(explorer, explorer, 1, 0), (grepper, explorer, 0, 1)],
        ),
        &Local::default(),
        false,
    );
    assert_eq!(frame.intervention, None);
    let bar = frame.bar.expect("a bar");
    assert_eq!(bar.kind, BarKind::Waiting);
    assert_eq!(bar.words, "2 subagents need you");
    assert_eq!(bar.review, review(ReviewOpens::Tree));
}

#[test]
fn the_sessions_own_intervention_comes_first_and_a_subagents_shows_once_it_is_dismissed() {
    let id = ApprovalId::new();
    let mut own = approving(id);
    let row = subagent_row("Explorer", ActivityStatus::Active);
    let Activity::Subagent { session_id, .. } = &row else {
        unreachable!("a Subagent's row");
    };
    let explorer = *session_id;
    own.activities.push(row);
    let both = with_beneath(own.clone(), &[(explorer, explorer, 1, 0)]);
    let mut local = Local::default();
    local.reconcile(&both);

    // Its own presents itself; the bar beneath is the work's.
    let first = framed(&both, &local, false);
    assert!(matches!(
        first.intervention,
        Some(Intervention::Approval { .. })
    ));
    assert_eq!(first.bar.map(|bar| bar.kind), Some(BarKind::Working));

    // Swiped away, the Subagent's shows on the bar.
    local.dismiss();
    let then = framed(&both, &local, false).bar.expect("a bar");
    assert_eq!(then.words, "Explorer needs approval");
    assert!(matches!(
        then.review.map(|review| review.opens),
        Some(ReviewOpens::Session { .. })
    ));

    // The Subagent's answered, its own waits behind Review again.
    let alone = framed(
        &with_beneath(own.clone(), &[(explorer, explorer, 0, 0)]),
        &local,
        false,
    )
    .bar
    .expect("a bar");
    assert_eq!(alone.words, "Approval waiting");
    assert_eq!(alone.review, review(ReviewOpens::Interventions));

    // Its own answered, the Subagent's shows.
    let mut answered = working();
    answered.activities = both.activities.clone();
    answered
        .activities
        .retain(|activity| matches!(activity, Activity::Subagent { .. }));
    let answered = with_beneath(answered, &[(explorer, explorer, 1, 0)]);
    assert_eq!(
        framed(&answered, &Local::default(), false)
            .bar
            .map(|bar| bar.words)
            .as_deref(),
        Some("Explorer needs approval")
    );
}

#[test]
fn on_an_unreachable_origin_a_subagents_intervention_marks_the_bar_with_nothing_to_review() {
    let (snapshot, explorer) = delegating("Explorer");
    let bar = framed(
        &with_beneath(snapshot.clone(), &[(explorer, explorer, 1, 0)]),
        &Local::default(),
        true,
    )
    .bar
    .expect("a bar");
    assert_eq!(bar.kind, BarKind::Waiting);
    assert_eq!(bar.words, "Explorer needs approval");
    assert_eq!(bar.review, None);

    // Its own, out of sight there too, comes first.
    let mut own = approving(ApprovalId::new());
    own.activities
        .push(subagent_row("Explorer", ActivityStatus::Active));
    let own = with_beneath(own, &[(explorer, explorer, 1, 0)]);
    assert_eq!(
        framed(&own, &Local::default(), true)
            .bar
            .map(|bar| bar.words)
            .as_deref(),
        Some("Approval waiting")
    );
}

fn provisional(refused: Option<&str>) -> Local {
    let mut provisional = Provisional::new(
        SessionId::new(),
        std::path::PathBuf::from("shaman"),
        "Draw the invite as a QR code\nin half-blocks".to_owned(),
        "shaman".to_owned(),
    );
    if let Some(why) = refused {
        provisional.progress = Progress::Refused(why.to_owned());
    }
    Local {
        provisional: Some(provisional),
        ..Local::default()
    }
}

fn provisionally_framed(local: &Local, unreachable: bool) -> SessionFrame {
    let mut listed = listed(None);
    listed.title = None;
    frame_of(
        Reaching {
            remote: "desk-key",
            pairings: &Pairings::default(),
        },
        Some(&listed),
        None,
        None,
        local,
        unreachable.then_some(Cut::Unreachable),
        &InTree::default(),
    )
}

#[test]
fn a_session_being_begun_is_titled_by_its_prompt_and_starts_with_no_time_and_no_stop() {
    let frame = provisionally_framed(&provisional(None), false);
    assert_eq!(frame.title, "Draw the invite as a QR code");
    assert_eq!(frame.place, "shaman");
    assert_eq!(
        frame.bar,
        Some(Bar {
            kind: BarKind::Working,
            words: "Starting".to_owned(),
            since: None,
            watching: None,
            stop: None,
            review: None,
        })
    );
    let composer = frame.composer.expect("a composer, though not listed");
    assert!(!composer.can_send, "it takes a draft and delivers nothing");
    assert_eq!(composer.queue, None);
    assert_eq!(frame.tree, None);
    assert_eq!(frame.intervention, None);
}

#[test]
fn a_refused_beginning_stands_without_a_bar_and_its_composer_replaces_the_prompt() {
    let local = provisional(Some("the workspace's directory is gone"));
    let frame = provisionally_framed(&local, false);
    assert_eq!(frame.bar, None);
    let composer = frame.composer.expect("a composer");
    assert!(composer.can_send);
    assert_eq!(composer.placeholder, "Write a new prompt instead");

    let items = provisional_items(local.provisional.as_ref().unwrap());
    assert_eq!(
        items
            .iter()
            .map(|item| item.kind.clone())
            .collect::<Vec<_>>(),
        vec![
            ItemKind::UserMessage {
                text: "Draw the invite as a QR code\nin half-blocks".to_owned(),
                note: None,
                sending: false,
            },
            ItemKind::Refused {
                words: "Could not create session: the workspace's directory is gone".to_owned(),
                may_have_begun: false,
                try_again: Some("Try again".to_owned()),
            },
        ]
    );
}

#[test]
fn a_session_being_begun_on_an_unreachable_origin_says_so_above_its_composer() {
    let frame = provisionally_framed(&provisional(Some("no")), true);
    assert!(
        frame
            .composer
            .and_then(|composer| composer.unreachable)
            .is_some()
    );
}

#[test]
fn a_session_being_begun_shows_its_prompt_as_a_bubble_marked_as_sending_until_answered() {
    let local = provisional(None);
    let provisional = local.provisional.as_ref().unwrap();
    let items = provisional_items(provisional);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, prompt_item_id(provisional.prompt.id));
    assert!(matches!(
        items[0].kind,
        ItemKind::UserMessage { sending: true, .. }
    ));
}

#[test]
fn a_beginning_never_answered_says_it_may_have_begun_and_never_that_it_was_refused() {
    let mut local = provisional(None);
    local.provisional.as_mut().unwrap().progress = Progress::MayHaveBegun;
    let frame = provisionally_framed(&local, false);
    assert_eq!(frame.bar, None);
    assert!(frame.composer.expect("a composer").can_send);
    let items = provisional_items(local.provisional.as_ref().unwrap());
    assert_eq!(
        items[1].kind,
        ItemKind::Refused {
            words: "The server did not answer, so the session may have begun".to_owned(),
            may_have_begun: true,
            try_again: Some("Try again".to_owned()),
        }
    );
    assert!(matches!(
        items[0].kind,
        ItemKind::UserMessage { sending: false, .. }
    ));
}

/// A stop whose answer was lost is owed back what it may have withdrawn, but
/// a steer the Session withdrew because the Turn it was to steer ended first
/// is its writer's (ADR 0087): another's is shown withdrawn and comes back
/// to no one here, while one this screen sent comes back, as does any Prompt
/// cancelled with no reason named.
#[test]
fn a_lost_stop_gives_back_a_steer_its_turn_ended_under_only_where_this_screen_sent_it() {
    let turn_id = shaman_protocol::TurnId::new();
    let withdrawn = |text: &str, withdrawal| Prompt {
        id: shaman_protocol::PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: shaman_protocol::PromptDelivery::Steer,
        admission_order: PromptOrder(1),
        status: shaman_protocol::PromptStatus::Cancelled,
        withdrawal,
        author: None,
        taken: None,
        refused_in: None,
    };
    let anothers = withdrawn(
        "Another client's steer",
        Some(shaman_protocol::PromptWithdrawal::TurnEndedFirst { turn_id }),
    );
    let ours = withdrawn(
        "This screen's steer",
        Some(shaman_protocol::PromptWithdrawal::TurnEndedFirst { turn_id }),
    );
    let plain = withdrawn("Withdrawn by the stop", None);
    let mut session = snapshot();
    session.prompts = vec![anothers.clone(), ours.clone(), plain.clone()];
    let mut local = Local {
        owed: [&anothers, &ours, &plain]
            .iter()
            .map(|prompt| (prompt.id, prompt.text.clone()))
            .collect(),
        sent: [ours.id].into_iter().collect(),
        ..Local::default()
    };

    assert_eq!(
        local.reconcile(&session),
        vec![ours.text.clone(), plain.text.clone()]
    );
    assert!(local.owed.is_empty(), "every one settled is let go of");
}

#[test]
fn one_waiting_on_another_server_is_pushed_there_where_the_phone_is_paired_with_it_and_its_tree_opened_where_not()
 {
    let (snapshot, parser) = delegating("Parser");
    let waiting_on = |origin: &str, key: &str| {
        let mut snapshot = with_beneath(snapshot.clone(), &[(parser, parser, 1, 0)]);
        let owing = &mut snapshot.subagent_interventions[0];
        owing.origin = Some(origin.to_owned());
        owing.origin_fingerprint = Some(key.to_owned());
        owing.via_origin = Some(origin.to_owned());
        frame_of(
            Reaching {
                remote: "desk-key",
                pairings: &desk_and_lab(),
            },
            Some(&listed(None)),
            Some(&snapshot),
            None,
            &Local::default(),
            None,
            &InTree::default(),
        )
        .bar
        .expect("a bar")
    };
    let on_lab = waiting_on("build", "lab-key");
    assert_eq!(on_lab.words, "Parser needs approval");
    assert_eq!(
        on_lab.review,
        review(ReviewOpens::Session {
            session: format!("lab-key/{parser}")
        }),
        "pushed on the lab, matched by its key"
    );
    let in_attic = waiting_on("attic", "attic-key");
    assert_eq!(in_attic.words, "Parser needs approval");
    assert_eq!(
        in_attic.review,
        review(ReviewOpens::Tree),
        "the phone opens nothing in the attic, so the tree says where it waits"
    );
}

#[test]
fn a_subagents_header_names_where_it_works_and_its_bar_what_waits_queued_behind_its_work() {
    let mut subagent = working();
    subagent.session.parent = Some(SessionId::new());
    let in_tree = InTree {
        subagent: true,
        named: Some("Parser · haiku".to_owned()),
        place: crate::tree::located(Some("lab"), std::path::Path::new("/srv/parser"), None, None),
        place_differs: true,
        stoppable: true,
        ..InTree::default()
    };
    let frame = |snapshot: &SessionSnapshot| {
        frame_of(
            Reaching {
                remote: "lab-key",
                pairings: &desk_and_lab(),
            },
            Some(&listed(None)),
            Some(snapshot),
            None,
            &Local::default(),
            None,
            &in_tree,
        )
    };
    let framed = frame(&subagent);
    assert_eq!(framed.place, "Parser · haiku · lab · parser");
    assert_eq!(framed.bar.expect("a bar").words, "Working");

    subagent.queued_delegations = 2;
    let framed = frame(&subagent);
    assert_eq!(framed.bar.expect("a bar").words, "Working · 2 queued");
}

/// What a Peer that spawned the Subagent here, and calls it `name` where it
/// gives one, is named by.
fn spawned_by_a_peer(name: Option<&str>) -> SessionSnapshot {
    let mut subagent = working();
    subagent.session.remote_parent = Some(shaman_protocol::RemoteParent {
        peer_fingerprint: "desk-key".to_owned(),
        peer_name: "desk".to_owned(),
        parent_session_id: SessionId::new(),
        root_session_id: SessionId::new(),
        delegator_name: None,
        subagent_name: name.map(str::to_owned),
        ancestor_depth: 1,
        origin_max_depth: 4,
        origin_max_concurrent: 10,
        forge: Default::default(),
    });
    subagent
}

#[test]
fn a_subagent_a_peer_spawned_opened_apart_from_its_tree_says_whose_it_is_named_or_not() {
    let frame = |snapshot: &SessionSnapshot, in_tree: &InTree| {
        frame_of(
            Reaching {
                remote: "lab-key",
                pairings: &desk_and_lab(),
            },
            Some(&listed(None)),
            Some(snapshot),
            None,
            &Local::default(),
            None,
            in_tree,
        )
    };
    // Before the part of its tree its Server holds is read, as after.
    assert_eq!(
        frame(&spawned_by_a_peer(Some("Parser")), &InTree::default()).place,
        "Parser · from desk"
    );
    let unnamed = frame(&spawned_by_a_peer(None), &InTree::default());
    assert_eq!(unnamed.place, "Subagent · from desk");
    assert!(unnamed.composer.is_none(), "it takes no Prompt");
    // Opened from inside its Peer's tree, it is that tree's, and whose it is
    // goes unsaid.
    let within = InTree {
        within: true,
        ..InTree::default()
    };
    assert!(
        !frame(&spawned_by_a_peer(Some("Parser")), &within)
            .place
            .contains("from")
    );
}

#[test]
fn a_subagent_on_a_linked_worktrees_branch_names_where_it_works_and_the_branch() {
    let checkout = shaman_protocol::CheckoutAssociation {
        recovery_revision: None,
        reclaim: None,
        id: shaman_protocol::CheckoutId("fix-lock".to_owned()),
        repository: shaman_protocol::RepositoryId("shaman".to_owned()),
        root: std::path::PathBuf::from("/srv/parser/.worktrees/fix-lock"),
        kind: shaman_protocol::CheckoutKind::Linked,
    };
    let mut subagent = working();
    subagent.session.parent = Some(SessionId::new());
    subagent.session.checkout = Some(checkout.clone());
    let read = Listed {
        checkouts: vec![shaman_protocol::CheckoutSummary {
            association: checkout,
            revision: Some(shaman_protocol::CheckoutRevision::Branch {
                name: "fix-lock".to_owned(),
                commit: None,
            }),
            availability: shaman_protocol::SourceControlAvailability::Available,
        }],
        ..listed(None)
    };
    let in_tree = InTree {
        subagent: true,
        named: Some("Parser · haiku".to_owned()),
        place: crate::tree::located(None, std::path::Path::new("/srv/parser"), None, None),
        ..InTree::default()
    };
    let place = |listed: &Listed| {
        frame_of(
            Reaching {
                remote: "desk-key",
                pairings: &desk_and_lab(),
            },
            Some(listed),
            Some(&subagent),
            None,
            &Local::default(),
            None,
            &in_tree,
        )
        .place
    };
    // Where its spawner works, but on a linked Worktree's branch.
    assert_eq!(place(&read), "Parser · haiku · parser · fix-lock");
    // Its Server not having said which branch, nothing of where.
    assert_eq!(place(&listed(None)), "Parser · haiku");
}
