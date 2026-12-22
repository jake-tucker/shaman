//! The Landing on one Server and the open Session on another, in either
//! direction: opening the Session leaves the Landing as it was, and what is
//! shown of each answers for its own Server.

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::{
    commands::SemanticCommandId, entrance::ClientTransition, events::ManagedEvent,
    workspaces::WorkspaceResolutionSurface,
};
use shaman_client_runtime::{Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AgentSelection, ExecutionDirectory, ModelId, Origin, PeerGrantPreset, ProviderId, Remote,
    RemoteStatus, SessionReference, SkillCatalog, SkillCatalogCapabilities, SkillCatalogStatus,
    SkillDescriptor, SkillId,
};

use crate::{
    composer::Caret,
    fixtures,
    run::{Ask, Desktop},
    testing::{
        Opened, a11y_node, a11y_states, asked, asked_where_it_opens, hand, land, opened, running,
        server, text_of,
    },
    window::Window,
};

fn studio() -> Origin {
    Origin::Remote("studio".to_owned())
}

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

fn write(rt: &mut Runtime<Window>, said: &str) {
    let said = said.to_owned();
    rt.update(move |window, _| {
        window.composer.text = said;
        window.composed();
        window.hand_draft_over(Caret::End);
    });
    settle(rt);
}

/// The Landing on `landing`'s Server with a draft written there, and a Session
/// open on the other of this machine and `studio`.
fn apart(landing: &Origin) -> (Runtime<Window>, Replies<Desktop>, SessionReference) {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "aa",
            RemoteStatus::Available,
        )])),
    );
    if *landing != Origin::Local {
        let landing = landing.clone();
        rt.update(move |window, _| window.move_landing(landing));
    }
    rt.update(|window, _| fixtures::landing_in_repository(window));
    write(&mut rt, "Half a thought");

    let mut session = fixtures::session();
    session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-fixture"),
        options: Vec::new(),
    });
    let open_on = match landing {
        Origin::Local => studio(),
        Origin::Remote(_) => Origin::Local,
    };
    let reference = SessionReference::new(open_on, session.id);
    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(fixtures::snapshot(&session, "Work apart")),
        },
    );
    settle(&mut rt);
    let _ = asked(&mut replies);
    (rt, replies, reference)
}

fn studio_ends(rt: &mut Runtime<Window>) {
    hand(
        rt,
        RuntimeEvent::Catalog {
            origin: studio(),
            event: ManagedEvent::RemoteFailed {
                status: RemoteStatus::Behind,
                message: "studio is older than this Shaman".to_owned(),
            },
        },
    );
    settle(rt);
}

#[test]
fn a_new_session_begins_where_the_landing_was_left() {
    for landing in [Origin::Local, studio()] {
        let (mut rt, mut replies, open) = apart(&landing);
        assert_eq!(rt.state.composer.text, "");
        write(&mut rt, "A reply");
        let _ = asked(&mut replies);

        rt.update(|window, _| window.new_session());
        settle(&mut rt);

        assert_eq!(rt.state.composer.text, "Half a thought");
        assert_eq!(*rt.state.model.landing_origin(), landing);
        assert_eq!(
            rt.state.model.landing().workspace().path,
            fixtures::workspace()
        );
        assert!(
            !asked(&mut replies).iter().any(|ask| matches!(
                ask,
                Ask::Runtime(
                    RuntimeRequest::MoveLanding { .. } | RuntimeRequest::ResolveWorkspace { .. }
                )
            )),
            "nothing of the landing is asked for again"
        );

        rt.update(move |window, _| window.open_session(open));
        settle(&mut rt);
        assert_eq!(
            rt.state.composer.text, "A reply",
            "the session kept its own"
        );
    }
}

#[test]
fn a_prompt_goes_to_the_open_sessions_server_wherever_the_landing_stands() {
    for landing in [Origin::Local, studio()] {
        let (mut rt, mut replies, open) = apart(&landing);
        write(&mut rt, "A reply");

        rt.update(|window, _| window.composer.focused = true);
        settle(&mut rt);
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        settle(&mut rt);

        assert!(
            asked(&mut replies).iter().any(|ask| matches!(
                ask,
                Ask::Model(ClientTransition::AdmitPrompt { session, .. }) if *session == open
            )),
            "{landing:?}"
        );
    }
}

#[test]
fn skills_are_offered_from_the_open_sessions_server_alone() {
    for landing in [Origin::Local, studio()] {
        let (mut rt, _replies, open) = apart(&landing);
        let request = rt
            .state
            .skill_catalog_request()
            .expect("the open session's skills are asked after");
        let from = |origin: &Origin, skill: &str| RuntimeEvent::Catalog {
            origin: origin.clone(),
            event: ManagedEvent::SkillCatalogUpdated(SkillCatalog {
                provider: request.provider.clone(),
                execution_directory: ExecutionDirectory {
                    path: request.execution_directory.path.clone(),
                },
                skills: vec![SkillDescriptor {
                    id: SkillId::new(format!("skill:{skill}")),
                    name: skill.to_owned(),
                    description: String::new(),
                    scope: None,
                }],
                capabilities: SkillCatalogCapabilities {
                    max_distinct_invocations: None,
                    supported_deliveries: Vec::new(),
                },
                status: SkillCatalogStatus::Fresh { warning: None },
            }),
        };

        // The same directory of the landing's own machine is another place.
        hand(&mut rt, from(&landing, "landings"));
        assert!(rt.state.current_skill_catalog().is_none(), "{landing:?}");
        hand(&mut rt, from(&open.origin, "sessions"));
        assert_eq!(
            rt.state
                .current_skill_catalog()
                .expect("the open session's skills are known")
                .skills[0]
                .name,
            "sessions"
        );
    }
}

#[test]
fn a_remote_that_stops_answering_refuses_only_what_is_in_view() {
    for landing in [Origin::Local, studio()] {
        let (mut rt, _replies, _) = apart(&landing);
        rt.update(|window, _| fixtures::mark_unreachable(window, studio()));
        settle(&mut rt);

        let refused = |rt: &mut Runtime<Window>| {
            rt.update(|window, tx| {
                let _ = window.run_command(SemanticCommandId::ModelList, tx);
            });
            settle(rt);
            let refused = !rt.state.has_picker_open();
            rt.update(|window, _| {
                window.close_all_pickers();
            });
            refused
        };
        let of_the_session = refused(&mut rt);
        rt.update(|window, _| window.new_session());
        settle(&mut rt);
        let of_the_landing = refused(&mut rt);

        assert_eq!(of_the_session, landing == Origin::Local, "{landing:?}");
        assert_eq!(of_the_landing, landing == studio(), "{landing:?}");
    }
}

#[test]
fn a_session_open_elsewhere_is_undisturbed_as_the_landings_remote_ends() {
    let (mut rt, _replies, open) = apart(&studio());
    write(&mut rt, "A reply");

    studio_ends(&mut rt);

    assert_eq!(rt.state.model.open().reference(), Some(&open));
    assert_eq!(rt.state.composer.text, "A reply");
    assert_eq!(*rt.state.model.landing_origin(), Origin::Local);
    assert!(text_of(&rt, "notice-strip-text").contains("studio"));

    rt.update(|window, _| window.new_session());
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Half a thought");
}

#[test]
fn a_session_whose_remote_ends_gives_its_draft_to_a_landing_that_stays() {
    let (mut rt, mut replies, _) = apart(&Origin::Local);
    write(&mut rt, "A reply");
    let _ = asked(&mut replies);

    studio_ends(&mut rt);

    assert!(rt.state.model.open().route().is_none());
    assert_eq!(rt.state.composer.text, "A reply");
    assert_eq!(
        rt.state.model.landing().workspace().path,
        fixtures::workspace()
    );
    assert!(text_of(&rt, "notice-strip-text").contains("studio"));
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::ResolveWorkspace { .. }))),
        "the landing is not asked to stand anywhere again"
    );
}

/// The window asks where it opens as it starts. Whatever the reader opens
/// first, the answer is where the Landing stands.
#[test]
fn where_the_window_opens_is_not_lost_to_a_session_opened_first() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    let opening = asked_where_it_opens(&rt);
    let session = SessionReference::new(Origin::Local, fixtures::session().id);
    rt.update(move |window, _| window.open_session(session));
    settle(&mut rt);
    assert!(!asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(
            WorkspaceResolutionSurface::Landing
        ))
    )));

    let root = fixtures::workspace();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::Landing,
            request_id: opening,
            result: Ok(fixtures::in_a_repository(&root, &root, "main")),
        },
    );
    assert!(!rt.state.model.landing_is_being_found());
    rt.update(|window, _| window.new_session());
    settle(&mut rt);
    assert_eq!(rt.state.model.landing().workspace().path, root);
}

/// Beginning on a machine before the answer came lets it go, since it is this
/// machine's alone. Coming back is choosing this one, which finds where by the
/// rule every machine chosen does.
#[test]
fn a_landing_moved_before_the_window_opened_anywhere_comes_back_by_the_rule() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "aa",
            RemoteStatus::Available,
        )])),
    );
    rt.update(|window, _| window.move_landing(studio()));
    let _ = asked(&mut replies);

    rt.update(|window, _| window.move_landing(Origin::Local));

    assert!(rt.state.model.landing_is_being_found());
    assert!(!rt.state.model.landing().is_opening());
    assert!(!asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::ResolveRecentWorkspace { .. })
    )));
}

/// A Workspace chosen and still being read is where the Landing will stand
/// whatever is opened meanwhile, until the reader begins anew on the Landing
/// itself.
#[test]
fn a_workspace_still_being_read_survives_a_session_opened_and_not_beginning_anew_there() {
    let (mut rt, mut replies, _) = apart(&Origin::Local);
    rt.update(|window, _| {
        window.resolution.begin_workspace_choice(
            fixtures::session().workspace,
            shaman_client_model::landing::LandedBy::Choice,
        );
    });
    let lets_go = |replies: &mut Replies<Desktop>| {
        asked(replies).iter().any(|ask| {
            matches!(
                ask,
                Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(
                    WorkspaceResolutionSurface::WorkspacePicker
                ))
            )
        })
    };

    rt.update(|window, _| {
        window.open_session(SessionReference::new(studio(), fixtures::session().id));
    });
    rt.update(|window, _| window.new_session());
    settle(&mut rt);
    assert!(!lets_go(&mut replies), "coming back finds the choice");
    assert!(rt.state.resolution.resolving_workspace().is_some());

    rt.update(|window, _| window.new_session());
    settle(&mut rt);
    assert!(lets_go(&mut replies), "beginning anew there lets go of it");
    assert!(rt.state.resolution.resolving_workspace().is_none());
}

#[test]
fn a_new_session_is_offered_from_the_sidebar_exactly_where_the_command_is() {
    for landing in [Origin::Local, studio()] {
        let (mut rt, _replies, _) = apart(&landing);
        land(
            &mut rt,
            server(ManagedEvent::Remotes(vec![Remote {
                fingerprint: "aa".to_owned(),
                ..fixtures::granting("studio", PeerGrantPreset::Observe.grant())
            }])),
        );
        let mut offered = Vec::new();
        for beginning in [false, true] {
            if beginning {
                rt.update(|window, _| window.new_session());
            }
            settle(&mut rt);
            let by_command = rt
                .state
                .model
                .command_availability(
                    SemanticCommandId::SessionNew,
                    &rt.state.availability_context(),
                )
                .is_available();
            let tree = rt.accessibility_json();
            let button = a11y_node(&tree, "new-session").expect("the sidebar offers it");
            assert_eq!(!a11y_states(button).contains(&"disabled"), by_command);
            offered.push(by_command);
        }
        assert_eq!(offered, [true, landing == Origin::Local], "{landing:?}");
    }
}
