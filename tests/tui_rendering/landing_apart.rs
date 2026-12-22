//! The Landing on one Server and the open Session on another, in either
//! direction: opening the Session leaves the Landing as it was, and what is
//! shown of each answers for its own Server.

use crate::tui_rendering::support::{
    WorkspaceDir, application_looking_at_studio, connected_application, deliver_remotes,
    failed_session_snapshot, grace_elapses, invoke, key, listed_session, remote_granting,
    rendered_application_rows, reveal_sidebar_listing, said, studio_stops_answering,
    type_terminal_text, workspace_dir, workspace_listing,
};
use crossterm::event::KeyCode;
use shaman::{
    managed_client::ManagedEvent,
    protocol::{Origin, PromptId, RemoteStatus, SessionId, SessionReference, Workspace},
    tui::{Application, ApplicationEvent, ApplicationTransition, SemanticCommandId},
};
use std::time::Duration;

const ROOM: (u16, u16) = (140, 40);

fn studio() -> Origin {
    Origin::Remote("studio".to_owned())
}

/// The Landing on `landing`'s Server with a draft written there, and a Session
/// open on the other of this machine and `studio`.
fn apart(landing: &Origin) -> (Application, SessionReference, WorkspaceDir) {
    let workspace = workspace_dir();
    let (mut application, open_on) = match landing {
        Origin::Local => {
            let mut application = connected_application(workspace.path());
            deliver_remotes(&mut application, vec![remote_granting("studio", None)]);
            (application, studio())
        }
        Origin::Remote(_) => (application_looking_at_studio(), Origin::Local),
    };
    type_terminal_text(&mut application, "Half a thought");
    let session = SessionReference::new(open_on, SessionId::new());
    open_from_sidebar(&mut application, &session, workspace.path());
    (application, session, workspace)
}

/// Opens `session` from its Sidebar row, working beneath `root`.
fn open_from_sidebar(
    application: &mut Application,
    session: &SessionReference,
    root: &std::path::Path,
) {
    let directory = root.join("apart");
    // Showing the Sidebar gives it the keys: on its scope, then past the
    // affordance beside that to the first row.
    reveal_sidebar_listing(
        application,
        &session.origin,
        vec![listed_session(
            session.session_id,
            "Work apart",
            &directory,
            1,
            1,
        )],
    );
    key(application, KeyCode::Down);
    key(application, KeyCode::Down);
    assert_eq!(
        key(application, KeyCode::Enter),
        ApplicationTransition::ViewAndAttachSession(session.clone())
    );
    application
        .handle_event(ApplicationEvent::OriginSessionAttached {
            reference: session.clone(),
            snapshot: failed_session_snapshot(
                session.session_id,
                PromptId::new(),
                "Work apart",
                &directory,
            ),
        })
        .expect("open the session");
}

/// `studio` is found to run an older Shaman than this side can speak with.
fn studio_ends(application: &mut Application) {
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: studio(),
            event: ManagedEvent::RemoteFailed {
                status: RemoteStatus::Behind,
                message: "studio is older than this Shaman".to_owned(),
            },
        })
        .expect("take the remote's end");
}

#[test]
fn a_new_session_begins_where_the_landing_was_left() {
    for landing in [Origin::Local, studio()] {
        let (mut application, _, _workspace) = apart(&landing);
        assert!(!said(&application, ROOM).contains("Half a thought"));
        type_terminal_text(&mut application, "A reply");

        invoke(&mut application, SemanticCommandId::SessionNew);

        assert!(said(&application, ROOM).contains("Half a thought"));
        assert_eq!(*application.client_model().landing_origin(), landing);
    }
}

#[test]
fn a_prompt_goes_to_the_open_sessions_server_wherever_the_landing_stands() {
    for landing in [Origin::Local, studio()] {
        let (mut application, open, _workspace) = apart(&landing);
        type_terminal_text(&mut application, "A reply");

        let ApplicationTransition::AdmitPrompt { session, .. } =
            key(&mut application, KeyCode::Enter)
        else {
            panic!("the reply is sent");
        };

        assert_eq!(session, open);
    }
}

/// Each picker lists what the Server it chooses on says: where to begin is the
/// Landing's to say, and an Agent or a place for the open Session its own.
#[test]
fn each_picker_asks_the_server_it_chooses_on() {
    for landing in [Origin::Local, studio()] {
        let (mut application, open, _workspace) = apart(&landing);
        let ApplicationTransition::ListWorkspaces(request) =
            invoke(&mut application, SemanticCommandId::WorkspaceList)
        else {
            panic!("the workspace picker lists the landing's workspaces");
        };
        assert_eq!(*request.origin(), landing);

        let (mut application, open_again, _workspace) = apart(&landing);
        assert_eq!(open_again.origin, open.origin);
        let ApplicationTransition::ListModels(request) =
            invoke(&mut application, SemanticCommandId::ModelList)
        else {
            panic!("the model picker lists the session's models");
        };
        assert_eq!(*request.origin(), open.origin);

        let (mut application, _, _workspace) = apart(&landing);
        let reading = invoke(&mut application, SemanticCommandId::SessionMove);
        let ApplicationTransition::ResolveWorkspace { origin, .. } = reading else {
            panic!("moving reads where the session stands, not {reading:?}");
        };
        assert_eq!(origin, open.origin);
    }
}

#[test]
fn a_remote_that_stops_answering_is_told_of_only_where_it_is_in_view() {
    for landing in [Origin::Local, studio()] {
        let (mut application, _, _workspace) = apart(&landing);
        studio_stops_answering(&mut application, 1, Duration::from_secs(5));
        grace_elapses(&mut application, studio());

        let of_the_session = said(&application, ROOM).contains("studio is unreachable");
        invoke(&mut application, SemanticCommandId::SessionNew);
        let of_the_landing = said(&application, ROOM).contains("studio is unreachable");

        assert_eq!(of_the_session, landing == Origin::Local, "{landing:?}");
        assert_eq!(of_the_landing, landing == studio(), "{landing:?}");
    }
}

#[test]
fn a_session_open_elsewhere_is_undisturbed_as_the_landings_remote_ends() {
    let (mut application, open, _workspace) = apart(&studio());
    type_terminal_text(&mut application, "A reply");

    studio_ends(&mut application);

    assert_eq!(application.client_model().open().reference(), Some(&open));
    let screen = said(&application, ROOM);
    assert!(screen.contains("A reply"), "{screen}");
    assert!(
        screen.contains("studio runs an older Shaman"),
        "the reader is told why the landing moved: {screen}"
    );
    invoke(&mut application, SemanticCommandId::SessionNew);
    let landing = rendered_application_rows(&application).join("\n");
    assert!(!landing.contains("studio ·"), "{landing}");
    assert!(landing.contains("Half a thought"), "{landing}");
}

#[test]
fn an_open_session_whose_remote_ends_gives_its_draft_to_the_landing() {
    let (mut application, _, _workspace) = apart(&Origin::Local);
    type_terminal_text(&mut application, "A reply");

    studio_ends(&mut application);

    assert_eq!(application.client_model().open().route(), None);
    let screen = said(&application, ROOM);
    assert!(screen.contains("A reply"), "{screen}");
    assert!(
        screen.contains("studio is older than this Shaman"),
        "{screen}"
    );
}

#[test]
fn a_workspace_resolving_for_the_landing_holds_back_no_open_session() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    deliver_remotes(&mut application, vec![remote_granting("studio", None)]);
    let open = SessionReference::new(studio(), SessionId::new());
    let ApplicationTransition::ListWorkspaces(request) =
        invoke(&mut application, SemanticCommandId::WorkspaceList)
    else {
        panic!("the workspace picker lists the landing's workspaces");
    };
    let atlas = workspace.path().join("atlas");
    std::fs::create_dir(&atlas).expect("make the workspace");
    application
        .handle_event(ApplicationEvent::WorkspacesListed {
            request,
            listing: workspace_listing(vec![Workspace::directory(atlas)]),
        })
        .expect("list the workspaces");
    type_terminal_text(&mut application, "atlas");
    let chosen = key(&mut application, KeyCode::Enter);
    assert!(
        matches!(
            chosen,
            ApplicationTransition::DetachSessionAndResolveWorkspace { .. }
        ),
        "{chosen:?}"
    );
    open_from_sidebar(&mut application, &open, workspace.path());
    type_terminal_text(&mut application, "A reply");

    assert!(matches!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::AdmitPrompt { session, .. } if session == open
    ));
}

#[test]
fn a_session_and_a_landing_whose_remotes_end_together_are_both_told_of() {
    let workspace = workspace_dir();
    let mut application = application_looking_at_studio();
    deliver_remotes(
        &mut application,
        vec![
            remote_granting("studio", None),
            remote_granting("attic", None),
        ],
    );
    let session = SessionReference::new(Origin::Remote("attic".to_owned()), SessionId::new());
    open_from_sidebar(&mut application, &session, workspace.path());
    type_terminal_text(&mut application, "A reply");

    deliver_remotes(&mut application, Vec::new());

    assert_eq!(*application.client_model().landing_origin(), Origin::Local);
    assert_eq!(application.client_model().open().route(), None);
    let screen = said(&application, ROOM);
    assert!(screen.contains("A reply"), "{screen}");
    for name in ["studio", "attic"] {
        assert!(
            screen.contains(&format!("{name} was removed")),
            "{name} is told of: {screen}"
        );
    }
}
