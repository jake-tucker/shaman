//! The composer's modes and the interrupt, through the model's entrance with
//! no Server and no runtime: the reader's presses in, what holds the keys and
//! what is asked out.

use std::time::Duration;

use shaman_protocol::{
    Prompt, PromptDelivery, PromptId, PromptOrder, PromptStatus, SessionRevision, SessionTimestamp,
    TurnStatus,
};

use super::*;
use crate::{
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    fixtures::{act, apply, land, model, moment_at, open_on, snapshot, submit, turn, write},
};

fn queued(text: &str, order: u64) -> Prompt {
    Prompt {
        id: PromptId::new(),
        text: text.to_owned(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        admission_order: PromptOrder(order),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    }
}

#[test]
fn the_queued_prompts_take_the_keys_and_hand_the_one_selected_to_the_act_asked() {
    let mut session = snapshot();
    let first = queued("first", 1);
    let second = queued("second", 2);
    session.prompts = vec![second.clone(), first.clone()];
    let mut model = open_on(&session);

    act(&mut model, ReaderAct::OpenQueuedPrompts);
    assert_eq!(
        model.composer_mode(),
        ComposerMode::QueuedPrompts { selected: first.id },
        "the earliest admitted is selected first"
    );
    act(
        &mut model,
        ReaderAct::SelectQueuedPrompt(QueuedPromptStep::Next),
    );
    act(
        &mut model,
        ReaderAct::SelectQueuedPrompt(QueuedPromptStep::Next),
    );
    assert_eq!(
        model.composer_mode(),
        ComposerMode::QueuedPrompts {
            selected: second.id
        }
    );

    let applied = act(&mut model, ReaderAct::CancelSelectedPrompt);
    assert_eq!(
        applied.transition,
        ClientTransition::CancelPrompt {
            session: model.in_outlook(session.session.id),
            prompt_id: second.id
        }
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn with_nothing_queued_the_keys_stay_with_the_draft() {
    let mut model = open_on(&snapshot());

    act(&mut model, ReaderAct::OpenQueuedPrompts);

    assert_eq!(model.composer_mode(), ComposerMode::Draft);
    assert_eq!(
        act(&mut model, ReaderAct::PromoteSelectedPrompt).transition,
        ClientTransition::Continue
    );
}

#[test]
fn the_leader_holds_the_keys_until_they_are_given_back() {
    let mut model = model();

    act(&mut model, ReaderAct::BeginLeader);
    assert_eq!(model.composer_mode(), ComposerMode::Leader);
    act(&mut model, ReaderAct::CloseComposerMode);
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn a_selection_whose_prompt_leaves_the_queue_moves_to_the_first_still_queued() {
    let mut session = snapshot();
    let first = queued("first", 1);
    let second = queued("second", 2);
    session.prompts = vec![first.clone(), second.clone()];
    let mut model = open_on(&session);
    act(&mut model, ReaderAct::OpenQueuedPrompts);

    let mut next = session.clone();
    next.revision = SessionRevision(2);
    next.prompts[0].status = PromptStatus::Delivered;
    land(&mut model, &next);

    assert_eq!(
        model.composer_mode(),
        ComposerMode::QueuedPrompts {
            selected: second.id
        }
    );
}

#[test]
fn an_interrupt_asks_for_a_second_press_and_then_stops_the_working_turn_keeping_it_open() {
    let mut session = snapshot();
    let working = turn(None, TurnStatus::Active);
    session.turns = vec![working.clone()];
    let mut model = open_on(&session);
    let now = crate::fixtures::start();

    act(&mut model, ReaderAct::RequestInterrupt(moment_at(now)));
    assert_eq!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation {
            turn_id: Some(working.id),
            armed_at: now
        }
    );

    let reference = model.in_outlook(session.session.id);
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment_at(now))).transition,
        ClientTransition::InterruptSession {
            session: reference.clone()
        }
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
    let view = model.view(&reference).expect("the open Session's view");
    view.toggle_turn(working.id);
    assert!(
        view.is_turn_folded(working.id),
        "the interrupt had opened the Turn's Fold, so toggling folds it"
    );
}

#[test]
fn a_confirmation_left_too_long_lapses_on_the_tick() {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&session);
    let armed = crate::fixtures::start();
    act(&mut model, ReaderAct::RequestInterrupt(moment_at(armed)));

    apply(
        &mut model,
        ClientEvent::Tick(moment_at(armed + Duration::from_millis(1))),
    );
    assert!(matches!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation { .. }
    ));

    let late = armed + INTERRUPT_CONFIRMATION_TIMEOUT;
    apply(&mut model, ClientEvent::Tick(moment_at(late)));
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn a_confirmation_pressed_too_late_is_a_first_press_again() {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&session);
    let armed = crate::fixtures::start();
    act(&mut model, ReaderAct::RequestInterrupt(moment_at(armed)));

    let late = armed + INTERRUPT_CONFIRMATION_TIMEOUT + Duration::from_millis(1);
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment_at(late))).transition,
        ClientTransition::Continue
    );
    assert_eq!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation {
            turn_id: session.turns.first().map(|turn| turn.id),
            armed_at: late
        },
        "the late press arms the gesture afresh"
    );
}

#[test]
fn with_nothing_to_stop_the_interrupt_key_is_inert() {
    let mut model = open_on(&snapshot());

    act(
        &mut model,
        ReaderAct::RequestInterrupt(moment_at(crate::fixtures::start())),
    );

    assert_eq!(model.composer_mode(), ComposerMode::Draft);
    assert_eq!(model.interrupt_target(false), None);
    assert_eq!(
        model.interrupt_target(true),
        Some(InterruptTarget::Subagents),
        "working Subagents the Client lists keep the Session going"
    );
}

#[test]
fn a_provisional_session_holds_a_confirmed_interrupt_until_its_session_arrives() {
    let mut model = model();
    write(&mut model, "Begin");
    submit(&mut model, PromptDelivery::Steer);
    let now = crate::fixtures::start();

    act(&mut model, ReaderAct::RequestInterrupt(moment_at(now)));
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment_at(now))).transition,
        ClientTransition::Continue
    );

    assert!(
        model
            .provisional()
            .is_some_and(crate::submission::ProvisionalSession::interrupt_intent)
    );
    act(&mut model, ReaderAct::RequestInterrupt(moment_at(now)));
    assert_eq!(
        model.composer_mode(),
        ComposerMode::Draft,
        "a claim holding the interrupt arms nothing more"
    );
}

#[test]
fn a_monitoring_sessions_interrupt_stops_its_watches_and_says_so_until_that_fails() {
    let mut session = snapshot();
    session.session.monitoring_since = Some(SessionTimestamp(7));
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    let now = crate::fixtures::start();

    act(&mut model, ReaderAct::RequestInterrupt(moment_at(now)));
    act(&mut model, ReaderAct::ConfirmInterrupt(moment_at(now)));
    assert!(model.watch_stop_requested(&reference, SessionTimestamp(7)));

    apply(
        &mut model,
        ClientEvent::SessionOperationFailed {
            asked_from: Some(reference.clone()),
            error: "could not stop".to_owned(),
        },
    );
    assert!(!model.watch_stop_requested(&reference, SessionTimestamp(7)));
    assert_eq!(model.composer_line(), Some("could not stop"));
}

#[test]
fn editing_a_queued_prompt_waits_for_cancel_then_restores_bindings_and_pushes_prior_draft_to_history()
 {
    use shaman_protocol::{
        AttachmentBinding, AttachmentId, PromptDelivery, SessionChange, SkillId, SkillInvocation,
        TextSpan,
    };

    let mut session = snapshot();
    let attachment_id = AttachmentId::new("att-1");
    let skill_id = SkillId::new("review");
    let mut prompt = queued("[Image 1] $review check this", 1);
    prompt.attachments = vec![AttachmentBinding {
        label: "[Image 1]".to_owned(),
        attachment_id: attachment_id.clone(),
        span: TextSpan { start: 0, end: 9 },
    }];
    prompt.skill_invocations = vec![SkillInvocation {
        skill_id: skill_id.clone(),
        name: "review".to_owned(),
        scope: None,
        span: TextSpan { start: 10, end: 17 },
    }];
    session.prompts = vec![prompt.clone()];
    let mut model = open_on(&session);
    let key = crate::draft::DraftKey::Session(model.in_outlook(session.session.id));
    write(&mut model, "In-progress thought");

    act(&mut model, ReaderAct::OpenQueuedPrompts);
    let applied = act(&mut model, ReaderAct::EditSelectedPrompt);
    assert_eq!(
        applied.transition,
        ClientTransition::CancelPrompt {
            session: model.in_outlook(session.session.id),
            prompt_id: prompt.id,
        }
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
    assert_eq!(
        model.drafts().text(&key),
        "In-progress thought",
        "draft stays untouched until the Server confirms cancellation"
    );

    // Server confirms cancellation -> Prompt and its bindings move into the draft, prior draft goes
    // into Prompt history, and `applied.edited_prompt` signals the Client to focus the composer.
    let confirmed = apply(
        &mut model,
        ClientEvent::Session {
            event: crate::events::SessionEvent::Updated(shaman_protocol::SessionUpdate {
                session_id: session.session.id,
                revision: SessionRevision(session.revision.0 + 1),
                changes: vec![SessionChange::PromptStatusChanged {
                    prompt_id: prompt.id,
                    status: PromptStatus::Cancelled,
                }],
            }),
            moment: crate::fixtures::moment(),
        },
    );
    assert!(confirmed.edited_prompt);
    assert_eq!(model.drafts().text(&key), "[Image 1] $review check this");
    assert_eq!(
        model.drafts().bound_attachments(&key),
        vec![attachment_id],
        "attachments stay bound when editing a queued Prompt"
    );
    assert!(
        model
            .drafts()
            .get(&key)
            .expect("draft")
            .valid_skill_ids()
            .contains(&skill_id),
        "skill invocations stay bound when editing a queued Prompt"
    );

    // Resubmitting sends a fresh PromptId because the old one is cancelled.
    let resubmitted = match submit(&mut model, PromptDelivery::Queue).transition {
        ClientTransition::AdmitPrompt { request, .. } => request.prompt.id,
        other => panic!("expected admission, got {other:?}"),
    };
    assert_ne!(resubmitted, prompt.id);

    // The draft that was being typed was saved into Prompt history.
    let draft = model.drafts_mut().draft_mut(key);
    assert!(draft.recall_previous().is_some());
    assert_eq!(draft.text(), "In-progress thought");
}

#[test]
fn editing_a_queued_prompt_that_gets_delivered_first_leaves_draft_and_history_untouched() {
    let mut session = snapshot();
    let prompt = queued("About to start", 1);
    session.prompts = vec![prompt.clone()];
    let mut model = open_on(&session);
    let key = crate::draft::DraftKey::Session(model.in_outlook(session.session.id));
    write(&mut model, "Keep my draft");

    act(&mut model, ReaderAct::EditQueuedPrompt(prompt.id));
    let mut delivered = session.clone();
    delivered.revision = SessionRevision(session.revision.0 + 1);
    delivered.prompts[0].status = PromptStatus::Delivered;
    land(&mut model, &delivered);

    assert_eq!(model.drafts().text(&key), "Keep my draft");
    assert!(
        model
            .drafts_mut()
            .draft_mut(key.clone())
            .recall_previous()
            .is_none(),
        "nothing was pushed into history"
    );
    // The awaited edit was dropped on delivery, so a later fresh snapshot missing the prompt does
    // not restore it either.
    model.note_run_ended();
    let mut without = delivered;
    without.revision = SessionRevision(without.revision.0 + 1);
    without.prompts.clear();
    land(&mut model, &without);
    assert_eq!(model.drafts().text(&key), "Keep my draft");
}

#[test]
fn cancel_selected_prompt_clears_composer_line_and_skips_unadmitted_prompts() {
    use shaman_protocol::PromptDelivery;

    let mut session = snapshot();
    let admitted = queued("Admitted", 1);
    session.prompts = vec![admitted.clone()];
    let mut model = open_on(&session);
    model.say("Previous refusal");

    act(&mut model, ReaderAct::OpenQueuedPrompts);
    let applied = act(&mut model, ReaderAct::CancelSelectedPrompt);
    assert_eq!(
        applied.transition,
        ClientTransition::CancelPrompt {
            session: model.in_outlook(session.session.id),
            prompt_id: admitted.id,
        }
    );
    assert_eq!(model.composer_line(), None);

    // An in-flight (not yet admitted) queued prompt cannot be cancelled via CancelSelectedPrompt.
    let session_empty = snapshot();
    let mut model2 = open_on(&session_empty);
    write(&mut model2, "Still queueing");
    submit(&mut model2, PromptDelivery::Queue);
    act(&mut model2, ReaderAct::OpenQueuedPrompts);
    assert_eq!(
        act(&mut model2, ReaderAct::CancelSelectedPrompt).transition,
        ClientTransition::Continue
    );
}

#[test]
fn direct_promote_and_cancel_act_on_the_named_prompt_including_on_a_pre_b3_idle_remote() {
    use shaman_protocol::Outlook;

    let mut session = snapshot();
    let first = queued("first", 1);
    let second = queued("second", 2);
    session.prompts = vec![first.clone(), second.clone()];
    let mut model = open_on(&session);

    let promoted = act(&mut model, ReaderAct::PromoteQueuedPrompt(second.id));
    assert_eq!(
        promoted.transition,
        ClientTransition::PromotePrompt {
            session: model.in_outlook(session.session.id),
            prompt_id: second.id,
        }
    );
    let cancelled = act(&mut model, ReaderAct::CancelQueuedPrompt(first.id));
    assert_eq!(
        cancelled.transition,
        ClientTransition::CancelPrompt {
            session: model.in_outlook(session.session.id),
            prompt_id: first.id,
        }
    );

    // Toward a pre-B3 Remote whose idle Session still reports a queued Prompt: shown as reported
    // and its cancel asks that Remote to cancel it.
    let remote = Outlook::Remote("legacy".to_owned());
    act(&mut model, ReaderAct::TurnOutlook(remote.clone()));
    let mut remote_session = snapshot();
    let stranded = queued("left on idle remote", 1);
    remote_session.prompts = vec![stranded.clone()];
    let remote_ref = SessionReference::new(remote, remote_session.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(remote_ref.clone(), crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(remote_session.clone()),
            moment: crate::fixtures::moment(),
        },
    );
    assert_eq!(model.queued_prompts(remote_session.session.id).len(), 1);
    let cancelled = act(&mut model, ReaderAct::CancelQueuedPrompt(stranded.id));
    assert_eq!(
        cancelled.transition,
        ClientTransition::CancelPrompt {
            session: remote_ref,
            prompt_id: stranded.id,
        }
    );
}

#[test]
fn approval_submission_reconciled_consumes_edited_prompt() {
    use shaman_protocol::{ApprovalId, SessionChange};

    let mut session = snapshot();
    let prompt = queued("Edited during approval reconcile", 1);
    session.prompts = vec![prompt.clone()];
    let mut model = open_on(&session);
    let session_ref = model.in_outlook(session.session.id);
    let key = crate::draft::DraftKey::Session(session_ref.clone());
    write(&mut model, "Prior draft");

    act(&mut model, ReaderAct::EditQueuedPrompt(prompt.id));

    let mut reconciled_snapshot = session.clone();
    reconciled_snapshot.revision = SessionRevision(session.revision.0 + 1);
    reconciled_snapshot.prompts[0].status = PromptStatus::Cancelled;
    let reconciled = apply(
        &mut model,
        ClientEvent::ApprovalSubmissionReconciled {
            session: session_ref,
            id: ApprovalId::new(),
            snapshot: Some(Box::new(reconciled_snapshot.clone())),
            error: None,
            moment: crate::fixtures::moment(),
        },
    );
    assert!(
        reconciled.edited_prompt,
        "ApprovalSubmissionReconciled reports and consumes edited_prompt"
    );
    assert_eq!(
        model.drafts().text(&key),
        "Edited during approval reconcile"
    );

    // A subsequent unrelated Session event must not observe a stale `edited_prompt: true`.
    let later = apply(
        &mut model,
        ClientEvent::Session {
            event: crate::events::SessionEvent::Updated(shaman_protocol::SessionUpdate {
                session_id: reconciled_snapshot.session.id,
                revision: SessionRevision(reconciled_snapshot.revision.0 + 1),
                changes: vec![SessionChange::TitleChanged {
                    title: "Renamed later".to_owned(),
                    title_pending: false,
                    icon: None,
                }],
            }),
            moment: crate::fixtures::moment(),
        },
    );
    assert!(!later.edited_prompt);
}

#[test]
fn key_surface_reconciles_overlays_panes_and_main_foot_by_rank() {
    use shaman_protocol::{
        Activity, ActivityId, Approval, ApprovalId, ApprovalOutcome, ApprovalSubject, SessionId,
    };

    let mut session = snapshot();
    let active_turn = turn(None, TurnStatus::Active);
    let approval_id = ApprovalId::new();
    let approval = Approval {
        id: approval_id,
        subject: ApprovalSubject::Command {
            command: "echo hi".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        reason: None,
    };
    session.turns = vec![active_turn.clone()];
    session.activities = vec![Activity::Approval {
        id: ActivityId::new(),
        turn_id: active_turn.id,
        approval: approval.clone(),
        tool_activity_id: None,
        detail_truncated: false,
        outcome: ApprovalOutcome::Pending,
        decision: None,
        follow_up_error: None,
        asked_at: Some(SessionTimestamp(1_500)),
    }];
    session.pending_approvals = vec![approval_id];
    let first = queued("wait", 1);
    session.prompts = vec![first];

    let mut m = open_on(&session);
    assert_eq!(m.key_surface(), KeySurface::Composer);
    assert!(m.key_surface().takes_window_chords());

    // Moving to Sidebar / Aside / Transcript / NoticeStrip reports that surface.
    for (surface, expected) in [
        (FocusedSurface::Sidebar, KeySurface::Sidebar),
        (FocusedSurface::Aside, KeySurface::Aside),
        (FocusedSurface::Transcript, KeySurface::Transcript),
        (FocusedSurface::NoticeStrip, KeySurface::NoticeStrip),
        (FocusedSurface::Main, KeySurface::Composer),
    ] {
        act(&mut m, ReaderAct::FocusSurface(surface));
        assert_eq!(m.focused_surface(), surface);
        assert_eq!(m.key_surface(), expected);
        assert!(m.key_surface().takes_window_chords());
    }

    // Opening queued Prompts on Main yields QueuedPrompts; leaving Main clears it.
    act(&mut m, ReaderAct::OpenQueuedPrompts);
    assert_eq!(m.key_surface(), KeySurface::QueuedPrompts);
    act(&mut m, ReaderAct::FocusSurface(FocusedSurface::Sidebar));
    assert_eq!(m.key_surface(), KeySurface::Sidebar);
    assert_eq!(m.composer_mode(), ComposerMode::Draft);

    // Opening a pending Approval returns focus to Main -> Intervention.
    act(&mut m, ReaderAct::OpenApproval(approval_id));
    assert_eq!(m.focused_surface(), FocusedSurface::Main);
    assert_eq!(m.key_surface(), KeySurface::Intervention);

    // Modals outrank everything and block window chords.
    m.workspace_picker_mut()
        .open(crate::destination::DestinationPurpose::Landing);
    assert_eq!(m.key_surface(), KeySurface::WorkspacePicker);
    assert!(!m.key_surface().takes_window_chords());

    m.worktree_picker_mut()
        .open(crate::destination::DestinationPurpose::Landing);
    assert_eq!(m.key_surface(), KeySurface::WorktreePicker);
    assert!(!m.key_surface().takes_window_chords());

    m.directory_browser_mut().open(
        shaman_protocol::Outlook::Local,
        std::path::PathBuf::from("."),
        crate::directory_browser::DirectoryBrowserProvenance::Standalone(
            crate::destination::DestinationPurpose::Landing,
        ),
    );
    assert_eq!(m.key_surface(), KeySurface::DirectoryBrowser);
    assert!(!m.key_surface().takes_window_chords());

    m.directory_browser_mut().close();
    m.worktree_picker_mut().close();
    m.workspace_picker_mut().close();
    assert_eq!(m.key_surface(), KeySurface::Intervention);

    // Command Palette is modal and blocks window chords, then yields back to what stood under it.
    m.command_palette_mut().open();
    assert_eq!(m.key_surface(), KeySurface::CommandPalette);
    assert!(!m.key_surface().takes_window_chords());
    m.command_palette_mut().close();
    assert_eq!(m.key_surface(), KeySurface::Intervention);

    // Dismissing the Approval returns to Composer (or SubagentBar for a Subagent Session).
    act(&mut m, ReaderAct::DismissApproval);
    assert_eq!(m.key_surface(), KeySurface::Composer);

    let mut subagent = snapshot();
    subagent.session.parent = Some(SessionId::new());
    let mut sub_model = open_on(&subagent);
    assert_eq!(sub_model.key_surface(), KeySurface::SubagentBar);
    act(
        &mut sub_model,
        ReaderAct::FocusSurface(FocusedSurface::Aside),
    );
    assert_eq!(sub_model.key_surface(), KeySurface::Aside);

    // Moving focus off Main closes an open docked SubagentPicker so the target pane holds the keys.
    assert!(
        sub_model
            .subagent_picker_mut()
            .open_over(&[shaman_protocol::SessionReference::new(
                shaman_protocol::Outlook::Local,
                SessionId::new(),
            )])
    );
    assert_eq!(sub_model.key_surface(), KeySurface::SubagentPicker);
    act(
        &mut sub_model,
        ReaderAct::FocusSurface(FocusedSurface::Sidebar),
    );
    assert!(!sub_model.subagent_picker().is_open());
    assert_eq!(sub_model.key_surface(), KeySurface::Sidebar);

    // Opening queued Prompts while a docked SubagentPicker is open closes the picker so queue keys answer.
    let mut queued_snap = snapshot();
    queued_snap.session.status = shaman_protocol::SessionStatus::Active;
    let first_prompt = queued("first", 1);
    let first = first_prompt.id;
    queued_snap.prompts.push(first_prompt);
    let mut queued_model = open_on(&queued_snap);
    assert!(queued_model.subagent_picker_mut().open_over(&[
        shaman_protocol::SessionReference::new(shaman_protocol::Outlook::Local, SessionId::new(),)
    ]));
    assert_eq!(queued_model.key_surface(), KeySurface::SubagentPicker);
    act(&mut queued_model, ReaderAct::OpenQueuedPrompts);
    assert!(!queued_model.subagent_picker().is_open());
    assert_eq!(queued_model.key_surface(), KeySurface::QueuedPrompts);
    assert_eq!(
        queued_model.composer_mode(),
        ComposerMode::QueuedPrompts { selected: first }
    );
}
