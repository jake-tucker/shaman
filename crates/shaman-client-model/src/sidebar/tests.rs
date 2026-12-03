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
    fixtures::{root, studio},
    listing::{ListingChange, SessionListRequest},
};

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
        title_pending: false,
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
        title_pending: false,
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
        title_pending: false,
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

// ---- The shelves ----

mod shelves {
    use shaman_protocol::{AutoSettle, SessionId, SessionListItem, SessionTimestamp};

    use super::{summary, workspace};
    use crate::sidebar::{
        SidebarListing, SidebarListingScope,
        shelves::{Settlement, ended_at, title_carries},
    };

    const DAY: u64 = 24 * 60 * 60 * 1_000;

    /// A Session titled `title`, rooted in `rooted_in`, created at `created`
    /// and last moving at `updated`, set aside at `settled` where it was.
    fn dated(
        title: &str,
        rooted_in: &str,
        created: u64,
        updated: u64,
        settled: Option<u64>,
    ) -> SessionListItem {
        let mut item = summary(SessionId::new(), title, rooted_in);
        let SessionListItem::Readable(summary) = &mut item else {
            unreachable!("a summary is readable")
        };
        summary.created_at = SessionTimestamp(created);
        summary.updated_at = SessionTimestamp(updated);
        summary.settled_at = settled.map(SessionTimestamp);
        item
    }

    fn holding(sessions: Vec<SessionListItem>) -> SidebarListing {
        let mut listed = SidebarListing::new(workspace("here"));
        listed.ask_for_sessions();
        for request in listed.take_listing_requests() {
            listed.load(&request, sessions.clone());
        }
        listed
    }

    fn titles<'a>(
        rows: impl IntoIterator<Item = crate::listing::PresentedSession<'a>>,
    ) -> Vec<&'a str> {
        rows.into_iter().map(|row| row.session().title()).collect()
    }

    #[test]
    fn active_rows_stand_newest_created_first_and_settled_ones_by_when_their_work_ended() {
        let now = 10 * DAY;
        let listed = holding(vec![
            dated("older active", "a", 1, now - 1_000, None),
            dated("newer active", "a", 2, now - 2_000, None),
            dated("set aside early", "a", 3, now, Some(now - 2 * DAY)),
            // Idle past the threshold, so it settles of itself, its work ending as it last moved.
            dated("gone quiet", "a", 4, now - 5 * DAY, None),
            dated("set aside late", "a", 5, now, Some(now - DAY)),
        ]);
        let settlement = Settlement::new(AutoSettle::Idle(3), SessionTimestamp(now));
        assert_eq!(
            titles(listed.active(settlement)),
            ["newer active", "older active"]
        );
        assert_eq!(
            titles(listed.settled(settlement)),
            ["set aside late", "set aside early", "gone quiet"]
        );
        let off = Settlement::new(AutoSettle::Off, SessionTimestamp(now));
        assert!(
            titles(listed.active(off)).contains(&"gone quiet"),
            "nothing settles of itself while auto-settle is off"
        );
    }

    #[test]
    fn a_settled_row_says_its_work_ended_when_it_was_set_aside_or_else_when_it_last_moved() {
        assert_eq!(
            ended_at(&dated("a", "a", 1, 50, Some(70))),
            SessionTimestamp(70)
        );
        assert_eq!(
            ended_at(&dated("a", "a", 1, 50, None)),
            SessionTimestamp(50)
        );
    }

    #[test]
    fn the_selector_offers_everywhere_all_workspaces_then_each_workspace_by_path_and_the_scope_narrows()
     {
        let mut listed = holding(vec![
            dated("in b", "b", 1, 1, None),
            dated("in a", "a", 2, 2, None),
        ]);
        let scopes = listed.scopes();
        let named = scopes
            .iter()
            .map(|scope| {
                scope.label(&|path| path.file_name().unwrap().to_string_lossy().into_owned())
            })
            .collect::<Vec<_>>();
        assert_eq!(named, ["Everywhere", "All workspaces", "a", "b", "here"]);
        listed.choose_scope(scopes[3].clone());
        let settlement = Settlement::new(AutoSettle::Off, SessionTimestamp(10));
        assert_eq!(titles(listed.active(settlement)), ["in b"]);
        listed.choose_scope(SidebarListingScope::AllWorkspaces);
        assert_eq!(titles(listed.active(settlement)), ["in a", "in b"]);
    }

    /// `item` begun by the Sidekick whose Session is `sidekick`.
    fn begun_by(mut item: SessionListItem, sidekick: SessionId) -> SessionListItem {
        let SessionListItem::Readable(summary) = &mut item else {
            unreachable!("a summary is readable")
        };
        summary.session.begun_by = Some(shaman_protocol::Author::Sidekick {
            session_id: sidekick,
            title: "Sidekick".to_owned(),
        });
        item
    }

    /// `item` Working since `since`.
    fn working(mut item: SessionListItem, since: u64) -> SessionListItem {
        let SessionListItem::Readable(summary) = &mut item else {
            unreachable!("a summary is readable")
        };
        summary.session.working_since = Some(SessionTimestamp(since));
        item
    }

    fn id_of(item: &SessionListItem) -> SessionId {
        item.readable().expect("a summary is readable").session.id
    }

    #[test]
    fn a_sidekicks_row_stands_where_the_subsessions_it_hides_hold_it() {
        let now = 10 * DAY;
        let settlement = Settlement::new(AutoSettle::Idle(3), SessionTimestamp(now));
        let sidekick = dated("Sidekick", "sidekick", 1, now, Some(now - DAY));
        let quiet = begun_by(
            dated("quiet", "a", 2, now - 5 * DAY, None),
            id_of(&sidekick),
        );
        // Settled with nothing to say beneath it, the Sidekick's row is settled.
        let mut listed = holding(vec![sidekick.clone(), quiet.clone()]);
        listed.adopt_hide_subsessions(true, true);
        assert_eq!(titles(listed.settled(settlement)), ["Sidekick"]);
        assert!(listed.active(settlement).is_empty());
        // A Subsession it hides at work holds it among the active, though its own Session stays settled.
        let busy = working(
            begun_by(dated("busy", "a", 3, now, None), id_of(&sidekick)),
            now - 1_000,
        );
        let mut listed = holding(vec![sidekick.clone(), quiet.clone(), busy.clone()]);
        listed.adopt_hide_subsessions(true, true);
        assert_eq!(titles(listed.active(settlement)), ["Sidekick"]);
        assert!(settlement.settles(&sidekick));
        // Narrowed to where only its Subsessions are rooted, the row goes where they would: settled while each
        // settles, active while one does not.
        let a = |listed: &SidebarListing| {
            listed
                .scopes()
                .into_iter()
                .find(|scope| matches!(scope, SidebarListingScope::Workspace(w) if w.path.ends_with("a")))
                .expect("the Workspace the Subsessions are rooted in")
        };
        let mut listed = holding(vec![sidekick.clone(), quiet.clone()]);
        listed.adopt_hide_subsessions(true, true);
        listed.choose_scope(a(&listed));
        assert_eq!(titles(listed.settled(settlement)), ["Sidekick"]);
        let fresh = begun_by(dated("fresh", "a", 4, now - 1_000, None), id_of(&sidekick));
        let mut listed = holding(vec![sidekick, quiet, fresh]);
        listed.adopt_hide_subsessions(true, true);
        listed.choose_scope(a(&listed));
        assert_eq!(titles(listed.active(settlement)), ["Sidekick"]);
    }

    #[test]
    fn a_search_keeps_the_titles_that_carry_it_whatever_their_case() {
        assert!(title_carries("relay", "Migrate Relay storage"));
        assert!(title_carries("", "anything"));
        assert!(!title_carries("rly", "Migrate Relay storage"));
    }
}

#[test]
fn a_remote_the_server_says_it_gained_joins_everywhere_and_is_asked_for_its_sessions() {
    let mut listed = SidebarListing::new(workspace("here"));
    let laptop = Outlook::Remote("laptop".to_owned());
    let mut gained = remote("laptop", RemoteStatus::Available);
    gained.fingerprint = "laptop's".to_owned();

    // Outside Everywhere a Remote gained is listed nowhere here.
    assert!(
        listed
            .take_remotes(std::slice::from_ref(&gained))
            .is_empty()
    );
    assert!(!listed.includes_origin(&laptop));

    listed.choose_scope(SidebarListingScope::Everywhere);
    listed.ask_for_sessions();
    let discovery = listed.take_everywhere_remote_request().expect("asked");
    let studio_listed = remote("studio", RemoteStatus::Available);
    // A Remotes push landing while Everywhere's read is pending supersedes the
    // stale discovery reply instead of being dropped.
    let pushed = listed.take_remotes(&[studio_listed.clone(), gained.clone()]);
    assert_eq!(
        pushed
            .iter()
            .map(SessionListRequest::outlook)
            .collect::<Vec<_>>(),
        [
            &Outlook::Local,
            &Outlook::Remote("studio".to_owned()),
            &laptop,
        ],
        "the pushed listing satisfies Everywhere immediately"
    );
    assert!(
        listed
            .load_everywhere_remotes(discovery, vec![studio_listed.clone()])
            .is_none(),
        "the stale discovery reply cannot overwrite the newer push"
    );
    assert!(listed.includes_origin(&laptop));
    assert!(listed.catalog_origins().contains(&laptop));
    assert!(
        listed
            .take_remotes(&[studio_listed.clone(), gained.clone()])
            .is_empty(),
        "a Remote taking part already is asked nothing again"
    );

    // A second Remote paired afterwards joins and is the only one asked.
    let mut desk = remote("desk", RemoteStatus::Available);
    desk.fingerprint = "desk's".to_owned();
    let desk_origin = Outlook::Remote("desk".to_owned());
    let asked = listed.take_remotes(&[studio_listed, gained, desk]);
    assert_eq!(
        asked
            .iter()
            .map(SessionListRequest::outlook)
            .collect::<Vec<_>>(),
        [&desk_origin],
        "only the Remote gained is asked for its Sessions"
    );
    assert!(listed.includes_origin(&desk_origin));
    assert!(listed.catalog_origins().contains(&desk_origin));
}
