//! The Session header: what names the open Session in either Client, its
//! Icon and Title, its Workspace, preceded by its Remote where its Origin is
//! one, and its Checkout State. The TUI draws it at the head of its main view,
//! and the desktop app in its band; both read it here, so the rules of what it
//! says are written once. How it is laid out, cut to its room and pressed is
//! each Client's own.

use shaman_protocol::{Origin, SessionSnapshot, Workspace};

use crate::checkouts_and_paths::CheckoutStateReading;
use crate::client::ClientModel;

/// What a Client shows in place of a Session's Title while the Session is
/// still being created or its initial Title is being derived.
pub const INITIALISING_TITLE: &str = "Initialising…";

/// What the header of the open Session says.
#[derive(Clone, Debug)]
pub struct SessionHeader<'a> {
    /// Its Title, each run of whitespace in it one space; empty where it has
    /// none yet.
    pub title: String,
    /// Whether the Session is still being created or its initial Title is
    /// still being derived; Clients show [`INITIALISING_TITLE`] instead of
    /// [`Self::title`] while true.
    pub title_pending: bool,
    /// The glyph of the Icon beside its Title: only where the Icon Catalog
    /// still carries it and there is a Title to stand beside.
    pub icon: Option<char>,
    /// The Remote it works on, where its Origin is one.
    pub remote: Option<String>,
    /// The Workspace it works in.
    pub workspace: &'a Workspace,
    /// That Workspace's name, in its own Server's syntax where it is known.
    pub workspace_name: String,
    /// The glyph the Workspace is named beside: its Icon's, or the plain
    /// folder's where it has none the Catalog carries.
    pub workspace_icon: char,
    /// What its Worktree's HEAD stands on, as its Server last read it, only
    /// where that is a branch: a detached commit or an unreadable Worktree is
    /// not orientation, and the header names neither.
    pub checkout: Option<CheckoutStateReading<'a>>,
}

impl ClientModel {
    /// The header of the Session the main view has open, once it has
    /// arrived; none on the Landing and while it is on its way.
    pub fn session_header(&self) -> Option<SessionHeader<'_>> {
        let open = self.open();
        Some(self.header_of(&open.reference()?.origin, open.snapshot()?))
    }

    /// The Title the listing gives the Session the main view is carried
    /// into, each run of whitespace in it one space, while it is on its way
    /// or failed to open: what names it before anything of it has been read.
    /// None once it has arrived, where its header names it, on the Landing,
    /// and where the listing holds no Title for it.
    pub fn listed_title(&self) -> Option<String> {
        let open = self.open();
        if open.snapshot().is_some() {
            return None;
        }
        let title = one_spaced(self.sidebar().listed_session(open.route()?)?.title());
        (!title.is_empty()).then_some(title)
    }

    /// Whether the Session currently opening (before its snapshot arrives) is
    /// marked as still deriving its initial Title in the Sidebar listing.
    pub fn listed_title_pending(&self) -> bool {
        let open = self.open();
        if open.snapshot().is_some() {
            return false;
        }
        open.route()
            .and_then(|route| self.sidebar().listed_session(route))
            .is_some_and(|session| session.title_pending())
    }

    /// The header of `snapshot`, a Session of `origin`'s: the open Session's,
    /// or the one a Provisional Session claims, drawn from its claim.
    pub fn header_of<'a>(
        &'a self,
        origin: &Origin,
        snapshot: &'a SessionSnapshot,
    ) -> SessionHeader<'a> {
        let title = one_spaced(&snapshot.title);
        let title_pending = snapshot.title_pending;
        let icon = (!title.is_empty() && !title_pending)
            .then_some(snapshot.icon.as_deref())
            .flatten()
            .and_then(shaman_icons::glyph);
        let workspace = &snapshot.session.workspace;
        let known = self.checkouts_and_paths();
        let checkout = snapshot
            .session
            .checkout
            .as_ref()
            .and_then(|association| known.checkout_state(origin, &association.id))
            .and_then(CheckoutStateReading::of)
            .filter(|reading| reading.on_a_branch());
        SessionHeader {
            title,
            title_pending,
            icon,
            remote: origin.remote_name().map(str::to_owned),
            workspace,
            workspace_name: known.workspace_name(origin, &workspace.path),
            workspace_icon: workspace
                .icon
                .as_deref()
                .and_then(shaman_icons::glyph)
                .unwrap_or(shaman_icons::FOLDER),
            checkout,
        }
    }
}

/// A Title as a header says it: each run of whitespace in it one space.
fn one_spaced(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{
        CheckoutKind, CheckoutRevision, CheckoutStateChanged, CheckoutSummary, Origin,
        SessionSnapshot,
    };

    use super::*;
    use crate::entrance::ClientEvent;
    use crate::events::ManagedEvent;
    use crate::fixtures::{act, apply, model, moment, on_branch, open_on, snapshot};

    /// `session` open, its Worktree read by its Server as `reading`.
    fn open_reading(mut session: SessionSnapshot, reading: CheckoutSummary) -> ClientModel {
        session.session.checkout = Some(reading.association.clone());
        let mut model = open_on(&session);
        read(&mut model, &Origin::Local, reading);
        model
    }

    fn read(model: &mut ClientModel, origin: &Origin, reading: CheckoutSummary) {
        let event = Box::new(ManagedEvent::CheckoutStateChanged(CheckoutStateChanged {
            checkout_id: reading.association.id.clone(),
            checkout_state: Some(reading),
        }));
        apply(
            model,
            match origin {
                Origin::Local => ClientEvent::Lifecycle {
                    event,
                    moment: moment(),
                },
                Origin::Remote(_) => ClientEvent::Catalog {
                    origin: origin.clone(),
                    event,
                    moment: moment(),
                },
            },
        );
    }

    #[test]
    fn the_landing_and_a_session_on_its_way_have_no_header() {
        assert!(model().session_header().is_none());
        let mut model = model();
        let on_its_way = model.on_landing_origin(snapshot().session.id);
        act(
            &mut model,
            crate::entrance::ReaderAct::OpenSession(on_its_way, crate::fixtures::moment()),
        );
        assert!(model.session_header().is_none());
    }

    #[test]
    fn a_session_on_its_way_is_named_by_the_title_its_listing_gives_it_until_it_arrives() {
        let session = snapshot();
        let mut model = model();
        let sidebar = model.sidebar_mut();
        sidebar.ask_for_sessions();
        let summary = shaman_protocol::SessionSummary {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            checkout_state: None,
            session: session.session.clone(),
            title: "  Draw\tthe band ".to_owned(),
            title_pending: false,
            icon: None,
            settled_at: None,
            standing_inputs: Default::default(),
            total_usage: None,
            own_cost: None,
            created_at: shaman_protocol::SessionTimestamp(1_000),
            updated_at: shaman_protocol::SessionTimestamp(2_000),
        };
        for request in sidebar.take_listing_requests() {
            sidebar.load(
                &request,
                vec![shaman_protocol::SessionListItem::Readable(Box::new(
                    summary.clone(),
                ))],
            );
        }
        assert_eq!(model.listed_title(), None, "nothing is on its way");
        let reference = model.on_landing_origin(session.session.id);
        act(
            &mut model,
            crate::entrance::ReaderAct::OpenSession(reference, crate::fixtures::moment()),
        );
        assert_eq!(model.listed_title().as_deref(), Some("Draw the band"));
        apply(
            &mut model,
            ClientEvent::SessionAttachFailed(crate::session::AttachFailure::other("gone")),
        );
        assert_eq!(
            model.listed_title().as_deref(),
            Some("Draw the band"),
            "an open that failed is named still"
        );
        apply(
            &mut model,
            ClientEvent::SessionAttached {
                snapshot: Box::new(session),
                moment: moment(),
            },
        );
        assert_eq!(model.listed_title(), None, "arrived, its header names it");
    }

    #[test]
    fn the_title_says_each_run_of_whitespace_as_one_space_and_the_icon_stands_only_beside_one() {
        let mut session = snapshot();
        session.title = "  Draw\tthe   band \n".to_owned();
        session.icon = Some("md-rocket_launch".to_owned());
        let model = open_on(&session);
        let header = model.session_header().unwrap();
        assert_eq!(header.title, "Draw the band");
        assert_eq!(header.icon, shaman_icons::glyph("md-rocket_launch"));
        assert!(header.icon.is_some());

        session.title = " ".to_owned();
        let model = open_on(&session);
        let header = model.session_header().unwrap();
        assert_eq!(header.title, "");
        assert_eq!(header.icon, None, "no Title, no Icon");

        session.title = "Named".to_owned();
        session.icon = Some("no-such-icon".to_owned());
        let model = open_on(&session);
        assert_eq!(model.session_header().unwrap().icon, None);
    }

    #[test]
    fn the_workspace_is_named_beside_its_icon_or_the_plain_folder() {
        let mut session = snapshot();
        let model = open_on(&session);
        let header = model.session_header().unwrap();
        assert_eq!(header.workspace_icon, shaman_icons::FOLDER);
        assert_eq!(
            header.workspace_name,
            crate::checkouts_and_paths::workspace_name(&session.session.workspace.path)
        );
        assert_eq!(
            header.remote, None,
            "this machine's Session names no Remote"
        );
        session.session.workspace.icon = Some("md-rocket_launch".to_owned());
        let model = open_on(&session);
        assert_eq!(
            Some(model.session_header().unwrap().workspace_icon),
            shaman_icons::glyph("md-rocket_launch")
        );
    }

    #[test]
    fn a_remotes_session_names_its_remote() {
        let studio = Origin::Remote("studio".to_owned());
        let mut model = model();
        act(
            &mut model,
            crate::entrance::ReaderAct::MoveLanding(studio.clone()),
        );
        let session = snapshot();
        let reference = model.on_landing_origin(session.session.id);
        act(
            &mut model,
            crate::entrance::ReaderAct::OpenSession(reference, crate::fixtures::moment()),
        );
        apply(
            &mut model,
            ClientEvent::SessionAttached {
                snapshot: Box::new(session),
                moment: moment(),
            },
        );
        assert_eq!(
            model.session_header().unwrap().remote.as_deref(),
            Some("studio")
        );
    }

    #[test]
    fn the_checkout_state_is_named_only_where_head_stands_on_a_branch() {
        let branch = on_branch("here", CheckoutKind::Linked, "feature");
        let model = open_reading(snapshot(), branch.clone());
        let reading = model.session_header().unwrap().checkout.unwrap();
        assert_eq!(reading.glyph(), Some(shaman_icons::WORKTREE));

        let mut detached = branch.clone();
        detached.revision = Some(CheckoutRevision::Detached {
            commit: "0123456789".to_owned(),
        });
        let model = open_reading(snapshot(), detached);
        assert!(model.session_header().unwrap().checkout.is_none());

        let mut unreadable = branch;
        unreadable.availability = shaman_protocol::SourceControlAvailability::Unavailable {
            reason: "gone".to_owned(),
        };
        let model = open_reading(snapshot(), unreadable);
        assert!(model.session_header().unwrap().checkout.is_none());
    }
}
