//! The listing the Sidebar draws: the Sessions it holds for each Origin it
//! ranges over, the population the reader chose for it, the asks for a fresh
//! listing it owes whoever dispatches them, and which Origins are recovering
//! or not yet read afresh; which shelf each row stands on and in what order
//! ([`shelves`]); and the words a row says ([`words`]). How a Client draws it
//! — how much of a shelf is on show, its search box, the row the reader is on
//! and where the column is scrolled to — is each Client's.

use std::{collections::HashSet, path::Path};

use shaman_protocol::{
    Origin, Remote, SessionListItem, SessionReference, SidebarScope as InitialSidebarScope,
    Workspace, WorkspaceId,
};

use crate::{
    events::ManagedEvent,
    listing::{
        ListedOrigins, ListedSession, ListingChange, SessionListRequest, SessionListScope,
        SessionListSurface, SessionListing, rooted_at,
    },
    remote_access::{AccessMoved, KnownAccess, RemoteAccess},
    remotes::machine_label,
};

pub mod shelves;
#[cfg(test)]
mod tests;
pub mod words;

/// What the selector calls the widest scope, whether or not a Remote is
/// paired.
const ALL_WORKSPACES: &str = "All workspaces";

/// What a listing of Sessions is narrowed to: every Workspace of every
/// reachable Server, one Server, or one Workspace of one.
///
/// This is the reader's own view of their work rather than a question for the
/// server, which is why it is not the [`SessionListScope`] a listing asks with:
/// the Sidebar asks every Server for its whole body of work however narrow the
/// scope, because the selector's entries are read off that listing and would
/// otherwise vanish the moment the reader narrowed to one of them. The two must
/// not be the same type, or a later hand would be free to send this one — and
/// the selector would empty itself the first time it was used. The
/// initial-scope Setting seeds it and the selector moves it; nothing writes it
/// back, and nothing the reader opens or chooses elsewhere moves it.
#[derive(Clone, Debug, Eq)]
pub enum SidebarListingScope {
    AllWorkspaces,
    Origin(Origin),
    /// A Workspace on the Server it lives on, since a Workspace's id is unique
    /// only within one.
    Workspace {
        origin: Origin,
        workspace: Workspace,
    },
}

impl PartialEq for SidebarListingScope {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::AllWorkspaces, Self::AllWorkspaces) => true,
            (Self::Origin(left), Self::Origin(right)) => left == right,
            (
                Self::Workspace { origin, workspace },
                Self::Workspace {
                    origin: other_origin,
                    workspace: other,
                },
            ) => origin == other_origin && workspace.id == other.id,
            _ => false,
        }
    }
}

impl SidebarListingScope {
    /// The one Server this scope is narrowed to, where it is.
    pub fn origin(&self) -> Option<&Origin> {
        match self {
            Self::AllWorkspaces => None,
            Self::Origin(origin) | Self::Workspace { origin, .. } => Some(origin),
        }
    }

    /// What the selector calls this scope: a Server by its name, and a
    /// Workspace by the name a row gives it, after its Remote's where it is on
    /// one.
    pub fn label(&self, name: &dyn Fn(&Origin, &Path) -> String) -> String {
        match self {
            Self::AllWorkspaces => ALL_WORKSPACES.to_owned(),
            Self::Origin(origin) => machine_label(origin).to_owned(),
            Self::Workspace { origin, workspace } => {
                let mut label = name(origin, &workspace.path);
                if let Some(remote) = origin.remote_name() {
                    label = format!("{remote} › {label}");
                }
                if workspace.main_unknown() {
                    label.push_str(" (main checkout unknown)");
                }
                label
            }
        }
    }

    /// Whether this Session is on the Server this scope names, and its work
    /// rooted at the Workspace it names. At it rather than under it: a
    /// Workspace is where work is rooted, so a Session in a directory beneath
    /// one belongs to its own Workspace and not to the one above.
    ///
    /// A Session whose Workspace Shaman could not read stands however narrow
    /// the listing of its Server. This is the reading the server gives a
    /// listing it narrows, and the two must agree: a Session nobody can place
    /// is one narrowing must not be the thing that hides.
    pub fn holds(&self, session: &ListedSession) -> bool {
        self.origin()
            .is_none_or(|origin| *origin == session.reference().origin)
            && match self {
                Self::AllWorkspaces | Self::Origin(_) => true,
                Self::Workspace { workspace, .. } => rooted_at(session, workspace),
            }
    }

    pub fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if let Self::Origin(origin) | Self::Workspace { origin, .. } = self {
            renames.apply_origin(origin);
        }
    }
}

/// The listing the Sidebar draws, and what it asks for to keep it true.
///
/// It ranges over every Server the Client can reach, whatever the scope and
/// whether or not the Sidebar is shown, so it is as true as its Servers the
/// moment it is shown.
#[derive(Clone, Debug)]
pub struct SidebarListing {
    /// The Session population the Sidebar draws, seeded once from the
    /// initial-scope Setting and moved by the selector afterwards.
    scope: SidebarListingScope,
    listing: SessionListing,
    /// The Servers taking part.
    origins: ListedOrigins,
    /// Participating Remotes whose catalog streams are waiting for a fresh
    /// snapshot. Their last rows remain visible but stale in the meantime.
    recovering_origins: HashSet<Origin>,
    /// Remotes that stopped answering, whose rows are still only what they
    /// said before until a fresh listing or catalog replaces them: one that
    /// answers again is asked afresh.
    unrefreshed_origins: HashSet<Origin>,
    /// What each Remote allows: no rows are held of one that does not let this
    /// side read its Sessions, and nothing is asked of it, until it does.
    access: KnownAccess,
    /// Whether the listing in flight is one the reader asked for by opening
    /// the Sidebar, rather than one it asked for on its own to catch up with a
    /// catalog another client moved. Their own ask is them looking again, so
    /// what they had left open is put away when it lands; a catch-up must
    /// leave them exactly where they are.
    asked_afresh: bool,
    /// A listing the Sidebar has asked for but has not yet handed to whoever
    /// dispatches it. Revealing the Sidebar is not always something a reader
    /// did — the initial-visibility Setting reveals it too — so the request
    /// waits here for the next caller able to carry it.
    awaiting_dispatch: Vec<SessionListRequest>,
}

/// How a listing the Sidebar was waiting on landed, where it is one the
/// Sidebar draws.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListingLanded {
    /// The reader asked for it by opening the Sidebar: it is them looking
    /// again.
    AskedAfresh,
    /// The Sidebar asked for it on its own, to catch up with a catalog that
    /// moved: the reader stays where they are.
    CaughtUp,
}

impl SidebarListing {
    /// A listing of every Workspace's Sessions, which is the whole body of
    /// work a reader has.
    pub fn new(current_workspace: impl Into<Workspace>) -> Self {
        Self {
            scope: SidebarListingScope::AllWorkspaces,
            listing: SessionListing::scoped(
                SessionListSurface::Sidebar,
                current_workspace,
                SessionListScope::AllWorkspaces,
            ),
            origins: ListedOrigins::default(),
            recovering_origins: HashSet::new(),
            unrefreshed_origins: HashSet::new(),
            access: KnownAccess::default(),
            asked_afresh: false,
            awaiting_dispatch: Vec::new(),
        }
    }

    /// What the Sidebar is narrowed to. This machine alone is every Workspace
    /// there is until a Remote is paired, and reads as such until then.
    pub fn scope(&self) -> &SidebarListingScope {
        if self.scope == SidebarListingScope::Origin(Origin::Local)
            && self.origins.remotes().is_empty()
        {
            return &SidebarListingScope::AllWorkspaces;
        }
        &self.scope
    }

    /// The listing itself, for its rows and readings.
    pub fn listing(&self) -> &SessionListing {
        &self.listing
    }

    /// Updates `origin`'s tracked working Sessions for a catalog event
    /// (`SessionWorkingChanged`, `SessionDeleted`, `SessionCatalogReconciled`)
    /// without mutating cached rows or asking for a catch-up listing.
    pub(crate) fn note_working_event(&mut self, origin: &Origin, event: &ManagedEvent) {
        self.listing.note_working_event(origin, event);
    }

    /// Clears all working state tracked for `origin` (both unlisted working
    /// Sessions and cached rows' `working_since`) once a replacement Server
    /// connects.
    pub(crate) fn clear_working(&mut self, origin: &Origin) {
        self.listing.clear_working(origin);
    }

    /// The Servers taking part, this machine's own first.
    pub fn origins(&self) -> &[Origin] {
        self.origins.as_slice()
    }

    /// The Servers taking part that the scope draws from.
    pub fn origins_in_scope(&self) -> impl Iterator<Item = &Origin> {
        let only = self.scope().origin();
        self.origins()
            .iter()
            .filter(move |origin| only.is_none_or(|only| only == *origin))
    }

    /// Whether this Origin's catalog stream is waiting on a fresh snapshot,
    /// its last rows standing stale meanwhile.
    pub fn is_recovering(&self, origin: &Origin) -> bool {
        self.recovering_origins.contains(origin)
    }

    /// Seeds the population from the initial-scope Setting, which has its say
    /// once and is then the reader's to overrule.
    pub fn seed_scope(&mut self, initial: InitialSidebarScope) {
        self.scope = match initial {
            InitialSidebarScope::Everywhere => SidebarListingScope::AllWorkspaces,
            InitialSidebarScope::ThisMachine => SidebarListingScope::Origin(Origin::Local),
            InitialSidebarScope::CurrentWorkspace => self.current_workspace_scope(),
        };
    }

    fn current_workspace_scope(&self) -> SidebarListingScope {
        let (origin, workspace) = self.listing.current_workspace().clone();
        SidebarListingScope::Workspace { origin, workspace }
    }

    /// Asks every reachable Server for its Sessions and leaves the requests for
    /// whoever can dispatch them, the rows already held standing until each
    /// answers.
    ///
    /// The scope is not part of the ask: the Sidebar always asks for the whole
    /// body of work, because the selector's entries are read off what comes
    /// back and narrowing the ask would take the other Workspaces off the
    /// selector along with their Sessions.
    pub fn ask_for_sessions(&mut self) {
        self.asked_afresh = true;
        self.origins.rejoin();
        self.awaiting_dispatch = self.listing.revisit_origins(self.origins.as_slice());
    }

    /// The Sessions of every Server taking part, before the scope narrows
    /// them.
    pub fn sessions(&self) -> Vec<&ListedSession> {
        self.listing.sessions_across(self.origins())
    }

    /// The listed Session `reference` names, in scope or not.
    pub fn listed_session(&self, reference: &SessionReference) -> Option<&ListedSession> {
        self.sessions()
            .into_iter()
            .find(|session| session.reference() == reference)
    }

    /// Asks for one Origin's Sessions again because its session-catalog
    /// stream reported the body of work moving under this client. A catch-up
    /// is not the reader looking again, so the rows stand until the answer
    /// arrives.
    pub fn catch_up_origin(&mut self, origin: Origin) {
        if !self.access.on(&origin).reads() || !self.origins.contains(&origin) {
            return;
        }
        self.asked_afresh = false;
        // Another Origin's ask may still wait to be dispatched beside this
        // one.
        self.awaiting_dispatch
            .retain(|request| request.outlook() != &origin);
        self.awaiting_dispatch
            .push(self.listing.catch_up_origin(origin));
    }

    /// Takes what an event of `outlook`'s Session catalog says of the rows
    /// listed there. Every change it reports leaves the Sidebar asking the
    /// server for that Origin's listing again, for everything the change does
    /// not say; what it does say is taken in place, so the frame is right
    /// before the answer lands. Says what it did to the rows.
    pub fn take_catalog_event(&mut self, outlook: &Origin, event: &ManagedEvent) -> ListingChange {
        if !event.moves_the_session_catalog() {
            return ListingChange::Unmoved;
        }
        self.catch_up_origin(outlook.clone());
        self.listing.take_catalog_event(outlook, event)
    }

    /// Whether a listing the server answered with would move anything the
    /// Sidebar draws, per [`SessionListing::would_move`].
    pub fn would_move(&self, request: &SessionListRequest, sessions: &[SessionListItem]) -> bool {
        self.listing.would_move(request, sessions)
    }

    /// The listings the Sidebar is waiting on, handed over exactly once so the
    /// caller that can dispatch them does so and no later caller repeats them.
    pub fn take_listing_requests(&mut self) -> Vec<SessionListRequest> {
        let awaiting = std::mem::take(&mut self.awaiting_dispatch);
        self.let_go_of_unreadable(awaiting)
    }

    /// Takes what each Remote lets this side do there.
    pub(crate) fn know_access(&mut self, access: KnownAccess) {
        self.access = access;
    }

    /// What `origin` lets this side do there, as the model settled it.
    pub fn access_on(&self, origin: &Origin) -> &RemoteAccess {
        self.access.on(origin)
    }

    /// Takes what moved of it: the rows of each Remote that may be read no
    /// longer go, and one that may be read again is listed afresh.
    pub(crate) fn access_moved(&mut self, moved: &AccessMoved) {
        for origin in &moved.unreadable {
            self.end_origin_recovery(origin);
            self.listing.remove_origin_catalog(origin);
        }
        for origin in &moved.readable {
            self.catch_up_origin(origin.clone());
        }
    }

    /// Those of `requests` made of an Origin that lets its Sessions be read,
    /// what the rest would have awaited let go of.
    fn let_go_of_unreadable(
        &mut self,
        requests: Vec<SessionListRequest>,
    ) -> Vec<SessionListRequest> {
        let (readable, unreadable) = requests
            .into_iter()
            .partition::<Vec<_>, _>(|request| self.access.on(request.outlook()).reads());
        for request in unreadable {
            self.listing.remove_origin_catalog(request.outlook());
        }
        readable
    }

    /// Takes the Client's own Server's listing of its Remotes, pushed as one
    /// is gained, renamed or removed: each it lists that is not yet taking part
    /// joins, and the listings to ask of them are answered. One no longer
    /// listed leaves by [`Self::end_origin`], as a Pairing ending takes it.
    pub fn take_remotes(&mut self, remotes: &[Remote]) -> Vec<SessionListRequest> {
        let gained = self.origins.take_remotes(remotes);
        let requests = self.listing.refresh_origins(&gained);
        self.let_go_of_unreadable(requests)
    }

    /// Re-keys renamed Remotes in one atomic pass across the listing, the
    /// scope, the Servers taking part, and recovery tracking, keeping their
    /// rows in place.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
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
    }

    /// Keeps a Remote's last catalog visible but marks it stale while its
    /// stream follows the recovery schedule.
    pub fn mark_origin_recovering(&mut self, outlook: Origin) {
        if self.includes_origin(&outlook) {
            self.unrefreshed_origins.insert(outlook.clone());
            self.recovering_origins.insert(outlook);
        }
    }

    /// A Remote answering again is no longer recovering, but what it last
    /// said stands as no more than that until it is read afresh, which is
    /// asked for here.
    pub fn mark_origin_answering(&mut self, outlook: &Origin) {
        self.recovering_origins.remove(outlook);
        if self.unrefreshed_origins.contains(outlook) {
            self.catch_up_origin(outlook.clone());
        }
    }

    /// A fresh catalog snapshot makes a Remote's cached rows current again.
    /// It says the Remote answers, too, which is
    /// [`Self::mark_origin_answering`]'s to take, asking nothing more once
    /// the rows are current; a Client keeping the reader on a row reads where
    /// they stand between the two.
    pub fn mark_origin_catalog_current(&mut self, outlook: &Origin) {
        self.unrefreshed_origins.remove(outlook);
    }

    /// Clears recovery state for a Remote the local Server no longer holds,
    /// without asking for a refresh that cannot succeed.
    pub fn end_origin_recovery(&mut self, outlook: &Origin) {
        self.recovering_origins.remove(outlook);
        self.unrefreshed_origins.remove(outlook);
    }

    /// Ends one Remote's participation and removes every cached row it owned.
    /// A scope narrowed to it, or to this machine where no Remote is left to
    /// tell it from, widens to every Workspace.
    pub fn end_origin(&mut self, outlook: &Origin) {
        self.origins.end(outlook);
        if self.scope.origin() == Some(outlook)
            || (self.scope == SidebarListingScope::Origin(Origin::Local)
                && self.origins.remotes().is_empty())
        {
            self.scope = SidebarListingScope::AllWorkspaces;
        }
        self.recovering_origins.remove(outlook);
        self.unrefreshed_origins.remove(outlook);
        self.listing.remove_origin_catalog(outlook);
    }

    /// Begins one reader-requested retry while leaving the stale presentation
    /// in place until the replacement stream supplies a fresh snapshot.
    pub fn retry_origin(&mut self, outlook: Origin) -> SessionListRequest {
        self.asked_afresh = false;
        self.listing.clear_error();
        self.listing.catch_up_origin(outlook)
    }

    /// Remote streams the runtime must keep for the listing. The local
    /// Server's catalog is already carried by the managed Client itself.
    pub fn catalog_origins(&self) -> HashSet<Origin> {
        self.origins.remotes().iter().cloned().collect()
    }

    /// Whether this Origin's rows are part of the listing.
    pub fn includes_origin(&self, outlook: &Origin) -> bool {
        self.origins.contains(outlook)
    }

    /// Takes the Sessions the server answered with, and says how the answer
    /// landed where it is one the Sidebar was waiting on; `None` where it is
    /// not, and nothing moved.
    pub fn load(
        &mut self,
        request: &SessionListRequest,
        sessions: Vec<SessionListItem>,
    ) -> Option<ListingLanded> {
        if !self.access.on(request.outlook()).reads() {
            return None;
        }
        if !self.listing.load(request, sessions) {
            return None;
        }
        // An answer to an ask made after the Remote answered again is what it
        // holds now.
        if !self.recovering_origins.contains(request.outlook()) {
            self.unrefreshed_origins.remove(request.outlook());
        }
        Some(if std::mem::take(&mut self.asked_afresh) {
            ListingLanded::AskedAfresh
        } else {
            ListingLanded::CaughtUp
        })
    }

    /// Takes the server's refusal to list.
    pub fn fail_listing(&mut self, request: &SessionListRequest, error: String) {
        if !self.access.on(request.outlook()).reads() {
            return;
        }
        self.listing.fail(request, error);
    }

    /// Clears what the listing last complained of: the reader is being
    /// answered afresh.
    pub fn clear_error(&mut self) {
        self.listing.clear_error();
    }

    /// Says what went wrong where the listing is drawn.
    pub fn report_error(&mut self, error: String) {
        self.listing.report_error(error);
    }

    /// What went wrong in the listing on show. A Remote that does not answer
    /// says so in a row of its own rather than here.
    pub fn error(&self) -> Option<&str> {
        self.listing.error(
            self.origins_in_scope()
                .filter(|origin| !self.is_recovering(origin)),
        )
    }

    /// Whether the listing on show is still on its way.
    pub fn is_loading(&self) -> bool {
        self.listing.is_loading(self.origins_in_scope())
    }

    /// What the Sidebar says in place of a list it has nothing to draw in,
    /// where `searching` says whether the reader's search box holds a query:
    /// that it is still asking, that the search matched nothing, or that there
    /// is no work yet, in what it is narrowed to where it is. An
    /// error already said is its own account of an empty list, and says none:
    /// a listing that failed has told nothing of whether a search matches.
    pub fn empty_reading(&self, searching: bool) -> Option<&'static str> {
        if self.is_loading() {
            return Some(words::LOADING);
        }
        if self.error().is_some() {
            return None;
        }
        // Its one row says why it has none.
        if self
            .scope()
            .origin()
            .is_some_and(|origin| !self.access.on(origin).reads())
        {
            return None;
        }
        if searching {
            return Some(words::NO_MATCH);
        }
        // A reader who narrowed is told what they narrowed to is empty rather
        // than that they have no work, which would be a lie about the rest of
        // it.
        Some(match self.scope() {
            SidebarListingScope::AllWorkspaces => words::NONE_YET,
            SidebarListingScope::Origin(_) => words::NONE_HERE,
            SidebarListingScope::Workspace { .. } => words::NONE_IN_WORKSPACE,
        })
    }

    /// Takes the Workspace this client has moved to, however it moved. Only
    /// what "where I am" means moves with it; the scope the reader chose is
    /// left exactly where they put it.
    pub fn adopt_workspace(&mut self, origin: Origin, workspace: impl Into<Workspace>) {
        self.listing.adopt_current_workspace(origin, workspace);
    }

    /// Takes the Workspace a Client with no directory of its own opened in,
    /// which its Server has only now said. A population the initial-scope
    /// Setting narrowed to the current Workspace before then was narrowed to
    /// where the Client stood while it waited, which was never where the
    /// reader is, so it is narrowed to `workspace` instead; any other
    /// population is left as it stands.
    pub fn adopt_opening_workspace(&mut self, origin: Origin, workspace: impl Into<Workspace>) {
        let stood_in = self.current_workspace_scope();
        self.adopt_workspace(origin, workspace);
        if self.scope == stood_in {
            self.scope = self.current_workspace_scope();
        }
    }

    /// Narrows what is drawn to `scope`, or widens it, and answers whether it
    /// moved. Nothing is asked of any Server: the listing is the whole body of
    /// work either way, and the scope decides which of it is drawn.
    pub fn choose_scope(&mut self, scope: SidebarListingScope) -> bool {
        let moved = *self.scope() != scope;
        self.scope = scope;
        moved
    }

    /// Narrows the population to `to` where it was narrowed to `left`, the
    /// Workspace of `origin` the Session being viewed has Moved out of, so that
    /// Session stays in view, and answers whether the population is now another
    /// Workspace's. A population chosen any other way is the reader's own
    /// choice and is left as it stands.
    pub fn follow_move(&mut self, origin: &Origin, left: &WorkspaceId, to: Workspace) -> bool {
        let SidebarListingScope::Workspace {
            origin: on,
            workspace: narrowed,
        } = &mut self.scope
        else {
            return false;
        };
        if on != origin || narrowed.id != *left {
            return false;
        }
        // Within one Workspace the population stands as it was.
        let moved = to.id != *left;
        *narrowed = to;
        moved
    }
}
