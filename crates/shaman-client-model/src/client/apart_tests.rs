//! The Landing on one Server and the open Session on another, each way
//! round: what is presented of the Session is read of where it lives, and
//! nothing done of it moves the Landing or anything it holds.

use shaman_protocol::{
    AgentSelection, ApprovalPosture, AttachmentId, ClaudePermissionMode, ModelId, Origin,
    PeerGrantPreset, PromptDelivery, ProviderId, Remote, RemoteStatus, ResolvedWorkspace,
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
        paired, recovering, root, snapshot, studio, submit, write,
    },
    remotes::{LandingSentHome, OpenSessionRenamed, RemoteLeftReason},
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
