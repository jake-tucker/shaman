//! The listing the Sidebar draws, with no Server and no Client: listings,
//! catalog events and the reader's choices in, the rows, the asks owed and
//! how each Origin stands out.

use shaman_protocol::{
    ModelAvailability, Outlook, Remote, RemoteStatus, Session, SessionCatalogRevision,
    SessionCatalogSnapshot, SessionDeleted, SessionId, SessionListItem, SessionReference,
    SessionStatus, SessionSummary, SessionTimestamp, SessionTitleChanged,
    SidebarScope as InitialSidebarScope, Workspace, WorkspacePaths,
};

use super::{ListingLanded, SidebarListing, SidebarListingScope};
use crate::{
    events::ManagedEvent,
    fixtures::root,
    listing::{ListingChange, SessionListRequest},
};

fn studio() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

fn workspace(name: &str) -> Workspace {
    Workspace::directory(root().join(name))
}

fn summary(session_id: SessionId, title: &str, rooted_in: &str) -> SessionListItem {
    SessionListItem::Readable(Box::new(SessionSummary {
        checkout_state: None,
        session: Session {
            pending_move: None,
            checkout: None,
            context_fill: None,
            prompt_cache: None,
            id: session_id,
            execution_directory: shaman_protocol::ExecutionDirectory {
                path: root().join(rooted_in),
            },
            workspace: workspace(rooted_in),
            agent_selection: None,
            agent_selection_availability: ModelAvailability::Available,
            approval_posture: None,
            status: SessionStatus::Idle,
            working_since: None,
            monitoring_since: None,
            parent: None,
            begun_by: None,
        },
        title: title.to_owned(),
        icon: None,
        settled_at: None,
        standing_inputs: Default::default(),
        total_usage: None,
        own_cost: None,
        remote_subsessions: Vec::new(),
        created_at: SessionTimestamp(1),
        updated_at: SessionTimestamp(1),
    }))
}

fn remote(name: &str, status: RemoteStatus) -> Remote {
    Remote {
        name: name.to_owned(),
        fingerprint: "fingerprint".to_owned(),
        ways: Vec::new(),
        status,
        icon: None,
    }
}

fn the_one_ask(listed: &mut SidebarListing) -> SessionListRequest {
    let mut requests = listed.take_listing_requests();
    assert_eq!(requests.len(), 1, "one ask is owed: {requests:?}");
    requests.remove(0)
}

fn titles(listed: &SidebarListing) -> Vec<&str> {
    listed
        .sessions_in_view()
        .into_iter()
        .map(|session| session.title())
        .collect()
}

/// A listing asked for and answered with `sessions`, on the Local Outlook.
fn listing_of(sessions: Vec<SessionListItem>) -> SidebarListing {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.ask_for_sessions();
    let request = the_one_ask(&mut listed);
    assert_eq!(
        listed.load(&request, sessions),
        Some(ListingLanded::AskedAfresh)
    );
    listed
}

#[test]
fn an_ask_is_handed_over_once_and_its_answer_lands_as_the_reader_looking_again() {
    let mut listed = SidebarListing::new(workspace("here"));
    assert!(listed.take_listing_requests().is_empty());

    listed.ask_for_sessions();
    let request = the_one_ask(&mut listed);
    assert!(
        listed.take_listing_requests().is_empty(),
        "handed over once"
    );
    assert!(listed.is_loading());
    assert!(listed.listing().awaits(&request));

    let session_id = SessionId::new();
    let landed = listed.load(&request, vec![summary(session_id, "Work", "here")]);

    assert_eq!(landed, Some(ListingLanded::AskedAfresh));
    assert!(!listed.is_loading());
    assert_eq!(titles(&listed), ["Work"]);
    assert!(
        listed
            .listed_session(&SessionReference::new(Outlook::Local, session_id))
            .is_some()
    );
}

#[test]
fn a_catalog_moving_has_a_shown_sidebar_catch_up_and_a_closed_one_ask_for_nothing() {
    let kept = SessionId::new();
    let mut listed = listing_of(vec![summary(kept, "Before", "here")]);
    let retitled = ManagedEvent::SessionTitleChanged(SessionTitleChanged {
        session_id: kept,
        title: "After".to_owned(),
        icon: None,
    });

    // A closed Sidebar still takes what the change says, but asks nothing:
    // revealing it asks anyway.
    assert_eq!(
        listed.take_catalog_event(&Outlook::Local, &retitled, false),
        ListingChange::Retitled
    );
    assert_eq!(titles(&listed), ["After"]);
    assert!(listed.take_listing_requests().is_empty());

    // A shown one asks again, and the answer is a catch-up, not the reader
    // looking again.
    listed.take_catalog_event(&Outlook::Local, &retitled, true);
    let request = the_one_ask(&mut listed);
    assert_eq!(
        listed.load(&request, vec![summary(kept, "After", "here")]),
        Some(ListingLanded::CaughtUp)
    );

    // An Origin the Sidebar does not range over asks for nothing.
    listed.take_catalog_event(&studio(), &retitled, true);
    assert!(listed.take_listing_requests().is_empty());

    // What moves nothing in the catalog moves nothing here.
    assert_eq!(
        listed.take_catalog_event(&Outlook::Local, &ManagedEvent::Connecting, true),
        ListingChange::Unmoved
    );
    assert!(listed.take_listing_requests().is_empty());
}

#[test]
fn a_remote_recovering_stands_stale_until_it_is_read_afresh() {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.choose_scope(SidebarListingScope::Everywhere);
    listed.ask_for_sessions();
    let discovery = listed
        .take_everywhere_remote_request()
        .expect("Everywhere asks for the paired Remotes first");
    listed
        .load_everywhere_remotes(discovery, vec![remote("studio", RemoteStatus::Available)])
        .expect("the answer is the one awaited");
    assert!(listed.includes_origin(&studio()));

    listed.mark_origin_recovering(studio());
    assert!(listed.is_recovering(&studio()));
    assert!(listed.is_unrefreshed(&studio()));

    // Answering again is no longer recovering, but what it said stands as
    // no more than that, so it is asked again.
    listed.mark_origin_answering(&studio(), true);
    assert!(!listed.is_recovering(&studio()));
    assert!(listed.is_unrefreshed(&studio()));
    let request = listed
        .take_listing_requests()
        .into_iter()
        .find(|request| request.outlook() == &studio())
        .expect("the Remote is asked again");

    // The answer to that ask is what it holds now.
    listed.load(&request, vec![summary(SessionId::new(), "Remote", "there")]);
    assert!(!listed.is_unrefreshed(&studio()));
}

#[test]
fn a_reconciled_catalog_makes_a_remote_current_and_its_end_takes_its_rows() {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.choose_scope(SidebarListingScope::Everywhere);
    listed.ask_for_sessions();
    let discovery = listed.take_everywhere_remote_request().expect("asked");
    let requests = listed
        .load_everywhere_remotes(discovery, vec![remote("studio", RemoteStatus::Available)])
        .expect("awaited");
    let remote_ask = requests
        .into_iter()
        .find(|request| request.outlook() == &studio())
        .expect("one listing per Origin");
    listed.load(
        &remote_ask,
        vec![summary(SessionId::new(), "Remote", "there")],
    );
    listed.mark_origin_recovering(studio());

    listed.mark_origin_catalog_current(&studio());
    assert!(!listed.is_unrefreshed(&studio()));
    assert!(listed.is_recovering(&studio()));
    listed.mark_origin_answering(&studio(), true);
    assert!(
        listed.take_listing_requests().is_empty(),
        "rows already current ask nothing more"
    );
    assert!(!listed.is_recovering(&studio()));
    assert!(!listed.is_unrefreshed(&studio()));
    assert_eq!(titles(&listed), ["Remote"]);

    listed.end_origin(&studio());
    assert!(!listed.includes_origin(&studio()));
    assert!(titles(&listed).is_empty());
}

#[test]
fn everywhere_discovers_its_remotes_once_and_a_superseded_answer_is_refused() {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.choose_scope(SidebarListingScope::Everywhere);
    listed.ask_for_sessions();
    let first = listed.take_everywhere_remote_request().expect("asked");
    assert!(
        listed.take_everywhere_remote_request().is_none(),
        "handed over once"
    );

    listed.ask_for_sessions();
    let second = listed
        .take_everywhere_remote_request()
        .expect("asked again");
    assert!(!listed.accepts_everywhere_remotes(first));
    assert!(
        listed
            .load_everywhere_remotes(first, vec![remote("studio", RemoteStatus::Available)])
            .is_none()
    );

    let requests = listed
        .load_everywhere_remotes(
            second,
            vec![
                remote("studio", RemoteStatus::Available),
                remote("gone", RemoteStatus::Revoked),
            ],
        )
        .expect("the newer answer lands");
    let origins = requests
        .iter()
        .map(|request| request.outlook().clone())
        .collect::<Vec<_>>();
    assert_eq!(origins, [Outlook::Local, studio()]);
    assert_eq!(
        listed.catalog_origins().into_iter().collect::<Vec<_>>(),
        [studio()]
    );

    // Leaving Everywhere gives up a discovery still owed.
    listed.ask_for_sessions();
    listed.choose_scope(SidebarListingScope::AllWorkspaces);
    assert!(listed.take_everywhere_remote_request().is_none());
}

#[test]
fn turning_toward_another_outlook_asks_it_only_where_the_sidebar_is_shown() {
    let mut listed = listing_of(vec![summary(SessionId::new(), "Local", "here")]);

    assert!(!listed.adopt_outlook(studio(), false));
    assert!(listed.take_listing_requests().is_empty());
    assert_eq!(
        listed.catalog_origins().into_iter().collect::<Vec<_>>(),
        [studio()]
    );

    assert!(listed.adopt_outlook(Outlook::Local, true));
    let request = the_one_ask(&mut listed);
    assert_eq!(request.outlook(), &Outlook::Local);
    assert_eq!(titles(&listed), ["Local"], "the rows held stand meanwhile");
    assert_eq!(
        listed.load(&request, vec![summary(SessionId::new(), "Local", "here")]),
        Some(ListingLanded::AskedAfresh)
    );
}

#[test]
fn a_scope_narrowed_to_the_workspace_a_move_left_follows_the_session() {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.seed_scope(InitialSidebarScope::CurrentWorkspace);
    assert!(listed.is_narrowed());
    let here = workspace("here").id;

    assert!(listed.follow_move(&here, workspace("there")));
    assert_eq!(
        listed.scope(),
        &SidebarListingScope::Workspace(workspace("there"))
    );

    // A population chosen any other way is the reader's.
    listed.choose_scope(SidebarListingScope::AllWorkspaces);
    assert!(!listed.follow_move(&workspace("there").id, workspace("elsewhere")));
    assert_eq!(listed.scope(), &SidebarListingScope::AllWorkspaces);
}

#[test]
fn rows_a_reconciled_catalog_does_not_name_leave_and_a_deletion_takes_its_row() {
    let (kept, gone, deleted) = (SessionId::new(), SessionId::new(), SessionId::new());
    let mut listed = listing_of(vec![
        summary(kept, "Kept", "here"),
        summary(gone, "Gone", "here"),
        summary(deleted, "Deleted", "here"),
    ]);

    assert_eq!(
        listed.take_catalog_event(
            &Outlook::Local,
            &ManagedEvent::SessionDeleted(SessionDeleted {
                session_id: deleted
            }),
            false,
        ),
        ListingChange::Dropped
    );
    listed.take_catalog_event(
        &Outlook::Local,
        &ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            workspace_paths: WorkspacePaths::default(),
            revision: SessionCatalogRevision(2),
            session_ids: vec![kept],
            checkout_states: Vec::new(),
        }),
        false,
    );

    assert_eq!(titles(&listed), ["Kept"]);
}

#[test]
fn hiding_subsessions_under_a_remote_asks_for_this_servers_sidekicks() {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.adopt_outlook(studio(), false);

    listed.adopt_hide_subsessions(true, true);

    let request = the_one_ask(&mut listed);
    assert_eq!(request.outlook(), &Outlook::Local);
    assert!(listed.includes_origin(&Outlook::Local));
    assert!(listed.hides_subsessions());

    // Hiding again is not hiding anew, and asks nothing.
    listed.adopt_hide_subsessions(true, true);
    assert!(listed.take_listing_requests().is_empty());
}

#[test]
fn a_retry_clears_the_complaint_and_asks_the_origin_again() {
    let mut listed = listing_of(Vec::new());
    listed.report_error("the server refused".to_owned());
    assert_eq!(listed.listing().error(), Some("the server refused"));

    let request = listed.retry_origin(Outlook::Local);

    assert!(listed.listing().error().is_none());
    assert_eq!(request.outlook(), &Outlook::Local);
}

#[test]
fn a_hidden_sidebar_under_everywhere_keeps_its_merged_listing_warm() {
    let kept = SessionId::new();
    let mut listed = SidebarListing::new(workspace("here"));
    listed.choose_scope(SidebarListingScope::Everywhere);
    listed.ask_for_sessions();
    let discovery = listed.take_everywhere_remote_request().expect("asked");
    let requests = listed
        .load_everywhere_remotes(discovery, vec![remote("studio", RemoteStatus::Available)])
        .expect("awaited");
    for request in requests {
        listed.load(&request, vec![summary(kept, "Kept", "here")]);
    }

    let retitled = ManagedEvent::SessionTitleChanged(SessionTitleChanged {
        session_id: kept,
        title: "Renamed".to_owned(),
        icon: None,
    });
    listed.take_catalog_event(&studio(), &retitled, false);

    let request = the_one_ask(&mut listed);
    assert_eq!(
        request.outlook(),
        &studio(),
        "Everywhere asks though hidden"
    );
}
