//! Shared Session listing: the request sequencing, stale-reply dropping,
//! Workspace scope, and catalog reconciliation that every surface listing
//! Sessions needs, held in one place so no surface reimplements them.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    ops::Deref,
};

use shaman_protocol::{
    Outlook, Remote, RemoteStatus, SessionId, SessionListItem, SessionReference,
    SessionStandingInputs, SessionSummary, SessionTimestamp, StandingReading, Workspace,
};

use crate::events::ManagedEvent;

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

    /// Widens this scope to every Workspace, or narrows it back to the one
    /// the client runs in — the flip a reader makes when a listing scoped to
    /// where they stand is too narrow, or too wide, for what they are after.
    #[cfg(test)]
    fn toggled(&self, current_workspace: &Workspace) -> Self {
        match self {
            Self::CurrentWorkspace(_) => Self::AllWorkspaces,
            Self::AllWorkspaces => Self::CurrentWorkspace(current_workspace.to_owned()),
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
    outlook: Outlook,
    scope: SessionListScope,
}

impl SessionListRequest {
    fn new(
        surface: SessionListSurface,
        id: u64,
        outlook: Outlook,
        scope: SessionListScope,
    ) -> Self {
        Self {
            surface,
            id,
            outlook,
            scope,
        }
    }

    pub fn scope(&self) -> &SessionListScope {
        &self.scope
    }

    pub fn surface(&self) -> SessionListSurface {
        self.surface
    }

    pub fn outlook(&self) -> &Outlook {
        &self.outlook
    }
}

/// One surface's request for the local Server's paired Remotes, used before
/// an Everywhere listing can ask each resulting Origin for its Sessions.
/// The surface is part of the identity because the Sidebar and Session picker
/// own independent scope and request sequences.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EverywhereListRequest {
    surface: SessionListSurface,
    id: u64,
}

impl EverywhereListRequest {
    /// The `id`th request `surface` made, which supersedes its earlier ones.
    pub const fn new(surface: SessionListSurface, id: u64) -> Self {
        Self { surface, id }
    }

    pub fn surface(self) -> SessionListSurface {
        self.surface
    }

    /// Which of `surface`'s requests this is.
    pub const fn id(self) -> u64 {
        self.id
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
    outlook: Outlook,
    /// The Workspace `CurrentWorkspace` scope means, kept so narrowing back to
    /// it needs nothing from the caller.
    current_workspace: Workspace,
    scope: SessionListScope,
    origins: HashMap<Outlook, OriginListing>,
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
    fn new(origin: Outlook, item: SessionListItem) -> Self {
        let reference = SessionReference::new(origin, item.id());
        Self { reference, item }
    }

    fn stamp_all(origin: &Outlook, sessions: Vec<SessionListItem>) -> Vec<Self> {
        sessions
            .into_iter()
            .map(|session| Self::new(origin.clone(), session))
            .collect()
    }

    pub fn reference(&self) -> &SessionReference {
        &self.reference
    }
}

impl Deref for ListedSession {
    type Target = SessionListItem;

    fn deref(&self) -> &Self::Target {
        &self.item
    }
}

/// One row a surface listing Sessions presents: the Session it stands for,
/// and the Subsessions it carries while the reader has them hidden
/// (`sidekick.hideSubsessions`).
///
/// A hidden Subsession is not gone from the listing: its Sidekick's row
/// stands for it, which is how the row comes to carry its Standing and the
/// open Session's highlight, and the Sidekick's Session is the way into it.
/// Which Sessions a row speaks for is read here once, so every surface that
/// lists Sessions reads a row the same way.
#[derive(Clone, Debug)]
pub struct PresentedSession<'a> {
    session: &'a ListedSession,
    /// Whether the row speaks for its own Session where it is drawn. Only a
    /// row kept for the Subsessions it hides there does not, its own Session
    /// being rooted elsewhere, or living on another Server than the one in
    /// view.
    speaks_for_itself: bool,
    subsessions: Vec<&'a ListedSession>,
}

impl<'a> PresentedSession<'a> {
    /// The Session this row stands for in its own right, which is the one
    /// opening the row opens.
    pub const fn session(&self) -> &'a ListedSession {
        self.session
    }

    /// The Subsessions this row hides and carries where it is drawn, which
    /// only a Sidekick's Session ever has and only while the reader hides
    /// them.
    pub fn subsessions(&self) -> &[&'a ListedSession] {
        &self.subsessions
    }

    /// Whether the row speaks for its own Session where it is drawn, rather
    /// than standing there only for the Subsessions it hides.
    pub const fn speaks_for_itself(&self) -> bool {
        self.speaks_for_itself
    }

    /// Whether this row answers for `reference`: its own Session, or a
    /// Subsession it hides where it is drawn.
    pub fn stands_for(&self, reference: &SessionReference) -> bool {
        self.session.reference() == reference
            || self
                .subsessions
                .iter()
                .any(|subsession| subsession.reference() == reference)
    }

    /// The Sessions whose Standing this row presents: its own where it speaks
    /// for itself, and every Subsession it carries, settled or not — hidden, a
    /// Subsession has no row of its own to say anything on, and what it owes
    /// must never be out of sight.
    pub fn speaking(&self) -> impl Iterator<Item = &'a ListedSession> + '_ {
        self.speaks_for_itself
            .then_some(self.session)
            .into_iter()
            .chain(self.subsessions.iter().copied())
    }

    /// The one reading this row presents: whatever holds of a Session it
    /// speaks for, by the precedence every Standing is read by. The open
    /// Session reads as Viewed, as opening it reports it Viewed — and only
    /// that one: opening a Sidekick's Session views none of the Subsessions
    /// its row carries, while opening one of them clears its outcome here.
    pub fn reading(&self, open: Option<&SessionReference>) -> StandingReading {
        self.speaking()
            .map(|session| {
                let reading = StandingReading::of(session);
                if open == Some(session.reference()) {
                    reading.viewed()
                } else {
                    reading
                }
            })
            .fold(StandingReading::default(), StandingReading::alongside)
    }

    /// Whether a Subsession this row carries has something to say — work, a
    /// Watch, an owed Intervention, or an outcome no Client has Viewed — which
    /// holds the row among the active however its own Session settled.
    pub fn carries_standing(&self) -> bool {
        self.subsessions
            .iter()
            .any(|subsession| subsession.standing().is_some())
    }

    /// This row as a listing narrowed to the Sessions `holds` keeps draws it:
    /// carrying only the Subsessions rooted there, speaking for its own
    /// Session only where that is rooted there too, and gone where it would
    /// stand for nothing. A Sidekick's Session is rooted in the Sidekick
    /// Workspace, so narrowing anywhere else keeps its row for the
    /// Subsessions it hides there — their one way in and the one place their
    /// Standing shows.
    pub fn narrowed(mut self, holds: impl Fn(&SessionListItem) -> bool) -> Option<Self> {
        self.speaks_for_itself &= holds(self.session);
        self.subsessions.retain(|subsession| holds(subsession));
        (self.speaks_for_itself || !self.subsessions.is_empty()).then_some(self)
    }
}

impl<'a> PresentedSession<'a> {
    const fn alone(session: &'a ListedSession) -> Self {
        Self {
            session,
            speaks_for_itself: true,
            subsessions: Vec::new(),
        }
    }

    /// The row an owner's Session stands as in view only for the Subsessions
    /// it hides there, speaking for none of its own.
    const fn standing_in(session: &'a ListedSession) -> Self {
        Self {
            session,
            speaks_for_itself: false,
            subsessions: Vec::new(),
        }
    }
}

impl Deref for PresentedSession<'_> {
    type Target = ListedSession;

    fn deref(&self) -> &Self::Target {
        self.session
    }
}

/// The rows `sessions` present, in the order they came: every Session its own
/// row, except — while `hide_subsessions` holds — a Subsession whose
/// Sidekick's Session is among them, which that Session's row carries
/// instead.
///
/// A Subsession is hidden only where something leads to it. Its Sidekick's
/// Session is looked for on the Subsession's own Origin, since a Session's
/// identity means nothing on another, and must be one the reader can open;
/// a Subsession whose Sidekick's Session is gone, or unreadable, is listed
/// as any other Session is. So a surface hiding Subsessions must hold the
/// whole of each Origin it lists, or it would take a Sidekick's Session
/// narrowed out of sight for one that no longer exists. Only a Session's
/// being begun by a Sidekick hides it: one a Sidekick merely acted on is
/// never hidden. No Sidekick works in a Sidekick Workspace, so the Session a
/// row carries Subsessions for is never itself hidden.
///
/// A Subsession this client's own Server's Sidekick began on a Remote names
/// no Sidekick there, only the Peer it came from; its Sidekick's Session,
/// listed among this client's own Server's, names it among the Sessions it
/// began on Remotes, and so carries it wherever both are held: listed
/// together under Everywhere, or — under that Remote's own Outlook — among
/// `owners`, this client's own Server's Sessions held beside the Sessions in
/// view. An owner's row stands in view only for the Subsessions it hides
/// there, carrying their Standing and none of its own, and opening it opens
/// the Sidekick's Session on its own Server. One a Sidekick on any other
/// Server began stays listed, as nothing here leads to it.
///
/// What a Remote that does not answer — one `reachable` denies — last said is
/// not current, so a Subsession of it is never carried by a row of another
/// Server, which would give that Standing as current: it stands as its
/// Remote's other rows do, marked as that Remote's.
pub fn present<'a>(
    sessions: impl IntoIterator<Item = &'a ListedSession>,
    owners: impl IntoIterator<Item = &'a ListedSession>,
    hide_subsessions: bool,
    reachable: impl Fn(&Outlook) -> bool,
) -> Vec<PresentedSession<'a>> {
    let sessions = sessions.into_iter().collect::<Vec<_>>();
    let owners = if hide_subsessions {
        owners
            .into_iter()
            .filter(|owner| owner.reference().origin == Outlook::Local)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let sidekicks = if hide_subsessions {
        sessions
            .iter()
            .chain(&owners)
            .filter(|session| session.readable().is_some())
            .map(|session| session.reference())
            .collect::<HashSet<_>>()
    } else {
        HashSet::new()
    };
    let began_on_remotes = if hide_subsessions {
        sessions
            .iter()
            .chain(&owners)
            .filter(|session| session.reference().origin == Outlook::Local)
            .filter_map(|session| Some((session.reference(), session.readable()?)))
            .flat_map(|(sidekick, summary)| {
                summary.remote_subsessions.iter().map(move |began| {
                    (
                        SessionReference::new(
                            Outlook::Remote(began.origin.clone()),
                            began.session_id,
                        ),
                        sidekick,
                    )
                })
            })
            .collect::<HashMap<_, _>>()
    } else {
        HashMap::new()
    };
    let sidekick_of = |session: &ListedSession| {
        let summary = session.readable()?;
        let origin = &session.reference().origin;
        let sidekick = match summary.session.sidekick() {
            Some(sidekick) => SessionReference::new(origin.clone(), sidekick),
            None => {
                matches!(
                    summary.session.begun_by,
                    Some(shaman_protocol::Author::PeerSidekick { .. })
                )
                .then_some(())?;
                (*began_on_remotes.get(session.reference())?).clone()
            }
        };
        let current = sidekick.origin == *origin || reachable(origin);
        (current && sidekicks.contains(&sidekick)).then_some(sidekick)
    };
    let mut rows = Vec::<PresentedSession<'a>>::with_capacity(sessions.len());
    let mut hidden = Vec::new();
    for session in sessions.iter().copied() {
        match sidekick_of(session) {
            Some(sidekick) => hidden.push((sidekick, session)),
            None => rows.push(PresentedSession::alone(session)),
        }
    }
    for (sidekick, subsession) in hidden {
        if let Some(row) = rows.iter_mut().find(|row| row.reference() == &sidekick) {
            row.subsessions.push(subsession);
            continue;
        }
        match owners.iter().find(|owner| owner.reference() == &sidekick) {
            Some(owner) => {
                let mut row = PresentedSession::standing_in(owner);
                row.subsessions.push(subsession);
                rows.push(row);
            }
            // Unreachable while no Sidekick's Session is a Subsession; listed
            // rather than lost should that ever stop holding.
            None => rows.push(PresentedSession::alone(subsession)),
        }
    }
    rows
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

/// Where a listed Session works, read as its own Origin's resolution would
/// have answered for that place: its Workspace, its directory, and the
/// Worktree it stands in with the reading the listing carried for it. A row is
/// all a Client has of an Origin it is turning toward to open one, so the
/// Landing there is furnished from it until that Origin says otherwise.
pub fn listed_context(summary: &SessionSummary) -> shaman_protocol::ResolvedWorkspace {
    shaman_protocol::ResolvedWorkspace {
        execution_status: shaman_protocol::ExecutionDirectoryStatus::Available,
        workspace: summary.session.workspace.clone(),
        execution_directory: Some(summary.session.execution_directory.clone()),
        checkout: summary.session.checkout.clone(),
        checkouts: summary.checkout_state.iter().cloned().collect(),
    }
}

/// Why an Origin's listing currently holds a complaint: either a listing
/// request itself failed (which clears as soon as a fresh listing starts or
/// lands for that Origin), or a surface reported a non-listing refusal beside
/// the rows on show (such as a refused attach or deletion, which survives a
/// background listing refresh until the surface clears it or a listing fails).
#[derive(Clone, Debug, Eq, PartialEq)]
enum OriginError {
    Listing(String),
    Reported(String),
}

impl OriginError {
    fn as_str(&self) -> &str {
        match self {
            Self::Listing(message) | Self::Reported(message) => message,
        }
    }

    fn is_listing(&self) -> bool {
        matches!(self, Self::Listing(_))
    }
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
    /// working when Outlook is turned elsewhere.
    working_overrides: HashMap<SessionId, bool>,
    loading: bool,
    error: Option<OriginError>,
}

/// The Origins an Everywhere surface asks, preserving the local Server first
/// and the durable Remote order after it. Ended Pairings cannot answer and do
/// not participate; an unavailable one may recover and remains included, and
/// so does one too far apart from this Server to speak with when last asked,
/// whose Pairing stands for an update to heal: asking it is what finds it
/// healed.
pub fn everywhere_origins(remotes: Vec<Remote>) -> Vec<Outlook> {
    let mut origins = vec![Outlook::Local];
    origins.extend(remotes.into_iter().filter_map(|remote| {
        (remote.status != RemoteStatus::Revoked).then_some(Outlook::Remote(remote.name))
    }));
    origins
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
            outlook: Outlook::Local,
            scope,
            current_workspace: current_workspace.into(),
            origins: HashMap::new(),
        }
    }

    /// Asks the server for the Sessions in scope, dropping what this listing
    /// holds: what it held answered a question the reader has moved past. The
    /// caller hands the returned request to the runtime and back to `load` or
    /// `fail` when the answer arrives.
    pub fn refresh(&mut self) -> SessionListRequest {
        self.refresh_origin(self.outlook.clone())
    }

    /// Asks one named Origin for its Sessions, leaving every other Origin's
    /// request conversation and rows alone. Any prior failure of this Origin's
    /// own listing goes with the fresh ask, while a failure reported beside
    /// the rows (such as a refused attach) stays on show through the refresh.
    fn refresh_origin(&mut self, outlook: Outlook) -> SessionListRequest {
        let request = self.catch_up_origin(outlook);
        let origin = self.origin_mut(request.outlook().clone());
        origin.sessions.clear();
        origin.loading = true;
        if origin.error.as_ref().is_some_and(OriginError::is_listing) {
            origin.error = None;
        }
        request
    }

    /// Asks again without dropping what this listing holds, which is how a
    /// surface already on screen catches up with a catalog another client
    /// moved: the rows the reader is reading stand until the answer arrives,
    /// and the answer replaces them whole. Numbering the request is what
    /// supersedes whatever this listing was waiting for before.
    /// Asks one named Origin again without disturbing rows held for any
    /// Origin, including the one being refreshed.
    pub fn catch_up_origin(&mut self, outlook: Outlook) -> SessionListRequest {
        let surface = self.surface;
        let scope = self.scope.clone();
        let origin = self.origin_mut(outlook.clone());
        origin.request_sequence = origin.request_sequence.wrapping_add(1);
        let request = SessionListRequest::new(surface, origin.request_sequence, outlook, scope);
        origin.pending_request = Some(request.clone());
        request
    }

    /// Asks one named Origin again as the reader turns back toward it. The
    /// rows held from their last visit are still that Origin's own answer, so
    /// they stand until the reply replaces them whole rather than blanking a
    /// column that was already true. An Origin holding nothing says it is
    /// loading, as a first visit should.
    pub fn revisit_origin(&mut self, outlook: Outlook) -> SessionListRequest {
        let request = self.catch_up_origin(outlook);
        let origin = self.origin_mut(request.outlook().clone());
        origin.loading = origin.sessions.is_empty();
        request
    }

    /// Starts one fresh listing conversation per Origin. The caller dispatches
    /// the returned requests independently, so a slow Server cannot hold up or
    /// invalidate any other Server's answer.
    pub fn refresh_origins(&mut self, origins: &[Outlook]) -> Vec<SessionListRequest> {
        origins
            .iter()
            .cloned()
            .map(|origin| self.refresh_origin(origin))
            .collect()
    }

    /// Widens the listing to every Workspace, or narrows it back to this
    /// client's own, and asks again. A failure the previous scope reported
    /// goes with it, because the reader is no longer looking at that listing.
    #[cfg(test)]
    fn toggle_scope(&mut self) -> SessionListRequest {
        self.scope = self.scope.toggled(&self.current_workspace);
        self.clear_error();
        self.refresh()
    }

    /// Moves to an explicitly chosen server listing scope and asks the
    /// Outlook again. Surfaces with more than two presentation scopes use
    /// this instead of the listing's two-state convenience toggle.
    pub fn refresh_in(&mut self, scope: SessionListScope) -> SessionListRequest {
        self.scope = scope;
        self.refresh()
    }

    /// Changes the server scope without beginning a listing conversation.
    /// Everywhere surfaces use this while paired-Remote discovery is the
    /// first request still in flight.
    pub fn adopt_scope(&mut self, scope: SessionListScope) {
        self.scope = scope;
    }

    /// Takes a listing the server answered with, stamping every row with the
    /// request's Outlook and keeping the most recently updated Session first.
    /// Reports whether the accepted reply belongs to the Origin on show — a
    /// caller with selection of its own reads that to know whether the rows
    /// beneath it moved.
    pub fn load(
        &mut self,
        request: &SessionListRequest,
        mut sessions: Vec<SessionListItem>,
    ) -> bool {
        let is_current = request.outlook() == &self.outlook;
        let Some(origin) = self.awaited_origin_mut(request) else {
            return false;
        };
        Self::preserve_newer_availability(&origin.sessions, &mut sessions);
        Self::order(&mut sessions);
        origin.sessions = ListedSession::stamp_all(request.outlook(), sessions);
        origin.working_overrides.clear();
        origin.loading = false;
        if origin.error.as_ref().is_some_and(OriginError::is_listing) {
            origin.error = None;
        }
        origin.pending_request = None;
        is_current
    }

    /// Takes a fresh listing after an Origin outage (Server restart, reattach,
    /// or Remote recovery) as the whole truth, without merging pre-outage
    /// pending-intervention revisions that may not survive a Server stop.
    pub(crate) fn load_authoritative(
        &mut self,
        request: &SessionListRequest,
        mut sessions: Vec<SessionListItem>,
    ) -> bool {
        let is_current = request.outlook() == &self.outlook;
        let Some(origin) = self.awaited_origin_mut(request) else {
            return false;
        };
        Self::order(&mut sessions);
        origin.sessions = ListedSession::stamp_all(request.outlook(), sessions);
        origin.working_overrides.clear();
        origin.loading = false;
        if origin.error.as_ref().is_some_and(OriginError::is_listing) {
            origin.error = None;
        }
        origin.pending_request = None;
        is_current
    }

    /// Whether a reply the server sent would move anything this listing holds.
    /// A catch-up after a change the client had already taken in place is
    /// answered with the listing already drawn, and an idle TUI must not pay a
    /// frame for that (ADR 0007) — nor for a straggler, which lands nowhere.
    pub fn would_move(&self, request: &SessionListRequest, sessions: &[SessionListItem]) -> bool {
        if !self.awaits(request) {
            return false;
        }
        if request.outlook() != &self.outlook {
            return false;
        }
        self.would_move_origin(request, sessions)
    }

    /// The same movement reading for a surface currently drawing more than
    /// one Origin at once.
    pub fn would_move_across(
        &self,
        request: &SessionListRequest,
        sessions: &[SessionListItem],
    ) -> bool {
        self.awaits(request) && self.would_move_origin(request, sessions)
    }

    fn would_move_origin(
        &self,
        request: &SessionListRequest,
        sessions: &[SessionListItem],
    ) -> bool {
        let origin = self.origins.get(request.outlook());
        // A listing still on its way, or one whose own request failed, says so
        // on screen, so the answer moves the frame whatever Sessions it
        // carries.
        if origin.is_some_and(|origin| {
            origin.loading || origin.error.as_ref().is_some_and(OriginError::is_listing)
        }) {
            return true;
        }
        let mut arriving = sessions.to_vec();
        if let Some(origin) = origin {
            Self::preserve_newer_availability(&origin.sessions, &mut arriving);
        }
        Self::order(&mut arriving);
        let arriving = ListedSession::stamp_all(request.outlook(), arriving);
        origin.is_none_or(|origin| arriving != origin.sessions)
    }

    /// The one order a listing keeps: the most recently updated Session first.
    /// It is stable, so two Sessions last updated at the same moment keep the
    /// order the server listed them in — and a reply carrying what the listing
    /// already holds is recognised as the same listing rather than a new one.
    fn order(sessions: &mut [SessionListItem]) {
        sessions.sort_by_key(|summary| Reverse(summary.updated_at()));
    }

    /// Takes the server's refusal of a listing, reporting whether it answered
    /// the request for the Origin on show.
    pub fn fail(&mut self, request: &SessionListRequest, error: String) -> bool {
        let is_current = request.outlook() == &self.outlook;
        let Some(origin) = self.awaited_origin_mut(request) else {
            return false;
        };
        origin.loading = false;
        origin.error = Some(OriginError::Listing(error));
        origin.pending_request = None;
        is_current
    }

    /// Drops every Origin's rows, result, and pending request, so a surface
    /// closing over it leaves no reply to land behind its back. Request
    /// sequences survive: reopening must never make a pre-close request valid
    /// again.
    pub fn clear(&mut self) {
        for origin in self.origins.values_mut() {
            origin.sessions.clear();
            origin.working_overrides.clear();
            origin.loading = false;
            origin.error = None;
            origin.pending_request = None;
        }
    }

    fn retitle_origin(
        &mut self,
        outlook: Outlook,
        session_id: SessionId,
        title: String,
        icon: Option<String>,
        title_pending: bool,
    ) {
        if let Some(summary) = self.readable_mut(&outlook, session_id) {
            summary.title = title;
            summary.icon = icon;
            summary.title_pending = title_pending;
        }
    }

    fn set_title_pending_origin(
        &mut self,
        outlook: Outlook,
        session_id: SessionId,
        title_pending: bool,
    ) {
        if let Some(summary) = self.readable_mut(&outlook, session_id) {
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
        outlook: Outlook,
        workspace_id: &shaman_protocol::WorkspaceId,
        icon: Option<String>,
    ) {
        if outlook == self.outlook && &self.current_workspace.id == workspace_id {
            self.current_workspace.icon = icon.clone();
        }
        for session in &mut self.origin_mut(outlook).sessions {
            if let SessionListItem::Readable(summary) = &mut session.item
                && &summary.session.workspace.id == workspace_id
            {
                summary.session.workspace.icon = icon.clone();
            }
        }
    }

    fn settle_origin(
        &mut self,
        outlook: Outlook,
        session_id: SessionId,
        settled_at: Option<SessionTimestamp>,
    ) {
        if let Some(summary) = self.readable_mut(&outlook, session_id) {
            summary.settled_at = settled_at;
        }
    }

    /// Records the Sessions a Sidekick's Session the server names began on
    /// its Remotes, which a reader hiding Subsessions reads to carry each in
    /// that Session's row.
    fn set_remote_subsessions_origin(
        &mut self,
        outlook: Outlook,
        session_id: SessionId,
        remote_subsessions: Vec<shaman_protocol::RemoteSession>,
    ) {
        if let Some(summary) = self.readable_mut(&outlook, session_id) {
            summary.remote_subsessions = remote_subsessions;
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
        outlook: Outlook,
        session_id: SessionId,
        working_since: Option<SessionTimestamp>,
    ) {
        let origin = self.origin_mut(outlook);
        if let Some(summary) =
            origin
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
            origin.working_overrides.remove(&session_id);
        } else if working_since.is_some() {
            origin.working_overrides.insert(session_id, true);
        } else {
            origin.working_overrides.remove(&session_id);
        }
    }

    /// Takes a Session beginning or ending Monitoring into the listing in
    /// hand. Like a Working change it moves nothing in the order this listing
    /// keeps, and unlike one it never moves when the Session was last active.
    fn set_monitoring_origin(
        &mut self,
        outlook: Outlook,
        session_id: SessionId,
        monitoring_since: Option<SessionTimestamp>,
    ) {
        if let Some(summary) = self.readable_mut(&outlook, session_id) {
            summary.session.monitoring_since = monitoring_since;
        }
    }

    /// Replaces the server facts from which this Session's Standing is read.
    /// The catalog carries them whole so a row already drawn can change its
    /// Rail and right slot before the catch-up listing arrives.
    fn set_standing_inputs_origin(
        &mut self,
        outlook: Outlook,
        session_id: SessionId,
        mut standing_inputs: SessionStandingInputs,
    ) {
        if let Some(summary) = self.readable_mut(&outlook, session_id) {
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
    pub fn take_catalog_event(&mut self, origin: &Outlook, event: &ManagedEvent) -> ListingChange {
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
            ManagedEvent::SessionRemoteSubsessionsChanged(changed) => {
                self.set_remote_subsessions_origin(
                    origin,
                    changed.session_id,
                    changed.remote_subsessions.clone(),
                );
                ListingChange::Revised
            }
            ManagedEvent::WorkspaceIconChanged(changed) => {
                self.set_workspace_icon_origin(origin, &changed.workspace_id, changed.icon.clone());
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
        outlook: &Outlook,
        session_id: SessionId,
    ) -> Option<&mut SessionSummary> {
        self.origin_mut(outlook.clone())
            .sessions
            .iter_mut()
            .find_map(|session| match &mut session.item {
                SessionListItem::Readable(summary) if summary.session.id == session_id => {
                    Some(summary.as_mut())
                }
                _ => None,
            })
    }

    fn remove_origin(&mut self, outlook: Outlook, session_id: SessionId) {
        let origin = self.origin_mut(outlook);
        origin.sessions.retain(|summary| summary.id() != session_id);
        origin.working_overrides.remove(&session_id);
    }

    fn retain_origin(&mut self, outlook: Outlook, session_ids: &[SessionId]) {
        let origin = self.origin_mut(outlook);
        origin
            .sessions
            .retain(|summary| session_ids.contains(&summary.id()));
        origin
            .working_overrides
            .retain(|session_id, _| session_ids.contains(session_id));
    }

    /// Records working-state changes from `origin`'s lifecycle stream without
    /// mutating `origin.sessions`, so a surface's own `take_catalog_event`
    /// still observes pre-event rows when relocating focus.
    pub(crate) fn note_working_event(&mut self, origin: &Outlook, event: &ManagedEvent) {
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
    pub fn working_session_ids(&self, origin: &Outlook) -> HashSet<SessionId> {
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
    pub(crate) fn clear_working(&mut self, origin: &Outlook) {
        if let Some(origin) = self.origins.get_mut(origin) {
            origin.working_overrides.clear();
            for listed in &mut origin.sessions {
                if let SessionListItem::Readable(summary) = &mut listed.item {
                    summary.session.working_since = None;
                }
            }
        }
    }

    pub fn sessions(&self) -> &[ListedSession] {
        self.current_origin()
            .map_or(&[], |origin| origin.sessions.as_slice())
    }

    /// Rows held for `origin`, regardless of which Origin the listing is
    /// currently turned toward.
    pub fn sessions_for(&self, origin: &Outlook) -> &[ListedSession] {
        self.origins
            .get(origin)
            .map_or(&[], |listing| listing.sessions.as_slice())
    }

    /// Rows held for the named Origins, in Origin order. Surfaces merging
    /// these rows impose their own shelf order afterwards.
    pub fn sessions_across(&self, origins: &[Outlook]) -> Vec<&ListedSession> {
        origins
            .iter()
            .filter_map(|origin| self.origins.get(origin))
            .flat_map(|origin| origin.sessions.iter())
            .collect()
    }

    /// Forgets the rows and in-flight reply validity of Origins no longer in a
    /// merged listing, while retaining their monotonically increasing request
    /// sequence. A Remote can leave and later rejoin discovery; its next ask
    /// must not reuse an id that a delayed reply from its previous membership
    /// still carries.
    pub fn retain_origins(&mut self, origins: &[Outlook]) {
        for (outlook, origin) in &mut self.origins {
            if origins.contains(outlook) {
                continue;
            }
            origin.pending_request = None;
            origin.sessions.clear();
            origin.working_overrides.clear();
            origin.loading = false;
            origin.error = None;
        }
    }

    /// Forgets one Origin's rows and any request still in flight for it.
    pub(crate) fn remove_origin_catalog(&mut self, outlook: &Outlook) {
        self.origins.remove(outlook);
    }

    /// Re-keys the listing's Outlook and cached Origin catalogs in one atomic
    /// pass when Remotes are renamed, keeping every row in place under the new
    /// name while dropping any in-flight request stamped with an old one.
    pub fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        renames.apply_origin(&mut self.outlook);
        self.origins = std::mem::take(&mut self.origins)
            .into_iter()
            .map(|(mut outlook, mut origin)| {
                if renames.apply_origin(&mut outlook) {
                    origin.pending_request = None;
                    origin.loading = false;
                    for session in &mut origin.sessions {
                        session.reference.origin = outlook.clone();
                    }
                }
                (outlook, origin)
            })
            .collect();
    }

    /// The Workspaces this listing puts on offer: every one its Sessions are
    /// rooted in, and the one this client works in — which stands whether or
    /// not there is work in it yet, being where the reader's next Session
    /// will be.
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
    pub fn workspaces(&self) -> Vec<Workspace> {
        let mut workspaces = self.listed_workspaces();
        if !workspaces
            .iter()
            .any(|known| known.id == self.current_workspace.id)
        {
            workspaces.push(self.current_workspace.clone());
        }
        workspaces
    }

    /// The Workspaces the Sessions this listing holds for the Origin in view
    /// are rooted in, each once, newest work first: what the Server's answers
    /// have said, short of the one this client works in.
    pub fn listed_workspaces(&self) -> Vec<Workspace> {
        shaman_protocol::distinct_workspaces(
            self.sessions()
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

    #[cfg(test)]
    fn scope(&self) -> &SessionListScope {
        &self.scope
    }

    pub fn outlook(&self) -> &Outlook {
        &self.outlook
    }

    /// The Workspace this client runs in, which is what `CurrentWorkspace`
    /// scope means and what a surface narrowing to "where I am" narrows to.
    pub fn current_workspace(&self) -> &Workspace {
        &self.current_workspace
    }

    /// Takes the Workspace this client has moved to. A listing narrowed to the
    /// one it was made for follows the reader across, so "where I am" goes on
    /// meaning where they are; one asking for every Workspace is already asking
    /// for the new one and is left alone. Nothing is asked of the server here:
    /// a surface that wants its listing to answer for the new Workspace asks
    /// for it.
    pub fn adopt_current_workspace(&mut self, workspace: impl Into<Workspace>) {
        let workspace = workspace.into();
        if matches!(self.scope, SessionListScope::CurrentWorkspace(_)) {
            self.scope = SessionListScope::CurrentWorkspace(workspace.clone());
        }
        self.current_workspace = workspace;
    }

    /// Turns this listing toward another Origin. Its rows and request state
    /// become the ones the surface reads; every other Origin's state remains
    /// held separately and no reply can cross between them.
    pub fn adopt_outlook(&mut self, outlook: Outlook) {
        self.outlook = outlook;
    }

    pub fn is_loading(&self) -> bool {
        self.current_origin().is_some_and(|origin| origin.loading)
    }

    pub fn is_loading_across(&self, origins: &[Outlook]) -> bool {
        origins.iter().any(|origin| {
            self.origins
                .get(origin)
                .is_some_and(|listing| listing.loading)
        })
    }

    pub fn error(&self) -> Option<&str> {
        self.current_origin()
            .and_then(|origin| origin.error.as_ref().map(OriginError::as_str))
    }

    pub fn error_across(&self, origins: &[Outlook]) -> Option<&str> {
        origins.iter().find_map(|origin| {
            self.origins
                .get(origin)
                .and_then(|listing| listing.error.as_ref().map(OriginError::as_str))
        })
    }

    /// Reports a failure that did not come from a listing request — an
    /// attach the server refused, say — beside the Sessions on show.
    pub fn report_error(&mut self, error: String) {
        self.current_origin_mut().error = Some(OriginError::Reported(error));
    }

    /// Reports a failure of listing discovery itself (such as Everywhere's
    /// paired-Remote read), which clears as soon as a fresh listing starts or
    /// lands.
    pub fn report_listing_error(&mut self, error: String) {
        self.current_origin_mut().error = Some(OriginError::Listing(error));
    }

    /// Clears a failure recorded for listing on the Origin on show, leaving
    /// any non-listing refusal reported beside the rows alone.
    pub fn clear_listing_error(&mut self) {
        if let Some(origin) = self.origins.get_mut(&self.outlook)
            && origin.error.as_ref().is_some_and(OriginError::is_listing)
        {
            origin.error = None;
        }
    }

    pub fn clear_error(&mut self) {
        self.current_origin_mut().error = None;
    }

    /// Clears any complaint held for `outlook`.
    pub fn clear_origin_error(&mut self, outlook: &Outlook) {
        if let Some(origin) = self.origins.get_mut(outlook) {
            origin.error = None;
        }
    }

    /// Whether this listing is still waiting for the reply to `request`. Any
    /// other reply is a straggler from a listing the reader has moved past.
    pub fn awaits(&self, request: &SessionListRequest) -> bool {
        self.origins
            .get(request.outlook())
            .and_then(|origin| origin.pending_request.as_ref())
            == Some(request)
    }

    /// Whether `origin` currently has any listing request in flight.
    pub(crate) fn has_pending_request(&self, origin: &Outlook) -> bool {
        self.origins
            .get(origin)
            .is_some_and(|origin| origin.pending_request.is_some())
    }

    fn awaited_origin_mut(&mut self, request: &SessionListRequest) -> Option<&mut OriginListing> {
        self.origins
            .get_mut(request.outlook())
            .filter(|origin| origin.pending_request.as_ref() == Some(request))
    }

    fn current_origin(&self) -> Option<&OriginListing> {
        self.origins.get(&self.outlook)
    }

    fn current_origin_mut(&mut self) -> &mut OriginListing {
        self.origins.entry(self.outlook.clone()).or_default()
    }

    fn origin_mut(&mut self, outlook: Outlook) -> &mut OriginListing {
        self.origins.entry(outlook).or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use shaman_protocol::{
        ModelAvailability, Outlook, Session, SessionId, SessionListItem, SessionReference,
        SessionStatus, SessionSummary, SessionTimestamp, UnreadableSessionSummary, Workspace,
    };

    use super::{SessionListScope, SessionListSurface, SessionListing};

    #[test]
    fn a_reply_to_a_superseded_request_is_dropped_and_the_current_one_lands() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let superseded = listing.refresh();
        let current = listing.refresh();

        assert!(
            !listing.load(&superseded, vec![summary("Stale", 3)]),
            "a reply to a superseded request is not the listing the reader asked for"
        );
        assert!(listing.sessions().is_empty(), "the stale reply landed");
        assert!(listing.load(&current, vec![summary("Fresh", 3)]));
        assert_eq!(titles(&listing), vec!["Fresh"]);
        assert!(!listing.is_loading(), "the reply ended the wait");
    }

    #[test]
    fn each_origin_keeps_its_own_rows_and_reply_sequence() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let local = listing.refresh();
        let studio = shaman_protocol::Outlook::Remote("studio".to_owned());
        listing.adopt_outlook(studio.clone());
        let remote = listing.refresh();

        assert!(listing.load(&remote, vec![summary("Remote", 2)]));
        assert_eq!(titles(&listing), vec!["Remote"]);
        assert_eq!(listing.sessions()[0].reference().origin, studio);

        assert!(
            !listing.load(&local, vec![summary("Local", 1)]),
            "a valid reply for another origin does not move the origin on show"
        );
        assert_eq!(titles(&listing), vec!["Remote"]);

        listing.adopt_outlook(shaman_protocol::Outlook::Local);
        assert_eq!(titles(&listing), vec!["Local"]);
        assert_eq!(
            listing.sessions()[0].reference().origin,
            shaman_protocol::Outlook::Local
        );
    }

    #[test]
    fn a_listing_orders_its_sessions_most_recently_updated_first() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh();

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
    fn toggling_scope_widens_to_every_workspace_and_asks_again() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh();
        listing.fail(&request, "unreachable".to_owned());

        let widened = listing.toggle_scope();

        assert_eq!(listing.scope(), &SessionListScope::AllWorkspaces);
        assert_eq!(widened.scope(), &SessionListScope::AllWorkspaces);
        assert!(
            listing.error().is_none(),
            "asking again leaves the previous failure behind"
        );
        assert!(listing.is_loading());

        let narrowed = listing.toggle_scope();

        assert_eq!(
            narrowed.scope(),
            &SessionListScope::CurrentWorkspace(workspace.clone().into()),
            "narrowing returns to the workspace the listing was made for"
        );
    }

    #[test]
    fn a_failure_reports_against_the_request_it_answers() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let superseded = listing.refresh();
        let current = listing.refresh();

        assert!(!listing.fail(&superseded, "stale".to_owned()));
        assert!(listing.error().is_none());
        assert!(listing.fail(&current, "unreachable".to_owned()));
        assert_eq!(listing.error(), Some("unreachable"));
        assert!(!listing.is_loading());
    }

    #[test]
    fn a_derived_title_and_icon_land_on_the_session_they_name() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh();
        listing.load(&request, vec![summary("Ask about tests", 1)]);
        let session_id = listing.sessions()[0].id();

        listing.retitle_origin(
            Outlook::Local,
            session_id,
            "Testing".to_owned(),
            Some("md-bug".to_owned()),
            false,
        );

        assert_eq!(titles(&listing), vec!["Testing"]);
        assert_eq!(listing.sessions()[0].icon(), Some("md-bug"));
    }

    #[test]
    fn a_settle_lands_on_the_session_it_names_without_moving_the_order() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh();
        listing.load(&request, vec![summary("Newer", 2), summary("Set aside", 1)]);
        let session_id = listing.sessions()[1].id();

        listing.settle_origin(Outlook::Local, session_id, Some(SessionTimestamp(9)));

        assert_eq!(titles(&listing), vec!["Newer", "Set aside"]);
        assert_eq!(
            listing.sessions()[1].settled_at(),
            Some(SessionTimestamp(9))
        );
        assert_eq!(listing.sessions()[0].settled_at(), None);

        listing.settle_origin(Outlook::Local, session_id, None);

        assert_eq!(listing.sessions()[1].settled_at(), None);
    }

    #[test]
    fn a_working_change_lands_on_the_session_it_names_without_moving_the_order() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh();
        listing.load(&request, vec![summary("Newer", 2), summary("Working", 1)]);
        let session_id = listing.sessions()[1].id();

        listing.set_working_origin(Outlook::Local, session_id, Some(SessionTimestamp(9)));

        assert_eq!(titles(&listing), vec!["Newer", "Working"]);
        assert_eq!(
            listing.sessions()[1].working_since(),
            Some(SessionTimestamp(9)),
            "the row the change names says its work is live"
        );
        assert_eq!(listing.sessions()[0].working_since(), None);

        listing.set_working_origin(Outlook::Local, session_id, None);

        assert_eq!(
            listing.sessions()[1].working_since(),
            None,
            "and the turn settling clears the reading"
        );
    }

    #[test]
    fn a_deleted_session_leaves_the_listing() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh();
        listing.load(&request, vec![summary("Kept", 2), summary("Deleted", 1)]);
        let deleted = listing.sessions()[1].id();

        listing.remove_origin(Outlook::Local, deleted);

        assert_eq!(titles(&listing), vec!["Kept"]);
        assert!(!listing.contains(&SessionReference::new(Outlook::Local, deleted)));
    }

    #[test]
    fn a_catalog_reconciliation_keeps_only_the_sessions_it_names() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh();
        listing.load(&request, vec![summary("Kept", 2), summary("Gone", 1)]);
        let kept = listing.sessions()[0].id();

        listing.retain_origin(Outlook::Local, &[kept]);

        assert_eq!(titles(&listing), vec!["Kept"]);
    }

    #[test]
    fn clearing_a_listing_drops_what_it_held_and_what_it_awaited() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh();
        listing.load(&request, vec![summary("Listed", 1)]);
        listing.fail(&request, "unreachable".to_owned());
        let in_flight = listing.refresh();

        listing.clear();

        assert!(listing.sessions().is_empty());
        assert!(listing.error().is_none());
        assert!(!listing.is_loading());
        let reopened = listing.refresh();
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
        let before_close = listing.refresh();

        listing.clear();
        let after_reopen = listing.refresh();

        assert!(
            !listing.load(&before_close, vec![summary("Late", 1)]),
            "the old request ID is not valid again after reopening"
        );
        assert!(listing.load(&after_reopen, vec![summary("Current", 2)]));
    }

    #[test]
    fn an_origin_returning_to_everywhere_does_not_reuse_its_old_request_sequence() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let remote = Outlook::Remote("studio".to_owned());
        let stale = listing.refresh_origin(remote.clone());

        listing.retain_origins(&[Outlook::Local]);
        let current = listing.refresh_origin(remote);

        assert!(
            !listing.load(&stale, vec![summary("Stale", 1)]),
            "a reply from before the origin left Everywhere cannot validate again"
        );
        listing.load(&current, vec![summary("Current", 2)]);
        assert!(
            !listing.awaits(&current),
            "the current reply lands even though another origin is on show"
        );
        listing.adopt_outlook(Outlook::Remote("studio".to_owned()));
        assert_eq!(titles(&listing), vec!["Current"]);
    }

    #[test]
    fn a_failure_of_its_own_stands_beside_the_sessions_already_listed() {
        let workspace = root().join("client");
        let mut listing = SessionListing::new(SessionListSurface::SessionPicker, workspace.clone());
        let request = listing.refresh();
        listing.load(&request, vec![summary("Listed", 1)]);

        listing.report_error("the server refused the attach".to_owned());

        assert_eq!(listing.error(), Some("the server refused the attach"));
        assert_eq!(
            titles(&listing),
            vec!["Listed"],
            "a failure of the reader's own making leaves the sessions on show"
        );

        listing.clear_error();

        assert!(listing.error().is_none());
        assert_eq!(titles(&listing), vec!["Listed"]);
    }

    #[test]
    fn the_workspaces_a_listing_derives_stand_newest_work_first_and_include_this_client_s_own() {
        let mut listing = SessionListing::scoped(
            SessionListSurface::Sidebar,
            root().join("here"),
            SessionListScope::AllWorkspaces,
        );
        let request = listing.refresh();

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
                .workspaces()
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
        let request = listing.refresh();

        listing.load(&request, vec![rooted("Work here", &root().join("here"), 4)]);

        assert_eq!(
            listing
                .workspaces()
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
        let request = listing.refresh();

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
                .workspaces()
                .into_iter()
                .map(|workspace| workspace.path)
                .collect::<Vec<_>>(),
            vec![root().join("here")]
        );
    }

    fn ids(listing: &SessionListing) -> Vec<SessionId> {
        listing
            .sessions()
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
        let request = listing.refresh();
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
        let studio = Outlook::Remote("studio".to_owned());
        listing.take_catalog_event(&studio, &retitle);
        assert_eq!(titles(&listing), ["Kept", "Gone"]);

        assert_eq!(
            listing.take_catalog_event(&Outlook::Local, &retitle),
            ListingChange::Retitled
        );
        assert_eq!(titles(&listing), ["Renamed", "Gone"]);

        let settled = ManagedEvent::SessionSettlementChanged(SessionSettlementChanged {
            session_id: kept_id,
            settled_at: Some(SessionTimestamp(9)),
        });
        assert_eq!(
            listing.take_catalog_event(&Outlook::Local, &settled),
            ListingChange::Revised
        );
        assert_eq!(
            listing
                .readable(&SessionReference::new(Outlook::Local, kept_id))
                .and_then(|summary| summary.settled_at),
            Some(SessionTimestamp(9))
        );

        let deleted = ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: gone_id,
        });
        assert_eq!(
            listing.take_catalog_event(&Outlook::Local, &deleted),
            ListingChange::Dropped
        );
        assert_eq!(ids(&listing), [kept_id]);

        assert_eq!(
            listing.take_catalog_event(&Outlook::Local, &ManagedEvent::Connecting),
            ListingChange::Unmoved
        );
        assert_eq!(ids(&listing), [kept_id]);
    }

    fn titles(listing: &SessionListing) -> Vec<&str> {
        listing
            .sessions()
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
        let failed = listing.refresh();
        assert!(listing.fail(
            &failed,
            "Could not reach the server to load sessions".to_owned()
        ));
        assert_eq!(
            listing.error(),
            Some("Could not reach the server to load sessions")
        );

        let catch_up = listing.catch_up_origin(Outlook::Local);
        assert!(
            listing.would_move(&catch_up, &[]),
            "clearing a listing error moves the frame even when the listing is empty"
        );
        assert!(listing.load(&catch_up, vec![summary("Recovered", 2)]));
        assert!(
            listing.error().is_none(),
            "a successful load clears a prior listing error"
        );

        // A fresh refresh clears a prior listing error immediately while loading.
        let failed_again = listing.catch_up_origin(Outlook::Local);
        listing.fail(&failed_again, "Could not load sessions".to_owned());
        assert_eq!(listing.error(), Some("Could not load sessions"));
        let refreshed = listing.refresh();
        assert!(
            listing.error().is_none(),
            "starting a fresh listing clears the previous listing failure"
        );
        assert!(listing.load_authoritative(&refreshed, vec![summary("Fresh", 3)]));
        assert!(listing.error().is_none());

        // load_authoritative also clears a listing error after a catch-up failure.
        let failed_before_auth = listing.catch_up_origin(Outlook::Local);
        listing.fail(&failed_before_auth, "Could not load sessions".to_owned());
        let authoritative = listing.catch_up_origin(Outlook::Local);
        assert!(listing.load_authoritative(&authoritative, vec![summary("Authoritative", 4)]));
        assert!(listing.error().is_none());

        // A non-listing failure reported beside the rows survives a background refresh and load
        // (as when a picker refuses an attach and refreshes its list).
        listing.report_error("the server refused the attach".to_owned());
        let after_refusal = listing.refresh();
        assert_eq!(listing.error(), Some("the server refused the attach"));
        assert!(listing.load(&after_refusal, vec![summary("Still listed", 5)]));
        assert_eq!(listing.error(), Some("the server refused the attach"));
    }

    fn summary(title: &str, updated_at: u64) -> SessionListItem {
        SessionListItem::Readable(Box::new(SessionSummary {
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
            updated_at: SessionTimestamp(updated_at),
        }))
    }

    fn root() -> PathBuf {
        Path::new(if cfg!(windows) { r"C:\" } else { "/" }).to_owned()
    }
}
