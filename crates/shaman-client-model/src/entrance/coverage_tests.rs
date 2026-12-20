//! What moved into the model besides the walk through it, each held through
//! the entrance: Server events answered with errors, the Server's word on a
//! Move, an Origin's loss and its end, the lines a landing says beneath the
//! composer, what leaving a Session or turning the Outlook lets go of, the
//! composer's mode lapsing on a Server's event, and the Transcript's Folds.

use std::time::{Duration, Instant};

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, AgentSelection, ExecutionDirectory, ModelId,
    MoveDestination, MoveLocation, MoveOutcome, Outlook, PrepareCheckoutRequest, PromptDelivery,
    PromptStatus, ProviderId, SessionChange, SessionId, TranscriptItem, TurnStatus,
};

use super::*;
use crate::{
    commands::SemanticCommandId,
    draft::DraftKey,
    events::ManagedEvent,
    fixtures::{
        act, apply, catalog, command, holding, kept_going_by_a_subagent, land, model, moment,
        open_on, recovering, root, snapshot, start, studio, submit, submit_preparing, turn, update,
        write,
    },
    keys::{ComposerMode, INTERRUPT_CONFIRMATION_TIMEOUT},
    moves::MOVE_PENDING_SAID,
    submission::ClaimState,
    transcript::FoldStep,
    view::{FoldDisclosure, PressedUnit, UnitPress},
};

fn selection(provider: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new(provider),
        model: ModelId::new("deep"),
        options: Vec::new(),
    }
}

fn preparing(applied: Applied) -> (PreparationAttempt, PromptId, PrepareCheckoutRequest) {
    match applied.transition {
        ClientTransition::PrepareCheckout {
            attempt,
            prompt_id,
            request,
        } => (attempt, prompt_id, request),
        other => panic!("expected a preparation, got {other:?}"),
    }
}

fn lifecycle_at(model: &mut ClientModel, event: ManagedEvent, moment: Instant) -> Applied {
    apply(
        model,
        ClientEvent::Lifecycle {
            event: Box::new(event),
            moment,
        },
    )
}

#[test]
fn a_preparation_answered_with_an_error_refuses_the_claim_and_a_retry_prepares_again_as_its_provider()
 {
    let mut model = model();
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(selection("claude")),
    );
    apply(
        &mut model,
        ClientEvent::LandingAgentSelectionConfirmed(selection("claude")),
    );
    write(&mut model, "Begin");
    let (attempt, prompt_id, request) = preparing(submit_preparing(&mut model));
    assert_eq!(request.prompt.text, "Begin");
    assert_eq!(
        request.provider,
        ProviderId::new("claude"),
        "the Landing's Provider is written into the intent"
    );

    let refused = apply(
        &mut model,
        ClientEvent::CheckoutPrepared {
            attempt,
            prompt_id,
            prepared: Prepared {
                id: request.id,
                destination: ExecutionDirectory {
                    path: root().join("worktree"),
                },
                ready: false,
            },
            error: Some("the branch exists".to_owned()),
        },
    );
    assert!(refused.answered);
    assert_eq!(refused.transition, ClientTransition::Continue);
    assert_eq!(
        model.provisional().map(ProvisionalSession::state),
        Some(&ClaimState::Refused {
            error: "the branch exists".to_owned()
        })
    );

    // A retry asks the Worktree not yet ready to be prepared again, under the
    // very Prompt that was refused and with a fresh attempt.
    let (again, retried_id, retried) = preparing(submit_preparing(&mut model));
    assert_eq!(retried_id, prompt_id);
    assert_ne!(again, attempt);
    assert_eq!(retried.provider, ProviderId::new("claude"));
}

#[test]
fn a_creation_refusal_not_awaited_leaves_a_standing_claim_and_its_drawing_alone() {
    let mut model = model();
    write(&mut model, "Begin");
    submit(&mut model, PromptDelivery::Steer);
    let generation = model.transcript_generation();

    let applied = apply(
        &mut model,
        ClientEvent::SessionCreationFailed {
            attempt: crate::submission::CreationAttempt::from_count(999),
            prompt_id: PromptId::new(),
            code: None,
            error: "someone else's".to_owned(),
        },
    );

    assert!(!applied.answered);
    assert_eq!(model.transcript_generation(), generation);
    assert!(!model.provisional().expect("the claim stands").refused());
    assert_eq!(model.composer_line(), None);
}

#[test]
fn a_move_asked_from_a_picker_is_followed_until_its_server_answers() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);

    let asked = act(
        &mut model,
        ReaderAct::MoveTo {
            session: reference.clone(),
            destination: MoveDestination::Directory {
                path: root().join("there"),
            },
        },
    );
    assert!(matches!(
        asked.transition,
        ClientTransition::MoveSession { .. }
    ));
    assert!(model.is_moving(&reference));

    apply(
        &mut model,
        ClientEvent::SessionMoved {
            session: reference.clone(),
            outcome: Box::new(MoveOutcome::Unknown),
        },
    );
    assert!(!model.is_moving(&reference));
    assert_eq!(
        model.composer_line(),
        Some("The move came to something this Shaman does not know.")
    );
}

/// A Session with a Move under way to `further`, at an Activity of `id`.
fn moving(id: ActivityId) -> (SessionSnapshot, MoveLocation, MoveLocation) {
    let mut session = snapshot();
    let from = MoveLocation {
        execution_directory: ExecutionDirectory {
            path: root().join("here"),
        },
        branch: None,
    };
    let to = MoveLocation {
        execution_directory: ExecutionDirectory {
            path: root().join("further"),
        },
        branch: None,
    };
    session.activities.push(Activity::Move {
        id,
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
        .push(TranscriptItem::Activity { activity_id: id });
    (session, from, to)
}

#[test]
fn a_move_that_failed_as_it_settled_is_said_beneath_the_composer() {
    let id = ActivityId::new();
    let (session, from, to) = moving(id);
    let mut model = open_on(&session);

    update(
        &mut model,
        &session,
        vec![SessionChange::MoveSettled {
            activity_id: id,
            status: ActivityStatus::Failed,
            from,
            to,
            error: Some("the directory is gone".to_owned()),
        }],
    );

    assert_eq!(
        model.composer_line(),
        Some("The move to further failed: the directory is gone")
    );
}

#[test]
fn a_move_that_settled_takes_back_what_was_said_of_it_waiting() {
    let id = ActivityId::new();
    let (session, from, to) = moving(id);
    let mut model = open_on(&session);
    model.say(format!(
        "{MOVE_PENDING_SAID}{}",
        to.execution_directory.path.display()
    ));

    update(
        &mut model,
        &session,
        vec![SessionChange::MoveSettled {
            activity_id: id,
            status: ActivityStatus::Completed,
            from,
            to,
            error: None,
        }],
    );

    assert_eq!(model.composer_line(), None);
}

#[test]
fn a_remote_lost_past_its_grace_is_drawn_and_one_gone_is_not() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));

    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    assert!(model.unreachable_remote().is_none(), "within its grace");

    apply(&mut model, ClientEvent::GraceElapsed(studio()));
    assert_eq!(
        model.unreachable_remote().map(|remote| remote.name),
        Some("studio")
    );

    apply(&mut model, ClientEvent::OriginGone(studio()));
    assert!(model.unreachable_remote().is_none());
}

#[test]
fn a_remote_that_failed_for_good_says_why() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    apply(&mut model, ClientEvent::GraceElapsed(studio()));

    apply(
        &mut model,
        ClientEvent::RemoteFailed("studio ended the pairing".to_owned()),
    );

    assert!(model.unreachable_remote().is_none());
    assert_eq!(model.composer_line(), Some("studio ended the pairing"));
}

#[test]
fn a_remote_the_server_no_longer_holds_waits_on_nothing_as_unreachable() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    apply(&mut model, ClientEvent::GraceElapsed(studio()));
    assert!(model.unreachable_remote().is_some());

    let applied = catalog(&mut model, &studio(), ManagedEvent::RemoteRemoved);

    assert!(
        model.unreachable_remote().is_none(),
        "a Remote removed is not tried again as one out of reach"
    );
    assert_eq!(
        applied.remotes, None,
        "what became of it is the Server's listing of its Remotes to say"
    );
}

#[test]
fn the_servers_listing_of_its_remotes_says_what_it_changed_whichever_outlook_is_turned_to() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    let studio_remote = shaman_protocol::Remote {
        edit_revision: Default::default(),
        name: "studio".to_owned(),
        fingerprint: "studio's".to_owned(),
        ways: Vec::new(),
        status: shaman_protocol::RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    lifecycle_at(
        &mut model,
        ManagedEvent::Remotes(vec![studio_remote.clone()]),
        moment(),
    );
    assert_eq!(model.remotes().listed(), [studio_remote]);

    let applied = lifecycle_at(&mut model, ManagedEvent::Remotes(Vec::new()), moment());

    let changed = applied.remotes.expect("changed Remotes");
    assert_eq!(changed.removed, vec!["studio".to_owned()]);
    assert_eq!(
        changed.outlook_removed,
        Some(crate::remotes::OutlookRemoved {
            name: "studio".to_owned(),
            message: "studio was removed from this machine".to_owned(),
        }),
        "the model names the removed Outlook and the words to show on this machine's Landing"
    );
    assert!(model.remotes().listed().is_empty());
    assert_eq!(
        model.outlook(),
        &Outlook::Local,
        "removing the Outlook's Remote returns the model to Local"
    );
    assert_eq!(
        model.composer_line(),
        Some("studio was removed from this machine")
    );
}

#[test]
fn renaming_a_remote_rekeys_open_session_draft_and_inflight_prompt_in_place() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    let studio_remote = shaman_protocol::Remote {
        edit_revision: Default::default(),
        name: "studio".to_owned(),
        fingerprint: "studio's".to_owned(),
        ways: Vec::new(),
        status: shaman_protocol::RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    lifecycle_at(
        &mut model,
        ManagedEvent::Remotes(vec![studio_remote.clone()]),
        moment(),
    );

    let snap = snapshot();
    let session_id = snap.session.id;
    let studio_ref = SessionReference::new(studio(), session_id);
    act(
        &mut model,
        ReaderAct::OpenSession(studio_ref.clone(), moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(snap),
            moment: moment(),
        },
    );

    // Submit a Prompt (now in flight), then type a follow-up draft while it is on its way.
    model
        .drafts_mut()
        .draft_mut(DraftKey::Session(studio_ref.clone()))
        .replace(0..0, "prompt in flight");
    let submitted = act(
        &mut model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Queue,
            landing: crate::fixtures::landing(),
        },
    );
    let ClientTransition::AdmitPrompt {
        session: asked_session,
        request,
    } = submitted.transition
    else {
        panic!(
            "expected AdmitPrompt transition, got {:?}",
            submitted.transition
        );
    };
    assert_eq!(asked_session, studio_ref);
    model
        .drafts_mut()
        .draft_mut(DraftKey::Session(studio_ref.clone()))
        .replace(0..0, "typed while renaming");

    let mut desk_remote = studio_remote;
    desk_remote.name = "desk".to_owned();
    let desk = Outlook::Remote("desk".to_owned());
    let desk_ref = SessionReference::new(desk.clone(), session_id);

    let applied = lifecycle_at(
        &mut model,
        ManagedEvent::Remotes(vec![desk_remote]),
        moment(),
    );
    let changed = applied.remotes.expect("rename reported");
    assert_eq!(
        changed.outlook_renamed,
        Some(crate::remotes::OutlookRenamed {
            from: studio(),
            to: desk.clone(),
            open_session: Some(desk_ref.clone()),
            hydrated: true,
        })
    );
    assert_eq!(model.outlook(), &desk);
    assert_eq!(model.open().route(), Some(&desk_ref));
    assert_eq!(model.open().reference(), Some(&desk_ref));
    assert_eq!(
        model.drafts().text(&DraftKey::Session(desk_ref.clone())),
        "typed while renaming",
        "the typed draft moves to the renamed Remote in place"
    );
    assert!(
        model
            .drafts()
            .text(&DraftKey::Session(studio_ref.clone()))
            .is_empty(),
        "nothing stays behind under the old name"
    );
    assert!(
        model.submission_pending(),
        "the Prompt in flight is kept under the new name"
    );

    // The in-flight admission settling with the pre-rename SessionReference still
    // matches, and reconciles when the Session's fresh snapshot under the new name
    // reports the Prompt.
    apply(
        &mut model,
        ClientEvent::PromptAdmitted {
            session: studio_ref.clone(),
            prompt_id: request.prompt.id,
        },
    );
    let mut after_rename = snapshot();
    after_rename.session.id = session_id;
    after_rename.prompts.push(shaman_protocol::Prompt {
        id: request.prompt.id,
        text: request.prompt.text.clone(),
        author: None,
        delivery: PromptDelivery::Queue,
        status: shaman_protocol::PromptStatus::Pending,
        admission_order: shaman_protocol::PromptOrder(1),
        withdrawal: None,
        taken: None,
        refused_in: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    });
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(after_rename),
            moment: moment(),
        },
    );
    assert!(
        !model.submission_pending(),
        "the admission stamped with the old Remote name settles the re-keyed submission"
    );
    assert_eq!(
        model.drafts().text(&DraftKey::Session(desk_ref.clone())),
        "typed while renaming",
        "the follow-up draft remains intact after the in-flight Prompt settles"
    );

    // A refusal arriving with the pre-rename SessionReference returns the Prompt
    // to the renamed Remote's composer rather than stranding it.
    let second = act(
        &mut model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Queue,
            landing: crate::fixtures::landing(),
        },
    );
    let ClientTransition::AdmitPrompt {
        session: second_session,
        request: second_request,
    } = second.transition
    else {
        panic!(
            "expected AdmitPrompt transition, got {:?}",
            second.transition
        );
    };
    assert_eq!(second_session, desk_ref);
    let mut study_remote = shaman_protocol::Remote {
        edit_revision: Default::default(),
        name: "study".to_owned(),
        fingerprint: "studio's".to_owned(),
        ways: Vec::new(),
        status: shaman_protocol::RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    study_remote.icon = None;
    lifecycle_at(
        &mut model,
        ManagedEvent::Remotes(vec![study_remote]),
        moment(),
    );
    let study_ref = SessionReference::new(Outlook::Remote("study".to_owned()), session_id);
    apply(
        &mut model,
        ClientEvent::PromptAdmissionFailed {
            session: desk_ref,
            prompt_id: second_request.prompt.id,
            error: "refused after rename".to_owned(),
        },
    );
    assert!(!model.submission_pending());
    assert_eq!(
        model.drafts().text(&DraftKey::Session(study_ref)),
        "typed while renaming",
        "the refused Prompt returns to the renamed Remote's composer"
    );
    assert_eq!(model.composer_line(), Some("refused after rename"));
}

#[test]
fn coalesced_remote_rename_chains_and_swaps_rekey_atomically_without_clobbering() {
    let remote = |name: &str, fp: &str| shaman_protocol::Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: fp.to_owned(),
        ways: Vec::new(),
        status: shaman_protocol::RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    let a = Outlook::Remote("a".to_owned());
    let b = Outlook::Remote("b".to_owned());
    let c = Outlook::Remote("c".to_owned());
    let mut model = model();
    lifecycle_at(
        &mut model,
        ManagedEvent::Remotes(vec![remote("a", "fp-1"), remote("b", "fp-2")]),
        moment(),
    );

    let session_a = SessionId::new();
    let session_b = SessionId::new();
    model
        .drafts_mut()
        .draft_mut(DraftKey::Session(SessionReference::new(
            a.clone(),
            session_a,
        )))
        .replace(0..0, "draft on fp-1");
    model
        .drafts_mut()
        .draft_mut(DraftKey::Session(SessionReference::new(
            b.clone(),
            session_b,
        )))
        .replace(0..0, "draft on fp-2");
    let fp1_path = std::env::temp_dir().join("fp1");
    let fp2_path = std::env::temp_dir().join("fp2");
    act(&mut model, ReaderAct::TurnOutlook(a.clone()));
    model.stand_landing_in(shaman_protocol::ResolvedWorkspace::directory(
        fp1_path.clone(),
    ));
    act(&mut model, ReaderAct::TurnOutlook(b.clone()));
    model.stand_landing_in(shaman_protocol::ResolvedWorkspace::directory(fp2_path));

    // Coalesced chain: fp-1 moves `a -> c` while fp-2 moves `b -> a` in one push.
    let chain = lifecycle_at(
        &mut model,
        ManagedEvent::Remotes(vec![remote("c", "fp-1"), remote("a", "fp-2")]),
        moment(),
    );
    assert_eq!(
        chain
            .remotes
            .as_ref()
            .and_then(|r| r.outlook_renamed.as_ref()),
        Some(&crate::remotes::OutlookRenamed {
            from: b.clone(),
            to: a.clone(),
            open_session: None,
            hydrated: false,
        })
    );
    assert_eq!(model.outlook(), &a, "Outlook followed fp-2 from `b` to `a`");
    assert_eq!(
        model
            .drafts()
            .text(&DraftKey::Session(SessionReference::new(
                c.clone(),
                session_a
            ))),
        "draft on fp-1",
        "fp-1's draft moved `a -> c` without being clobbered by `b -> a`"
    );
    assert_eq!(
        model
            .drafts()
            .text(&DraftKey::Session(SessionReference::new(
                a.clone(),
                session_b
            ))),
        "draft on fp-2",
        "fp-2's draft moved `b -> a` without clobbering `a -> c`"
    );
    // Turning to `c` restores fp-1's Landing workspace from `ClientModel::landing`.
    act(&mut model, ReaderAct::TurnOutlook(c.clone()));
    model.landing_mut().turn_to(
        &c,
        (
            shaman_protocol::Workspace::directory(std::path::PathBuf::from("fallback")),
            None,
        ),
    );
    assert_eq!(model.landing().workspace().path, fp1_path);

    // Coalesced swap: fp-1 (`c`) and fp-2 (`a`) swap names in one push!
    let swap = lifecycle_at(
        &mut model,
        ManagedEvent::Remotes(vec![remote("a", "fp-1"), remote("c", "fp-2")]),
        moment(),
    );
    assert_eq!(
        swap.remotes
            .as_ref()
            .and_then(|r| r.outlook_renamed.as_ref()),
        Some(&crate::remotes::OutlookRenamed {
            from: c.clone(),
            to: a.clone(),
            open_session: None,
            hydrated: false,
        }),
        "a swap does not flip Outlook back to its old name"
    );
    assert_eq!(model.outlook(), &a, "Outlook stayed on fp-1 under `a`");
    assert_eq!(
        model
            .drafts()
            .text(&DraftKey::Session(SessionReference::new(
                a.clone(),
                session_a
            ))),
        "draft on fp-1"
    );
    assert_eq!(
        model
            .drafts()
            .text(&DraftKey::Session(SessionReference::new(
                c.clone(),
                session_b
            ))),
        "draft on fp-2"
    );
    // Active names after swap are never shadowed by stale aliases.
    assert_eq!(model.remotes().resolve_origin(&a), a);
    assert_eq!(model.remotes().resolve_origin(&c), c);
}

#[test]
fn coalesced_remove_and_rename_onto_removed_name_preserves_the_surviving_remote() {
    let remote = |name: &str, fp: &str| shaman_protocol::Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: fp.to_owned(),
        ways: Vec::new(),
        status: shaman_protocol::RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    let studio_origin = Outlook::Remote("studio".to_owned());
    let laptop_origin = Outlook::Remote("laptop".to_owned());
    let fp1_path = std::env::temp_dir().join("shaman-coalesce-fp1");
    let fp2_path = std::env::temp_dir().join("shaman-coalesce-fp2");
    let session_studio = SessionId::new();
    let session_laptop = SessionId::new();

    // Case 1: Outlook is on `laptop` (fp-2) with an open Session & draft while
    // `studio` (fp-1) is removed and `laptop` (fp-2) is renamed to `studio` in
    // one coalesced push. `laptop` MUST survive under `studio` with nothing wiped.
    {
        let mut model = model();
        lifecycle_at(
            &mut model,
            ManagedEvent::Remotes(vec![remote("studio", "fp-1"), remote("laptop", "fp-2")]),
            moment(),
        );
        act(&mut model, ReaderAct::TurnOutlook(studio_origin.clone()));
        model.stand_landing_in(shaman_protocol::ResolvedWorkspace::directory(
            fp1_path.clone(),
        ));
        model
            .drafts_mut()
            .draft_mut(DraftKey::Session(SessionReference::new(
                studio_origin.clone(),
                session_studio,
            )))
            .replace(0..0, "dead fp-1 draft");

        act(&mut model, ReaderAct::TurnOutlook(laptop_origin.clone()));
        model.stand_landing_in(shaman_protocol::ResolvedWorkspace::directory(
            fp2_path.clone(),
        ));
        let laptop_ref = SessionReference::new(laptop_origin.clone(), session_laptop);
        let mut laptop_snap = snapshot();
        laptop_snap.session.id = session_laptop;
        act(
            &mut model,
            ReaderAct::OpenSession(laptop_ref.clone(), moment()),
        );
        apply(
            &mut model,
            ClientEvent::SessionAttached {
                snapshot: Box::new(laptop_snap),
                moment: moment(),
            },
        );
        model
            .drafts_mut()
            .draft_mut(DraftKey::Session(laptop_ref))
            .replace(0..0, "live fp-2 draft");

        let applied = lifecycle_at(
            &mut model,
            ManagedEvent::Remotes(vec![remote("studio", "fp-2")]),
            moment(),
        );
        let changed = applied.remotes.expect("changed Remotes");
        assert_eq!(changed.removed, vec!["studio".to_owned()]);
        assert_eq!(
            changed.renamed,
            vec![crate::remotes::RemoteRenamed {
                from: "laptop".to_owned(),
                to: "studio".to_owned(),
            }]
        );
        assert!(changed.outlook_removed.is_none());
        assert_eq!(
            changed.outlook_renamed,
            Some(crate::remotes::OutlookRenamed {
                from: laptop_origin.clone(),
                to: studio_origin.clone(),
                open_session: Some(SessionReference::new(studio_origin.clone(), session_laptop)),
                hydrated: true,
            })
        );
        assert_eq!(model.outlook(), &studio_origin);
        assert_eq!(
            model.open().reference(),
            Some(&SessionReference::new(
                studio_origin.clone(),
                session_laptop
            ))
        );
        assert_eq!(
            model
                .drafts()
                .text(&DraftKey::Session(SessionReference::new(
                    studio_origin.clone(),
                    session_laptop,
                ))),
            "live fp-2 draft"
        );
        assert_eq!(
            model
                .drafts()
                .text(&DraftKey::Session(SessionReference::new(
                    studio_origin.clone(),
                    session_studio,
                ))),
            "",
            "dead fp-1's Session draft was purged before fp-2 moved onto studio"
        );
        assert_eq!(model.composer_line(), None);
        assert_eq!(model.landing().workspace().path, fp2_path);
    }

    // Case 2: Outlook is on `studio` (fp-1) while `studio` (fp-1) is removed
    // and `laptop` (fp-2) is renamed to `studio` in one coalesced push.
    // Outlook MUST return to Local with removal words, while fp-2 survives under `studio`.
    {
        let mut model = model();
        lifecycle_at(
            &mut model,
            ManagedEvent::Remotes(vec![remote("studio", "fp-1"), remote("laptop", "fp-2")]),
            moment(),
        );
        act(&mut model, ReaderAct::TurnOutlook(laptop_origin.clone()));
        model.stand_landing_in(shaman_protocol::ResolvedWorkspace::directory(
            fp2_path.clone(),
        ));
        model
            .drafts_mut()
            .draft_mut(DraftKey::Session(SessionReference::new(
                laptop_origin.clone(),
                session_laptop,
            )))
            .replace(0..0, "live fp-2 draft");

        act(&mut model, ReaderAct::TurnOutlook(studio_origin.clone()));
        let studio_ref = SessionReference::new(studio_origin.clone(), session_studio);
        let mut studio_snap = snapshot();
        studio_snap.session.id = session_studio;
        act(
            &mut model,
            ReaderAct::OpenSession(studio_ref.clone(), moment()),
        );
        apply(
            &mut model,
            ClientEvent::SessionAttached {
                snapshot: Box::new(studio_snap),
                moment: moment(),
            },
        );
        model
            .drafts_mut()
            .draft_mut(DraftKey::Session(studio_ref))
            .replace(0..0, "fp-1 draft coming home");

        let applied = lifecycle_at(
            &mut model,
            ManagedEvent::Remotes(vec![remote("studio", "fp-2")]),
            moment(),
        );
        let changed = applied.remotes.expect("changed Remotes");
        assert_eq!(
            changed.outlook_removed,
            Some(crate::remotes::OutlookRemoved {
                name: "studio".to_owned(),
                message: "studio was removed from this machine".to_owned(),
            })
        );
        assert!(changed.outlook_renamed.is_none());
        assert_eq!(model.outlook(), &Outlook::Local);
        assert!(model.open().reference().is_none());
        assert_eq!(
            model.composer_line(),
            Some("studio was removed from this machine")
        );
        assert_eq!(
            model.drafts().text(&DraftKey::Landing),
            "fp-1 draft coming home",
            "fp-1's open Session draft came home to Landing"
        );
        assert_eq!(
            model
                .drafts()
                .text(&DraftKey::Session(SessionReference::new(
                    studio_origin.clone(),
                    session_laptop,
                ))),
            "live fp-2 draft",
            "fp-2's Session draft survived under its new name `studio`"
        );
        act(&mut model, ReaderAct::TurnOutlook(studio_origin.clone()));
        model.landing_mut().turn_to(
            &studio_origin,
            (
                shaman_protocol::Workspace::directory(std::path::PathBuf::from("fallback")),
                None,
            ),
        );
        assert_eq!(
            model.landing().workspace().path,
            fp2_path,
            "fp-2's Landing workspace survived under its new name `studio`"
        );
    }
}

#[test]
fn a_pairing_ended_forgets_the_landing_selection_remembered_there() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(selection("codex")),
    );
    apply(
        &mut model,
        ClientEvent::LandingAgentSelectionConfirmed(selection("codex")),
    );
    act(&mut model, ReaderAct::TurnOutlook(Outlook::Local));

    apply(&mut model, ClientEvent::PairingEnded(studio()));
    act(&mut model, ReaderAct::TurnOutlook(studio()));

    assert_eq!(model.landing_agent_selection(), None);
}

#[test]
fn an_attach_that_failed_keeps_the_route_and_says_why() {
    let mut model = model();
    let target = model.in_outlook(SessionId::new());
    act(
        &mut model,
        ReaderAct::OpenSession(target.clone(), crate::fixtures::moment()),
    );

    apply(
        &mut model,
        ClientEvent::SessionAttachFailed(crate::session::AttachFailure {
            error: "no such session".to_owned(),
            session_not_found: true,
            remote_unreachable: false,
        }),
    );

    assert_eq!(model.open().route(), Some(&target));
    assert_eq!(
        model.open().opening_error(),
        Some("Could not load session: no such session")
    );
}

#[test]
fn turning_the_outlook_leaves_the_landings_attachments_behind_as_plain_labels() {
    let mut model = model();
    let draft = model.drafts_mut().draft_mut(DraftKey::Landing);
    draft
        .insert_attachment(0..0, shaman_protocol::AttachmentId::new("picture"))
        .expect("an empty span");

    let turned = act(&mut model, ReaderAct::TurnOutlook(studio()));

    assert_eq!(turned.left_behind.in_draft.len(), 1);
    assert!(turned.left_behind.elsewhere.is_empty());
    assert_eq!(model.drafts().text(&DraftKey::Landing), "[Image 1] ");
    assert!(
        model
            .drafts()
            .bound_attachments(&DraftKey::Landing)
            .is_empty()
    );
}

#[test]
fn an_interrupts_confirmation_lapses_on_a_servers_event_as_on_the_tick() {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&session);
    act(&mut model, ReaderAct::RequestInterrupt(moment()));

    let late = start() + INTERRUPT_CONFIRMATION_TIMEOUT + Duration::from_millis(1);
    lifecycle_at(&mut model, ManagedEvent::Connecting, late);
    assert_eq!(model.composer_mode(), ComposerMode::Draft);

    act(&mut model, ReaderAct::RequestInterrupt(late));
    apply(
        &mut model,
        ClientEvent::Catalog {
            origin: Outlook::Local,
            event: Box::new(ManagedEvent::ChangeSkipped),
            moment: start() + 2 * INTERRUPT_CONFIRMATION_TIMEOUT + Duration::from_millis(2),
        },
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn an_interrupt_for_subagents_alone_stands_while_they_work_and_lapses_once_they_settle() {
    let session = kept_going_by_a_subagent();
    let mut model = open_on(&session);
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert!(matches!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation { turn_id: None, .. }
    ));

    let mut settled = session.clone();
    settled.revision = shaman_protocol::SessionRevision(session.revision.0 + 1);
    if let Activity::Subagent { status, .. } = &mut settled.activities[0] {
        *status = ActivityStatus::Completed;
    }
    land(&mut model, &settled);

    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn a_replaced_server_lets_go_of_the_selection_asked_and_its_reading_settles_the_steers_and_refusals()
 {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    crate::fixtures::own_server_answers(&mut model, SessionId::new());
    write(&mut model, "A steer");
    let ClientTransition::AdmitPrompt { request: steer, .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the steer goes to the open Session");
    };
    let held = holding(
        &session,
        &steer.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &held);
    write(&mut model, "Refused");
    let ClientTransition::AdmitPrompt {
        request: refused, ..
    } = submit(&mut model, PromptDelivery::Queue).transition
    else {
        panic!("the Prompt goes to the open Session");
    };
    apply(
        &mut model,
        ClientEvent::PromptAdmissionFailed {
            session: reference.clone(),
            prompt_id: refused.prompt.id,
            error: "busy".to_owned(),
        },
    );
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(selection("codex")),
    );
    assert!(model.selection_update_pending());

    crate::fixtures::replace_own_server(&mut model);

    assert!(!model.selection_update_pending());
    assert_eq!(
        model.drafts().text(&DraftKey::Session(reference.clone())),
        "Refused",
        "the open Session keeps its draft"
    );
    assert_eq!(
        model.pending_prompts(session.session.id).len(),
        1,
        "the steer waits for the new Server's reading to say what became of it"
    );

    // The new Server withdrew the steer as it settled the stop, and does not
    // hold the refused Prompt: the steer comes back behind the draft, and the
    // refusal stays the draft's to send again.
    let mut restored = held.clone();
    restored.revision = shaman_protocol::SessionRevision(held.revision.0 + 1);
    restored.prompts[0].status = PromptStatus::Cancelled;
    land(&mut model, &restored);

    assert!(model.pending_prompts(session.session.id).is_empty());
    let draft = model.drafts_mut().draft_mut(DraftKey::Session(reference));
    assert_eq!(draft.text(), "Refused");
    assert!(draft.recall_previous().is_some());
    assert_eq!(draft.text(), "A steer");
}

#[test]
fn a_deleted_session_lets_go_of_every_steer_and_refusal_asked_of_it() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    write(&mut model, "A steer");
    let ClientTransition::AdmitPrompt { request: steer, .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the steer goes to the open Session");
    };
    let waiting = holding(
        &session,
        &steer.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &waiting);
    write(&mut model, "Refused");
    let ClientTransition::AdmitPrompt {
        request: refused, ..
    } = submit(&mut model, PromptDelivery::Queue).transition
    else {
        panic!("the Prompt goes to the open Session");
    };
    apply(
        &mut model,
        ClientEvent::PromptAdmissionFailed {
            session: reference.clone(),
            prompt_id: refused.prompt.id,
            error: "busy".to_owned(),
        },
    );

    lifecycle_at(
        &mut model,
        ManagedEvent::SessionDeleted(shaman_protocol::SessionDeleted {
            session_id: session.session.id,
        }),
        moment(),
    );

    assert!(model.pending_prompts(session.session.id).is_empty());
    assert!(!model.drafts().holds(&DraftKey::Session(reference)));
}

/// Turning the Outlook away and back leaves the Session as going to the
/// Landing does, and keeps the steers followed there, as that does, to settle
/// when the Session is next read.
#[test]
fn turning_the_outlook_keeps_the_steers_followed_on_the_server_turned_from() {
    let session = snapshot();
    let mut model = open_on(&session);
    write(&mut model, "A steer");
    let ClientTransition::AdmitPrompt { request: steer, .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the steer goes to the open Session");
    };
    land(
        &mut model,
        &holding(
            &session,
            &steer.prompt,
            PromptDelivery::Steer,
            PromptStatus::Pending,
        ),
    );

    act(&mut model, ReaderAct::TurnOutlook(studio()));
    act(&mut model, ReaderAct::TurnOutlook(Outlook::Local));

    assert_eq!(
        model
            .pending_prompts(session.session.id)
            .iter()
            .map(|pending| pending.prompt.id)
            .collect::<Vec<_>>(),
        vec![steer.prompt.id]
    );
}

/// A settled Turn holding a Command that ran to its end, at an Activity of
/// `id`.
fn finished_command(id: ActivityId) -> (SessionSnapshot, shaman_protocol::TurnId) {
    let mut session = snapshot();
    let settled = turn(None, TurnStatus::Completed);
    session.activities.push(Activity::Command {
        read: None,
        id,
        turn_id: settled.id,
        status: ActivityStatus::Completed,
        command: "cargo build".to_owned(),
        cwd: None,
        output: "done".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
    });
    session
        .transcript
        .push(TranscriptItem::Activity { activity_id: id });
    let turn_id = settled.id;
    session.turns = vec![settled];
    (session, turn_id)
}

#[test]
fn a_binary_fold_opens_where_it_holds_content_back_and_folds_at_its_open_header() {
    let id = ActivityId::new();
    let (session, _) = finished_command(id);
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    let press = |model: &mut ClientModel, folded, on_header, hides_content| {
        act(
            model,
            ReaderAct::Press(PressedUnit::Activity {
                activity_id: id,
                fold: FoldDisclosure::Binary { folded },
                press: UnitPress {
                    on_marker: false,
                    on_header,
                    hides_content,
                },
            }),
        );
    };
    let step = |model: &ClientModel| {
        model
            .view(&reference)
            .expect("the open view")
            .fold_step(id, FoldStep::Folded)
    };

    press(&mut model, true, true, true);
    assert_eq!(step(&model), FoldStep::Expanded);
    press(&mut model, false, false, false);
    assert_eq!(
        step(&model),
        FoldStep::Expanded,
        "a press off the header does nothing"
    );
    press(&mut model, false, true, false);
    assert_eq!(step(&model), FoldStep::Folded);
}

#[test]
fn a_group_pressed_opens_where_it_holds_members_back_and_collapses_at_its_open_header() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    let group = ActivityId::new();
    let press = |model: &mut ClientModel, on_header, hides_content| {
        act(
            model,
            ReaderAct::Press(PressedUnit::Group {
                group_id: group,
                press: UnitPress {
                    on_marker: false,
                    on_header,
                    hides_content,
                },
            }),
        );
    };
    let collapsed = |model: &ClientModel| {
        model
            .view(&reference)
            .expect("the open view")
            .is_collapsed(group)
    };
    assert!(collapsed(&model), "Groups open collapsed");

    press(&mut model, true, true);
    assert!(!collapsed(&model));
    press(&mut model, true, false);
    assert!(collapsed(&model));
}

#[test]
fn a_turn_toggled_and_the_fold_and_turn_postures_flipped_move_the_open_view() {
    let id = ActivityId::new();
    let (session, turn_id) = finished_command(id);
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    act(&mut model, ReaderAct::BeginLeader);

    command(
        &mut model,
        SemanticCommandId::TranscriptTurnToggle,
        CommandSubject::Turn(turn_id),
        CommandContext::default(),
    );
    assert!(
        !model
            .view(&reference)
            .expect("the view")
            .is_turn_folded(turn_id),
        "the settled Turn opens"
    );
    assert_eq!(
        model.composer_mode(),
        ComposerMode::Leader,
        "a Turn's toggle leaves the keys where they are"
    );

    command(
        &mut model,
        SemanticCommandId::TranscriptTurnsToggle,
        CommandSubject::View,
        CommandContext::default(),
    );
    assert_eq!(
        model.composer_mode(),
        ComposerMode::Draft,
        "a posture's toggle gives the keys back"
    );

    let before = model
        .view(&reference)
        .expect("the view")
        .fold_step(id, FoldStep::Folded);
    command(
        &mut model,
        SemanticCommandId::TranscriptFoldsToggle,
        CommandSubject::View,
        CommandContext::default(),
    );
    assert_ne!(
        model
            .view(&reference)
            .expect("the view")
            .fold_step(id, FoldStep::Folded),
        before
    );
}

#[test]
fn a_command_that_is_not_the_models_moves_nothing() {
    let session = snapshot();
    let mut model = open_on(&session);
    act(&mut model, ReaderAct::BeginLeader);

    let applied = command(
        &mut model,
        SemanticCommandId::SessionContext,
        CommandSubject::View,
        CommandContext::default(),
    );

    assert!(!SemanticSessionCommand::acts_on_session(
        SemanticCommandId::SessionContext
    ));
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(model.composer_mode(), ComposerMode::Leader);
}

#[test]
fn remote_failed_under_open_session_leaves_for_landing_moves_draft_and_keeps_incompatible_pairing()
{
    use crate::remotes::{OutlookLeftRemote, RemoteLeftReason};
    use shaman_protocol::{Remote, RemoteStatus};

    for (status, reason, expected_notice, keeps_in_remotes) in [
        (
            RemoteStatus::Revoked,
            RemoteLeftReason::RemovedByRemote,
            "studio removed this machine. Pair with it again from `shaman` in a terminal.",
            true,
        ),
        (
            RemoteStatus::Behind,
            RemoteLeftReason::RemoteOlder,
            "studio runs an older Shaman. Update it there to reach it.",
            true,
        ),
        (
            RemoteStatus::Ahead,
            RemoteLeftReason::LocalOlder,
            "Update Shaman on this machine to reach studio.",
            true,
        ),
    ] {
        let mut model = model();
        model.hold_paired_remote_catalogs(true);
        let studio_remote = Remote {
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
        };
        lifecycle_at(
            &mut model,
            ManagedEvent::Remotes(vec![studio_remote]),
            moment(),
        );

        // Seed a prior Landing draft so leaving pushes it into Prompt history.
        model
            .drafts_mut()
            .draft_mut(DraftKey::Landing)
            .replace(0..0, "old landing draft");

        // Turn to studio, open a Session, type a draft (and walk history so stale
        // history_position is also cleared on recovery).
        act(&mut model, ReaderAct::TurnOutlook(studio()));
        let snap = snapshot();
        let reference = SessionReference::new(studio(), snap.session.id);
        act(
            &mut model,
            ReaderAct::OpenSession(reference.clone(), moment()),
        );
        apply(
            &mut model,
            ClientEvent::SessionAttached {
                snapshot: Box::new(snap),
                moment: moment(),
            },
        );
        model
            .drafts_mut()
            .draft_mut(DraftKey::Session(reference.clone()))
            .replace(0..0, "session draft on studio");

        let applied = catalog(
            &mut model,
            &studio(),
            ManagedEvent::RemoteFailed {
                status,
                message: "terminal remote failure".to_owned(),
            },
        );

        assert_eq!(
            applied.outlook_left_remote,
            Some(OutlookLeftRemote {
                origin: studio(),
                reason,
            })
        );
        assert_eq!(applied.ended, Some(reference));
        assert!(applied.left);
        assert_eq!(model.outlook(), &Outlook::Local);
        assert!(model.open().route().is_none());
        assert_eq!(
            model.notices().showing().map(|n| n.text.as_str()),
            Some(expected_notice)
        );
        assert_eq!(
            model.drafts().text(&DraftKey::Landing),
            "session draft on studio"
        );
        assert!(
            model
                .drafts_mut()
                .draft_mut(DraftKey::Landing)
                .recall_previous()
                .is_some()
        );
        assert_eq!(
            model.drafts().text(&DraftKey::Landing),
            "old landing draft",
            "prior Landing draft was pushed into Prompt history"
        );
        assert_eq!(
            model.remotes().named("studio").is_some(),
            keeps_in_remotes,
            "Pairing record remains on the Server with updated status"
        );
        assert_eq!(
            model.remotes().named("studio").map(|r| r.status),
            Some(status)
        );
        assert!(
            !model.notification_catalog_origins().contains(&studio()),
            "terminal Remote does not spin up a background catalog reconnect loop"
        );

        // A follow-up Server push of the same terminal status does not re-raise a second Notice.
        let before_count = model.notices().active().len();
        let follow_up = lifecycle_at(
            &mut model,
            ManagedEvent::Remotes(vec![Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "studio-fp".to_owned(),
                ways: Vec::new(),
                status,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }]),
            moment(),
        );
        assert!(follow_up.outlook_left_remote.is_none());
        assert_eq!(model.notices().active().len(), before_count);
    }
}

#[test]
fn remote_failed_while_outlook_is_elsewhere_drops_rows_silently_and_heals_on_update() {
    use shaman_protocol::{Remote, RemoteStatus};

    let mut model = model();
    model.hold_paired_remote_catalogs(true);
    let studio_remote = Remote {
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
    };
    lifecycle_at(
        &mut model,
        ManagedEvent::Remotes(vec![studio_remote.clone()]),
        moment(),
    );

    // Stay on Outlook::Local with a Local Session open.
    let local_snap = snapshot();
    let local_ref = SessionReference::new(Outlook::Local, local_snap.session.id);
    act(
        &mut model,
        ReaderAct::OpenSession(local_ref.clone(), moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(local_snap),
            moment: moment(),
        },
    );

    // studio becomes Behind while Outlook is Local: nothing is said, Local stays open,
    // and studio stops background polling until it heals.
    let applied = catalog(
        &mut model,
        &studio(),
        ManagedEvent::RemoteFailed {
            status: RemoteStatus::Behind,
            message: "older".to_owned(),
        },
    );
    assert!(applied.outlook_left_remote.is_none());
    assert!(model.notices().showing().is_none());
    assert_eq!(model.open().reference(), Some(&local_ref));
    assert_eq!(model.outlook(), &Outlook::Local);
    assert!(!model.notification_catalog_origins().contains(&studio()));

    // Once studio is updated and answers Available again, background notification tracking resumes.
    lifecycle_at(
        &mut model,
        ManagedEvent::Remotes(vec![studio_remote]),
        moment(),
    );
    assert!(model.notification_catalog_origins().contains(&studio()));
}
