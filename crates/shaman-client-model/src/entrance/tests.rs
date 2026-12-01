//! The model through its one entrance, headless: no Server and no runtime,
//! only events and reader acts in and transitions and readings out. A reader
//! begins a Provisional Session from the Landing, sends a Prompt, steers the
//! Turn it began, queues another and promotes it, and interrupts; and what a
//! Server says ends, replaces or moves the Session under them.

use std::time::Duration;

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, CommandAutoExpand, CompactSessionRequest,
    EffectiveSettings, ManualCompaction, MoveDestination, Outlook, PromptDelivery, PromptStatus,
    ProviderCapabilities, SessionCatalogRevision, SessionCatalogSnapshot, SessionDeleted,
    SessionId, SessionReference, SessionSnapshot, SettingsSnapshot, TranscriptItem, TurnStatus,
    WorkspacePaths,
};

use super::*;
use crate::{
    commands::SemanticCommandId,
    draft::DraftKey,
    events::ManagedEvent,
    fixtures::{
        acp, act, apply, command, hear_catalog, holding, land, listed, model, moment, moment_at,
        on_provider, open_on, root, snapshot, submit, turn, write,
    },
    keys::ComposerMode,
    transcript::FoldStep,
    view::{FoldDisclosure, PressedUnit, UnitPress},
};

fn admitted(applied: &Applied) -> (SessionReference, AdmitPromptRequest) {
    match &applied.transition {
        ClientTransition::AdmitPrompt { session, request } => (session.clone(), request.clone()),
        other => panic!("expected an admission, got {other:?}"),
    }
}

fn lifecycle(model: &mut ClientModel, event: ManagedEvent) -> Applied {
    apply(
        model,
        ClientEvent::Lifecycle {
            event: Box::new(event),
            moment: moment(),
        },
    )
}

#[test]
fn a_reader_begins_a_session_sends_steers_queues_and_interrupts() {
    let mut model = model();

    // The Landing's first Prompt claims a Provisional Session and asks for it.
    write(&mut model, "Fix the bug");
    let applied = submit(&mut model, PromptDelivery::Steer);
    assert_eq!(
        applied.submitted,
        Some(SubmissionOutcome::Claimed { retried: false })
    );
    let ClientTransition::CreateSession {
        request: creation, ..
    } = applied.transition
    else {
        panic!("the claim asks for its Session");
    };
    let first = creation.prompt;
    assert_eq!(
        model.provisional().map(|claim| claim.prompt().id),
        Some(first.id)
    );

    // The Server answers with the Session it made, Working on that Prompt,
    // which stands in the claim's place.
    let mut made = holding(
        &snapshot(),
        &first,
        PromptDelivery::Steer,
        PromptStatus::Delivered,
    );
    made.turns = vec![turn(Some(first.id), TurnStatus::Active)];
    let applied = apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(made.clone()),
            moment: moment(),
        },
    );
    assert!(applied.released.is_some(), "the claim is let go of");
    assert_eq!(applied.transition, ClientTransition::Continue);
    let session = model.in_outlook(made.session.id);
    assert!(model.provisional().is_none());
    assert_eq!(model.open().reference(), Some(&session));
    assert_eq!(model.draft_in_view(), DraftKey::Session(session.clone()));

    // A Prompt sent while the Turn works steers it, and is drawn from this
    // Client's hand until the Session reports it.
    write(&mut model, "Look at the tests too");
    let applied = submit(&mut model, PromptDelivery::Steer);
    assert_eq!(applied.submitted, Some(SubmissionOutcome::Admitted));
    let (asked, steer) = admitted(&applied);
    assert_eq!(asked, session);
    assert_eq!(steer.delivery, PromptDelivery::Steer);
    apply(
        &mut model,
        ClientEvent::PromptAdmitted {
            session: session.clone(),
            prompt_id: steer.prompt.id,
        },
    );
    let steering = holding(
        &made,
        &steer.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &steering);
    assert!(model.drafts().is_empty(&DraftKey::Session(session.clone())));
    assert!(
        model
            .pending_prompts(made.session.id)
            .iter()
            .any(|pending| pending.prompt.id == steer.prompt.id)
    );

    // A Prompt queued waits to begin a Turn of its own, and the reader takes
    // the queue to promote it to a steer of the working Turn.
    write(&mut model, "Then update the changelog");
    let (_, queued) = admitted(&submit(&mut model, PromptDelivery::Queue));
    assert_eq!(queued.delivery, PromptDelivery::Queue);
    land(
        &mut model,
        &holding(
            &steering,
            &queued.prompt,
            PromptDelivery::Queue,
            PromptStatus::Pending,
        ),
    );
    act(&mut model, ReaderAct::OpenQueuedPrompts);
    assert_eq!(
        act(&mut model, ReaderAct::PromoteSelectedPrompt).transition,
        ClientTransition::PromotePrompt {
            session: session.clone(),
            prompt_id: queued.prompt.id
        }
    );

    // The interrupt asks for a second press, then stops the working Turn.
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert!(matches!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation {
            turn_id: Some(_),
            ..
        }
    ));
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment())).transition,
        ClientTransition::InterruptSession { session }
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn an_interrupt_confirmed_while_the_session_is_claimed_is_sent_once_it_arrives() {
    let mut model = model();
    write(&mut model, "Begin");
    let ClientTransition::CreateSession {
        request: creation, ..
    } = submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the claim asks for its Session");
    };
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment())).transition,
        ClientTransition::Continue,
        "nothing to send it to yet"
    );

    let mut made = snapshot();
    made.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let made = holding(
        &made,
        &creation.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    let applied = apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(made.clone()),
            moment: moment(),
        },
    );
    let session = model.in_outlook(made.session.id);
    assert_eq!(
        applied.transition,
        ClientTransition::InterruptSession {
            session: session.clone()
        }
    );

    // The Prompt the interrupt withdraws comes back to the draft.
    let mut withdrawn = made.clone();
    withdrawn.revision = shaman_protocol::SessionRevision(made.revision.0 + 1);
    withdrawn.prompts[0].status = PromptStatus::Cancelled;
    land(&mut model, &withdrawn);
    assert_eq!(model.drafts().text(&DraftKey::Session(session)), "Begin");
}

#[test]
fn a_root_session_whose_turn_settles_while_open_is_reported_viewed() {
    let mut session = snapshot();
    let working = turn(None, TurnStatus::Active);
    session.turns = vec![working.clone()];
    let mut model = open_on(&session);

    // An update that settles nothing asks nothing.
    let unsettled = crate::fixtures::update(
        &mut model,
        &session,
        vec![shaman_protocol::SessionChange::SessionStatusChanged {
            status: shaman_protocol::SessionStatus::Active,
        }],
    );
    assert_eq!(unsettled.transition, ClientTransition::Continue);

    let mut at = session.clone();
    at.revision = shaman_protocol::SessionRevision(session.revision.0 + 1);
    let settled = crate::fixtures::update(
        &mut model,
        &at,
        vec![shaman_protocol::SessionChange::TurnStatusChanged {
            turn_id: working.id,
            status: TurnStatus::Completed,
            settled_at: Some(shaman_protocol::SessionTimestamp(2_000)),
        }],
    );

    assert_eq!(
        settled.transition,
        ClientTransition::ViewSession(model.in_outlook(session.session.id))
    );
}

#[test]
fn a_deleted_open_session_ends_with_its_draft_and_what_was_asked_of_it() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "Never sent");
    let (_, steer) = admitted(&submit(&mut model, PromptDelivery::Steer));
    // The Leader would stand across anything that leaves the keys alone.
    act(&mut model, ReaderAct::BeginLeader);

    let applied = lifecycle(
        &mut model,
        ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: session.session.id,
        }),
    );

    assert_eq!(applied.ended, Some(reference.clone()));
    assert!(model.has_departed(&reference));
    assert!(model.open().route().is_none());
    assert!(!model.drafts().holds(&DraftKey::Session(reference)));
    assert!(model.pending_prompts(session.session.id).is_empty());
    assert!(
        model
            .pending_prompts(session.session.id)
            .iter()
            .all(|pending| pending.prompt.id != steer.prompt.id)
    );
    assert_eq!(
        model.composer_line(),
        Some("Session ended because it was deleted")
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn a_reconciled_catalog_without_the_open_session_ends_it_too() {
    let session = snapshot();
    let mut model = open_on(&session);

    let applied = lifecycle(
        &mut model,
        ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            workspace_paths: WorkspacePaths::default(),
            revision: SessionCatalogRevision::INITIAL,
            session_ids: Vec::new(),
            checkout_states: Vec::new(),
        }),
    );

    assert_eq!(applied.ended, Some(model.in_outlook(session.session.id)));
}

#[test]
fn another_sessions_deletion_leaves_the_open_one_alone() {
    let session = snapshot();
    let mut model = open_on(&session);

    let applied = lifecycle(
        &mut model,
        ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: SessionId::new(),
        }),
    );

    assert!(applied.ended.is_none());
    assert!(model.open().projection().is_some());
}

#[test]
fn turning_the_outlook_while_a_prompt_is_on_its_way_lets_it_go_and_leaves_the_session() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "Steer");
    let (_, steer) = admitted(&submit(&mut model, PromptDelivery::Steer));

    act(
        &mut model,
        ReaderAct::TurnOutlook(Outlook::Remote("studio".to_owned())),
    );

    assert_eq!(model.outlook(), &Outlook::Remote("studio".to_owned()));
    assert!(model.open().route().is_none());
    assert!(!model.submission_pending());
    assert!(
        model
            .pending_prompts(session.session.id)
            .iter()
            .all(|pending| pending.prompt.id != steer.prompt.id)
    );
}

#[test]
fn a_remote_left_brings_the_open_sessions_draft_home_and_gives_back_what_was_on_its_way() {
    let mut model = model();
    act(
        &mut model,
        ReaderAct::TurnOutlook(Outlook::Remote("studio".to_owned())),
    );
    let session = snapshot();
    let reference = model.in_outlook(session.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: moment(),
        },
    );
    write(&mut model, "Going home");
    admitted(&submit(&mut model, PromptDelivery::Steer));
    write(&mut model, " and more");

    let applied = apply(
        &mut model,
        ClientEvent::RemoteLeft {
            origin: Outlook::Remote("studio".to_owned()),
            message: "studio is gone".to_owned(),
        },
    );

    assert_eq!(applied.ended, Some(reference.clone()));
    assert!(!model.submission_pending());
    assert_eq!(model.composer_line(), Some("studio is gone"));
    assert!(model.view(&reference).is_none());
    assert!(model.drafts().holds(&DraftKey::Landing));
}

#[test]
fn a_compaction_is_refused_before_anything_is_sent_where_the_catalog_says_it_must_be() {
    let mut model = model();
    let compact = |model: &mut ClientModel, instructions: Option<&str>| {
        command(
            model,
            SemanticCommandId::SessionCompact,
            instructions.map_or(CommandSubject::View, |text| {
                CommandSubject::Text(text.to_owned())
            }),
            CommandContext::default(),
        )
        .transition
    };

    assert_eq!(compact(&mut model, None), ClientTransition::Continue);
    assert_eq!(
        model.composer_line(),
        Some("Open a session to compact its context")
    );

    // An ACP Provider whose catalog declares no manual Compaction is refused
    // by the name its catalog gives it.
    let session = on_provider(snapshot(), "gemini");
    let mut model = open_on(&session);
    let declaring = |manual_compaction| ProviderCapabilities {
        manual_compaction,
        ..ProviderCapabilities::default()
    };
    hear_catalog(
        &mut model,
        &Outlook::Local,
        vec![acp(
            "gemini",
            "Gemini",
            declaring(ManualCompaction::Unsupported),
        )],
    );
    assert_eq!(compact(&mut model, None), ClientTransition::Continue);
    assert_eq!(
        model.composer_line(),
        Some("Gemini compacts only when it chooses to, so it can't be asked to compact now")
    );

    // Once it compacts on request, a bare `/compact` goes and one carrying
    // instructions it takes none of is refused.
    hear_catalog(
        &mut model,
        &Outlook::Local,
        vec![acp(
            "gemini",
            "Gemini",
            declaring(ManualCompaction::Supported),
        )],
    );
    assert_eq!(
        compact(&mut model, Some("keep the plan")),
        ClientTransition::Continue
    );
    assert_eq!(
        model.composer_line(),
        Some("Gemini takes no instructions for a compaction; send /compact on its own")
    );
    assert_eq!(
        compact(&mut model, None),
        ClientTransition::CompactSession {
            session: model.in_outlook(session.session.id),
            request: CompactSessionRequest { instructions: None },
        }
    );
    assert_eq!(model.composer_line(), None);
}

/// A Native Provider from a Server too old to name capabilities keeps what
/// it declared then: Codex compacts on request but takes no instructions.
#[test]
fn a_native_provider_whose_catalog_names_no_capabilities_compacts_as_it_always_has() {
    let session = on_provider(snapshot(), "codex");
    let mut model = open_on(&session);
    hear_catalog(
        &mut model,
        &Outlook::Local,
        vec![listed("codex", "Codex", None, None)],
    );
    let applied = command(
        &mut model,
        SemanticCommandId::SessionCompact,
        CommandSubject::Text("keep the plan".to_owned()),
        CommandContext::default(),
    );
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(
        model.composer_line(),
        Some("Codex takes no instructions for a compaction; send /compact on its own")
    );
}

#[test]
fn a_move_is_asked_of_the_open_session_and_its_answer_said_beneath_its_composer() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);

    let refused = command(
        &mut model,
        SemanticCommandId::SessionMove,
        CommandSubject::Text(root().join("elsewhere").display().to_string()),
        CommandContext {
            in_sidekick_workspace: true,
        },
    );
    assert_eq!(refused.transition, ClientTransition::Continue);
    assert_eq!(
        model.composer_line(),
        Some("A sidekick's session never moves: the sidekick workspace is what makes it one")
    );

    let picker = command(
        &mut model,
        SemanticCommandId::SessionMove,
        CommandSubject::View,
        CommandContext {
            in_sidekick_workspace: false,
        },
    );
    assert_eq!(picker.opens_move_picker, Some(reference.clone()));

    let asked = command(
        &mut model,
        SemanticCommandId::SessionMove,
        CommandSubject::Text(root().join("elsewhere").display().to_string()),
        CommandContext {
            in_sidekick_workspace: false,
        },
    );
    assert!(matches!(
        asked.transition,
        ClientTransition::MoveSession {
            request: shaman_protocol::MoveSessionRequest {
                destination: MoveDestination::Directory { .. }
            },
            ..
        }
    ));
    assert!(model.is_moving(&reference));

    apply(
        &mut model,
        ClientEvent::SessionMoveFailed {
            session: reference.clone(),
            error: "no such directory".to_owned(),
        },
    );
    assert!(!model.is_moving(&reference));
    assert_eq!(model.composer_line(), Some("no such directory"));
}

/// A Session working on a Command that streams its output, at an Activity
/// of `id`.
fn running_command(id: ActivityId) -> SessionSnapshot {
    let mut session = snapshot();
    let working = turn(None, TurnStatus::Active);
    session.activities.push(Activity::Command {
        read: None,
        id,
        turn_id: working.id,
        status: ActivityStatus::Active,
        command: "cargo test".to_owned(),
        cwd: None,
        output: "running".to_owned(),
        output_truncated: false,
        exit_status: None,
    });
    session
        .transcript
        .push(TranscriptItem::Activity { activity_id: id });
    session.turns = vec![working];
    session
}

#[test]
fn a_command_shown_long_enough_grows_on_the_tick_and_lets_its_growth_go_once_it_settles() {
    let mut model = model();
    let mut settings = EffectiveSettings::default();
    settings.transcript.command_auto_expand = CommandAutoExpand::AfterMillis(500);
    // A lone Command stands as its own unit, not a collapsed Group's member,
    // whose growth would wait for the Group to open.
    settings.transcript.groups = shaman_protocol::GroupPosture::Off;
    apply(
        &mut model,
        ClientEvent::SettingsReported(Box::new(SettingsSnapshot {
            settings,
            pinned: Default::default(),
            diagnostics: Vec::new(),
        })),
    );
    let command = ActivityId::new();
    let session = running_command(command);
    let opened = crate::fixtures::start();
    let target = model.in_outlook(session.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(target.clone(), crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment_at(opened),
        },
    );

    apply(
        &mut model,
        ClientEvent::Tick(moment_at(opened + Duration::from_millis(100))),
    );
    let view = model.view(&target).expect("the open Session's view");
    assert!(view.can_auto_promote(command), "too soon to grow");

    apply(
        &mut model,
        ClientEvent::Tick(moment_at(opened + Duration::from_millis(600))),
    );
    let view = model.view(&target).expect("the open Session's view");
    assert!(!view.can_auto_promote(command));
    assert_eq!(view.fold_step(command, FoldStep::Folded), FoldStep::Peek);

    let mut settled = session.clone();
    settled.revision = shaman_protocol::SessionRevision(2);
    if let Activity::Command { status, .. } = &mut settled.activities[0] {
        *status = ActivityStatus::Completed;
    }
    land(&mut model, &settled);
    let view = model.view(&target).expect("the open Session's view");
    assert!(view.can_auto_promote(command), "its growth was let go");
}

/// The model opened on `session` under Settings that grow a running command at
/// once, its Groups as `groups` says.
fn growing_under(session: &SessionSnapshot, groups: shaman_protocol::GroupPosture) -> ClientModel {
    let mut model = model();
    let mut settings = EffectiveSettings::default();
    settings.transcript.command_auto_expand = CommandAutoExpand::AfterMillis(0);
    settings.transcript.groups = groups;
    apply(
        &mut model,
        ClientEvent::SettingsReported(Box::new(SettingsSnapshot {
            settings,
            pinned: Default::default(),
            diagnostics: Vec::new(),
        })),
    );
    let target = model.in_outlook(session.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(target, crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    );
    model
}

#[test]
fn a_running_command_is_owed_its_growth_only_where_the_reader_sees_it_and_set_it_no_step() {
    let command = ActivityId::new();
    let mut session = running_command(command);
    // A second command beside it, so the two stand as one Group.
    let mut beside = session.activities[0].clone();
    let other = ActivityId::new();
    if let Activity::Command { id, .. } = &mut beside {
        *id = other;
    }
    session.activities.push(beside);
    session
        .transcript
        .push(TranscriptItem::Activity { activity_id: other });

    let model = growing_under(&session, shaman_protocol::GroupPosture::Collapsed);
    assert!(
        !model.owes_live_output_growth(),
        "hidden in a collapsed Group, it is owed nothing until the Group opens"
    );

    let mut model = growing_under(&session, shaman_protocol::GroupPosture::Off);
    assert!(
        model.owes_live_output_growth(),
        "shown, it is owed its growth"
    );
    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: command,
            fold: FoldDisclosure::Binary { folded: true },
            press: FoldDisclosure::Binary { folded: true }.header_press(),
        }),
    );
    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: other,
            fold: FoldDisclosure::Binary { folded: true },
            press: FoldDisclosure::Binary { folded: true }.header_press(),
        }),
    );
    assert!(
        !model.owes_live_output_growth(),
        "a step the reader set is owed no growth"
    );
}

#[test]
fn a_hydrating_session_renews_what_a_client_draws_from() {
    let session = snapshot();
    let mut model = model();
    let before = model.transcript_generation();

    let model = {
        let target = model.in_outlook(session.session.id);
        act(
            &mut model,
            ReaderAct::OpenSession(target, crate::fixtures::moment()),
        );
        apply(
            &mut model,
            ClientEvent::SessionAttached {
                snapshot: Box::new(session),
                moment: moment(),
            },
        );
        model
    };

    assert_ne!(model.transcript_generation(), before);
}

#[test]
fn pressing_a_unit_opens_and_folds_it_by_the_steps_its_fold_was_drawn_with() {
    let command = ActivityId::new();
    let session = running_command(command);
    let mut model = open_on(&session);
    let view_of = |model: &ClientModel| {
        model
            .view(&model.in_outlook(session.session.id))
            .expect("the open Session's view")
            .fold_step(command, FoldStep::Folded)
    };
    let press = |on_marker, on_header, hides_content| UnitPress {
        on_marker,
        on_header,
        hides_content,
    };

    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: command,
            fold: FoldDisclosure::Staged(FoldStep::Folded),
            press: press(false, true, true),
        }),
    );
    assert_eq!(view_of(&model), FoldStep::Peek);
    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: command,
            fold: FoldDisclosure::Staged(FoldStep::Peek),
            press: press(true, false, true),
        }),
    );
    assert_eq!(view_of(&model), FoldStep::Expanded);
    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: command,
            fold: FoldDisclosure::Staged(FoldStep::Expanded),
            press: press(false, false, false),
        }),
    );
    assert_eq!(
        view_of(&model),
        FoldStep::Expanded,
        "a press off the header does nothing"
    );
    act(
        &mut model,
        ReaderAct::Press(PressedUnit::Activity {
            activity_id: command,
            fold: FoldDisclosure::Staged(FoldStep::Expanded),
            press: press(false, true, false),
        }),
    );
    assert_eq!(view_of(&model), FoldStep::Folded);
}

#[test]
fn a_groups_posture_is_left_alone_while_grouping_is_off() {
    let session = snapshot();
    let mut model = model();
    let mut settings = EffectiveSettings::default();
    settings.transcript.groups = shaman_protocol::GroupPosture::Off;
    apply(
        &mut model,
        ClientEvent::SettingsReported(Box::new(SettingsSnapshot {
            settings,
            pinned: Default::default(),
            diagnostics: Vec::new(),
        })),
    );
    let target = model.in_outlook(session.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(target.clone(), crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: moment(),
        },
    );
    let group = ActivityId::new();
    let collapsed = model.view(&target).expect("the view").is_collapsed(group);

    let groups_toggle = |model: &mut ClientModel| {
        command(
            model,
            SemanticCommandId::TranscriptGroupsToggle,
            CommandSubject::View,
            CommandContext::default(),
        )
    };
    groups_toggle(&mut model);
    assert_eq!(
        model.view(&target).expect("the view").is_collapsed(group),
        collapsed,
        "with grouping off the posture is not flipped unseen"
    );

    let mut grouped = EffectiveSettings::default();
    grouped.transcript.groups = shaman_protocol::GroupPosture::Collapsed;
    apply(
        &mut model,
        ClientEvent::SettingsReported(Box::new(SettingsSnapshot {
            settings: grouped,
            pinned: Default::default(),
            diagnostics: Vec::new(),
        })),
    );
    groups_toggle(&mut model);
    assert_ne!(
        model.view(&target).expect("the view").is_collapsed(group),
        collapsed,
        "with grouping on it flips"
    );
}

#[test]
fn an_origins_change_passed_over_says_it_is_newer() {
    let mut model = model();
    let studio = Outlook::Remote("studio".to_owned());

    let applied = crate::fixtures::catalog(&mut model, &studio, ManagedEvent::ChangeSkipped);

    assert_eq!(applied.newer, Some(studio));
}

fn attach(model: &mut ClientModel, session: &SessionSnapshot) -> Applied {
    let target = model.in_outlook(session.session.id);
    act(
        model,
        ReaderAct::OpenSession(target, crate::fixtures::moment()),
    );
    apply(
        model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    )
}

#[test]
fn attaching_a_root_session_asks_to_view_it_and_a_subagents_asks_nothing() {
    let mut model = model();
    let root_session = snapshot();

    assert_eq!(
        attach(&mut model, &root_session).transition,
        ClientTransition::ViewSession(model.in_outlook(root_session.session.id))
    );

    let mut child = snapshot();
    child.session.parent = Some(root_session.session.id);
    assert_eq!(
        attach(&mut model, &child).transition,
        ClientTransition::Continue
    );
}

#[test]
fn attaching_one_session_over_another_asks_to_view_the_one_attached() {
    let first = snapshot();
    let second = snapshot();
    let mut model = open_on(&first);

    assert_eq!(
        attach(&mut model, &second).transition,
        ClientTransition::ViewSession(model.in_outlook(second.session.id))
    );
}

#[test]
fn opening_the_landing_passes_over_what_the_left_sessions_stream_still_sends() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "left behind");

    let applied = crate::fixtures::open_landing(&mut model);
    assert!(applied.left);
    assert!(model.drafts().is_empty(&DraftKey::Landing));

    let mut later = session.clone();
    later.revision = shaman_protocol::SessionRevision(2);
    let taken = land(&mut model, &later)
        .taken
        .expect("a stream event is taken");
    assert!(!taken.landed, "the left Session's stream is passed over");
    assert!(model.open().route().is_none());
}

#[test]
fn the_sessions_a_client_lists_beneath_the_open_one_keep_an_interrupt_standing_while_it_stays_open()
{
    let beneath = |working| Moment {
        now: crate::fixtures::start(),
        sessions_beneath_working: working,
    };
    let session = snapshot();
    let mut model = open_on(&session);

    act(&mut model, ReaderAct::RequestInterrupt(beneath(false)));
    assert_eq!(
        model.composer_mode(),
        ComposerMode::Draft,
        "an idle Session with nothing working beneath it has nothing to stop"
    );

    act(&mut model, ReaderAct::RequestInterrupt(beneath(true)));
    let armed = ComposerMode::InterruptConfirmation {
        turn_id: None,
        armed_at: crate::fixtures::start(),
    };
    assert_eq!(model.composer_mode(), armed);
    apply(&mut model, ClientEvent::Tick(beneath(true)));
    assert_eq!(
        model.composer_mode(),
        armed,
        "the confirmation stands while the Sessions beneath work"
    );

    apply(&mut model, ClientEvent::Tick(beneath(false)));
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn settling_a_session_asks_its_server_to_and_leaves_the_open_one_only_once_it_is_settled() {
    let snapshot = crate::fixtures::snapshot();
    let mut model = crate::fixtures::open_on(&snapshot);
    let open = model.open().route().cloned().expect("a Session is open");
    for settled in [true, false] {
        let applied = crate::fixtures::act(
            &mut model,
            ReaderAct::Settle {
                session: open.clone(),
                settled,
            },
        );
        assert_eq!(
            applied.transition,
            ClientTransition::SettleSession {
                session: open.clone(),
                settled,
            }
        );
        assert_eq!(
            model.open().route(),
            Some(&open),
            "asking moves nothing until the Server answers"
        );
    }
    // Another Session settled leaves the reader where they are.
    let elsewhere = SessionReference::new(Outlook::Local, shaman_protocol::SessionId::new());
    let applied = crate::fixtures::apply(
        &mut model,
        ClientEvent::SessionSettled { session: elsewhere },
    );
    assert!(!applied.left);
    assert_eq!(model.open().route(), Some(&open));
    // The one open settled, the reader is left on the Landing, as beginning anew leaves them.
    let applied = crate::fixtures::apply(
        &mut model,
        ClientEvent::SessionSettled {
            session: open.clone(),
        },
    );
    assert!(applied.left, "the stream of the Session left is let go of");
    assert!(model.open().route().is_none(), "on the Landing");
}

#[test]
fn a_session_settled_while_it_is_on_its_way_open_is_left_too() {
    let mut model = crate::fixtures::model();
    let opening = model.in_outlook(shaman_protocol::SessionId::new());
    crate::fixtures::act(
        &mut model,
        ReaderAct::OpenSession(opening.clone(), crate::fixtures::moment()),
    );
    assert_eq!(model.open().route(), Some(&opening));
    let applied =
        crate::fixtures::apply(&mut model, ClientEvent::SessionSettled { session: opening });
    assert!(applied.left);
    assert!(model.open().route().is_none());
}
