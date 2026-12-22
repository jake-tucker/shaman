//! The listing the Sidebar draws, with no Server and no Client: listings,
//! catalog events and the reader's choices in, the rows, the asks owed and
//! how each Origin stands out.

use shaman_protocol::{
    ModelAvailability, Origin, Remote, RemoteStatus, Session, SessionCatalogRevision,
    SessionCatalogSnapshot, SessionDeleted, SessionId, SessionListItem, SessionReference,
    SessionStatus, SessionSummary, SessionTimestamp, SessionTitleChanged,
    SidebarScope as InitialSidebarScope, Workspace, WorkspacePaths,
};

use super::{ListingLanded, SidebarListing};
use crate::{
    events::ManagedEvent,
    fixtures::{root, studio},
    listing::{ListingChange, ListingScope, SessionListRequest},
};

fn workspace(name: &str) -> Workspace {
    Workspace::directory(root().join(name))
}

fn summary(session_id: SessionId, title: &str, rooted_in: &str) -> SessionListItem {
    SessionListItem::Readable(Box::new(SessionSummary {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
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
            remote_parent: None,
        },
        title: title.to_owned(),
        title_pending: false,
        icon: None,
        settled_at: None,
        standing_inputs: Default::default(),
        total_usage: None,
        own_cost: None,
        created_at: SessionTimestamp(1),
        updated_at: SessionTimestamp(1),
    }))
}

fn remote(name: &str, status: RemoteStatus) -> Remote {
    Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: "fingerprint".to_owned(),
        ways: Vec::new(),
        status,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    }
}

fn the_one_ask(listed: &mut SidebarListing) -> SessionListRequest {
    let mut requests = listed.take_listing_requests();
    assert_eq!(requests.len(), 1, "one ask is owed: {requests:?}");
    requests.remove(0)
}

fn titles(listed: &SidebarListing) -> Vec<&str> {
    listed
        .sessions()
        .into_iter()
        .map(|session| session.title())
        .collect()
}

/// A listing asked for and answered with `sessions`, by this machine alone.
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

/// A listing `remotes` have joined, answered by nobody yet and owing no ask.
fn paired_with(remotes: &[&str]) -> SidebarListing {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.take_remotes(&available(remotes));
    listed
}

fn available(remotes: &[&str]) -> Vec<Remote> {
    remotes
        .iter()
        .map(|name| remote(name, RemoteStatus::Available))
        .collect()
}

fn asked_of(requests: &[SessionListRequest]) -> Vec<&Origin> {
    requests.iter().map(SessionListRequest::outlook).collect()
}

/// Answers every ask the listing owes with one Session of each Origin's own,
/// named after it.
fn answer_all(listed: &mut SidebarListing) {
    for request in listed.take_listing_requests() {
        let name = request
            .outlook()
            .remote_name()
            .unwrap_or("local")
            .to_owned();
        listed.load(&request, vec![summary(SessionId::new(), &name, &name)]);
    }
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
            .listed_session(&SessionReference::new(Origin::Local, session_id))
            .is_some()
    );
}

#[test]
fn a_catalog_moving_has_the_sidebar_catch_up_leaving_the_reader_where_they_are() {
    let kept = SessionId::new();
    let mut listed = listing_of(vec![summary(kept, "Before", "here")]);
    let retitled = ManagedEvent::SessionTitleChanged(SessionTitleChanged {
        session_id: kept,
        title: "After".to_owned(),
        title_pending: false,
        icon: None,
    });

    // What the change says is taken at once, and the rest asked for: a
    // catch-up, not the reader looking again.
    assert_eq!(
        listed.take_catalog_event(&Origin::Local, &retitled),
        ListingChange::Retitled
    );
    assert_eq!(titles(&listed), ["After"]);
    let request = the_one_ask(&mut listed);
    assert_eq!(
        listed.load(&request, vec![summary(kept, "After", "here")]),
        Some(ListingLanded::CaughtUp)
    );

    // An Origin the Sidebar does not range over asks for nothing.
    listed.take_catalog_event(&studio(), &retitled);
    assert!(listed.take_listing_requests().is_empty());

    // What moves nothing in the catalog moves nothing here.
    assert_eq!(
        listed.take_catalog_event(&Origin::Local, &ManagedEvent::Connecting),
        ListingChange::Unmoved
    );
    assert!(listed.take_listing_requests().is_empty());
}

#[test]
fn a_remote_recovering_stands_stale_until_it_is_read_afresh() {
    let mut listed = paired_with(&["studio"]);
    assert!(listed.includes_origin(&studio()));

    listed.mark_origin_recovering(studio());
    assert!(listed.is_recovering(&studio()));

    // Answering again is no longer recovering, but what it said stands as
    // no more than that, so it is asked again.
    listed.mark_origin_answering(&studio());
    assert!(!listed.is_recovering(&studio()));
    let request = listed
        .take_listing_requests()
        .into_iter()
        .find(|request| request.outlook() == &studio())
        .expect("the Remote is asked again");

    // The answer to that ask is what it holds now, so answering again asks
    // nothing more.
    listed.load(&request, vec![summary(SessionId::new(), "Remote", "there")]);
    listed.mark_origin_answering(&studio());
    assert!(
        listed
            .take_listing_requests()
            .iter()
            .all(|request| request.outlook() != &studio()),
        "rows read afresh ask nothing more"
    );
}

#[test]
fn a_reconciled_catalog_makes_a_remote_current_and_its_end_takes_its_rows() {
    let mut listed = SidebarListing::new(workspace("here"));
    let requests = listed.take_remotes(&available(&["studio"]));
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
    assert!(listed.is_recovering(&studio()));
    listed.mark_origin_answering(&studio());
    assert!(
        listed.take_listing_requests().is_empty(),
        "rows already current ask nothing more"
    );
    assert!(!listed.is_recovering(&studio()));
    assert_eq!(titles(&listed), ["Remote"]);

    listed.end_origin(&studio());
    assert!(!listed.includes_origin(&studio()));
    assert!(titles(&listed).is_empty());
}

#[test]
fn every_reachable_server_is_asked_whatever_the_scope_and_a_remote_no_longer_paired_is_not() {
    let mut listed = SidebarListing::new(workspace("here"));
    let gained = listed.take_remotes(&[
        remote("studio", RemoteStatus::Available),
        remote("gone", RemoteStatus::Revoked),
    ]);
    assert_eq!(asked_of(&gained), [&studio()]);
    assert_eq!(
        listed.catalog_origins().into_iter().collect::<Vec<_>>(),
        [studio()]
    );

    for scope in [
        ListingScope::AllWorkspaces,
        ListingScope::Origin(Origin::Local),
        ListingScope::Origin(studio()),
        ListingScope::Workspace {
            origin: studio(),
            workspace: workspace("there"),
        },
    ] {
        listed.choose_scope(scope);
        assert!(
            listed.take_listing_requests().is_empty(),
            "choosing a scope asks for nothing"
        );
        listed.ask_for_sessions();
        assert_eq!(
            asked_of(&listed.take_listing_requests()),
            [&Origin::Local, &studio()]
        );
    }
}

#[test]
fn a_remote_too_far_apart_leaves_until_it_answers_or_the_reader_looks_again() {
    let mut listed = paired_with(&["studio"]);
    listed.end_origin(&studio());

    assert!(
        listed
            .take_remotes(&[remote("studio", RemoteStatus::Behind)])
            .is_empty()
    );
    assert!(!listed.includes_origin(&studio()));
    assert_eq!(
        asked_of(&listed.take_remotes(&available(&["studio"]))),
        [&studio()],
        "one answering again joins"
    );

    listed.end_origin(&studio());
    listed.ask_for_sessions();
    assert_eq!(
        asked_of(&listed.take_listing_requests()),
        [&Origin::Local, &studio()],
        "asking it is what finds it healed"
    );
}

#[test]
fn a_scope_on_a_remote_whose_pairing_ends_widens_to_all_workspaces() {
    let on_studio = || ListingScope::Workspace {
        origin: studio(),
        workspace: workspace("there"),
    };
    for (scope, widens) in [
        (ListingScope::Origin(studio()), true),
        (on_studio(), true),
        (ListingScope::Origin(Origin::Local), false),
        (
            ListingScope::Origin(Origin::Remote("desk".to_owned())),
            false,
        ),
    ] {
        let mut listed = paired_with(&["studio", "desk"]);
        listed.choose_scope(scope.clone());
        listed.end_origin(&studio());
        let expected = if widens {
            ListingScope::AllWorkspaces
        } else {
            scope
        };
        assert_eq!(listed.scope(), &expected);
    }
}

#[test]
fn this_machine_is_a_scope_only_while_a_remote_is_paired() {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.seed_scope(InitialSidebarScope::ThisMachine);
    assert_eq!(listed.scope(), &ListingScope::AllWorkspaces);

    listed.take_remotes(&available(&["studio"]));
    assert_eq!(
        listed.scope(),
        &ListingScope::Origin(Origin::Local),
        "the Setting stands once there is another machine to tell this one from"
    );

    listed.end_origin(&studio());
    assert_eq!(listed.scope(), &ListingScope::AllWorkspaces);
    listed.take_remotes(&available(&["studio"]));
    assert_eq!(
        listed.scope(),
        &ListingScope::AllWorkspaces,
        "a scope that fell back stays where it fell"
    );
}

/// Every surface has the reader choose among the same machines, whatever each
/// Remote's status.
#[test]
fn the_selector_the_setting_and_the_metrics_offer_the_same_machines() {
    use RemoteStatus::{Ahead, Available, Behind, Revoked, Unavailable};
    let scope = shaman_protocol::settings::SCHEMA
        .iter()
        .find(|setting| setting.key == "sidebar.initialScope")
        .expect("the setting is declared");
    let this_machine = scope
        .values
        .named()
        .iter()
        .find(|choice| choice.value == "this_machine")
        .expect("it names this machine");
    for statuses in [
        &[][..],
        &[Revoked],
        &[Behind],
        &[Ahead, Behind],
        &[Unavailable],
        &[Behind, Available],
    ] {
        let remotes = statuses
            .iter()
            .enumerate()
            .map(|(at, status)| {
                crate::fixtures::remote(&format!("r{at}"), &format!("{at}"), *status)
            })
            .collect::<Vec<_>>();
        let mut known = crate::remotes::KnownRemotes::default();
        known.hear(remotes.clone());
        let mut listed = SidebarListing::new(workspace("here"));
        listed.seed_scope(InitialSidebarScope::ThisMachine);
        listed.take_remotes(&remotes);
        // The reader looking again asks even those too far apart, and offers
        // them no more for that.
        listed.ask_for_sessions();

        let machines = listed
            .scopes()
            .into_iter()
            .filter_map(|scope| match scope {
                ListingScope::Origin(origin) => Some(origin),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(machines, known.machines(), "{statuses:?}");
        let offered = scope.offers(
            this_machine,
            &shaman_protocol::EffectiveSettings::default(),
            known.offers_machines(),
        );
        assert_eq!(offered, !machines.is_empty(), "{statuses:?}");
        assert_eq!(
            *listed.scope() == ListingScope::Origin(Origin::Local),
            offered,
            "the value offered is the one the sidebar keeps to: {statuses:?}"
        );
    }
}

#[test]
fn choosing_all_workspaces_before_a_remote_is_paired_outlasts_the_setting() {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.seed_scope(InitialSidebarScope::ThisMachine);
    listed.choose_scope(ListingScope::AllWorkspaces);
    listed.take_remotes(&available(&["studio"]));
    assert_eq!(listed.scope(), &ListingScope::AllWorkspaces);
}

#[test]
fn a_renamed_remote_takes_the_scope_with_it() {
    let desk = Origin::Remote("desk".to_owned());
    let mut before = remote("studio", RemoteStatus::Available);
    before.fingerprint = "one".to_owned();
    let mut after = before.clone();
    after.name = "desk".to_owned();
    let renames = crate::remotes::RemoteRenames::from_renamed(&[crate::remotes::RemoteRenamed {
        from: "studio".to_owned(),
        to: "desk".to_owned(),
    }]);
    for scope_on in [
        ListingScope::Origin as fn(Origin) -> ListingScope,
        |origin| ListingScope::Workspace {
            origin,
            workspace: workspace("there"),
        },
    ] {
        let mut listed = SidebarListing::new(workspace("here"));
        listed.take_remotes(std::slice::from_ref(&before));
        listed.choose_scope(scope_on(studio()));
        listed.rename_origins(&renames);
        assert_eq!(listed.scope(), &scope_on(desk.clone()));
        assert_eq!(listed.origins(), [Origin::Local, desk.clone()]);
        assert!(
            listed.take_remotes(std::slice::from_ref(&after)).is_empty(),
            "it takes part already"
        );
    }
}

#[test]
fn a_scope_narrowed_to_the_workspace_a_move_left_follows_the_session() {
    let mut listed = SidebarListing::new(workspace("here"));
    listed.seed_scope(InitialSidebarScope::CurrentWorkspace);
    let here = workspace("here").id;

    assert!(listed.follow_move(&Origin::Local, &here, workspace("there")));
    assert_eq!(
        listed.scope(),
        &ListingScope::Workspace {
            origin: Origin::Local,
            workspace: workspace("there"),
        }
    );

    // The same path on another machine is another Workspace.
    assert!(!listed.follow_move(&studio(), &workspace("there").id, workspace("elsewhere")));

    // A population chosen any other way is the reader's.
    listed.choose_scope(ListingScope::AllWorkspaces);
    assert!(!listed.follow_move(
        &Origin::Local,
        &workspace("there").id,
        workspace("elsewhere")
    ));
    assert_eq!(listed.scope(), &ListingScope::AllWorkspaces);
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
            &Origin::Local,
            &ManagedEvent::SessionDeleted(SessionDeleted {
                session_id: deleted
            }),
        ),
        ListingChange::Dropped
    );
    listed.take_catalog_event(
        &Origin::Local,
        &ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            workspace_paths: WorkspacePaths::default(),
            revision: SessionCatalogRevision(2),
            session_ids: vec![kept],
            checkout_states: Vec::new(),
        }),
    );

    assert_eq!(titles(&listed), ["Kept"]);
}

#[test]
fn a_retry_clears_the_complaint_and_asks_the_origin_again() {
    let mut listed = listing_of(Vec::new());
    listed.report_error("the server refused".to_owned());
    assert_eq!(listed.error(), Some("the server refused"));

    let request = listed.retry_origin(Origin::Local);

    assert!(listed.error().is_none());
    assert_eq!(request.outlook(), &Origin::Local);
}

// ---- The shelves ----

mod shelves {
    use shaman_protocol::{AutoSettle, SessionId, SessionListItem, SessionTimestamp};

    use super::{summary, workspace};
    use crate::{
        listing::ListingScope,
        sidebar::{
            SidebarListing,
            shelves::{Settlement, ended_at, title_carries},
        },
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
        rows: impl IntoIterator<Item = &'a crate::listing::ListedSession>,
    ) -> Vec<&'a str> {
        rows.into_iter().map(|row| row.title()).collect()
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

    fn labels(listed: &SidebarListing) -> Vec<String> {
        listed
            .scopes()
            .iter()
            .map(|scope| {
                scope.label(&|_, path| path.file_name().unwrap().to_string_lossy().into_owned())
            })
            .collect()
    }

    #[test]
    fn with_no_remote_the_selector_offers_all_workspaces_then_each_by_path_and_the_scope_narrows() {
        let mut listed = holding(vec![
            dated("in b", "b", 1, 1, None),
            dated("in a", "a", 2, 2, None),
        ]);
        assert_eq!(labels(&listed), ["All workspaces", "a", "b", "here"]);
        listed.choose_scope(listed.scopes()[2].clone());
        let settlement = Settlement::new(AutoSettle::Off, SessionTimestamp(10));
        assert_eq!(titles(listed.active(settlement)), ["in b"]);
        assert_eq!(
            labels(&listed),
            ["All workspaces", "a", "b", "here"],
            "narrowing takes nothing off the selector"
        );
        listed.choose_scope(ListingScope::AllWorkspaces);
        assert_eq!(titles(listed.active(settlement)), ["in a", "in b"]);
    }

    #[test]
    fn with_remotes_the_selector_offers_each_machine_then_each_machines_workspaces() {
        let mut listed = super::paired_with(&["studio", "desk"]);
        listed.ask_for_sessions();
        super::answer_all(&mut listed);
        assert_eq!(
            labels(&listed),
            [
                "All workspaces",
                "This machine",
                "studio",
                "desk",
                "here",
                "local",
                "studio › studio",
                "desk › desk",
            ]
        );

        let settlement = Settlement::new(AutoSettle::Off, SessionTimestamp(10));
        for (choice, rows) in [
            (1, vec!["local"]),
            (2, vec!["studio"]),
            (4, vec![]),
            (7, vec!["desk"]),
        ] {
            listed.choose_scope(listed.scopes()[choice].clone());
            assert_eq!(titles(listed.active(settlement)), rows);
        }
    }

    #[test]
    fn one_path_on_two_machines_is_two_workspaces() {
        let mut listed = super::paired_with(&["studio"]);
        listed.ask_for_sessions();
        for request in listed.take_listing_requests() {
            let title = request
                .outlook()
                .remote_name()
                .unwrap_or("local")
                .to_owned();
            listed.load(&request, vec![dated(&title, "shaman", 1, 1, None)]);
        }
        let settlement = Settlement::new(AutoSettle::Off, SessionTimestamp(10));
        listed.choose_scope(ListingScope::Workspace {
            origin: super::studio(),
            workspace: workspace("shaman"),
        });
        assert_eq!(titles(listed.active(settlement)), ["studio"]);
    }

    #[test]
    fn a_search_keeps_the_titles_that_carry_it_whatever_their_case() {
        assert!(title_carries("relay", "Migrate Relay storage"));
        assert!(title_carries("", "anything"));
        assert!(!title_carries("rly", "Migrate Relay storage"));
    }
}

#[test]
fn asking_afresh_keeps_the_rows_held_until_each_server_answers() {
    let mut listed = paired_with(&["studio", "attic"]);
    listed.ask_for_sessions();
    let requests = listed.take_listing_requests();
    for request in &requests[..2] {
        let name = request.outlook().remote_name().unwrap_or("local");
        listed.load(request, vec![summary(SessionId::new(), name, name)]);
    }
    listed.fail_listing(&requests[2], "attic failed".to_owned());
    listed.mark_origin_recovering(studio());

    listed.ask_for_sessions();
    let requests = listed.take_listing_requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(titles(&listed), ["local", "studio"], "no row is let go of");
    assert_eq!(listed.error(), None, "each is being asked again");
    assert!(listed.is_loading(), "attic has no rows to stand meanwhile");

    listed.load(
        &requests[0],
        vec![summary(SessionId::new(), "new", "local")],
    );
    listed.fail_listing(&requests[1], "studio is out of reach".to_owned());
    listed.load(&requests[2], Vec::new());
    assert_eq!(titles(&listed), ["new", "studio"]);
    assert!(listed.is_recovering(&studio()));
}

#[test]
fn a_remote_the_server_says_it_gained_joins_and_is_the_only_one_asked() {
    let mut listed = paired_with(&["studio"]);
    let laptop = Origin::Remote("laptop".to_owned());

    let asked = listed.take_remotes(&available(&["studio", "laptop"]));
    assert_eq!(asked_of(&asked), [&laptop]);
    assert!(listed.includes_origin(&laptop));
    assert!(listed.catalog_origins().contains(&laptop));
    assert!(
        listed
            .take_remotes(&available(&["studio", "laptop"]))
            .is_empty(),
        "a Remote taking part already is asked nothing again"
    );
}

#[test]
fn a_collapsed_shelf_keeps_only_the_open_row_and_reopens_at_the_same_depth() {
    let mut shelf = super::shelves::SettledShelf::default();
    let draw =
        |shelf: &super::shelves::SettledShelf| shelf.project((1..=40).collect(), |row| *row == 38);
    let closed = draw(&shelf);
    assert_eq!(closed.total, 40);
    assert_eq!(closed.rows, [38]);
    assert_eq!(closed.more, None);

    shelf.toggle();
    assert_eq!(draw(&shelf).rows, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 38]);
    assert_eq!(draw(&shelf).more, Some(25));
    shelf.show_more();
    shelf.toggle();
    assert_eq!(draw(&shelf).rows, [38]);
    shelf.toggle();
    assert_eq!(draw(&shelf).rows.len(), 36);
    assert_eq!(draw(&shelf).more, Some(4));
    shelf.show_more();
    assert_eq!(draw(&shelf).rows, (1..=40).collect::<Vec<_>>());
    assert_eq!(draw(&shelf).more, None);
    shelf.reset_depth();
    assert_eq!(draw(&shelf).rows.len(), 11);
}
