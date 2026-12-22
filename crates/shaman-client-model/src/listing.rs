//! Shared Session listing: the request sequencing, stale-reply dropping,
//! Workspace scope, and catalog reconciliation that every surface listing
//! Sessions needs, held in one place so no surface reimplements them.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    ops::Deref,
};

use shaman_protocol::{
    Origin, Remote, RemoteStatus, SessionId, SessionListItem, SessionReference,
    SessionStandingInputs, SessionSummary, SessionTimestamp, StandingReading, Workspace,
};

use crate::{events::ManagedEvent, landing::is_nowhere, remotes};

mod scope;

pub use scope::ListingScope;

/// What a Session catalog's event did to the rows a listing holds: whether
/// it moved any, and whether in a way a surface keeping the reader on a row
/// has to answer for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListingChange {
    /// Nothing a row is drawn from moves.
    Unmoved,
    /// Rows are revised in place, none renamed and none gone.
    Revised,
    /// A row's Title moves, which is what a query is read against, so the
    /// row the reader is on may leave the rows a query shows.
    Retitled,
    /// Rows leave the listing.
    Dropped,
}

#[derive(Clone, Debug, Eq)]
pub enum SessionListScope {
    CurrentWorkspace(Workspace),
    AllWorkspaces,
}

impl PartialEq for SessionListScope {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::CurrentWorkspace(left), Self::CurrentWorkspace(right)) => left.id == right.id,
            (Self::AllWorkspaces, Self::AllWorkspaces) => true,
            _ => false,
        }
    }
}

impl SessionListScope {
    pub fn workspace_filter(&self) -> Option<&shaman_protocol::WorkspaceId> {
        match self {
            Self::CurrentWorkspace(workspace) => Some(&workspace.id),
            Self::AllWorkspaces => None,
        }
    }
}

/// Which surface a Session listing answers. The Session picker over the main
/// view, the Sidebar beside it, and the model's whole-catalog notification
/// tracker can each list Sessions at once, so every request names its own, and
/// none can take another's reply for one of its own.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SessionListSurface {
    SessionPicker,
    Sidebar,
    Notifications,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionListRequest {
    surface: SessionListSurface,
    id: u64,
    origin: Origin,
    scope: SessionListScope,
}

impl SessionListRequest {
    fn new(surface: SessionListSurface, id: u64, origin: Origin, scope: SessionListScope) -> Self {
        Self {
            surface,
            id,
            origin,
            scope,
        }
    }

    pub fn scope(&self) -> &SessionListScope {
        &self.scope
    }

    pub fn surface(&self) -> SessionListSurface {
        self.surface
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }
}

/// One surface's view of the Sessions its Origin servers hold.
///
/// A listing owns the conversation with the server — it numbers each request
/// so a reply to a superseded one is dropped, remembers which Workspace scope
/// the reader asked for, and keeps what it holds true as the session-catalog
/// stream reports retitles, deletions, and reconciliations. Each Origin owns
/// its request sequence, reply validity, rows, and loading result. What the
/// listing does not own is how those Sessions read: within each Origin it
/// keeps them most recently updated first, and a surface that wants another
/// order sections and sorts what it derives from them.
#[derive(Clone, Debug)]
pub struct SessionListing {
    /// The surface this listing belongs to, stamped on every request it makes
    /// so a reply lands on the listing that asked and on no other.
    surface: SessionListSurface,
    /// The Workspace this client runs in and the Server it is on, since a
    /// Workspace's identity is only unique within its Origin.
    current_workspace: (Origin, Workspace),
    scope: SessionListScope,
    origins: HashMap<Origin, OriginListing>,
    /// A refusal reported beside the rows on show, such as a refused attach
    /// or deletion. It stands through a listing's own refreshes until the
    /// surface clears it.
    reported: Option<String>,
}

/// One row held by a Client listing: the wire item together with the Origin
/// that gives its Session identity meaning. The server has no merged-listing
/// concept, so the Client stamps this reference when it accepts a reply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedSession {
    reference: SessionReference,
    item: SessionListItem,
}

impl ListedSession {
    fn new(origin: Origin, item: SessionListItem) -> Self {
        let reference = SessionReference::new(origin, item.id());
        Self { reference, item }
    }

    fn stamp_all(origin: &Origin, sessions: Vec<SessionListItem>) -> Vec<Self> {
        sessions
            .into_iter()
            .map(|session| Self::new(origin.clone(), session))
            .collect()
    }

    pub fn reference(&self) -> &SessionReference {
        &self.reference
    }

    /// The one reading this row presents, by the precedence every Standing is
    /// read by. The open Session reads as Viewed, as opening it reports it
    /// Viewed.
    pub fn reading(&self, open: Option<&SessionReference>) -> StandingReading {
        let reading = StandingReading::of(self);
        if open == Some(self.reference()) {
            reading.viewed()
        } else {
            reading
        }
    }
}

impl Deref for ListedSession {
    type Target = SessionListItem;

    fn deref(&self) -> &Self::Target {
        &self.item
    }
}

/// Whether `session` is rooted at `workspace`, as a listing narrowed to it
/// reads: at it rather than under it, since a Session in a directory beneath
/// a Workspace belongs to its own. A Session whose Workspace Shaman could not
/// read stands however narrow the listing, because that is the reading the
/// server gives a listing it narrows, and a Client narrowing for itself must
/// agree with it.
pub fn rooted_at(session: &SessionListItem, workspace: &Workspace) -> bool {
    session
        .workspace()
        .is_none_or(|rooted| rooted.id == workspace.id)
}

/// The rows and request conversation belonging to one Origin. Keeping the
/// sequence beside the rows prevents a reply for one Server from superseding
/// or validating a reply for another.
#[derive(Clone, Debug, Default)]
struct OriginListing {
    request_sequence: u64,
    /// The request whose reply this listing is waiting for. Any other reply is
    /// a straggler from a listing the reader has already moved past.
    pending_request: Option<SessionListRequest>,
    sessions: Vec<ListedSession>,
    /// Working-state overrides observed on this Origin's lifecycle stream
    /// (`SessionWorkingChanged`, `SessionDeleted`, `SessionCatalogReconciled`)
    /// without mutating `sessions`, so surfaces keep pre-event rows until
    /// their own `take_catalog_event` runs and still know which Sessions are
    /// working.
    working_overrides: HashMap<SessionId, bool>,
    loading: bool,
    /// Whether its Server has answered with a listing since it was asked
    /// afresh, which one that failed since leaves standing.
    answered: bool,
    /// Why this Origin's last listing failed, until one starts or lands.
    error: Option<String>,
}

/// The Servers a listing ranges over: this machine's own first, then each
/// paired Remote the local Server names. Every surface listing Sessions keeps
/// one of its own beside its [`SessionListing`].
#[derive(Clone, Debug)]
pub struct ListedOrigins {
    /// Those taking part.
    origins: Vec<Origin>,
    /// Every Remote whose Pairing stands, as the local Server last listed
    /// them, taking part or not.
    paired: Vec<PairedRemote>,
}

#[derive(Clone, Debug)]
struct PairedRemote {
    origin: Origin,
    /// Whether neither side was too old to speak with the other when last
    /// heard of.
    spoken_with: bool,
}

impl Default for ListedOrigins {
    fn default() -> Self {
        Self {
            origins: vec![Origin::Local],
            paired: Vec::new(),
        }
    }
}

impl ListedOrigins {
    /// The Servers taking part, this machine's own first.
    pub fn as_slice(&self) -> &[Origin] {
        &self.origins
    }

    pub fn contains(&self, origin: &Origin) -> bool {
        self.origins.contains(origin)
    }

    /// The Remotes taking part, in the local Server's order.
    pub fn remotes(&self) -> &[Origin] {
        &self.origins[1..]
    }

    /// The Servers taking part that `scope` draws from.
    pub fn in_scope<'a>(&'a self, scope: &'a ListingScope) -> impl Iterator<Item = &'a Origin> {
        self.origins
            .iter()
            .filter(move |origin| scope.takes_in(origin))
    }

    /// The machines a selector offers to narrow to, by the rule
    /// [`KnownRemotes::machines`](remotes::KnownRemotes::machines) offers them
    /// by wherever else a reader chooses one.
    pub fn machines(&self) -> Vec<Origin> {
        remotes::machines(self.spoken_with().cloned())
    }

    fn spoken_with(&self) -> impl Iterator<Item = &Origin> {
        self.paired
            .iter()
            .filter(|remote| remote.spoken_with)
            .map(|remote| &remote.origin)
    }

    /// What `scope` comes to among these Servers: this machine alone is every
    /// Workspace there is while no other is offered, and reads as such until
    /// one is.
    pub fn standing<'a>(&self, scope: &'a ListingScope) -> &'a ListingScope {
        if *scope == ListingScope::Origin(Origin::Local) && self.spoken_with().next().is_none() {
            return &ListingScope::AllWorkspaces;
        }
        scope
    }

    /// Takes the local Server's listing of its Remotes and answers which have
    /// joined: each newly paired, and each answering again after one side was
    /// too old to speak with. One no longer listed leaves by [`Self::end`],
    /// as a Pairing ending takes it.
    pub fn take_remotes(&mut self, remotes: &[Remote]) -> Vec<Origin> {
        let paired = remotes
            .iter()
            .filter(|remote| remote.status != RemoteStatus::Revoked)
            .map(|remote| PairedRemote {
                origin: Origin::Remote(remote.name.clone()),
                spoken_with: remotes::speaks_with(remote.status),
            })
            .collect::<Vec<_>>();
        let gained = paired
            .iter()
            .filter(|remote| {
                !self.origins.contains(&remote.origin)
                    && (remote.spoken_with || self.place(&remote.origin).is_none())
            })
            .map(|remote| remote.origin.clone())
            .collect::<Vec<_>>();
        self.paired = paired;
        let mut origins = std::mem::take(&mut self.origins);
        origins.extend(gained.iter().cloned());
        origins.sort_by_key(|origin| (*origin != Origin::Local, self.place(origin)));
        self.origins = origins;
        gained
    }

    /// Where `origin` stands among the paired Remotes, where it is one.
    fn place(&self, origin: &Origin) -> Option<usize> {
        self.paired
            .iter()
            .position(|remote| remote.origin == *origin)
    }

    /// Has every Remote whose Pairing stands take part again, one too far
    /// apart from this Server to speak with when last asked included: asking
    /// it is what finds it healed by an update.
    pub fn rejoin(&mut self) {
        self.origins = std::iter::once(Origin::Local)
            .chain(self.paired.iter().map(|remote| remote.origin.clone()))
            .collect();
    }

    /// Ends one Remote's part, its Pairing over or one side too old to speak
    /// with the other, and answers whether that widened `scope`: one narrowed
    /// to it, or to this machine where no other is left to tell it from, comes
    /// to every Workspace, and stays there should the Remote come back.
    pub fn end(&mut self, origin: &Origin, scope: &mut ListingScope) -> bool {
        self.origins
            .retain(|known| *known == Origin::Local || known != origin);
        for remote in &mut self.paired {
            remote.spoken_with &= remote.origin != *origin;
        }
        let widened = *scope != ListingScope::AllWorkspaces
            && (scope.origin() == Some(origin)
                || *self.standing(scope) == ListingScope::AllWorkspaces);
        if widened {
            *scope = ListingScope::AllWorkspaces;
        }
        widened
    }

    pub fn rename(&mut self, renames: &remotes::RemoteRenames) {
        let paired = self.paired.iter_mut().map(|remote| &mut remote.origin);
        for origin in self.origins.iter_mut().chain(paired) {
            renames.apply_origin(origin);
        }
    }
}

impl SessionListing {
    /// A listing scoped, as it opens, to the Workspace this client runs in.
    pub fn new(surface: SessionListSurface, current_workspace: impl Into<Workspace>) -> Self {
        let current_workspace = current_workspace.into();
        let scope = SessionListScope::CurrentWorkspace(current_workspace.clone());
        Self::scoped(surface, current_workspace, scope)
    }

    /// A listing that opens on a scope of the caller's choosing, for a surface
    /// whose opening scope is not the Workspace the client runs in.
    pub fn scoped(
        surface: SessionListSurface,
        current_workspace: impl Into<Workspace>,
        scope: SessionListScope,
    ) -> Self {
        Self {
            surface,
            scope,
            current_workspace: (Origin::Local, current_workspace.into()),
            origins: HashMap::new(),
            reported: None,
        }
    }

    /// Asks one named Origin for its Sessions, dropping what this listing holds
    /// of it: what it held answered a question the reader has moved past. The
    /// caller hands the returned request to the runtime and back to `load` or
    /// `fail` when the answer arrives. Every other Origin's request
    /// conversation and rows are left alone, and so is a failure reported
    /// beside the rows (such as a refused attach).
    pub fn refresh_origin(&mut self, origin: Origin) -> SessionListRequest {
        let request = self.catch_up_origin(origin);
        let listing = self.origin_mut(request.origin().clone());
        listing.sessions.clear();
        listing.loading = true;
        listing.answered = false;
        listing.error = None;
        request
    }

    /// Asks one named Origin again without dropping what this listing holds,
    /// which is how a surface already on screen catches up with a catalog
    /// another client moved: the rows the reader is reading stand until the
    /// answer arrives, and the answer replaces them whole. Numbering the
    /// request is what supersedes whatever this listing was waiting for before.
    pub fn catch_up_origin(&mut self, origin: Origin) -> SessionListRequest {
        let surface = self.surface;
        let scope = self.scope.clone();
        let listing = self.origin_mut(origin.clone());
        listing.request_sequence = listing.request_sequence.wrapping_add(1);
        let request = SessionListRequest::new(surface, listing.request_sequence, origin, scope);
        listing.pending_request = Some(request.clone());
        request
    }

    /// Starts one fresh listing conversation per Origin. The caller dispatches
    /// the returned requests independently, so a slow Server cannot hold up or
    /// invalidate any other Server's answer.
    pub fn refresh_origins(&mut self, origins: &[Origin]) -> Vec<SessionListRequest> {
        origins
            .iter()
            .cloned()
            .map(|origin| self.refresh_origin(origin))
            .collect()
    }

    /// Asks each of `origins` afresh as the reader looks again. The rows held
    /// of one stand until its answer replaces them, however long it takes to
    /// answer or never does; one with none says it is loading.
    pub fn revisit_origins(&mut self, origins: &[Origin]) -> Vec<SessionListRequest> {
        origins
            .iter()
            .cloned()
            .map(|origin| {
                if self.origin_mut(origin.clone()).sessions.is_empty() {
                    return self.refresh_origin(origin);
                }
                self.origin_mut(origin.clone()).error = None;
                self.catch_up_origin(origin)
            })
            .collect()
    }

    /// Those of `requests` made of an Origin whose Sessions `reads` says may
    /// be read, what the rest would have awaited let go of: a Remote that
    /// lets none be read would only refuse.
    pub fn let_go_of_unreadable(
        &mut self,
        requests: Vec<SessionListRequest>,
        reads: impl Fn(&Origin) -> bool,
    ) -> Vec<SessionListRequest> {
        let (readable, unreadable) = requests
            .into_iter()
            .partition::<Vec<_>, _>(|request| reads(request.origin()));
        for request in unreadable {
            self.remove_origin_catalog(request.origin());
        }
        readable
    }

    /// Has the listings asked for from here on ask for `scope`.
    pub fn adopt_scope(&mut self, scope: SessionListScope) {
        self.scope = scope;
    }

    /// Takes a listing the server answered with, stamping every row with the
    /// request's Origin and keeping the most recently updated Session first.
    /// Answers whether it was the reply awaited: a straggler lands nowhere.
    pub fn load(
        &mut self,
        request: &SessionListRequest,
        mut sessions: Vec<SessionListItem>,
    ) -> bool {
        let Some(origin) = self.awaited_origin_mut(request) else {
            return false;
        };
        Self::preserve_newer_availability(&origin.sessions, &mut sessions);
        Self::order(&mut sessions);
        origin.sessions = ListedSession::stamp_all(request.origin(), sessions);
        origin.working_overrides.clear();
        origin.loading = false;
        origin.answered = true;
        origin.error = None;
        origin.pending_request = None;
        true
    }

    /// Takes a fresh listing after an Origin outage (Server restart, reattach,
    /// or Remote recovery) as the whole truth, without merging pre-outage
    /// pending-intervention revisions that may not survive a Server stop.
    pub(crate) fn load_authoritative(
        &mut self,
        request: &SessionListRequest,
        mut sessions: Vec<SessionListItem>,
    ) -> bool {
        let Some(origin) = self.awaited_origin_mut(request) else {
            return false;
        };
        Self::order(&mut sessions);
        origin.sessions = ListedSession::stamp_all(request.origin(), sessions);
        origin.working_overrides.clear();
        origin.loading = false;
        origin.answered = true;
        origin.error = None;
        origin.pending_request = None;
        true
    }

    /// Whether a reply the server sent would move anything this listing holds.
    /// A catch-up after a change the client had already taken in place is
    /// answered with the listing already drawn, and an idle TUI must not pay a
    /// frame for that (ADR 0007) — nor for a straggler, which lands nowhere.
    pub fn would_move(&self, request: &SessionListRequest, sessions: &[SessionListItem]) -> bool {
        if !self.awaits(request) {
            return false;
        }
        let origin = self.origins.get(request.origin());
        // A listing still on its way, or one whose own request failed, says so
        // on screen, so the answer moves the frame whatever Sessions it
        // carries.
        if origin.is_some_and(|origin| origin.loading || origin.error.is_some()) {
            return true;
        }
        let mut arriving = sessions.to_vec();
        if let Some(origin) = origin {
            Self::preserve_newer_availability(&origin.sessions, &mut arriving);
        }
        Self::order(&mut arriving);
        let arriving = ListedSession::stamp_all(request.origin(), arriving);
        origin.is_none_or(|origin| arriving != origin.sessions)
    }

    /// The one order a listing keeps: the most recently updated Session first.
    /// It is stable, so two Sessions last updated at the same moment keep the
    /// order the server listed them in — and a reply carrying what the listing
    /// already holds is recognised as the same listing rather than a new one.
    fn order(sessions: &mut [SessionListItem]) {
        sessions.sort_by_key(|summary| Reverse(summary.updated_at()));
    }

    /// Takes the server's refusal of a listing, answering whether it was the
    /// reply awaited.
    pub fn fail(&mut self, request: &SessionListRequest, error: String) -> bool {
        let Some(origin) = self.awaited_origin_mut(request) else {
            return false;
        };
        origin.loading = false;
        origin.error = Some(error);
        origin.pending_request = None;
        true
    }

    /// Drops every Origin's rows, result, and pending request, so a surface
    /// closing over it leaves no reply to land behind its back. Request
    /// sequences survive: reopening must never make a pre-close request valid
    /// again.
    pub fn clear(&mut self) {
        self.reported = None;
        for origin in self.origins.values_mut() {
            origin.sessions.clear();
            origin.working_overrides.clear();
            origin.loading = false;
            origin.answered = false;
            origin.error = None;
            origin.pending_request = None;
        }
    }

    fn retitle_origin(
        &mut self,
        origin: Origin,
        session_id: SessionId,
        title: String,
        icon: Option<String>,
        title_pending: bool,
    ) {
        if let Some(summary) = self.readable_mut(&origin, session_id) {
            summary.title = title;
            summary.icon = icon;
            summary.title_pending = title_pending;
        }
    }

    fn set_title_pending_origin(
        &mut self,
        origin: Origin,
        session_id: SessionId,
        title_pending: bool,
    ) {
        if let Some(summary) = self.readable_mut(&origin, session_id) {
            summary.title_pending = title_pending;
        }
    }

    /// Takes a Workspace's newly derived Icon into every listed Session
    /// rooted there, and into the client's own current Workspace where this
    /// is it — which is what lets the Landing draw an Icon beside a Workspace
    /// that has no Session of its own yet. Unlike a Session's own retitle,
    /// this names no Session id: a Workspace's Icon is one fact shared by
    /// every row rooted under it, so one change moves as many rows as are
    /// listed for it.
    fn set_workspace_icon_origin(
        &mut self,
        origin: Origin,
        workspace_id: &shaman_protocol::WorkspaceId,
        icon: Option<String>,
    ) {
        let (current_origin, current) = &mut self.current_workspace;
        if origin == *current_origin && &current.id == workspace_id {
            current.icon = icon.clone();
        }
        for session in &mut self.origin_mut(origin).sessions {
            if let SessionListItem::Readable(summary) = &mut session.item
                && &summary.session.workspace.id == workspace_id
            {
                summary.session.workspace.icon = icon.clone();
            }
        }
    }

    fn settle_origin(
        &mut self,
        origin: Origin,
        session_id: SessionId,
        settled_at: Option<SessionTimestamp>,
    ) {
        if let Some(summary) = self.readable_mut(&origin, session_id) {
            summary.settled_at = settled_at;
        }
    }

    /// Records when the Session the server names began its uninterrupted
    /// subtree Working interval, or `None` when the last descendant Settles —
    /// which keeps a Working label true while Subagents outlive their parent
    /// Turn. The order this listing keeps is by when a Session was last
    /// updated, which this change does not carry, so nothing moves until the
    /// next listing lands.
    fn set_working_origin(
        &mut self,
        origin: Origin,
        session_id: SessionId,
        working_since: Option<SessionTimestamp>,
    ) {
        let listing = self.origin_mut(origin);
        if let Some(summary) =
            listing
                .sessions
                .iter_mut()
                .find_map(|listed| match &mut listed.item {
                    SessionListItem::Readable(summary) if summary.session.id == session_id => {
                        Some(summary)
                    }
                    _ => None,
                })
        {
            summary.session.working_since = working_since;
            listing.working_overrides.remove(&session_id);
        } else if working_since.is_some() {
            listing.working_overrides.insert(session_id, true);
        } else {
            listing.working_overrides.remove(&session_id);
        }
    }

    /// Takes a Session beginning or ending Monitoring into the listing in
    /// hand. Like a Working change it moves nothing in the order this listing
    /// keeps, and unlike one it never moves when the Session was last active.
    fn set_monitoring_origin(
        &mut self,
        origin: Origin,
        session_id: SessionId,
        monitoring_since: Option<SessionTimestamp>,
    ) {
        if let Some(summary) = self.readable_mut(&origin, session_id) {
            summary.session.monitoring_since = monitoring_since;
        }
    }

    /// Replaces the server facts from which this Session's Standing is read.
    /// The catalog carries them whole so a row already drawn can change its
    /// Rail and right slot before the catch-up listing arrives.
    fn set_standing_inputs_origin(
        &mut self,
        origin: Origin,
        session_id: SessionId,
        mut standing_inputs: SessionStandingInputs,
    ) {
        if let Some(summary) = self.readable_mut(&origin, session_id) {
            Self::preserve_newer_standing_inputs(&summary.standing_inputs, &mut standing_inputs);
            summary.standing_inputs = standing_inputs;
        }
    }

    /// A listing reply may have been captured before a newer catalog event
    /// reached this Client. Preserve the newer typed availability while still
    /// taking every unrelated field from the reply.
    fn preserve_newer_availability(known: &[ListedSession], arriving: &mut [SessionListItem]) {
        for item in arriving {
            let Some(known) = known.iter().find(|known| known.id() == item.id()) else {
                continue;
            };
            let (Some(known), SessionListItem::Readable(arriving)) = (known.readable(), item)
            else {
                continue;
            };
            Self::preserve_newer_standing_inputs(
                &known.standing_inputs,
                &mut arriving.standing_inputs,
            );
        }
    }

    fn preserve_newer_standing_inputs(
        known: &SessionStandingInputs,
        arriving: &mut SessionStandingInputs,
    ) {
        if arriving.pending_questionnaires_revision.0 < known.pending_questionnaires_revision.0 {
            arriving
                .pending_questionnaires
                .clone_from(&known.pending_questionnaires);
            arriving
                .submitting_questionnaires
                .clone_from(&known.submitting_questionnaires);
            arriving.pending_questionnaires_revision = known.pending_questionnaires_revision;
        }
        if arriving.pending_approvals_revision.0 < known.pending_approvals_revision.0 {
            arriving
                .pending_approvals
                .clone_from(&known.pending_approvals);
            arriving
                .submitting_approvals
                .clone_from(&known.submitting_approvals);
            arriving.pending_approvals_revision = known.pending_approvals_revision;
        }
        for known in &known.subagent_interventions {
            match arriving
                .subagent_interventions
                .iter_mut()
                .find(|entry| entry.session_id == known.session_id)
            {
                Some(incoming) if incoming.revision.0 < known.revision.0 => {
                    *incoming = known.clone()
                }
                None => arriving.subagent_interventions.push(known.clone()),
                _ => {}
            }
        }
    }

    /// Takes what an event of `origin`'s Session catalog says of the rows
    /// listed there into the listing in hand, so the frame is right before
    /// the listing the change has a surface ask for lands; and says what it
    /// did. A creation says an id and nothing a row is drawn from, and a
    /// total moving or a Workspace's Description moves nothing a row draws.
    pub fn take_catalog_event(&mut self, origin: &Origin, event: &ManagedEvent) -> ListingChange {
        let origin = origin.clone();
        match event {
            ManagedEvent::SessionTitleChanged(retitled) => {
                self.retitle_origin(
                    origin,
                    retitled.session_id,
                    retitled.title.clone(),
                    retitled.icon.clone(),
                    retitled.title_pending,
                );
                ListingChange::Retitled
            }
            ManagedEvent::SessionTitlePendingChanged(changed) => {
                self.set_title_pending_origin(origin, changed.session_id, changed.title_pending);
                ListingChange::Retitled
            }
            ManagedEvent::SessionLinkedIssuesChanged(changed) => {
                if let Some(summary) = self.readable_mut(&origin, changed.session_id) {
                    summary.linked_issues.clone_from(&changed.linked_issues);
                }
                ListingChange::Revised
            }
            ManagedEvent::SessionDeleted(deleted) => {
                self.remove_origin(origin, deleted.session_id);
                ListingChange::Dropped
            }
            ManagedEvent::SessionCatalogReconciled(snapshot) => {
                self.retain_origin(origin, &snapshot.session_ids);
                ListingChange::Dropped
            }
            ManagedEvent::SessionSettlementChanged(settled) => {
                self.settle_origin(origin, settled.session_id, settled.settled_at);
                ListingChange::Revised
            }
            ManagedEvent::SessionWorkingChanged(working) => {
                self.set_working_origin(origin, working.session_id, working.working_since);
                ListingChange::Revised
            }
            ManagedEvent::SessionMonitoringChanged(monitoring) => {
                self.set_monitoring_origin(
                    origin,
                    monitoring.session_id,
                    monitoring.monitoring_since,
                );
                ListingChange::Revised
            }
            ManagedEvent::SessionStandingInputsChanged(changed) => {
                self.set_standing_inputs_origin(origin, changed.session_id, changed.inputs.clone());
                ListingChange::Revised
            }
            ManagedEvent::WorkspaceIconChanged(changed) => {
                self.set_workspace_icon_origin(origin, &changed.workspace_id, changed.icon.clone());
                ListingChange::Revised
            }
            ManagedEvent::SessionLinkedPullRequestsChanged(changed) => {
                if let Some(summary) = self.readable_mut(&origin, changed.session_id) {
                    summary
                        .linked_pull_requests
                        .clone_from(&changed.linked_pull_requests);
                }
                ListingChange::Revised
            }
            _ => ListingChange::Unmoved,
        }
    }

    /// The summary a readable Session is listed by, wherever it is listed.
    pub fn readable(&self, session: &SessionReference) -> Option<&SessionSummary> {
        self.origins
            .get(&session.origin)?
            .sessions
            .iter()
            .find_map(|listed| match &listed.item {
                SessionListItem::Readable(summary) if summary.session.id == session.session_id => {
                    Some(summary.as_ref())
                }
                _ => None,
            })
    }

    /// The listed summary a catalog change names, for the changes that revise
    /// one Session in place. A Session Shaman could not read carries no summary
    /// to revise, so it is passed over rather than reported missing.
    fn readable_mut(
        &mut self,
        origin: &Origin,
        session_id: SessionId,
    ) -> Option<&mut SessionSummary> {
        self.origin_mut(origin.clone())
            .sessions
            .iter_mut()
            .find_map(|session| match &mut session.item {
                SessionListItem::Readable(summary) if summary.session.id == session_id => {
                    Some(summary.as_mut())
                }
                _ => None,
            })
    }

    fn remove_origin(&mut self, origin: Origin, session_id: SessionId) {
        let listing = self.origin_mut(origin);
        listing
            .sessions
            .retain(|summary| summary.id() != session_id);
        listing.working_overrides.remove(&session_id);
    }

    fn retain_origin(&mut self, origin: Origin, session_ids: &[SessionId]) {
        let listing = self.origin_mut(origin);
        listing
            .sessions
            .retain(|summary| session_ids.contains(&summary.id()));
        listing
            .working_overrides
            .retain(|session_id, _| session_ids.contains(session_id));
    }

    /// Records working-state changes from `origin`'s lifecycle stream without
    /// mutating `origin.sessions`, so a surface's own `take_catalog_event`
    /// still observes pre-event rows when relocating focus.
    pub(crate) fn note_working_event(&mut self, origin: &Origin, event: &ManagedEvent) {
        match event {
            ManagedEvent::SessionWorkingChanged(working) => {
                let origin = self.origin_mut(origin.clone());
                origin
                    .working_overrides
                    .insert(working.session_id, working.working_since.is_some());
            }
            ManagedEvent::SessionDeleted(deleted) => {
                if let Some(origin) = self.origins.get_mut(origin) {
                    if origin
                        .sessions
                        .iter()
                        .any(|listed| listed.id() == deleted.session_id)
                    {
                        origin.working_overrides.insert(deleted.session_id, false);
                    } else {
                        origin.working_overrides.remove(&deleted.session_id);
                    }
                }
            }
            ManagedEvent::SessionCatalogReconciled(snapshot) => {
                if let Some(origin) = self.origins.get_mut(origin) {
                    origin
                        .working_overrides
                        .retain(|session_id, _| snapshot.session_ids.contains(session_id));
                    for listed in &origin.sessions {
                        if !snapshot.session_ids.contains(&listed.id()) {
                            origin.working_overrides.insert(listed.id(), false);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The Sessions currently working on `origin`, combining listed rows whose
    /// `working_since` is set with any working-state overrides reported on
    /// `origin`'s lifecycle stream since the last listing loaded.
    pub fn working_session_ids(&self, origin: &Origin) -> HashSet<SessionId> {
        let Some(origin) = self.origins.get(origin) else {
            return HashSet::new();
        };
        let mut working: HashSet<SessionId> = origin
            .sessions
            .iter()
            .filter(|listed| {
                listed.working_since().is_some()
                    && origin.working_overrides.get(&listed.id()) != Some(&false)
            })
            .map(|listed| listed.id())
            .collect();
        working.extend(
            origin
                .working_overrides
                .iter()
                .filter_map(|(&id, &is_working)| is_working.then_some(id)),
        );
        working
    }

    /// Whether `session` is currently working on its Origin, combining any
    /// lifecycle working-state override with the cached readable listing row.
    /// Matches [`Self::working_session_ids`] by reading `working_since` rather
    /// than `session.status`, which may stay `Active` after a Turn settles
    /// via `SessionWorkingChanged { working_since: None }` or Server restart.
    pub fn is_working(&self, session: &SessionReference) -> bool {
        let Some(origin) = self.origins.get(&session.origin) else {
            return false;
        };
        if let Some(&working) = origin.working_overrides.get(&session.session_id) {
            return working;
        }
        origin
            .sessions
            .iter()
            .find(|listed| listed.id() == session.session_id)
            .and_then(|listed| listed.readable())
            .is_some_and(|summary| summary.session.working_since.is_some())
    }

    /// Clears all working state tracked for `origin` — both lifecycle working
    /// overrides and `working_since` on cached readable rows — once a
    /// replacement Server connects and nothing from the old Server is still
    /// working.
    pub(crate) fn clear_working(&mut self, origin: &Origin) {
        if let Some(origin) = self.origins.get_mut(origin) {
            origin.working_overrides.clear();
            for listed in &mut origin.sessions {
                if let SessionListItem::Readable(summary) = &mut listed.item {
                    summary.session.working_since = None;
                }
            }
        }
    }

    /// Rows held for `origin`.
    pub fn sessions_for(&self, origin: &Origin) -> &[ListedSession] {
        self.origins
            .get(origin)
            .map_or(&[], |listing| listing.sessions.as_slice())
    }

    /// Rows held for the named Origins, in Origin order. Surfaces merging
    /// these rows impose their own shelf order afterwards.
    pub fn sessions_across(&self, origins: &[Origin]) -> Vec<&ListedSession> {
        origins
            .iter()
            .filter_map(|origin| self.origins.get(origin))
            .flat_map(|origin| origin.sessions.iter())
            .collect()
    }

    /// Forgets one Origin's rows and any request still in flight for it, while
    /// retaining its monotonically increasing request sequence. A Remote can
    /// leave and later rejoin; its next ask must not reuse an id that a delayed
    /// reply from its previous membership still carries.
    pub fn remove_origin_catalog(&mut self, origin: &Origin) {
        if let Some(listing) = self.origins.get_mut(origin) {
            *listing = OriginListing {
                request_sequence: listing.request_sequence,
                ..OriginListing::default()
            };
        }
    }

    /// Re-keys the client's own place and the cached Origin catalogs in one
    /// atomic pass when Remotes are renamed, keeping every row in place under
    /// the new name while dropping any in-flight request stamped with an old
    /// one.
    pub fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        renames.apply_origin(&mut self.current_workspace.0);
        self.origins = std::mem::take(&mut self.origins)
            .into_iter()
            .map(|(mut origin, mut listing)| {
                if renames.apply_origin(&mut origin) {
                    listing.pending_request = None;
                    listing.loading = false;
                    for session in &mut listing.sessions {
                        session.reference.origin = origin.clone();
                    }
                }
                (origin, listing)
            })
            .collect();
    }

    /// The Workspaces of `origin` this listing puts on offer: every one its
    /// Sessions there are rooted in, and the one this client works in where it
    /// is on that Server — which stands whether or not there is work in it yet,
    /// being where the reader's next Session will be.
    ///
    /// Each stands once. Deduplication is by path alone because both spellings
    /// that reach here are already the server's canonical reading: it roots a
    /// Session at one, and the client takes its own the same way, so two
    /// spellings of one directory never make two Workspaces.
    ///
    /// They come out in the order the listing keeps — newest work first — so a
    /// Workspace stands where its newest Session puts it and a surface wanting
    /// recency has that order already. One wanting another sorts what it
    /// derives. The Workspace this client works in, having no Session of its
    /// own to date it, comes last where the listing does not already name it.
    pub fn workspaces(&self, origin: &Origin) -> Vec<Workspace> {
        let mut workspaces = self.listed_workspaces(origin);
        let (current_origin, current) = &self.current_workspace;
        if current_origin == origin
            && !is_nowhere(current)
            && !workspaces.iter().any(|known| known.id == current.id)
        {
            workspaces.push(current.clone());
        }
        workspaces
    }

    /// Whether `origin`'s Server has answered for what this holds of it and is
    /// asked for nothing newer.
    pub(crate) fn is_answered(&self, origin: &Origin) -> bool {
        self.origins
            .get(origin)
            .is_some_and(|listing| listing.answered && listing.pending_request.is_none())
    }

    /// Why `origin`'s last listing failed, where it did.
    pub(crate) fn failure(&self, origin: &Origin) -> Option<&str> {
        self.origins.get(origin)?.error.as_deref()
    }

    /// Whether `origin`'s Server is being asked for its Sessions.
    pub(crate) fn is_asked(&self, origin: &Origin) -> bool {
        self.origins
            .get(origin)
            .is_some_and(|listing| listing.pending_request.is_some())
    }

    /// The Workspaces the Sessions this listing holds for `origin` are rooted
    /// in, each once, newest work first: what the Server's answers have said,
    /// short of the one this client works in.
    pub fn listed_workspaces(&self, origin: &Origin) -> Vec<Workspace> {
        shaman_protocol::distinct_workspaces(
            self.sessions_for(origin)
                .iter()
                .filter_map(|session| session.workspace()),
        )
    }

    pub fn contains(&self, reference: &SessionReference) -> bool {
        self.origins.get(&reference.origin).is_some_and(|origin| {
            origin
                .sessions
                .iter()
                .any(|summary| summary.reference() == reference)
        })
    }

    /// The Workspace this client runs in and the Server it is on, which is
    /// what a surface narrowing to "where I am" narrows to.
    pub fn current_workspace(&self) -> &(Origin, Workspace) {
        &self.current_workspace
    }

    /// The scope narrowed to [`Self::current_workspace`].
    pub fn current_workspace_scope(&self) -> ListingScope {
        let (origin, workspace) = self.current_workspace.clone();
        ListingScope::Workspace { origin, workspace }
    }

    /// Takes the Workspace this client has moved to, on `origin`. Nothing is
    /// asked of the server here: a surface that wants its listing to answer
    /// for the new Workspace asks for it.
    pub fn adopt_current_workspace(&mut self, origin: Origin, workspace: impl Into<Workspace>) {
        self.current_workspace = (origin, workspace.into());
    }

    /// Whether any of `origins` has a fresh listing outstanding.
    pub fn is_loading<'a>(&self, origins: impl IntoIterator<Item = &'a Origin>) -> bool {
        origins.into_iter().any(|origin| {
            self.origins
                .get(origin)
                .is_some_and(|listing| listing.loading)
        })
    }

    /// What the reader is to be told went wrong: a failure reported beside the
    /// rows, or else the first of `origins` whose listing failed.
    pub fn error<'a>(&'a self, origins: impl IntoIterator<Item = &'a Origin>) -> Option<&'a str> {
        self.reported.as_deref().or_else(|| {
            origins
                .into_iter()
                .find_map(|origin| self.origins.get(origin)?.error.as_deref())
        })
    }

    /// Reports a failure that did not come from a listing request — an
    /// attach the server refused, say — beside the Sessions on show.
    pub fn report_error(&mut self, error: String) {
        self.reported = Some(error);
    }

    /// Clears every failure held: the reader is being answered afresh.
    pub fn clear_error(&mut self) {
        self.reported = None;
        for origin in self.origins.values_mut() {
            origin.error = None;
        }
    }

    /// Whether this listing is still waiting for the reply to `request`. Any
    /// other reply is a straggler from a listing the reader has moved past.
    pub fn awaits(&self, request: &SessionListRequest) -> bool {
        self.origins
            .get(request.origin())
            .and_then(|origin| origin.pending_request.as_ref())
            == Some(request)
    }

    /// Whether `origin` currently has any listing request in flight.
    pub(crate) fn has_pending_request(&self, origin: &Origin) -> bool {
        self.origins
            .get(origin)
            .is_some_and(|origin| origin.pending_request.is_some())
    }

    fn awaited_origin_mut(&mut self, request: &SessionListRequest) -> Option<&mut OriginListing> {
        self.origins
            .get_mut(request.origin())
            .filter(|origin| origin.pending_request.as_ref() == Some(request))
    }

    fn origin_mut(&mut self, origin: Origin) -> &mut OriginListing {
        self.origins.entry(origin).or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use shaman_protocol::{
        ModelAvailability, Origin, Session, SessionId, SessionListItem, SessionReference,
        SessionStatus, SessionSummary, SessionTimestamp, UnreadableSessionSummary, Workspace,
    };

    use super::{SessionListScope, SessionListSurface, SessionListing};

    #[test]
    fn a_reply_to_a_superseded_request_is_dropped_and_the_current_one_lands() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let superseded = listing.refresh_origin(Origin::Local);
        let current = listing.refresh_origin(Origin::Local);

        assert!(
            !listing.load(&superseded, vec![summary("Stale", 3)]),
            "a reply to a superseded request is not the listing the reader asked for"
        );
        assert!(
            listing.sessions_for(&Origin::Local).is_empty(),
            "the stale reply landed"
        );
        assert!(listing.load(&current, vec![summary("Fresh", 3)]));
        assert_eq!(titles(&listing), vec!["Fresh"]);
        assert!(
            !listing.is_loading(&[Origin::Local]),
            "the reply ended the wait"
        );
    }

    #[test]
    fn each_origin_keeps_its_own_rows_and_reply_sequence() {
        let mut listing =
            SessionListing::new(SessionListSurface::SessionPicker, root().join("client"));
        let studio = Origin::Remote("studio".to_owned());
        let local = listing.refresh_origin(Origin::Local);
        let remote = listing.refresh_origin(studio.clone());

        assert!(listing.load(&remote, vec![summary("Remote", 2)]));
        assert!(listing.load(&local, vec![summary("Local", 1)]));

        for (origin, title) in [(studio, "Remote"), (Origin::Local, "Local")] {
            let rows = listing.sessions_for(&origin);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].title(), title);
            assert_eq!(rows[0].reference().origin, origin);
        }
    }

    #[test]
    fn a_listing_orders_its_sessions_most_recently_updated_first() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh_origin(Origin::Local);

        listing.load(
            &request,
            vec![
                summary("Older", 1),
                summary("Newest", 9),
                summary("Older", 5),
            ],
        );

        assert_eq!(titles(&listing), vec!["Newest", "Older", "Older"]);
    }

    #[test]
    fn a_failure_reports_against_the_request_it_answers() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let superseded = listing.refresh_origin(Origin::Local);
        let current = listing.refresh_origin(Origin::Local);

        assert!(!listing.fail(&superseded, "stale".to_owned()));
        assert!(listing.error(&[Origin::Local]).is_none());
        assert!(listing.fail(&current, "unreachable".to_owned()));
        assert_eq!(listing.error(&[Origin::Local]), Some("unreachable"));
        assert!(!listing.is_loading(&[Origin::Local]));
    }

    #[test]
    fn a_derived_title_and_icon_land_on_the_session_they_name() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh_origin(Origin::Local);
        listing.load(&request, vec![summary("Ask about tests", 1)]);
        let session_id = listing.sessions_for(&Origin::Local)[0].id();

        listing.retitle_origin(
            Origin::Local,
            session_id,
            "Testing".to_owned(),
            Some("md-bug".to_owned()),
            false,
        );

        assert_eq!(titles(&listing), vec!["Testing"]);
        assert_eq!(
            listing.sessions_for(&Origin::Local)[0].icon(),
            Some("md-bug")
        );
    }

    #[test]
    fn a_settle_lands_on_the_session_it_names_without_moving_the_order() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh_origin(Origin::Local);
        listing.load(&request, vec![summary("Newer", 2), summary("Set aside", 1)]);
        let session_id = listing.sessions_for(&Origin::Local)[1].id();

        listing.settle_origin(Origin::Local, session_id, Some(SessionTimestamp(9)));

        assert_eq!(titles(&listing), vec!["Newer", "Set aside"]);
        assert_eq!(
            listing.sessions_for(&Origin::Local)[1].settled_at(),
            Some(SessionTimestamp(9))
        );
        assert_eq!(listing.sessions_for(&Origin::Local)[0].settled_at(), None);

        listing.settle_origin(Origin::Local, session_id, None);

        assert_eq!(listing.sessions_for(&Origin::Local)[1].settled_at(), None);
    }

    #[test]
    fn a_working_change_lands_on_the_session_it_names_without_moving_the_order() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh_origin(Origin::Local);
        listing.load(&request, vec![summary("Newer", 2), summary("Working", 1)]);
        let session_id = listing.sessions_for(&Origin::Local)[1].id();

        listing.set_working_origin(Origin::Local, session_id, Some(SessionTimestamp(9)));

        assert_eq!(titles(&listing), vec!["Newer", "Working"]);
        assert_eq!(
            listing.sessions_for(&Origin::Local)[1].working_since(),
            Some(SessionTimestamp(9)),
            "the row the change names says its work is live"
        );
        assert_eq!(
            listing.sessions_for(&Origin::Local)[0].working_since(),
            None
        );

        listing.set_working_origin(Origin::Local, session_id, None);

        assert_eq!(
            listing.sessions_for(&Origin::Local)[1].working_since(),
            None,
            "and the turn settling clears the reading"
        );
    }

    #[test]
    fn a_deleted_session_leaves_the_listing() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh_origin(Origin::Local);
        listing.load(&request, vec![summary("Kept", 2), summary("Deleted", 1)]);
        let deleted = listing.sessions_for(&Origin::Local)[1].id();

        listing.remove_origin(Origin::Local, deleted);

        assert_eq!(titles(&listing), vec!["Kept"]);
        assert!(!listing.contains(&SessionReference::new(Origin::Local, deleted)));
    }

    #[test]
    fn a_catalog_reconciliation_keeps_only_the_sessions_it_names() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh_origin(Origin::Local);
        listing.load(&request, vec![summary("Kept", 2), summary("Gone", 1)]);
        let kept = listing.sessions_for(&Origin::Local)[0].id();

        listing.retain_origin(Origin::Local, &[kept]);

        assert_eq!(titles(&listing), vec!["Kept"]);
    }

    #[test]
    fn clearing_a_listing_drops_what_it_held_and_what_it_awaited() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh_origin(Origin::Local);
        listing.load(&request, vec![summary("Listed", 1)]);
        listing.fail(&request, "unreachable".to_owned());
        let in_flight = listing.refresh_origin(Origin::Local);

        listing.clear();

        assert!(listing.sessions_for(&Origin::Local).is_empty());
        assert!(listing.error(&[Origin::Local]).is_none());
        assert!(!listing.is_loading(&[Origin::Local]));
        let reopened = listing.refresh_origin(Origin::Local);
        assert!(
            !listing.load(&in_flight, vec![summary("Late", 1)]),
            "a pre-close reply cannot collide with the request made after reopening"
        );
        assert!(listing.load(&reopened, vec![summary("Reopened", 2)]));
        assert_eq!(titles(&listing), vec!["Reopened"]);
    }

    #[test]
    fn reopening_does_not_reuse_the_request_sequence_from_before_clear() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let before_close = listing.refresh_origin(Origin::Local);

        listing.clear();
        let after_reopen = listing.refresh_origin(Origin::Local);

        assert!(
            !listing.load(&before_close, vec![summary("Late", 1)]),
            "the old request ID is not valid again after reopening"
        );
        assert!(listing.load(&after_reopen, vec![summary("Current", 2)]));
    }

    #[test]
    fn an_origin_paired_again_does_not_reuse_its_old_request_sequence() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let remote = Origin::Remote("studio".to_owned());
        let stale = listing.refresh_origin(remote.clone());

        listing.remove_origin_catalog(&remote);
        let current = listing.refresh_origin(remote);

        assert!(
            !listing.load(&stale, vec![summary("Stale", 1)]),
            "a reply from before the origin left cannot validate again"
        );
        assert!(listing.load(&current, vec![summary("Current", 2)]));
        assert_eq!(
            listing.sessions_for(&Origin::Remote("studio".to_owned()))[0].title(),
            "Current"
        );
    }

    #[test]
    fn a_failure_of_its_own_stands_beside_the_sessions_already_listed() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh_origin(Origin::Local);
        listing.load(&request, vec![summary("Listed", 1)]);

        listing.report_error("the server refused the attach".to_owned());

        assert_eq!(
            listing.error(&[Origin::Local]),
            Some("the server refused the attach")
        );
        assert_eq!(
            titles(&listing),
            vec!["Listed"],
            "a failure of the reader's own making leaves the sessions on show"
        );

        listing.clear_error();

        assert!(listing.error(&[Origin::Local]).is_none());
        assert_eq!(titles(&listing), vec!["Listed"]);
    }

    #[test]
    fn the_workspaces_a_listing_derives_stand_newest_work_first_and_include_this_client_s_own() {
        let mut listing = SessionListing::scoped(
            SessionListSurface::Sidebar,
            root().join("here"),
            SessionListScope::AllWorkspaces,
        );
        let request = listing.refresh_origin(Origin::Local);

        listing.load(
            &request,
            vec![
                rooted("Older there", &root().join("there"), 2),
                rooted("Newest elsewhere", &root().join("elsewhere"), 9),
                rooted("Newer there", &root().join("there"), 7),
            ],
        );

        assert_eq!(
            listing
                .workspaces(&Origin::Local)
                .into_iter()
                .map(|workspace| workspace.path)
                .collect::<Vec<_>>(),
            vec![
                root().join("elsewhere"),
                root().join("there"),
                root().join("here"),
            ],
            "each workspace stands once, where its newest session puts it, and the one \
             this client works in stands whether or not any work is rooted there yet"
        );
    }

    #[test]
    fn a_workspace_this_client_works_in_and_has_worked_in_stands_once() {
        let mut listing = SessionListing::scoped(
            SessionListSurface::Sidebar,
            root().join("here"),
            SessionListScope::AllWorkspaces,
        );
        let request = listing.refresh_origin(Origin::Local);

        listing.load(&request, vec![rooted("Work here", &root().join("here"), 4)]);

        assert_eq!(
            listing
                .workspaces(&Origin::Local)
                .into_iter()
                .map(|workspace| workspace.path)
                .collect::<Vec<_>>(),
            vec![root().join("here")]
        );
    }

    /// A Session listed without a Workspace says nothing about where it was
    /// rooted, so it puts no Workspace on offer — there is no path a reader
    /// could be taken to.
    #[test]
    fn a_session_listed_without_a_workspace_puts_none_on_offer() {
        let mut listing = SessionListing::scoped(
            SessionListSurface::Sidebar,
            root().join("here"),
            SessionListScope::AllWorkspaces,
        );
        let request = listing.refresh_origin(Origin::Local);

        listing.load(
            &request,
            vec![SessionListItem::Unreadable(UnreadableSessionSummary {
                id: SessionId::new(),
                title: "Unreadable".to_owned(),
                created_at: SessionTimestamp(1),
                updated_at: SessionTimestamp(8),
                workspace: None,
            })],
        );

        assert_eq!(
            listing
                .workspaces(&Origin::Local)
                .into_iter()
                .map(|workspace| workspace.path)
                .collect::<Vec<_>>(),
            vec![root().join("here")]
        );
    }

    fn ids(listing: &SessionListing) -> Vec<SessionId> {
        listing
            .sessions_for(&Origin::Local)
            .iter()
            .map(|session| session.id())
            .collect()
    }

    #[test]
    fn a_catalog_event_moves_the_rows_of_its_own_origin_alone() {
        use shaman_protocol::{SessionDeleted, SessionSettlementChanged, SessionTitleChanged};

        use super::ListingChange;
        use crate::events::ManagedEvent;

        let mut listing = SessionListing::new(SessionListSurface::Sidebar, root().join("client"));
        let request = listing.refresh_origin(Origin::Local);
        let (kept, gone) = (summary("Kept", 2), summary("Gone", 1));
        let (kept_id, gone_id) = (kept.id(), gone.id());
        assert!(listing.load(&request, vec![kept, gone]));

        let retitle = ManagedEvent::SessionTitleChanged(SessionTitleChanged {
            session_id: kept_id,
            title: "Renamed".to_owned(),
            title_pending: false,
            icon: None,
        });
        // Another Origin's change names a Session of its own, whatever its id.
        let studio = Origin::Remote("studio".to_owned());
        listing.take_catalog_event(&studio, &retitle);
        assert_eq!(titles(&listing), ["Kept", "Gone"]);

        assert_eq!(
            listing.take_catalog_event(&Origin::Local, &retitle),
            ListingChange::Retitled
        );
        assert_eq!(titles(&listing), ["Renamed", "Gone"]);

        let settled = ManagedEvent::SessionSettlementChanged(SessionSettlementChanged {
            session_id: kept_id,
            settled_at: Some(SessionTimestamp(9)),
        });
        assert_eq!(
            listing.take_catalog_event(&Origin::Local, &settled),
            ListingChange::Revised
        );
        assert_eq!(
            listing
                .readable(&SessionReference::new(Origin::Local, kept_id))
                .and_then(|summary| summary.settled_at),
            Some(SessionTimestamp(9))
        );

        let deleted = ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: gone_id,
        });
        assert_eq!(
            listing.take_catalog_event(&Origin::Local, &deleted),
            ListingChange::Dropped
        );
        assert_eq!(ids(&listing), [kept_id]);

        assert_eq!(
            listing.take_catalog_event(&Origin::Local, &ManagedEvent::Connecting),
            ListingChange::Unmoved
        );
        assert_eq!(ids(&listing), [kept_id]);
    }

    fn titles(listing: &SessionListing) -> Vec<&str> {
        listing
            .sessions_for(&Origin::Local)
            .iter()
            .map(|session| session.title())
            .collect()
    }

    /// A listed Session rooted at the Workspace the caller names, which is
    /// what a listing spanning several Workspaces is made of.
    fn rooted(title: &str, workspace: &Path, updated_at: u64) -> SessionListItem {
        let SessionListItem::Readable(mut listed) = summary(title, updated_at) else {
            unreachable!("the fixture builds a readable session");
        };
        listed.session.workspace = Workspace::directory(workspace.to_owned());
        SessionListItem::Readable(listed)
    }

    #[test]
    fn a_successful_listing_clears_a_listing_error_but_keeps_a_reported_error() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::Sidebar, workspace);

        // A failed listing reports its error and marks a catch-up answer as moving the frame.
        let failed = listing.refresh_origin(Origin::Local);
        assert!(listing.fail(
            &failed,
            "Could not reach the server to load sessions".to_owned()
        ));
        assert_eq!(
            listing.error(&[Origin::Local]),
            Some("Could not reach the server to load sessions")
        );

        let catch_up = listing.catch_up_origin(Origin::Local);
        assert!(
            listing.would_move(&catch_up, &[]),
            "clearing a listing error moves the frame even when the listing is empty"
        );
        assert!(listing.load(&catch_up, vec![summary("Recovered", 2)]));
        assert!(
            listing.error(&[Origin::Local]).is_none(),
            "a successful load clears a prior listing error"
        );

        // A fresh refresh clears a prior listing error immediately while loading.
        let failed_again = listing.catch_up_origin(Origin::Local);
        listing.fail(&failed_again, "Could not load sessions".to_owned());
        assert_eq!(
            listing.error(&[Origin::Local]),
            Some("Could not load sessions")
        );
        let refreshed = listing.refresh_origin(Origin::Local);
        assert!(
            listing.error(&[Origin::Local]).is_none(),
            "starting a fresh listing clears the previous listing failure"
        );
        assert!(listing.load_authoritative(&refreshed, vec![summary("Fresh", 3)]));
        assert!(listing.error(&[Origin::Local]).is_none());

        // load_authoritative also clears a listing error after a catch-up failure.
        let failed_before_auth = listing.catch_up_origin(Origin::Local);
        listing.fail(&failed_before_auth, "Could not load sessions".to_owned());
        let authoritative = listing.catch_up_origin(Origin::Local);
        assert!(listing.load_authoritative(&authoritative, vec![summary("Authoritative", 4)]));
        assert!(listing.error(&[Origin::Local]).is_none());

        // A non-listing failure reported beside the rows survives a background refresh and load
        // (as when a picker refuses an attach and refreshes its list).
        listing.report_error("the server refused the attach".to_owned());
        let after_refusal = listing.refresh_origin(Origin::Local);
        assert_eq!(
            listing.error(&[Origin::Local]),
            Some("the server refused the attach")
        );
        assert!(listing.load(&after_refusal, vec![summary("Still listed", 5)]));
        assert_eq!(
            listing.error(&[Origin::Local]),
            Some("the server refused the attach")
        );
    }

    fn summary(title: &str, updated_at: u64) -> SessionListItem {
        SessionListItem::Readable(Box::new(SessionSummary {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            checkout_state: None,
            session: Session {
                pending_move: None,
                checkout: None,
                context_fill: None,
                prompt_cache: None,
                id: SessionId::new(),
                execution_directory: shaman_protocol::ExecutionDirectory {
                    path: root().join("workspace"),
                },
                workspace: Workspace::directory(root().join("workspace")),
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
            updated_at: SessionTimestamp(updated_at),
        }))
    }

    fn root() -> PathBuf {
        Path::new(if cfg!(windows) { r"C:\" } else { "/" }).to_owned()
    }
}
