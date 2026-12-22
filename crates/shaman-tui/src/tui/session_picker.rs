//! Session switcher state and the query that narrows it.

use std::{cmp::Reverse, collections::HashSet, path::Path};

use crate::protocol::{
    Origin, Remote, SessionListItem, SessionReference, SessionStatus, SessionTimestamp,
};

use shaman_client_model::{
    events::ManagedEvent,
    listing::{ListedOrigins, ListedSession, ListingChange, SessionListing, listed_context},
    sidebar::SidebarListingScope,
};

use super::{
    SessionListRequest, SessionListScope, SessionListSurface, fuzzy::fuzzy_matches,
    list_window::ListWindow, pointer_targets::PointerTargets,
};

#[derive(Clone, Debug)]
pub(super) struct SessionPicker {
    open: bool,
    /// The Sessions on offer, and the conversation with the server that keeps
    /// them true. The picker holds only what it does with them: the query it
    /// filters by and the row the reader is on.
    listing: SessionListing,
    /// What the picker is narrowed to. Unlike the Sidebar it asks for no more
    /// than it is narrowed to, so it offers no Workspace but the one the
    /// reader is in.
    scope: SidebarListingScope,
    /// The Servers it ranges over.
    origins: ListedOrigins,
    /// The Remotes that have stopped answering, whose rows the picker holds
    /// are what they last said rather than what is so now.
    recovering_origins: HashSet<Origin>,
    /// The Remotes that stopped answering and have answered again, whose
    /// rows the picker holds are still only what they said before, until a
    /// fresh listing or catalog replaces them.
    unrefreshed_origins: HashSet<Origin>,
    awaiting_dispatch: Vec<SessionListRequest>,
    query: String,
    selected: Option<SessionReference>,
    attaching: Option<SessionReference>,
    confirming_delete: Option<SessionReference>,
    deleting: Option<SessionReference>,
    window: ListWindow,
    /// Where the last frame drew each Session's row.
    targets: PointerTargets<SessionReference>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SessionPickerRow<'a> {
    pub(super) reference: &'a SessionReference,
    pub(super) origin: &'a Origin,
    pub(super) title: &'a str,
    /// The Icon Catalog name standing beside this row's Title, carried raw
    /// rather than resolved so drawing it stays gated in one place — the
    /// renderer, which is what already resolves every other Icon in the TUI.
    /// A Session whose derivation was skipped, failed, or abandoned has none.
    pub(super) icon: Option<&'a str>,
    pub(super) selected: bool,
    pub(super) current: bool,
    pub(super) active: bool,
    pub(super) pending_questionnaires: usize,
    pub(super) pending_approvals: usize,
    pub(super) unreadable: bool,
    pub(super) updated_at: SessionTimestamp,
    pub(super) workspace: Option<&'a Path>,
    pub(super) remote: Option<&'a str>,
    pub(super) confirming_delete: bool,
}

impl SessionPicker {
    pub(super) fn new(current_workspace: impl Into<crate::protocol::Workspace>) -> Self {
        let listing = SessionListing::new(SessionListSurface::SessionPicker, current_workspace);
        Self {
            open: false,
            scope: current_workspace_scope(&listing),
            listing,
            origins: ListedOrigins::default(),
            recovering_origins: HashSet::new(),
            unrefreshed_origins: HashSet::new(),
            awaiting_dispatch: Vec::new(),
            query: String::new(),
            selected: None,
            attaching: None,
            confirming_delete: None,
            deleting: None,
            window: ListWindow::default(),
            targets: PointerTargets::default(),
        }
    }

    pub(super) fn open(&mut self) -> Vec<SessionListRequest> {
        self.open = true;
        self.query.clear();
        self.listing.clear_error();
        self.begin_listing()
    }

    /// Takes the Workspace this client has moved to, so the picker's own
    /// narrowing to "where I am" narrows to where the reader now is.
    pub(super) fn adopt_workspace(
        &mut self,
        origin: Origin,
        workspace: impl Into<crate::protocol::Workspace>,
    ) {
        let here = self.scope == current_workspace_scope(&self.listing);
        self.listing.adopt_current_workspace(origin, workspace);
        if here {
            self.scope = current_workspace_scope(&self.listing);
        }
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.listing.clear();
        self.awaiting_dispatch.clear();
        self.forget_selection();
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn is_loading(&self) -> bool {
        self.listing.is_loading(self.origins_heard())
    }

    pub(super) fn query(&self) -> &str {
        &self.query
    }

    /// What went wrong in the listing on show.
    pub(super) fn error(&self) -> Option<&str> {
        self.listing.error(self.origins_heard())
    }

    pub(super) fn scope(&self) -> &SidebarListingScope {
        &self.scope
    }

    /// The Servers in scope the reader is kept waiting on and told the
    /// failures of. A Remote known not to answer is not one among every
    /// other's Sessions, but is where it is all the picker is narrowed to.
    fn origins_heard(&self) -> impl Iterator<Item = &Origin> {
        self.origins_in_scope().filter(|origin| {
            self.scope.origin().is_some() || !self.recovering_origins.contains(*origin)
        })
    }

    fn origins_in_scope(&self) -> impl Iterator<Item = &Origin> {
        let only = self.scope.origin();
        self.origins
            .as_slice()
            .iter()
            .filter(move |origin| only.is_none_or(|only| only == *origin))
    }

    pub(super) fn load(
        &mut self,
        request: &SessionListRequest,
        sessions: Vec<SessionListItem>,
        current: Option<&SessionReference>,
    ) {
        if !self.listing.load(request, sessions) {
            return;
        }
        // An answer to an ask made after the Remote answered again is what it
        // holds now.
        if !self.recovering_origins.contains(request.outlook()) {
            self.unrefreshed_origins.remove(request.outlook());
        }
        self.attaching = None;
        self.confirming_delete = None;
        self.selected = current
            .filter(|current| self.offers(current))
            .cloned()
            .or_else(|| self.visible_references().first().cloned());
    }

    /// Takes what an event of `outlook`'s Session catalog says of the rows
    /// the picker holds there, asking for that Origin's listing again where
    /// the change moves the catalog. Working and Monitoring are not drawn by
    /// this picker, so neither is taken into its rows.
    pub(super) fn take_catalog_event(&mut self, outlook: &Origin, event: &ManagedEvent) {
        if event.moves_the_session_catalog() {
            self.catch_up_origin(outlook.clone());
        }
        if matches!(
            event,
            ManagedEvent::SessionWorkingChanged(_) | ManagedEvent::SessionMonitoringChanged(_)
        ) {
            return;
        }
        if self.listing.take_catalog_event(outlook, event) == ListingChange::Dropped {
            self.forget_absent();
        }
    }

    /// Whether a listing the server answered with would move anything the
    /// picker draws.
    pub(super) fn would_move(
        &self,
        request: &SessionListRequest,
        sessions: &[SessionListItem],
    ) -> bool {
        self.listing.would_move(request, sessions)
    }

    /// Whether a reply the server sent answers the listing this surface is
    /// still waiting for.
    pub(super) fn awaits_listing(&self, request: &SessionListRequest) -> bool {
        self.listing.awaits(request)
    }

    pub(super) fn fail_listing(&mut self, request: &SessionListRequest, error: String) {
        if !self.listing.fail(request, error) {
            return;
        }
        self.attaching = None;
        self.confirming_delete = None;
    }

    /// The client left the Session the picker was opening. The attach
    /// behind it has been let go of, so the picker stops waiting on an answer
    /// that is never coming.
    pub(super) fn abandon_attach(&mut self) {
        self.attaching = None;
    }

    pub(super) fn fail_attach(&mut self, error: String) -> Vec<SessionListRequest> {
        // Said after the rows are let go of, which lets go of what was last
        // said beside them.
        let asks = self.begin_listing();
        self.listing.report_error(error);
        asks
    }

    pub(super) fn insert(&mut self, text: &str) {
        self.confirming_delete = None;
        self.query.push_str(text);
        self.select_first_visible();
        self.window.open();
    }

    pub(super) fn delete_backward(&mut self) {
        self.confirming_delete = None;
        self.query.pop();
        self.select_first_visible();
        self.window.open();
    }

    /// Moves on to the next scope: the Workspace the reader is in, every
    /// Workspace, and then, once a Remote is paired, each machine's.
    pub(super) fn toggle_scope(&mut self) -> Vec<SessionListRequest> {
        self.forget_selection();
        self.listing.clear_error();
        let mut scopes = vec![
            current_workspace_scope(&self.listing),
            SidebarListingScope::AllWorkspaces,
        ];
        if !self.origins.remotes().is_empty() {
            scopes.extend(
                self.origins
                    .as_slice()
                    .iter()
                    .cloned()
                    .map(SidebarListingScope::Origin),
            );
        }
        let next = scopes
            .iter()
            .position(|scope| *scope == self.scope)
            .map_or(0, |at| (at + 1) % scopes.len());
        self.scope = scopes.swap_remove(next);
        self.begin_listing()
    }

    /// Takes the Client's own Server's listing of its Remotes as the
    /// Sidebar's listing does (`SidebarListing::take_remotes`): each Remote
    /// gained joins, and the listings to ask of those in scope are answered
    /// where the picker is on show.
    pub(super) fn take_remotes(&mut self, remotes: &[Remote]) -> Vec<SessionListRequest> {
        let mut gained = self.origins.take_remotes(remotes);
        gained.retain(|origin| self.scope.origin().is_none_or(|only| only == origin));
        if self.open {
            self.listing.refresh_origins(&gained)
        } else {
            Vec::new()
        }
    }

    /// Re-keys renamed Remotes in one atomic pass across the picker's listing,
    /// scope, Servers, recovery tracking, and selected/in-flight Session
    /// references.
    pub(super) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        self.listing.rename_origins(renames);
        self.scope.rename_origins(renames);
        self.origins.rename(renames);
        renames.rekey_origin_set(&mut self.recovering_origins);
        renames.rekey_origin_set(&mut self.unrefreshed_origins);
        self.awaiting_dispatch
            .retain(|request| renames.renamed_origin(request.outlook()).is_none());
        for session in [
            &mut self.selected,
            &mut self.attaching,
            &mut self.confirming_delete,
            &mut self.deleting,
        ]
        .into_iter()
        .flatten()
        {
            renames.apply_reference(session);
        }
    }

    pub(super) fn includes_origin(&self, outlook: &Origin) -> bool {
        self.origins.contains(outlook)
    }

    /// Lets go of an ask of a Remote that lets none of its Sessions be read.
    pub(super) fn let_go_of(&mut self, request: &SessionListRequest) {
        self.listing.remove_origin_catalog(request.outlook());
    }

    /// Re-asks only the Origin whose catalog moved, keeping the rows already
    /// held until its replacement arrives.
    pub(super) fn catch_up_origin(&mut self, outlook: Origin) {
        if self.open && self.origins_in_scope().any(|origin| *origin == outlook) {
            // Another Origin's ask may still wait to be dispatched beside
            // this one.
            self.awaiting_dispatch
                .retain(|request| request.outlook() != &outlook);
            self.awaiting_dispatch
                .push(self.listing.catch_up_origin(outlook));
        }
    }

    /// Keeps a Remote's rows on offer but takes what it last said as no
    /// longer current while it does not answer.
    pub(super) fn mark_origin_recovering(&mut self, outlook: Origin) {
        if self.includes_origin(&outlook) {
            self.unrefreshed_origins.insert(outlook.clone());
            self.recovering_origins.insert(outlook);
        }
    }

    /// A Remote answering again is no longer unreachable, but what the
    /// picker holds of it is still only what it said before, until it is read
    /// afresh, which is asked for here.
    pub(super) fn mark_origin_answering(&mut self, outlook: &Origin) {
        self.recovering_origins.remove(outlook);
        if self.unrefreshed_origins.contains(outlook) {
            self.catch_up_origin(outlook.clone());
        }
    }

    /// A fresh catalog snapshot makes what the picker holds of a Remote
    /// current again.
    pub(super) fn mark_origin_catalog_current(&mut self, outlook: &Origin) {
        self.recovering_origins.remove(outlook);
        self.unrefreshed_origins.remove(outlook);
    }

    /// Clears recovery state for a Remote the local Server no longer holds,
    /// without asking for a refresh that cannot succeed.
    pub(super) fn end_origin_recovery(&mut self, outlook: &Origin) {
        self.recovering_origins.remove(outlook);
        self.unrefreshed_origins.remove(outlook);
    }

    /// Ends one Remote's participation and takes all of its rows away without
    /// allowing a delayed reply from that membership to validate if the same
    /// Remote name is paired again later. A picker narrowed to it, or to this
    /// machine where no Remote is left to tell it from, widens to every
    /// Workspace.
    pub(super) fn end_origin(&mut self, outlook: &Origin) {
        if !self.includes_origin(outlook) {
            return;
        }
        self.origins.end(outlook);
        self.listing.remove_origin_catalog(outlook);
        if self.scope.origin() == Some(outlook)
            || (self.scope == SidebarListingScope::Origin(Origin::Local)
                && self.origins.remotes().is_empty())
        {
            self.scope = SidebarListingScope::AllWorkspaces;
            if self.open {
                self.awaiting_dispatch = self.begin_listing();
            }
        }
        self.forget_absent();
    }

    pub(super) fn take_listing_requests(&mut self) -> Vec<SessionListRequest> {
        std::mem::take(&mut self.awaiting_dispatch)
    }

    pub(super) fn select_previous(&mut self) {
        self.move_selection(-1);
    }

    pub(super) fn select_next(&mut self) {
        self.move_selection(1);
    }

    pub(super) fn page_previous(&mut self) {
        self.move_selection(-10);
    }

    pub(super) fn page_next(&mut self) {
        self.move_selection(10);
    }

    /// Where the last frame drew each Session's row.
    pub(super) fn targets(&self) -> &PointerTargets<SessionReference> {
        &self.targets
    }

    /// Moves focus onto the Session drawn under the pointer, as the keys
    /// would, and answers whether it moved. What was pointed at is in view
    /// already, so the window holds.
    pub(super) fn point_at(&mut self, position: ratatui::layout::Position) -> bool {
        match self.targets.at(position) {
            Some(reference) if self.selected.as_ref() != Some(&reference) => {
                self.confirming_delete = None;
                self.selected = Some(reference);
                self.window.hold();
                true
            }
            _ => false,
        }
    }

    pub(super) fn begin_attach(&mut self) -> Option<SessionReference> {
        if self.is_loading() {
            return None;
        }
        self.confirming_delete = None;
        let selected = self.selected.clone()?;
        self.sessions()
            .into_iter()
            .find(|summary| summary.reference() == &selected)?
            .readable()?;
        self.attaching = Some(selected.clone());
        self.listing.clear_error();
        Some(selected)
    }

    pub(super) fn context_of(
        &self,
        reference: &SessionReference,
    ) -> Option<crate::protocol::ResolvedWorkspace> {
        self.sessions()
            .into_iter()
            .find(|row| row.reference() == reference)
            .and_then(|row| row.readable())
            .map(listed_context)
    }

    pub(super) fn is_attaching(&self) -> bool {
        self.attaching.is_some()
    }

    pub(super) fn is_deleting(&self) -> bool {
        self.deleting.is_some()
    }

    pub(super) fn is_busy(&self) -> bool {
        self.is_attaching() || self.is_deleting()
    }

    pub(super) fn begin_deletion(&mut self) -> Option<SessionReference> {
        if self.is_loading() || self.deleting.is_some() {
            return None;
        }
        let selected = self.selected.clone()?;
        if self.confirming_delete.as_ref() != Some(&selected) {
            self.confirming_delete = Some(selected.clone());
            self.listing.clear_error();
            return None;
        }
        self.confirming_delete = None;
        self.deleting = Some(selected.clone());
        Some(selected)
    }

    pub(super) fn fail_deletion(&mut self, reference: &SessionReference, error: String) {
        if self.deleting.as_ref() != Some(reference) {
            return;
        }
        self.deleting = None;
        self.listing.report_error(error);
    }

    pub(super) fn attaching_to(&self, reference: &SessionReference) -> bool {
        self.attaching.as_ref() == Some(reference)
    }

    fn rows(
        &self,
        current: Option<&SessionReference>,
    ) -> impl Iterator<Item = SessionPickerRow<'_>> {
        let wide = !matches!(self.scope, SidebarListingScope::Workspace { .. });
        let every_server = self.scope == SidebarListingScope::AllWorkspaces;
        self.sessions()
            .into_iter()
            .filter(|row| fuzzy_matches(&self.query, row.title()))
            .map(move |summary| {
                let readable = summary.readable();
                SessionPickerRow {
                    reference: summary.reference(),
                    origin: &summary.reference().origin,
                    pending_questionnaires: readable.map_or(0, |readable| {
                        readable.standing_inputs.pending_questionnaire_count()
                    }),
                    pending_approvals: readable.map_or(0, |readable| {
                        readable.standing_inputs.pending_approval_count()
                    }),
                    title: summary.title(),
                    icon: summary.icon(),
                    selected: self.selected.as_ref() == Some(summary.reference()),
                    current: readable.is_some() && current == Some(summary.reference()),
                    active: readable
                        .is_some_and(|readable| readable.session.status == SessionStatus::Active),
                    unreadable: readable.is_none(),
                    updated_at: summary.updated_at(),
                    workspace: wide
                        .then(|| {
                            summary
                                .workspace()
                                .map(|workspace| workspace.path.as_path())
                        })
                        .flatten(),
                    remote: every_server
                        .then(|| summary.reference().origin.remote_name())
                        .flatten(),
                    confirming_delete: self.confirming_delete.as_ref() == Some(summary.reference()),
                }
            })
    }

    pub(super) fn visible_rows(
        &self,
        capacity: usize,
        current: Option<&SessionReference>,
    ) -> impl Iterator<Item = SessionPickerRow<'_>> {
        let rows = self.rows(current).collect::<Vec<_>>();
        let selected = rows.iter().position(|row| row.selected);
        self.window.show(rows, capacity, selected)
    }

    fn select_first_visible(&mut self) {
        self.selected = self.visible_references().first().cloned();
    }

    fn move_selection(&mut self, distance: isize) {
        self.confirming_delete = None;
        let visible = self.visible_references();
        if visible.is_empty() {
            self.selected = None;
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|selected| visible.iter().position(|reference| reference == selected))
            .unwrap_or(0);
        let len = visible.len() as isize;
        let next = (current as isize + distance).rem_euclid(len) as usize;
        self.selected = Some(visible[next].clone());
        self.window.reveal();
    }

    /// Whether `reference` has a row on offer, its Title carrying the query.
    fn offers(&self, reference: &SessionReference) -> bool {
        self.visible_references().contains(reference)
    }

    fn visible_references(&self) -> Vec<SessionReference> {
        self.sessions()
            .into_iter()
            .filter(|row| fuzzy_matches(&self.query, row.title()))
            .map(|row| row.reference().clone())
            .collect()
    }

    /// The rows on offer, most recently updated first, every Session its own.
    fn sessions(&self) -> Vec<&ListedSession> {
        let mut rows = self
            .listing
            .sessions_across(self.origins.as_slice())
            .into_iter()
            .filter(|row| {
                self.scope
                    .origin()
                    .is_none_or(|origin| *origin == row.reference().origin)
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| Reverse(row.updated_at()));
        rows
    }

    /// Asks the listing again and puts the picker back where a fresh listing
    /// leaves it: nothing selected, nothing in flight, and the list to open
    /// on whichever row the answer puts the reader on.
    fn begin_listing(&mut self) -> Vec<SessionListRequest> {
        self.forget_selection();
        self.awaiting_dispatch.clear();
        self.window.open();
        self.listing.adopt_scope(match &self.scope {
            SidebarListingScope::Workspace { workspace, .. } => {
                SessionListScope::CurrentWorkspace(workspace.clone())
            }
            SidebarListingScope::AllWorkspaces | SidebarListingScope::Origin(_) => {
                SessionListScope::AllWorkspaces
            }
        });
        // Rows held of a Server it no longer asks answered another scope.
        self.listing.clear();
        let asked = self.origins_in_scope().cloned().collect::<Vec<_>>();
        self.listing.refresh_origins(&asked)
    }

    fn forget_selection(&mut self) {
        self.selected = None;
        self.attaching = None;
        self.confirming_delete = None;
        self.deleting = None;
    }

    /// Drops what the picker was pointing at once the Sessions behind it have
    /// left the listing, so no row is confirmed, attached, or deleted twice.
    fn forget_absent(&mut self) {
        for reference in [
            &mut self.confirming_delete,
            &mut self.attaching,
            &mut self.deleting,
        ] {
            if reference
                .as_ref()
                .is_some_and(|reference| !self.listing.contains(reference))
            {
                *reference = None;
            }
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| !self.listing.contains(selected))
        {
            self.select_first_visible();
        }
    }
}

/// The scope of the Workspace the reader is in, on the Server it is on.
fn current_workspace_scope(listing: &SessionListing) -> SidebarListingScope {
    let (origin, workspace) = listing.current_workspace().clone();
    SidebarListingScope::Workspace { origin, workspace }
}
