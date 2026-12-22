//! The Landing on one Server and the open Session on another, each way
//! round: what is presented of the Session is read of where it lives, and
//! nothing done of it moves the Landing or anything it holds.

use shaman_protocol::{
    AgentSelection, ApprovalPosture, AttachmentId, ClaudePermissionMode, ModelId, Origin,
    PeerGrantPreset, PromptDelivery, PromptId, ProviderId, Remote, RemoteStatus, ResolvedWorkspace,
    SessionReference,
};

use crate::{
    client::{AvailabilityContext, ClientModel, CommandAvailability},
    commands::SemanticCommandId,
    draft::DraftKey,
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    events::ManagedEvent,
    fixtures::{
        act, apply, catalog, intent, land, model, moment, open_at, open_landing, own_lifecycle,
        paired, recovering, root, snapshot, studio, submit, submit_preparing, write,
    },
    notice::NoticeKind,
    remotes::{LandingSentHome, OpenSessionRenamed, RemoteLeftReason},
    submission::{LandingPlace, PreparationFailure},
    workspaces::{LettingGo, WorkspaceResolutionSurface},
};

/// Which Server each stands on: the Landing's, and the open Session's.
const EITHER_WAY: [fn() -> (Origin, Origin); 2] =
    [|| (Origin::Local, studio()), || (studio(), Origin::Local)];

fn selection(model: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new(model),
        options: Vec::new(),
    }
}

/// A model paired with "studio", its Landing moved to `landing`, standing in
/// the fixtures' root.
fn standing_on(landing: &Origin) -> ClientModel {
    let mut model = model();
    own_lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![paired("studio", "studio-fp")]),
    );
    if landing.remote_name().is_some() {
        act(&mut model, ReaderAct::MoveLanding(landing.clone()));
    }
    model.stand_landing_in(ResolvedWorkspace::directory(root().to_path_buf()));
    model
}

fn fail_studio(model: &mut ClientModel, status: RemoteStatus) -> crate::entrance::Applied {
    catalog(
        model,
        &studio(),
        ManagedEvent::RemoteFailed {
            status,
            message: "studio cannot be spoken with".to_owned(),
        },
    )
}

/// "studio" goes out of reach and stays so past its grace.
fn lose_studio(model: &mut ClientModel) {
    catalog(model, &studio(), ManagedEvent::Recovering(recovering(1)));
    apply(model, ClientEvent::GraceElapsed(studio()));
}

fn unavailable(model: &ClientModel, id: SemanticCommandId) -> Option<String> {
    match model.command_availability(id, &AvailabilityContext::for_desktop()) {
        CommandAvailability::Available => None,
        CommandAvailability::Unavailable(why) => Some(why),
    }
}

#[test]
fn opening_a_session_and_going_back_leaves_the_landing_as_it_was() {
    for (landing, elsewhere) in EITHER_WAY.map(|way| way()) {
        let mut model = standing_on(&landing);
        act(
            &mut model,
            ReaderAct::ChooseAgentSelection(selection("careful")),
        );
        model.landing_mut().set_new_worktree(Some(intent()));
        let posture = ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::AcceptEdits,
        };
        model
            .landing_mut()
            .set_approval_posture(&landing, Some(posture.clone()));
        write(&mut model, "half written");
        model
            .drafts_mut()
            .draft_mut(DraftKey::Landing)
            .insert_attachment(0..0, AttachmentId::new("picture"))
            .expect("the start is a span");
        let written = model.drafts().text(&DraftKey::Landing).to_owned();

        let mut session = snapshot();
        session.session.agent_selection = Some(selection("fast"));
        open_at(&mut model, elsewhere.clone(), &session);
        assert_eq!(model.landing_origin(), &landing);
        assert_eq!(model.open_origin(), &elsewhere);
        write(&mut model, "said to the session");

        open_landing(&mut model);

        assert_eq!(model.landing_origin(), &landing);
        assert_eq!(model.open_origin(), &landing);
        assert_eq!(model.landing().workspace().path, root());
        assert_eq!(model.landing().execution_directory(), Some(root()));
        assert!(model.landing().new_worktree().is_some());
        assert_eq!(model.landing().approval_posture(&landing), Some(posture));
        assert_eq!(model.landing_agent_selection(), Some(&selection("careful")));
        assert_eq!(model.drafts().text(&DraftKey::Landing), written);
        assert_eq!(
            model.drafts().bound_attachments(&DraftKey::Landing).len(),
            1
        );
        assert_eq!(
            model
                .drafts()
                .text(&DraftKey::Session(SessionReference::new(
                    elsewhere,
                    session.session.id
                ))),
            "said to the session"
        );
    }
}

#[test]
fn a_session_whose_server_is_no_longer_spoken_with_goes_with_its_draft_and_the_landing_stays() {
    for (status, reason) in [
        (RemoteStatus::Revoked, "removed this machine"),
        (RemoteStatus::Behind, "older Shaman"),
        (RemoteStatus::Ahead, "Update Shaman on this machine"),
    ] {
        let mut model = standing_on(&Origin::Local);
        let session = snapshot();
        open_at(&mut model, studio(), &session);
        write(&mut model, "unsent");

        let applied = fail_studio(&mut model, status);

        assert_eq!(
            applied.ended,
            Some(SessionReference::new(studio(), session.session.id))
        );
        assert!(applied.left);
        assert_eq!(applied.landing_sent_home, None, "{status:?}");
        assert_eq!(model.open().route(), None);
        assert_eq!(model.landing_origin(), &Origin::Local);
        assert_eq!(model.landing().workspace().path, root());
        assert_eq!(model.drafts().text(&DraftKey::Landing), "unsent");
        assert_eq!(model.composer_line(), Some("studio cannot be spoken with"));
        let notice = model.notices().showing().expect("a Notice says why");
        assert!(notice.text.contains(reason), "{}", notice.text);
    }
}

#[test]
fn a_landing_sent_home_leaves_a_session_open_elsewhere_undisturbed() {
    for removed in [true, false] {
        let mut model = standing_on(&studio());
        let session = snapshot();
        let open = SessionReference::new(Origin::Local, session.session.id);
        open_at(&mut model, Origin::Local, &session);
        write(&mut model, "unsent");

        let applied = if removed {
            own_lifecycle(&mut model, ManagedEvent::Remotes(Vec::new()))
        } else {
            fail_studio(&mut model, RemoteStatus::Behind)
        };

        assert_eq!(
            applied.landing_sent_home,
            Some(LandingSentHome {
                origin: studio(),
                reason: if removed {
                    RemoteLeftReason::RemovedFromThisMachine
                } else {
                    RemoteLeftReason::RemoteOlder
                },
            })
        );
        assert_eq!(applied.ended, None);
        assert!(!applied.left);
        assert_eq!(model.open().reference(), Some(&open));
        assert_eq!(model.landing_origin(), &Origin::Local);
        assert_eq!(
            model.drafts().text(&DraftKey::Session(open.clone())),
            "unsent"
        );
        assert!(model.drafts().is_empty(&DraftKey::Landing));
        assert!(model.notices().showing().is_some(), "the reader is told");

        let mut later = session.clone();
        later.revision.0 += 1;
        assert!(
            land(&mut model, &later).taken.expect("its stream").landed,
            "the open Session is still followed"
        );
    }
}

#[test]
fn a_server_out_of_reach_is_said_of_whichever_stands_there_and_moves_nothing() {
    // The Session's.
    let mut model = standing_on(&Origin::Local);
    open_at(&mut model, studio(), &snapshot());
    lose_studio(&mut model);
    assert!(model.unreachable_remote().is_some());
    assert!(model.open_session_is_unreachable());
    assert!(unavailable(&model, SemanticCommandId::SessionRename).is_some());
    write(&mut model, "unsent");
    assert_eq!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::Continue
    );
    open_landing(&mut model);
    assert!(model.unreachable_remote().is_none());
    write(&mut model, "begin here");
    assert!(matches!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::CreateSession { .. }
    ));

    // The Landing's.
    let mut model = standing_on(&studio());
    open_at(&mut model, Origin::Local, &snapshot());
    lose_studio(&mut model);
    assert!(model.unreachable_remote().is_none());
    assert!(!model.open_session_is_unreachable());
    assert_eq!(unavailable(&model, SemanticCommandId::SessionRename), None);
    assert_eq!(unavailable(&model, SemanticCommandId::SessionNew), None);
    write(&mut model, "sent");
    assert!(matches!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::AdmitPrompt { .. }
    ));
    open_landing(&mut model);
    assert_eq!(model.landing_origin(), &studio());
    assert!(model.unreachable_remote().is_some());
}

#[test]
fn what_a_remote_does_not_allow_is_refused_of_what_stands_on_it_alone() {
    let read_only = || {
        let grant = PeerGrantPreset::Observe.grant();
        Remote {
            capabilities: Some(grant.capabilities().to_vec()),
            posture_ceiling: Some(grant.posture_ceiling()),
            ..paired("studio", "studio-fp")
        }
    };
    for (landing, elsewhere) in EITHER_WAY.map(|way| way()) {
        let mut model = standing_on(&landing);
        own_lifecycle(&mut model, ManagedEvent::Remotes(vec![read_only()]));
        open_at(&mut model, elsewhere.clone(), &snapshot());
        let refused = elsewhere == studio();
        for id in [
            SemanticCommandId::SessionRename,
            SemanticCommandId::SessionMove,
            SemanticCommandId::ModelList,
        ] {
            assert_eq!(unavailable(&model, id).is_some(), refused, "{id:?}");
        }
        write(&mut model, "carry on");
        assert_eq!(
            submit(&mut model, PromptDelivery::Steer).transition == ClientTransition::Continue,
            refused
        );

        let mut landed = standing_on(&landing);
        own_lifecycle(&mut landed, ManagedEvent::Remotes(vec![read_only()]));
        open_at(&mut landed, elsewhere, &snapshot());
        open_landing(&mut landed);
        write(&mut landed, "begin");
        assert_eq!(
            submit(&mut landed, PromptDelivery::Steer).transition == ClientTransition::Continue,
            landing == studio()
        );
    }
}

#[test]
fn a_remote_renamed_carries_the_landing_and_the_session_each_where_it_stands() {
    let desk = Origin::Remote("desk".to_owned());
    for (landing, elsewhere) in EITHER_WAY.map(|way| way()) {
        let mut model = standing_on(&landing);
        let session = snapshot();
        open_at(&mut model, elsewhere.clone(), &session);

        let applied = own_lifecycle(
            &mut model,
            ManagedEvent::Remotes(vec![paired("desk", "studio-fp")]),
        );

        let renamed = |origin: &Origin| {
            if *origin == studio() {
                desk.clone()
            } else {
                origin.clone()
            }
        };
        let open = SessionReference::new(renamed(&elsewhere), session.session.id);
        assert_eq!(model.landing_origin(), &renamed(&landing));
        assert_eq!(model.open().reference(), Some(&open));
        assert_eq!(
            applied.remotes.expect("a rename").open_renamed,
            (elsewhere == studio()).then_some(OpenSessionRenamed {
                session: open,
                hydrated: true,
            })
        );
        assert_eq!(model.landing().workspace().path, root());
    }
}

#[test]
fn the_catalogs_of_both_servers_are_followed() {
    for (landing, elsewhere) in EITHER_WAY.map(|way| way()) {
        let mut model = standing_on(&landing);
        open_at(&mut model, elsewhere, &snapshot());
        assert!(model.remotes_followed_now().contains(&studio()));
        open_landing(&mut model);
        if landing == studio() {
            assert!(model.remotes_followed_now().contains(&studio()));
        }
    }
}

#[test]
fn a_catalog_ends_only_the_session_that_lives_in_it() {
    for (landing, elsewhere) in EITHER_WAY.map(|way| way()) {
        let mut model = standing_on(&landing);
        let session = snapshot();
        open_at(&mut model, elsewhere.clone(), &session);
        let deleted = ManagedEvent::SessionDeleted(shaman_protocol::SessionDeleted {
            session_id: session.session.id,
        });
        let heard = |model: &mut ClientModel, origin: &Origin| match origin {
            Origin::Local => own_lifecycle(model, deleted.clone()),
            Origin::Remote(_) => catalog(model, origin, deleted.clone()),
        };

        assert_eq!(heard(&mut model, &landing).ended, None);
        assert!(model.open().route().is_some());

        assert_eq!(
            heard(&mut model, &elsewhere).ended,
            Some(SessionReference::new(elsewhere, session.session.id))
        );
        assert_eq!(model.landing_origin(), &landing);
    }
}

#[test]
fn a_prompt_beginning_a_session_survives_reading_another_and_opens_nothing_as_it_settles() {
    let mut model = standing_on(&studio());
    write(&mut model, "begin");
    let ClientTransition::CreateSession { .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the Landing asks for a Session");
    };
    let session = snapshot();
    act(
        &mut model,
        ReaderAct::OpenSession(
            SessionReference::new(Origin::Local, session.session.id),
            moment(),
        ),
    );
    assert!(model.submission_pending(), "it is still on its way");
    assert_eq!(model.open_origin(), &Origin::Local);
}

/// What `sent` admits to a Session, or a failure to have sent it.
fn admitted(sent: crate::entrance::Applied) -> (SessionReference, PromptId) {
    match sent.transition {
        ClientTransition::AdmitPrompt { session, request } => (session, request.prompt.id),
        other => panic!("the prompt goes to the open session, got {other:?}"),
    }
}

#[test]
fn a_session_begun_from_the_landing_holds_nothing_back_from_a_session_elsewhere() {
    let mut model = standing_on(&studio());
    write(&mut model, "begin over there");
    let ClientTransition::PrepareCheckout {
        attempt, prompt_id, ..
    } = submit_preparing(&mut model).transition
    else {
        panic!("a new worktree is prepared first");
    };
    let session = snapshot();
    open_at(&mut model, Origin::Local, &session);
    write(&mut model, "and this here");
    assert!(model.composer_button().enabled);

    let (reference, sent) = admitted(submit(&mut model, PromptDelivery::Steer));
    assert_eq!(reference.origin, Origin::Local);
    write(&mut model, "a second");
    assert!(
        !model.composer_button().enabled,
        "the session's own is on its way"
    );
    assert_eq!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::Continue
    );

    // The preparation's failure is the landing's, said there and nowhere else.
    let failed = apply(
        &mut model,
        ClientEvent::CheckoutPreparationFailed {
            attempt,
            prompt_id,
            failure: PreparationFailure {
                error: "no room".to_owned(),
                server_not_reached: false,
                forbidden: false,
            },
        },
    );
    assert!(failed.answered);
    assert_eq!(model.composer_line(), None);
    assert!(!model.composer_button().enabled, "the other still is");

    apply(
        &mut model,
        ClientEvent::PromptAdmissionFailed {
            session: reference,
            prompt_id: sent,
            error: "not now".to_owned(),
        },
    );
    assert_eq!(model.composer_line(), Some("not now"));
    assert_eq!(model.drafts().text(&model.draft_in_view()), "and this here");

    open_landing(&mut model);
    assert_eq!(model.composer_line(), Some("no room"));
    assert_eq!(model.drafts().text(&DraftKey::Landing), "begin over there");
}

#[test]
fn a_prompt_on_its_way_to_a_session_holds_back_that_session_alone() {
    for origin in [Origin::Local, studio()] {
        let mut model = standing_on(&Origin::Local);
        let (first, second) = (snapshot(), snapshot());
        open_at(&mut model, origin.clone(), &first);
        write(&mut model, "to the first");
        let (to_first, first_prompt) = admitted(submit(&mut model, PromptDelivery::Steer));

        open_at(&mut model, origin, &second);
        write(&mut model, "to the second");
        let (to_second, _) = admitted(submit(&mut model, PromptDelivery::Steer));
        assert_ne!(to_first, to_second);

        open_landing(&mut model);
        write(&mut model, "to begin");
        assert!(matches!(
            submit(&mut model, PromptDelivery::Steer).transition,
            ClientTransition::CreateSession { .. }
        ));

        // The first's refusal is its own, wherever the reader is by then.
        apply(
            &mut model,
            ClientEvent::PromptAdmissionFailed {
                session: to_first.clone(),
                prompt_id: first_prompt,
                error: "refused".to_owned(),
            },
        );
        assert_eq!(model.composer_line(), None);
        assert!(model.provisional().is_some(), "the claim stands");
        act(&mut model, ReaderAct::OpenSession(to_first, moment()));
        assert_eq!(model.composer_line(), Some("refused"));
        assert_eq!(model.drafts().text(&model.draft_in_view()), "to the first");
    }
}

#[test]
fn a_prompt_admitted_to_a_session_left_is_settled_there_and_says_nothing_here() {
    let mut model = standing_on(&Origin::Local);
    open_at(&mut model, studio(), &snapshot());
    write(&mut model, "a reply");
    let (session, prompt_id) = admitted(submit(&mut model, PromptDelivery::Steer));
    open_landing(&mut model);
    model.say("something of the landing's");

    apply(
        &mut model,
        ClientEvent::PromptAdmitted { session, prompt_id },
    );

    assert!(!model.submission_pending());
    assert_eq!(model.composer_line(), Some("something of the landing's"));
}

#[test]
fn a_workspace_resolving_for_the_landing_holds_back_no_session() {
    let mut model = standing_on(&studio());
    open_at(&mut model, Origin::Local, &snapshot());
    write(&mut model, "a reply");

    let sent = act(
        &mut model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Steer,
            landing: LandingPlace {
                resolving: Some("atlas".to_owned()),
                ..crate::fixtures::landing()
            },
        },
    );

    admitted(sent);
    assert_eq!(model.composer_line(), None);
}

/// A model whose Landing stands on "studio", with a Session begun there from a
/// draft holding a picture, and a Session open on this machine.
fn beginning_with_a_picture() -> (ClientModel, PromptId) {
    let mut model = standing_on(&studio());
    write(&mut model, "look at this");
    model
        .drafts_mut()
        .draft_mut(DraftKey::Landing)
        .insert_attachment(0..0, AttachmentId::new("picture"))
        .expect("the start is a span");
    let ClientTransition::CreateSession { request, .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("the landing asks for a session");
    };
    assert_eq!(request.prompt.attachments.len(), 1);
    open_at(&mut model, Origin::Local, &snapshot());
    (model, request.prompt.id)
}

#[test]
fn what_a_pairing_ending_gives_back_binds_nothing_its_remote_stored() {
    for already_refused in [false, true] {
        let (mut model, prompt_id) = beginning_with_a_picture();
        if already_refused {
            let attempt = model.current_creation_attempt().expect("it is asked for");
            apply(
                &mut model,
                ClientEvent::SessionCreationFailed {
                    attempt,
                    prompt_id,
                    code: None,
                    error: "no room".to_owned(),
                },
            );
        }

        let applied = own_lifecycle(&mut model, ManagedEvent::Remotes(Vec::new()));

        assert_eq!(applied.left_behind.in_draft.len(), 1);
        assert!(
            model
                .notices()
                .active()
                .iter()
                .any(|notice| notice.kind == NoticeKind::AttachmentsDemoted),
            "the reader is warned of what was left behind"
        );

        open_landing(&mut model);
        assert!(
            model
                .drafts()
                .text(&DraftKey::Landing)
                .contains("look at this")
        );
        assert!(
            model
                .drafts()
                .bound_attachments(&DraftKey::Landing)
                .is_empty()
        );
        assert!(model.composer_line().is_some(), "and told why it came back");
    }
}

#[test]
fn a_refusal_for_silence_goes_as_the_server_it_names_answers_and_no_other() {
    let mut model = model();
    own_lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![
            paired("studio", "studio-fp"),
            paired("garage", "garage-fp"),
        ]),
    );
    let garage = Origin::Remote("garage".to_owned());
    act(&mut model, ReaderAct::MoveLanding(studio()));
    open_at(&mut model, garage.clone(), &snapshot());
    for origin in [&studio(), &garage] {
        catalog(&mut model, origin, ManagedEvent::Recovering(recovering(1)));
    }
    let refusal = model
        .refuse_landing_if_unreachable()
        .expect("the landing's server is silent");

    catalog(&mut model, &garage, ManagedEvent::RemoteRecovered);
    assert_eq!(
        model.composer_line(),
        Some(refusal.as_str()),
        "the line is about the other"
    );

    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    assert_eq!(model.composer_line(), None);
}

#[test]
fn the_landings_remote_and_the_sessions_ending_together_are_each_seen_to() {
    // Whichever of the two is listed first.
    for (landing, open_on) in [("attic", "studio"), ("studio", "attic")] {
        let [landing, open_on] = [landing, open_on].map(|name| Origin::Remote(name.to_owned()));
        let mut model = model();
        own_lifecycle(
            &mut model,
            ManagedEvent::Remotes(vec![
                paired("attic", "attic-fp"),
                paired("studio", "studio-fp"),
            ]),
        );
        act(&mut model, ReaderAct::MoveLanding(landing.clone()));
        write(&mut model, "begin here");
        model
            .drafts_mut()
            .draft_mut(DraftKey::Landing)
            .insert_attachment(0..0, AttachmentId::new("the landing's"))
            .expect("the start is a span");
        let session = snapshot();
        open_at(&mut model, open_on.clone(), &session);
        let open = SessionReference::new(open_on.clone(), session.session.id);
        write(&mut model, "a reply");
        model
            .drafts_mut()
            .draft_mut(DraftKey::Session(open.clone()))
            .insert_attachment(0..0, AttachmentId::new("the session's"))
            .expect("the start is a span");

        let applied = own_lifecycle(&mut model, ManagedEvent::Remotes(Vec::new()));

        assert_eq!(applied.ended, Some(open));
        assert!(applied.left);
        assert_eq!(
            applied.landing_sent_home,
            Some(LandingSentHome {
                origin: landing.clone(),
                reason: RemoteLeftReason::RemovedFromThisMachine,
            })
        );
        assert_eq!(applied.left_behind.in_draft.len(), 2);
        assert_eq!(model.landing_origin(), &Origin::Local);
        assert!(model.open().route().is_none());
        assert!(model.drafts().text(&DraftKey::Landing).contains("a reply"));
        let line = model.composer_line().expect("the reader is told");
        assert!(line.contains(open_on.remote_name().unwrap()), "{line}");
        for origin in [&landing, &open_on] {
            let name = origin.remote_name().unwrap();
            assert!(
                model.notices().active().iter().any(|notice| notice.kind
                    == NoticeKind::RemoteEnded(name.to_owned())
                    && notice.text.contains(name)),
                "{name} is told of"
            );
        }
    }
}

#[test]
fn a_choice_still_resolving_gives_way_to_a_newer_one_and_not_to_a_session_opened() {
    use WorkspaceResolutionSurface as Surface;
    let let_go = |by| {
        [
            Surface::WorktreeList,
            Surface::WorktreeSelection,
            Surface::Landing,
            Surface::WorkspacePicker,
            Surface::Sidekick,
            Surface::MovePicker,
            Surface::MoveWorkspace,
        ]
        .into_iter()
        .filter(|surface| surface.let_go_by(by))
        .collect::<Vec<_>>()
    };
    let choices = [
        Surface::WorktreeSelection,
        Surface::WorkspacePicker,
        Surface::Sidekick,
    ];
    for newer in choices {
        assert_eq!(let_go(LettingGo::AskedAfter(newer)), choices);
    }
    assert!(let_go(LettingGo::AskedAfter(Surface::MovePicker)).is_empty());
    assert_eq!(
        let_go(LettingGo::RouteLeft),
        [
            Surface::Sidekick,
            Surface::MovePicker,
            Surface::MoveWorkspace
        ]
    );

    let mut model = standing_on(&studio());
    assert_eq!(model.beginning_anew(), LettingGo::BegunAnew);
    for choice in choices {
        assert!(let_go(LettingGo::BegunAnew).contains(&choice));
    }
    open_at(&mut model, Origin::Local, &snapshot());
    assert_eq!(model.beginning_anew(), LettingGo::RouteLeft);
    assert_eq!(
        model.resolution_origin(Surface::MoveWorkspace),
        &Origin::Local
    );
    assert_eq!(model.resolution_origin(Surface::WorkspacePicker), &studio());
}
