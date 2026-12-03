//! The listing the Sidebar draws: the Sessions it holds for each Origin it
//! ranges over, the population the reader chose for it, the asks for a fresh
//! listing it owes whoever dispatches them, and which Origins are recovering
//! or not yet read afresh; which shelf each row stands on and in what order
//! ([`shelves`]); and the words a row says ([`words`]). How a Client draws it
//! — how much of a shelf is on show, its search box, the row the reader is on
//! and where the column is scrolled to — is each Client's.

use std::{collections::HashSet, path::Path};

use shaman_protocol::{
    Outlook, Remote, SessionListItem, SessionReference, SidebarScope as InitialSidebarScope,
    Workspace, WorkspaceId,
};

use crate::{
    events::ManagedEvent,
    listing::{
        EverywhereListRequest, ListedSession, ListingChange, SessionListRequest, SessionListScope,
        SessionListSurface, SessionListing, everywhere_origins, rooted_at,
    },
};

pub mod shelves;
#[cfg(test)]
mod tests;
pub mod words;

/// What the selector calls every Workspace on the current Outlook, as distinct
/// from Everywhere's wider set of Origin servers.
const ALL_WORKSPACES: &str = "All workspaces";
const EVERYWHERE: &str = "Everywhere";

/// The population the Sidebar draws: every reachable Origin, every Workspace
/// on the Outlook, or one Workspace on it.
///
/// This is the reader's own view of their work rather than a question for the
/// server, which is why it is not the [`SessionListScope`] a listing asks with:
/// the Sidebar asks for the whole body of work however narrow the scope,
/// because the selector's entries are read off that listing and would otherwise
/// vanish the moment the reader narrowed to one of them. The two must not be
/// the same type, or a later hand would be free to send this one — and the
/// selector would empty itself the first time it was used. The initial-scope
/// Setting seeds it and the selector moves it; nothing writes it back.
#[derive(Clone, Debug, Eq)]
pub enum SidebarListingScope {
    Everywhere,
    AllWorkspaces,
    Workspace(Workspace),
}

impl PartialEq for SidebarListingScope {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Workspace(left), Self::Workspace(right)) => left.id == right.id,
            (Self::Everywhere, Self::Everywhere) | (Self::AllWorkspaces, Self::AllWorkspaces) => {
                true
            }
            _ => false,
        }
    }
}

impl SidebarListingScope {
    /// What the selector calls this scope: the Workspace by the name a row
    /// gives it, or the words for all of them.
    pub fn label(&self, name: &dyn Fn(&Path) -> String) -> String {
        match self {
            Self::Everywhere => EVERYWHERE.to_owned(),
            Self::AllWorkspaces => ALL_WORKSPACES.to_owned(),
            Self::Workspace(workspace) => {
                let name = name(&workspace.path);
                if workspace.main_unknown() {
                    format!("{name} (main checkout unknown)")
                } else {
                    name
                }
            }
        }
    }

    /// Whether this Session's work is rooted at the Workspace this scope names.
    /// At it rather than under it: a Workspace is where work is rooted, so a
    /// Session in a directory beneath one belongs to its own Workspace and not
    /// to the one above.
    ///
    /// A Session whose Workspace Shaman could not read stands wherever the
    /// listing stands, narrowed or not. This is the reading the server gives a
    /// listing it narrows, and the two must agree: a Session nobody can place
    /// is one narrowing must not be the thing that hides.
    pub fn holds(&self, session: &SessionListItem) -> bool {
        match self {
            Self::Everywhere | Self::AllWorkspaces => true,
            Self::Workspace(workspace) => rooted_at(session, workspace),
        }
    }
}

/// The listing the Sidebar draws, and what it asks for to keep it true.
///
/// Whether the Sidebar is shown is the Client's to say, and is said to each
/// act that asks: a Sidebar the reader closed asks for nothing, because
/// revealing it asks anyway.
#[derive(Clone, Debug)]
pub struct SidebarListing {
    /// The Session population the Sidebar draws, seeded once from the
    /// initial-scope Setting and moved by the selector afterwards.
    scope: SidebarListingScope,
    listing: SessionListing,
    /// The Origins participating in Everywhere, local first and followed by
    /// each paired non-terminal Remote in the order the local Server named it.
    everywhere_origins: Vec<Outlook>,
    /// Participating Remotes whose catalog streams are waiting for a fresh
    /// snapshot. Their last rows remain visible but stale in the meantime.
    recovering_origins: HashSet<Outlook>,
    /// Remotes that stopped answering and have answered again, whose rows
    /// are still only what they said before, until a fresh listing or
    /// catalog replaces them: none of them is carried by a row of another
    /// Server meanwhile.
    unrefreshed_origins: HashSet<Outlook>,
    /// Whether Subsessions are left out, each carried by its Sidekick's row
    /// instead, which is what has the Sidebar ask for Sidekicks beside a
    /// Remote's Sessions.
    hide_subsessions: bool,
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
    /// Sequence used to supersede paired-Remote discovery when Everywhere is
    /// chosen again before an older answer lands.
    everywhere_remote_sequence: u64,
    /// Whether the current discovery request still needs handing to the run
    /// loop. Its identity remains in `pending_everywhere_remotes` afterwards
    /// so only that request's answer can alter the merged listing.
    everywhere_remote_dispatch_pending: bool,
    pending_everywhere_remotes: Option<u64>,
}

/// How a listing the Sidebar was waiting on landed, where it is one the
/// Sidebar draws.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListingLanded {
    /// The reader asked for it by opening the Sidebar or turning it toward
    /// another Origin: it is them looking again.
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
            everywhere_origins: Vec::new(),
            recovering_origins: HashSet::new(),
            unrefreshed_origins: HashSet::new(),
            hide_subsessions: false,
            asked_afresh: false,
            awaiting_dispatch: Vec::new(),
            everywhere_remote_sequence: 0,
            everywhere_remote_dispatch_pending: false,
            pending_everywhere_remotes: None,
        }
    }

    /// The population the Sidebar draws.
    pub fn scope(&self) -> &SidebarListingScope {
        &self.scope
    }

    /// The listing itself, for its rows and readings.
    pub fn listing(&self) -> &SessionListing {
        &self.listing
    }

    /// Updates `origin`'s tracked working Sessions for a catalog event
    /// (`SessionWorkingChanged`, `SessionDeleted`, `SessionCatalogReconciled`)
    /// without mutating cached rows or asking for a catch-up listing.
    pub(crate) fn note_working_event(&mut self, origin: &Outlook, event: &ManagedEvent) {
        self.listing.note_working_event(origin, event);
    }

    /// Clears all working state tracked for `origin` (both unlisted working
    /// Sessions and cached rows' `working_since`) once a replacement Server
    /// connects.
    pub(crate) fn clear_working(&mut self, origin: &Outlook) {
        self.listing.clear_working(origin);
    }

    /// The Origins participating in Everywhere.
    pub fn everywhere_origins(&self) -> &[Outlook] {
        &self.everywhere_origins
    }

    /// Whether this Origin's catalog stream is waiting on a fresh snapshot,
    /// its last rows standing stale meanwhile.
    pub fn is_recovering(&self, origin: &Outlook) -> bool {
        self.recovering_origins.contains(origin)
    }

    /// Whether this Origin's rows are only what it said before it stopped
    /// answering, until it is read afresh.
    pub fn is_unrefreshed(&self, origin: &Outlook) -> bool {
        self.unrefreshed_origins.contains(origin)
    }

    /// Whether Subsessions are left out, each carried by its Sidekick's row.
    pub fn hides_subsessions(&self) -> bool {
        self.hide_subsessions
    }

    /// Whether the Sidebar is answering for one Workspace rather than for the
    /// reader's whole body of work.
    pub fn is_narrowed(&self) -> bool {
        matches!(self.scope, SidebarListingScope::Workspace(_))
    }

    /// Takes whether Subsessions are hidden. Under a Remote's Outlook, the
    /// Sidekicks that hide its Subsessions are this client's own Server's,
    /// so a shown Sidebar asks for them once hiding begins.
    pub fn adopt_hide_subsessions(&mut self, hide: bool, shown: bool) {
        let hiding_anew = hide && !self.hide_subsessions;
        self.hide_subsessions = hide;
        if hiding_anew && shown && self.wants_owners() {
            self.awaiting_dispatch
                .push(self.listing.revisit_origin(Outlook::Local));
        }
    }

    /// Seeds the population from the initial-scope Setting, which has its say
    /// once and is then the reader's to overrule.
    pub fn seed_scope(&mut self, initial: InitialSidebarScope) {
        self.scope = match initial {
            InitialSidebarScope::Everywhere => SidebarListingScope::Everywhere,
            InitialSidebarScope::AllWorkspaces => SidebarListingScope::AllWorkspaces,
            InitialSidebarScope::CurrentWorkspace => {
                SidebarListingScope::Workspace(self.listing.current_workspace().to_owned())
            }
        };
    }

    /// Asks the server for the Sessions in scope and leaves the request for
    /// whoever can dispatch it; under Everywhere, for the paired Remotes
    /// first, each of which is then listed.
    ///
    /// The scope is not part of the ask: the Sidebar always asks for the whole
    /// body of work, because the selector's entries are read off what comes
    /// back and narrowing the ask would take the other Workspaces off the
    /// selector along with their Sessions.
    pub fn ask_for_sessions(&mut self) {
        self.asked_afresh = true;
        if self.scope == SidebarListingScope::Everywhere {
            self.awaiting_dispatch.clear();
            self.everywhere_remote_sequence = self.everywhere_remote_sequence.wrapping_add(1);
            self.pending_everywhere_remotes = Some(self.everywhere_remote_sequence);
            self.everywhere_remote_dispatch_pending = true;
            return;
        }
        self.everywhere_remote_dispatch_pending = false;
        self.pending_everywhere_remotes = None;
        self.awaiting_dispatch = vec![self.listing.refresh()];
        self.ask_for_owners();
    }

    /// Whether the rows in view take Sidekicks of this client's own Server
    /// beside them: under a Remote's Outlook, while the reader hides
    /// Subsessions, since a Subsession a Sidekick here began there is
    /// carried by that Sidekick's row.
    fn wants_owners(&self) -> bool {
        self.hide_subsessions
            && self.scope != SidebarListingScope::Everywhere
            && self.listing.outlook().remote_name().is_some()
    }

    /// Asks this client's own Server for its Sessions beside the Outlook's,
    /// with whatever rows it holds of them standing, where the rows in view
    /// take its Sidekicks beside them.
    fn ask_for_owners(&mut self) {
        if self.wants_owners() {
            self.awaiting_dispatch
                .push(self.listing.revisit_origin(Outlook::Local));
        }
    }

    /// This client's own Server's Sessions held beside the Outlook's, where
    /// the rows in view take its Sidekicks beside them.
    pub fn owners(&self) -> Vec<&ListedSession> {
        if self.wants_owners() {
            self.listing.sessions_across(&[Outlook::Local])
        } else {
            Vec::new()
        }
    }

    /// The Sessions the population on show ranges over, before it is
    /// narrowed to a Workspace or presented.
    pub fn sessions_in_view(&self) -> Vec<&ListedSession> {
        if self.scope == SidebarListingScope::Everywhere {
            self.listing.sessions_across(&self.everywhere_origins)
        } else {
            self.listing.sessions().iter().collect()
        }
    }

    /// The listed Session `reference` names, wherever the population on show
    /// holds it: a Sidekick of this client's own Server standing in view for
    /// the Subsessions it hides there is found as any row is.
    pub fn listed_session(&self, reference: &SessionReference) -> Option<&ListedSession> {
        if self.scope == SidebarListingScope::Everywhere {
            return self
                .listing
                .sessions_across(&self.everywhere_origins)
                .into_iter()
                .find(|session| session.reference() == reference);
        }
        self.listing
            .sessions()
            .iter()
            .find(|session| session.reference() == reference)
            .or_else(|| {
                self.owners()
                    .into_iter()
                    .find(|session| session.reference() == reference)
            })
    }

    /// Asks for one Origin's Sessions again because its session-catalog
    /// stream reported the body of work moving under this client.
    ///
    /// A Sidebar the reader has closed asks for nothing, because revealing it
    /// asks anyway — while one the frame merely has no columns for goes on
    /// asking, so that the columns coming back bring a Sidebar that is true. A
    /// catch-up is not the reader looking again either, so the rows stand
    /// until the answer arrives. Everywhere owns its interest independently
    /// of whether the Sidebar is shown, so a hidden Sidebar keeps the merged
    /// listing warm.
    pub fn catch_up_origin(&mut self, outlook: Outlook, shown: bool) {
        let participates = if self.scope == SidebarListingScope::Everywhere {
            self.everywhere_origins.contains(&outlook)
        } else {
            outlook == *self.listing.outlook() || (outlook == Outlook::Local && self.wants_owners())
        };
        if !participates || (!shown && self.scope != SidebarListingScope::Everywhere) {
            return;
        }
        self.asked_afresh = false;
        // Another Origin's ask may still wait to be dispatched beside this
        // one.
        self.awaiting_dispatch
            .retain(|request| request.outlook() != &outlook);
        self.awaiting_dispatch
            .push(self.listing.catch_up_origin(outlook));
    }

    /// Takes what an event of `outlook`'s Session catalog says of the rows
    /// listed there. Every change it reports leaves the Sidebar asking the
    /// server for that Origin's listing again, for everything the change does
    /// not say; what it does say is taken in place, so the frame is right
    /// before the answer lands. Says what it did to the rows.
    pub fn take_catalog_event(
        &mut self,
        outlook: &Outlook,
        event: &ManagedEvent,
        shown: bool,
    ) -> ListingChange {
        if !event.moves_the_session_catalog() {
            return ListingChange::Unmoved;
        }
        self.catch_up_origin(outlook.clone(), shown);
        self.listing.take_catalog_event(outlook, event)
    }

    /// Whether a listing the server answered with would move anything the
    /// Sidebar draws, per [`SessionListing::would_move`].
    pub fn would_move(&self, request: &SessionListRequest, sessions: &[SessionListItem]) -> bool {
        if self.scope == SidebarListingScope::Everywhere {
            self.listing.would_move_across(request, sessions)
        } else {
            self.listing.would_move(request, sessions)
        }
    }

    /// The listings the Sidebar is waiting on, handed over exactly once so the
    /// caller that can dispatch them does so and no later caller repeats them.
    pub fn take_listing_requests(&mut self) -> Vec<SessionListRequest> {
        std::mem::take(&mut self.awaiting_dispatch)
    }

    /// The paired-Remote listing Everywhere waits on, handed over exactly
    /// once.
    pub fn take_everywhere_remote_request(&mut self) -> Option<EverywhereListRequest> {
        std::mem::take(&mut self.everywhere_remote_dispatch_pending).then_some(
            EverywhereListRequest::new(
                SessionListSurface::Sidebar,
                self.pending_everywhere_remotes?,
            ),
        )
    }

    /// Whether a paired-Remote reply still belongs to the scope on show.
    pub fn accepts_everywhere_remotes(&self, request: EverywhereListRequest) -> bool {
        request.surface() == SessionListSurface::Sidebar
            && self.scope == SidebarListingScope::Everywhere
            && self.pending_everywhere_remotes == Some(request.id())
    }

    /// Begins one fresh listing per reachable Origin from the durable Remote
    /// list returned by the local Server. Revoked and incompatible Pairings
    /// are terminal and contribute neither requests nor stale rows.
    pub fn load_everywhere_remotes(
        &mut self,
        request: EverywhereListRequest,
        remotes: Vec<Remote>,
    ) -> Option<Vec<SessionListRequest>> {
        if !self.accepts_everywhere_remotes(request) {
            return None;
        }
        self.pending_everywhere_remotes = None;
        self.listing.clear_listing_error();
        let origins = everywhere_origins(remotes);
        self.listing.retain_origins(&origins);
        self.recovering_origins
            .retain(|outlook| origins.contains(outlook));
        self.unrefreshed_origins
            .retain(|outlook| origins.contains(outlook));
        self.everywhere_origins = origins;
        Some(self.listing.refresh_origins(&self.everywhere_origins))
    }

    /// Takes the Client's own Server's listing of its Remotes, pushed as one
    /// is gained, renamed or removed: under Everywhere, each it lists that is
    /// not yet taking part joins, and the listings to ask of them are
    /// answered. Where Everywhere's initial read of the paired Remotes is
    /// still on its way, this authoritative listing supersedes it so no
    /// pushed update is lost behind a stale reply. One no longer listed leaves
    /// by [`Self::end_origin`], as a Pairing ending takes it. Nothing is asked
    /// outside Everywhere.
    pub fn take_remotes(&mut self, remotes: &[Remote]) -> Vec<SessionListRequest> {
        if self.scope != SidebarListingScope::Everywhere {
            return Vec::new();
        }
        if self.pending_everywhere_remotes.take().is_some() {
            self.listing.clear_listing_error();
            let origins = everywhere_origins(remotes.to_vec());
            self.everywhere_remote_dispatch_pending = false;
            self.listing.retain_origins(&origins);
            self.recovering_origins
                .retain(|outlook| origins.contains(outlook));
            self.unrefreshed_origins
                .retain(|outlook| origins.contains(outlook));
            self.everywhere_origins = origins;
            return self.listing.refresh_origins(&self.everywhere_origins);
        }
        let gained: Vec<Outlook> = remotes
            .iter()
            .filter(|remote| {
                matches!(
                    remote.status,
                    shaman_protocol::RemoteStatus::Available
                        | shaman_protocol::RemoteStatus::Unavailable
                )
            })
            .map(|remote| Outlook::Remote(remote.name.clone()))
            .filter(|origin| !self.everywhere_origins.contains(origin))
            .collect();
        self.everywhere_origins.extend(gained.iter().cloned());
        self.listing.refresh_origins(&gained)
    }

    /// Re-keys renamed Remotes in one atomic pass across the listing,
    /// Everywhere membership, and recovery tracking, keeping their rows in
    /// place.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        self.listing.rename_origins(renames);
        for origin in &mut self.everywhere_origins {
            renames.apply_origin(origin);
        }
        renames.rekey_origin_set(&mut self.recovering_origins);
        renames.rekey_origin_set(&mut self.unrefreshed_origins);
        self.awaiting_dispatch
            .retain(|request| renames.renamed_origin(request.outlook()).is_none());
    }

    /// Takes the local Server's refusal to list the paired Remotes, where the
    /// scope on show still waits on it.
    pub fn fail_everywhere_remotes(
        &mut self,
        request: EverywhereListRequest,
        error: String,
    ) -> bool {
        if !self.accepts_everywhere_remotes(request) {
            return false;
        }
        self.pending_everywhere_remotes = None;
        self.listing.report_listing_error(error);
        true
    }

    /// Keeps a Remote's last catalog visible but marks it stale while its
    /// stream follows the recovery schedule.
    pub fn mark_origin_recovering(&mut self, outlook: Outlook) {
        if self.includes_origin(&outlook) {
            self.unrefreshed_origins.insert(outlook.clone());
            self.recovering_origins.insert(outlook);
        }
    }

    /// A Remote answering again is no longer recovering, but what it last
    /// said stands as no more than that until it is read afresh, which is
    /// asked for here.
    pub fn mark_origin_answering(&mut self, outlook: &Outlook, shown: bool) {
        self.recovering_origins.remove(outlook);
        if self.unrefreshed_origins.contains(outlook) {
            self.catch_up_origin(outlook.clone(), shown);
        }
    }

    /// A fresh catalog snapshot makes a Remote's cached rows current again.
    /// It says the Remote answers, too, which is
    /// [`Self::mark_origin_answering`]'s to take, asking nothing more once
    /// the rows are current; a Client keeping the reader on a row reads where
    /// they stand between the two.
    pub fn mark_origin_catalog_current(&mut self, outlook: &Outlook) {
        self.unrefreshed_origins.remove(outlook);
    }

    /// Clears recovery state for a Remote the local Server no longer holds,
    /// without asking for a refresh that cannot succeed.
    pub fn end_origin_recovery(&mut self, outlook: &Outlook) {
        self.recovering_origins.remove(outlook);
        self.unrefreshed_origins.remove(outlook);
    }

    /// Ends one Remote's participation and removes every cached row it owned.
    pub fn end_origin(&mut self, outlook: &Outlook) {
        self.everywhere_origins.retain(|origin| origin != outlook);
        self.recovering_origins.remove(outlook);
        self.unrefreshed_origins.remove(outlook);
        self.listing.remove_origin_catalog(outlook);
    }

    /// Begins one reader-requested retry while leaving the stale presentation
    /// in place until the replacement stream supplies a fresh snapshot.
    pub fn retry_origin(&mut self, outlook: Outlook) -> SessionListRequest {
        self.asked_afresh = false;
        self.listing.clear_origin_error(&outlook);
        self.listing.clear_error();
        self.listing.catch_up_origin(outlook)
    }

    /// Remote streams the runtime must keep for the chosen scope. The local
    /// Server's catalog is already carried by the managed Client itself.
    pub fn catalog_origins(&self) -> HashSet<Outlook> {
        if self.scope == SidebarListingScope::Everywhere {
            return self
                .everywhere_origins
                .iter()
                .filter(|outlook| matches!(outlook, Outlook::Remote(_)))
                .cloned()
                .collect();
        }
        match self.listing.outlook() {
            Outlook::Local => HashSet::new(),
            outlook @ Outlook::Remote(_) => HashSet::from([outlook.clone()]),
        }
    }

    /// Whether this Origin's rows are part of the listing on show. Everywhere
    /// ranges over every Server the Client can reach; every narrower scope
    /// ranges over the Outlook's own — which is still an Origin that can stop
    /// answering.
    pub fn includes_origin(&self, outlook: &Outlook) -> bool {
        if self.scope == SidebarListingScope::Everywhere {
            return self.everywhere_origins.contains(outlook);
        }
        // Turned toward a Remote, this client's own Server's Sidekicks stand
        // beside its Sessions, and are kept as true as they.
        self.listing.outlook() == outlook || (*outlook == Outlook::Local && self.wants_owners())
    }

    /// Takes the Sessions the server answered with, and says how the answer
    /// landed where it is one the Sidebar was waiting on and draws; `None`
    /// where it is not, and nothing a reader is looking at moved.
    pub fn load(
        &mut self,
        request: &SessionListRequest,
        sessions: Vec<SessionListItem>,
    ) -> Option<ListingLanded> {
        let awaited = self.listing.awaits(request);
        let shown = self.scope == SidebarListingScope::Everywhere
            || request.outlook() == self.listing.outlook();
        self.listing.load(request, sessions);
        // An answer to an ask made after the Remote answered again is what it
        // holds now.
        if awaited && !self.recovering_origins.contains(request.outlook()) {
            self.unrefreshed_origins.remove(request.outlook());
        }
        if !awaited || !shown {
            return None;
        }
        Some(if std::mem::take(&mut self.asked_afresh) {
            ListingLanded::AskedAfresh
        } else {
            ListingLanded::CaughtUp
        })
    }

    /// Takes the server's refusal to list.
    pub fn fail_listing(&mut self, request: &SessionListRequest, error: String) {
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

    /// Whether the listing on show is still on its way.
    pub fn is_loading(&self) -> bool {
        if self.scope == SidebarListingScope::Everywhere {
            self.pending_everywhere_remotes.is_some()
                || self.listing.is_loading_across(&self.everywhere_origins)
        } else {
            self.listing.is_loading()
        }
    }

    /// What the Sidebar says in place of a list it has nothing to draw in,
    /// where `searching` says whether the reader's search box holds a query:
    /// that it is still asking, that the search matched nothing, or that there
    /// is no work yet, in the one Workspace it is narrowed to where it is. An
    /// error already said is its own account of an empty list, and says none:
    /// a listing that failed has told nothing of whether a search matches.
    pub fn empty_reading(&self, searching: bool) -> Option<&'static str> {
        if self.is_loading() {
            return Some(words::LOADING);
        }
        if self.listing.error().is_some() {
            return None;
        }
        Some(match (searching, self.is_narrowed()) {
            (true, _) => words::NO_MATCH,
            // A reader who narrowed to one Workspace is told that Workspace is
            // empty rather than that they have no work, which would be a lie
            // about the rest of it.
            (false, true) => words::NONE_IN_WORKSPACE,
            (false, false) => words::NONE_YET,
        })
    }

    /// Takes the Workspace this client has moved to, however it moved. Only
    /// what "where I am" means moves with it; the scope the reader chose is
    /// left exactly where they put it.
    pub fn adopt_workspace(&mut self, workspace: impl Into<Workspace>) {
        self.listing.adopt_current_workspace(workspace.into());
    }

    /// Takes the Workspace a Client with no directory of its own opened in,
    /// which its Server has only now said. A population the initial-scope
    /// Setting narrowed to the current Workspace before then was narrowed to
    /// where the Client stood while it waited, which was never where the
    /// reader is, so it is narrowed to `workspace` instead; any other
    /// population is left as it stands.
    pub fn adopt_opening_workspace(&mut self, workspace: impl Into<Workspace>) {
        let workspace = workspace.into();
        let stood_in = SidebarListingScope::Workspace(self.listing.current_workspace().to_owned());
        self.adopt_workspace(workspace.clone());
        if self.scope == stood_in {
            self.choose_scope(SidebarListingScope::Workspace(workspace));
        }
    }

    /// Narrows the population to one Workspace, or widens it, and answers
    /// whether it moved. Nothing is asked of the server: the listing is the
    /// whole body of work either way, and the scope decides which of it is
    /// drawn.
    pub fn choose_scope(&mut self, scope: SidebarListingScope) -> bool {
        if self.scope == scope {
            return false;
        }
        self.scope = scope;
        if self.scope != SidebarListingScope::Everywhere {
            self.everywhere_remote_dispatch_pending = false;
            self.pending_everywhere_remotes = None;
        }
        true
    }

    /// Narrows the population to `to` where it was narrowed to `left`, the
    /// Workspace the Session being viewed has Moved out of, so that Session
    /// stays in view, and answers whether the population is now another
    /// Workspace's. A population chosen any other way is the reader's own
    /// choice and is left as it stands.
    pub fn follow_move(&mut self, left: &WorkspaceId, to: Workspace) -> bool {
        let SidebarListingScope::Workspace(narrowed) = &mut self.scope else {
            return false;
        };
        if narrowed.id != *left {
            return false;
        }
        // Within one Workspace the population stands as it was.
        if to.id == *left {
            *narrowed = to;
            return false;
        }
        self.choose_scope(SidebarListingScope::Workspace(to))
    }

    /// Turns the listing toward another Outlook and gives up the asks owed to
    /// the one it turns from. A shown Sidebar asks the new Origin again with
    /// its rows standing, so a reader returning to a Remote sees the listing
    /// they left rather than a blank column that refills; only an Origin
    /// Everywhere has never included needs the paired Remotes listed afresh
    /// before it can be shown at all. Answers whether it asked, which is the
    /// reader looking again.
    pub fn adopt_outlook(&mut self, outlook: Outlook, shown: bool) -> bool {
        self.listing.adopt_outlook(outlook.clone());
        self.awaiting_dispatch.clear();
        self.everywhere_remote_dispatch_pending = false;
        self.pending_everywhere_remotes = None;
        if !shown {
            return false;
        }
        if self.scope == SidebarListingScope::Everywhere
            && !self.everywhere_origins.contains(&outlook)
        {
            self.ask_for_sessions();
            return true;
        }
        self.revisit_origin_on_show();
        true
    }

    /// Turns the listing toward another Outlook and nothing more, which is
    /// all Everywhere needs where it supplied the row that turned it.
    pub fn turn_listing(&mut self, outlook: Outlook) {
        self.listing.adopt_outlook(outlook);
    }

    /// Asks the Origin on show again with its rows standing, as the reader
    /// looking again; see [`Self::adopt_outlook`].
    pub fn revisit_origin_on_show(&mut self) {
        self.asked_afresh = true;
        let outlook = self.listing.outlook().clone();
        self.awaiting_dispatch = vec![self.listing.revisit_origin(outlook)];
        self.ask_for_owners();
    }
}
