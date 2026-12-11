//! Deciding which top-level Sessions call a reader who is not looking, and
//! when each call is replaced or withdrawn (E15, `CONTEXT.md`: **Notification**).
//!
//! Three kinds, each spoken for by a top-level Session for its whole tree:
//!
//! - **Needs the reader**: the Session's tree went from owing no Intervention
//!   to owing one — its own or a Subagent's at any depth — and never for a
//!   second while one is owed. Called at once.
//! - **Failed**: the Session's latest Turn settled failed, whatever Watches
//!   run. Held briefly so another Client's Viewed report can land first.
//! - **Finished**: the Session's latest Turn settled completed and left the
//!   Session neither Working nor Monitoring. Held briefly like Failed.
//!
//! At most one Notification stands per top-level Session at a time, a newer
//! call taking the older one's place. Calls carry only fixed facts from the
//! listing — Title, Workspace, Origin, kind, and which Session owes an
//! Intervention — and nothing from any Transcript.
//!
//! The model always holds its own Server's whole listing regardless of the
//! Sidebar's scope, search, or visibility, and can be asked to hold every
//! paired Remote's catalog (`hold_paired_remote_catalogs`). A Client tells the
//! model whether it has the reader's attention; the TUI ignores the calls.

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use shaman_protocol::{
    LatestTurnStatus, NotificationEvents, Outlook, Remote, RemoteStatus, SessionId,
    SessionListItem, SessionReference, SessionStandingInputs, SessionSummary, SessionTimestamp,
    TurnStatus, Workspace,
};

use crate::{
    entrance::ReaderAct,
    events::ManagedEvent,
    listing::{
        ListedSession, SessionListRequest, SessionListScope, SessionListSurface, SessionListing,
    },
    pairings::{Named, Pairings, Reach},
    remote_access::{AccessMoved, KnownAccess},
    remotes::RemoteRenames,
};

#[cfg(test)]
mod tests;

/// How long an outcome Notification (`Failed` or `Finished`) is held so that
/// another Client's Viewed report can land first.
pub const OUTCOME_HOLD_DELAY: Duration = Duration::from_secs(1);

/// Whether an Intervention owed by a Session is an Approval or a Questionnaire.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterventionKind {
    Approval,
    Questionnaire,
}

/// What a top-level Session is calling the reader about.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NotificationKind {
    /// The Session's tree went from owing no Intervention to owing one:
    /// its own or a Subagent's at any depth, on whichever Server.
    NeedsReader {
        intervention: InterventionKind,
        /// The Session choosing it opens: the one that owes the
        /// Intervention — the top-level Session itself, or a Subagent's own
        /// Session where this Client reaches it — or the top-level Session
        /// for a Subagent on a Server this Client holds no Pairing with.
        target: SessionReference,
        /// Whether a Subagent owes it rather than the top-level Session.
        by_subagent: bool,
    },
    /// The top-level Session's latest Turn settled failed.
    Failed,
    /// The top-level Session's latest Turn settled completed and left the
    /// Session neither Working nor Monitoring.
    Finished,
}

impl NotificationKind {
    /// Whether `setting` allows Notifications of this kind to be raised.
    pub const fn allowed_by(&self, setting: NotificationEvents) -> bool {
        match setting {
            NotificationEvents::All => true,
            NotificationEvents::Attention => !matches!(self, Self::Finished),
            NotificationEvents::None => false,
        }
    }
}

/// One typed Notification call spoken for by a top-level Session for its
/// whole tree. Carries only fixed facts from the listing and nothing from any
/// Transcript.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NotificationCall {
    /// The top-level Session speaking for its tree (at most one Notification
    /// stands per top-level Session at a time).
    pub session: SessionReference,
    /// The top-level Session's Title.
    pub title: String,
    /// The Workspace the top-level Session is rooted in.
    pub workspace: Workspace,
    /// What this Session is calling the reader about.
    pub kind: NotificationKind,
}

impl NotificationCall {
    /// The Session choosing this Notification opens: a Subagent's own Session
    /// for its Intervention, and the top-level Session otherwise.
    pub fn target(&self) -> &SessionReference {
        match &self.kind {
            NotificationKind::NeedsReader { target, .. } => target,
            NotificationKind::Failed | NotificationKind::Finished => &self.session,
        }
    }

    /// Whether choosing this call opens a Subagent's own Session rather than
    /// the top-level Session.
    pub fn is_subagent(&self) -> bool {
        self.target() != &self.session
    }

    /// The Outlook choosing this call looks from: the top-level Session's
    /// Origin, whose tree holds the Session it opens, wherever that lives.
    pub const fn outlook(&self) -> &Outlook {
        &self.session.origin
    }

    /// What choosing this call asks of the model, once the Outlook faces
    /// [`Self::outlook`]: opening the Session it targets, a Subagent's
    /// inside the top-level Session's tree.
    pub fn open_act(&self, moment: Instant) -> ReaderAct {
        if self.is_subagent() {
            ReaderAct::OpenInTree {
                session: self.target().clone(),
                tree: self.session.clone(),
                moment,
            }
        } else {
            ReaderAct::OpenSession(self.session.clone(), moment)
        }
    }

    /// Fixed body words for this call (E15).
    pub fn body(&self) -> &'static str {
        match &self.kind {
            NotificationKind::NeedsReader {
                intervention,
                by_subagent,
                ..
            } => match (by_subagent, intervention) {
                (false, InterventionKind::Approval) => "Needs approval",
                (false, InterventionKind::Questionnaire) => "Has a question",
                (true, InterventionKind::Approval) => "A subagent needs approval",
                (true, InterventionKind::Questionnaire) => "A subagent has a question",
            },
            NotificationKind::Failed => "Failed",
            NotificationKind::Finished => "Finished",
        }
    }
}

/// One change to the set of standing Notifications: raise (or replace) the
/// Notification standing for a top-level Session, or withdraw it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NotificationChange {
    /// Raise a Notification for `0.session`, replacing any Notification
    /// already standing for that top-level Session.
    Raise(Box<NotificationCall>),
    /// Withdraw whatever Notification stands for this top-level Session.
    Withdraw(SessionReference),
}

impl NotificationChange {
    /// Constructs a [`Self::Raise`] change for `call`.
    pub fn raise(call: NotificationCall) -> Self {
        Self::Raise(Box::new(call))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum OriginSync {
    /// No initial listing has landed yet: the first listing establishes the
    /// baseline and raises nothing.
    #[default]
    AwaitingInitial,
    /// Baseline held and receiving live catalog events.
    Live,
    /// Origin went away (disconnected, restarted, or Unreachable) and is
    /// awaiting a fresh listing: when it lands, only Sessions newly needing
    /// the reader raise, while outcomes that landed meanwhile do not.
    Reconciling,
}

#[derive(Clone, Debug)]
struct TrackedSession {
    title: String,
    workspace: Workspace,
    owed_intervention: bool,
    latest_turn: Option<LatestTurnStatus>,
    viewed_at: Option<SessionTimestamp>,
    working: bool,
    monitoring: bool,
}

#[derive(Clone, Debug)]
struct StandingNotification {
    call: NotificationCall,
    settled_at: Option<SessionTimestamp>,
    /// The Session's `viewed_at` at the time this call stood (including any
    /// own unfocused view echo already absorbed), so only a subsequent
    /// `viewed_at` advance from another Client withdraws it.
    viewed_baseline: Option<SessionTimestamp>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HeldOutcomeKind {
    Failed,
    Finished,
}

impl HeldOutcomeKind {
    const fn to_notification_kind(self) -> NotificationKind {
        match self {
            Self::Failed => NotificationKind::Failed,
            Self::Finished => NotificationKind::Finished,
        }
    }
}

#[derive(Clone, Debug)]
struct HeldOutcome {
    kind: HeldOutcomeKind,
    settled_at: SessionTimestamp,
    /// When it is to be raised, or `None` while it waits to hear whether the
    /// Session is still Working: its hold has elapsed, and neither the Session
    /// going idle nor a listing has said yet.
    due_at: Option<Instant>,
    /// Highest `viewed_at` already known or absorbed as our own unfocused
    /// view echo; only a `viewed_at` strictly above this (and `>= settled_at`)
    /// counts as another Client Viewing the Session.
    viewed_baseline: Option<SessionTimestamp>,
}

/// Notification decision state and whole-Server catalog held by [`crate::client::ClientModel`].
#[derive(Clone, Debug)]
pub struct Notifications {
    listing: SessionListing,
    hold_paired_remote_catalogs: bool,
    has_attention: bool,
    outcome_hold_delay: Duration,
    origin_sync: HashMap<Outlook, OriginSync>,
    tracked: HashMap<SessionReference, TrackedSession>,
    standing: HashMap<SessionReference, StandingNotification>,
    held: HashMap<SessionReference, HeldOutcome>,
    awaiting_dispatch: HashMap<Outlook, SessionListRequest>,
    own_unfocused_views: HashMap<SessionReference, u32>,
    /// Remotes whose catalog stream or status failed as incompatible
    /// (`Behind` or `Ahead`) in this run: excluded from background
    /// notification polling until they heal or are removed, preventing
    /// reconnect loops while keeping the Pairing standing on the Server.
    incompatible_origins: HashSet<Outlook>,
    /// The Client's own Pairings, which a remote Subagent's Intervention is
    /// targeted through.
    pairings: Pairings,
    /// The Remotes that do not answer now: what their Subagents owe stands
    /// withdrawn until they do.
    unreachable: HashSet<Outlook>,
    /// What each Remote allows: of one that does not let this side read its
    /// Sessions nothing is held or asked, and the Interventions of one that
    /// does not let it answer them call nobody here.
    access: KnownAccess,
}

impl Notifications {
    /// Creates a notification model starting with attention (`true`), holding
    /// the local Server's whole listing and not holding paired Remote catalogs
    /// until asked.
    pub fn new(current_workspace: impl Into<Workspace>) -> Self {
        let mut origin_sync = HashMap::new();
        origin_sync.insert(Outlook::Local, OriginSync::AwaitingInitial);
        Self {
            listing: SessionListing::scoped(
                SessionListSurface::Notifications,
                current_workspace,
                SessionListScope::AllWorkspaces,
            ),
            hold_paired_remote_catalogs: false,
            has_attention: true,
            outcome_hold_delay: OUTCOME_HOLD_DELAY,
            origin_sync,
            tracked: HashMap::new(),
            standing: HashMap::new(),
            held: HashMap::new(),
            awaiting_dispatch: HashMap::new(),
            own_unfocused_views: HashMap::new(),
            incompatible_origins: HashSet::new(),
            pairings: Pairings::default(),
            unreachable: HashSet::new(),
            access: KnownAccess::default(),
        }
    }

    /// Takes the Client's own Pairings, which a remote Subagent's
    /// Intervention is targeted through from now on.
    pub(crate) fn know_pairings(&mut self, pairings: Pairings) {
        self.pairings = pairings;
    }

    /// The Remote `origin` stopped answering: what Subagents there owe counts
    /// for nothing until it answers again, so every Notification standing for
    /// one is handed to what else its tree still owes — raised again for
    /// that — or withdrawn where nothing else is owed.
    pub(crate) fn note_unreachable(&mut self, origin: &Outlook) -> Vec<NotificationChange> {
        if !self.unreachable.insert(origin.clone()) {
            return Vec::new();
        }
        self.settle_standing_calls(|reference, target, by_subagent| {
            by_subagent && reference.origin != *origin && target.origin == *origin
        })
    }

    /// Hands each Notification standing for an Intervention that `moved` names,
    /// given the Session it speaks for, the one it opens and whether a Subagent
    /// owes it, to what else its tree still owes, or withdraws it where nothing
    /// else is owed.
    fn settle_standing_calls(
        &mut self,
        moved: impl Fn(&SessionReference, &SessionReference, bool) -> bool,
    ) -> Vec<NotificationChange> {
        let mut affected: Vec<SessionReference> = self
            .standing
            .iter()
            .filter(|(reference, entry)| {
                matches!(
                    &entry.call.kind,
                    NotificationKind::NeedsReader { target, by_subagent, .. }
                        if moved(reference, target, *by_subagent)
                )
            })
            .map(|(reference, _)| reference.clone())
            .collect();
        affected.sort_by(cmp_session_ref);
        let mut out = Vec::new();
        for reference in affected {
            let still_owed = self
                .listing
                .readable(&reference)
                .and_then(|summary| self.owed(&reference, summary));
            match (still_owed, self.standing.get_mut(&reference)) {
                (Some(owed), Some(entry)) => {
                    entry.call.kind = owed.kind();
                    out.push(NotificationChange::raise(entry.call.clone()));
                }
                (None, Some(_)) => {
                    self.standing.remove(&reference);
                    out.push(NotificationChange::Withdraw(reference));
                }
                (_, None) => {}
            }
        }
        self.recount_owed();
        out
    }

    /// The Remote `origin` answers again: what its Subagents still owe is
    /// raised again, as owing anew.
    pub(crate) fn note_reachable(
        &mut self,
        origin: &Outlook,
        open_route: Option<&SessionReference>,
        setting: NotificationEvents,
        now: Instant,
    ) -> Vec<NotificationChange> {
        if !self.unreachable.remove(origin) {
            return Vec::new();
        }
        self.call_for_what_is_owed(open_route, setting, now)
    }

    /// Raises what any tracked Session owes the reader that it did not count
    /// as owing.
    fn call_for_what_is_owed(
        &mut self,
        open_route: Option<&SessionReference>,
        setting: NotificationEvents,
        now: Instant,
    ) -> Vec<NotificationChange> {
        let mut tracked: Vec<SessionReference> = self.tracked.keys().cloned().collect();
        tracked.sort_by(cmp_session_ref);
        let mut out = Vec::new();
        for reference in tracked {
            if let Some(summary) = self.listing.readable(&reference).cloned() {
                self.evaluate_live_summary(
                    &reference, &summary, false, open_route, setting, now, &mut out,
                );
            }
        }
        out
    }

    /// Takes what each Remote lets this side do there.
    pub(crate) fn know_access(&mut self, access: KnownAccess) {
        self.access = access;
    }

    /// Takes what moved of it: what is owed on a Remote that does not let this
    /// side answer it calls nobody here, all that is held of one that may be
    /// read no longer goes, and one that comes to allow either is raised for
    /// and read again.
    pub(crate) fn access_moved(
        &mut self,
        moved: &AccessMoved,
        open_route: Option<&SessionReference>,
        setting: NotificationEvents,
        now: Instant,
    ) -> Vec<NotificationChange> {
        let mut out = Vec::new();
        // Ahead of settling what stands, which counts anew what is owed.
        if moved.operable {
            out.extend(self.call_for_what_is_owed(open_route, setting, now));
        }
        if moved.operable || moved.inoperable {
            let access = self.access.clone();
            out.extend(
                self.settle_standing_calls(|_, target, _| !access.on(&target.origin).operates()),
            );
        }
        for origin in &moved.unreadable {
            out.extend(self.purge_origin(origin));
        }
        for origin in &moved.readable {
            if self.hold_paired_remote_catalogs {
                self.origin_sync
                    .insert(origin.clone(), OriginSync::AwaitingInitial);
                self.queue_listing(origin.clone());
            }
        }
        out
    }

    /// Counts again whether each tracked Session owes the reader, as the
    /// Remotes answering now say.
    fn recount_owed(&mut self) {
        let owed: Vec<(SessionReference, bool)> = self
            .tracked
            .keys()
            .filter_map(|reference| {
                let summary = self.listing.readable(reference)?;
                Some((reference.clone(), self.owed(reference, summary).is_some()))
            })
            .collect();
        for (reference, owes) in owed {
            if let Some(tracked) = self.tracked.get_mut(&reference) {
                tracked.owed_intervention = owes;
            }
        }
    }

    /// The first Intervention the tree `reference` heads owes the reader, as
    /// `summary` says, and the Session choosing it opens.
    fn owed(
        &self,
        reference: &SessionReference,
        summary: &SessionSummary,
    ) -> Option<OwedIntervention> {
        first_owed_intervention(
            reference,
            &summary.standing_inputs,
            &self.pairings,
            &self.unreachable,
            &self.access,
        )
    }

    /// Whether the Client currently has the reader's attention (e.g. window
    /// has system focus).
    pub const fn has_attention(&self) -> bool {
        self.has_attention
    }

    /// Whether the model has been asked to hold every paired Remote's catalog.
    pub const fn holds_paired_remote_catalogs(&self) -> bool {
        self.hold_paired_remote_catalogs
    }

    /// How long outcome Notifications (`Failed` and `Finished`) are held
    /// before raising so another Client's Viewed report can land first.
    pub const fn outcome_hold_delay(&self) -> Duration {
        self.outcome_hold_delay
    }

    /// Sets the outcome hold duration (injectable for tests with no sleeps).
    pub fn set_outcome_hold_delay(&mut self, delay: Duration) {
        self.outcome_hold_delay = delay;
    }

    /// The whole-Server Session listing held for notifications, independent of
    /// the Sidebar's scope, search, or visibility.
    pub fn listing(&self) -> &SessionListing {
        &self.listing
    }

    /// The Sessions currently held for `origin`.
    pub fn sessions_for(&self, origin: &Outlook) -> &[ListedSession] {
        self.listing.sessions_for(origin)
    }

    /// Currently standing Notifications, sorted deterministically by Session.
    pub fn standing(&self) -> Vec<&NotificationCall> {
        let mut calls: Vec<&NotificationCall> =
            self.standing.values().map(|entry| &entry.call).collect();
        calls.sort_by(|left, right| cmp_session_ref(&left.session, &right.session));
        calls
    }

    /// The Notification currently standing for top-level Session `session`, if
    /// any.
    pub fn standing_for(&self, session: &SessionReference) -> Option<&NotificationCall> {
        self.standing.get(session).map(|entry| &entry.call)
    }

    /// Earliest deadline at which a held outcome Notification is due to fire,
    /// or `None` when no outcome is held for a moment that will come.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.held.values().filter_map(|held| held.due_at).min()
    }

    /// Hands over every pending `ListSessions` ask queued for the model's
    /// whole-Server catalog, once each, in deterministic Origin order.
    pub fn take_listing_requests(&mut self) -> Vec<SessionListRequest> {
        let mut requests: Vec<(Outlook, SessionListRequest)> =
            self.awaiting_dispatch.drain().collect();
        requests.sort_by(|(left, _), (right, _)| left.cmp(right));
        requests.into_iter().map(|(_, request)| request).collect()
    }

    /// Withdraws every currently standing Notification and drops all held
    /// outcomes (for example, when the desktop app quits).
    pub fn withdraw_all(&mut self) -> Vec<NotificationChange> {
        self.held.clear();
        let mut withdrawn: Vec<SessionReference> = self.standing.drain().map(|(k, _)| k).collect();
        withdrawn.sort_by(cmp_session_ref);
        withdrawn
            .into_iter()
            .map(NotificationChange::Withdraw)
            .collect()
    }

    /// Configures whether the model asks to hold every paired Remote's catalog.
    /// Turning it on queues initial listing requests for any already-known
    /// non-Revoked Remotes not yet loaded.
    pub(crate) fn set_hold_paired_remote_catalogs(&mut self, hold: bool, known_remotes: &[Remote]) {
        self.hold_paired_remote_catalogs = hold;
        if hold {
            for remote in known_remotes {
                if remote.status == RemoteStatus::Revoked {
                    continue;
                }
                let origin = Outlook::Remote(remote.name.clone());
                if !self.origin_sync.contains_key(&origin) {
                    self.origin_sync
                        .insert(origin.clone(), OriginSync::AwaitingInitial);
                    self.queue_listing(origin);
                }
            }
        } else {
            self.awaiting_dispatch
                .retain(|origin, _| *origin == Outlook::Local);
        }
    }

    /// Remote catalog streams the runtime should keep open for notifications:
    /// empty unless `hold_paired_remote_catalogs` is enabled, in which case
    /// every paired non-Revoked Remote not currently known to be incompatible.
    pub(crate) fn catalog_origins(&self, known_remotes: &[Remote]) -> HashSet<Outlook> {
        if !self.hold_paired_remote_catalogs {
            return HashSet::new();
        }
        known_remotes
            .iter()
            .filter(|remote| {
                remote.status != RemoteStatus::Revoked
                    && !self
                        .incompatible_origins
                        .contains(&Outlook::Remote(remote.name.clone()))
            })
            .map(|remote| Outlook::Remote(remote.name.clone()))
            .collect()
    }

    /// Updates whether the Client has the reader's attention. When gaining
    /// attention while a Session is open, withdraws any standing Notification
    /// that would open that Session and cancels any held outcome for it.
    pub(crate) fn set_attention(
        &mut self,
        has_attention: bool,
        open_route: Option<&SessionReference>,
    ) -> Vec<NotificationChange> {
        self.has_attention = has_attention;
        if !has_attention {
            return Vec::new();
        }
        let Some(open) = open_route else {
            return Vec::new();
        };
        self.own_unfocused_views.remove(open);
        self.withdraw_for_focused_session(open)
    }

    /// Called when the reader opens `target` as the main view's Session.
    pub(crate) fn on_open_session(
        &mut self,
        target: &SessionReference,
        previous_open: Option<&SessionReference>,
    ) -> Vec<NotificationChange> {
        if let Some(prev) = previous_open
            && prev != target
        {
            self.own_unfocused_views.remove(prev);
        }
        if !self.has_attention {
            return Vec::new();
        }
        self.own_unfocused_views.remove(target);
        self.withdraw_for_focused_session(target)
    }

    /// Called when the reader leaves the open Session (for the Landing or
    /// another Outlook).
    pub(crate) fn on_leave_session(&mut self, left: &SessionReference) {
        self.own_unfocused_views.remove(left);
    }

    /// Records that this Client itself emitted `ViewSession` for `session`
    /// while lacking the reader's attention, so the Server's resulting
    /// `viewed_at` echo does not suppress or withdraw this unfocused open
    /// Session's Notification.
    pub(crate) fn note_own_unfocused_view(&mut self, session: &SessionReference) {
        if self.has_attention {
            return;
        }
        *self.own_unfocused_views.entry(session.clone()).or_insert(0) += 1;
    }

    /// Marks the local Server (and every `Live` Remote, since Remote streams
    /// ride through the local Server) as needing reconciliation once a Server
    /// answers again.
    pub(crate) fn note_own_server_lost(&mut self) {
        for sync in self.origin_sync.values_mut() {
            if *sync == OriginSync::Live {
                *sync = OriginSync::Reconciling;
            }
        }
        self.held.clear();
        self.own_unfocused_views.clear();
    }

    /// Takes an event of `origin`'s lifecycle or catalog stream.
    pub(crate) fn take_origin_event(
        &mut self,
        origin: &Outlook,
        event: &ManagedEvent,
        open_route: Option<&SessionReference>,
        setting: NotificationEvents,
        now: Instant,
    ) -> Vec<NotificationChange> {
        let mut out = Vec::new();
        match event {
            ManagedEvent::Connected(_) if *origin == Outlook::Local => {
                let sync = self.origin_sync.entry(Outlook::Local).or_default();
                if *sync == OriginSync::Live {
                    *sync = OriginSync::Reconciling;
                    self.held.retain(|session, _| session.origin != *origin);
                    self.own_unfocused_views
                        .retain(|session, _| session.origin != *origin);
                }
                self.queue_listing(Outlook::Local);
            }
            ManagedEvent::Connecting if *origin == Outlook::Local => {
                if let Some(sync) = self.origin_sync.get_mut(&Outlook::Local)
                    && *sync == OriginSync::Live
                {
                    *sync = OriginSync::Reconciling;
                    self.held.retain(|session, _| session.origin != *origin);
                    self.own_unfocused_views
                        .retain(|session, _| session.origin != *origin);
                }
            }
            ManagedEvent::Recovering(_)
            | ManagedEvent::RemoteForbidden(_)
            | ManagedEvent::ServerShutdown(_) => {
                if let Some(sync) = self.origin_sync.get_mut(origin)
                    && *sync == OriginSync::Live
                {
                    *sync = OriginSync::Reconciling;
                }
                self.held.retain(|session, _| session.origin != *origin);
                self.own_unfocused_views
                    .retain(|session, _| session.origin != *origin);
            }
            ManagedEvent::RemoteRecovered => {
                if let Some(sync) = self.origin_sync.get_mut(origin)
                    && *sync == OriginSync::Live
                {
                    *sync = OriginSync::Reconciling;
                    self.own_unfocused_views
                        .retain(|session, _| session.origin != *origin);
                }
                if self.tracks_origin_for_listing(origin) {
                    self.queue_listing(origin.clone());
                }
            }
            ManagedEvent::RemoteFailed { status, .. } => {
                if matches!(status, RemoteStatus::Behind | RemoteStatus::Ahead) {
                    out.extend(self.mark_incompatible(origin));
                } else {
                    out.extend(self.purge_origin(origin));
                }
            }
            ManagedEvent::RemoteRemoved => {
                // `ManagedEvent::Remotes` carries whether it was removed or
                // renamed; drop any un-dispatched listing ask for now.
                self.awaiting_dispatch.remove(origin);
            }
            ManagedEvent::SessionDeleted(deleted) => {
                self.listing.take_catalog_event(origin, event);
                let reference = SessionReference::new(origin.clone(), deleted.session_id);
                self.remove_session(&reference, &mut out);
                if self.tracks_origin_for_listing(origin) {
                    self.queue_listing(origin.clone());
                }
            }
            ManagedEvent::SessionCatalogReconciled(snapshot) => {
                self.listing.take_catalog_event(origin, event);
                let kept: HashSet<SessionId> = snapshot.session_ids.iter().copied().collect();
                let removed: Vec<SessionReference> = self
                    .tracked
                    .keys()
                    .chain(self.standing.keys())
                    .chain(self.held.keys())
                    .filter(|reference| {
                        reference.origin == *origin && !kept.contains(&reference.session_id)
                    })
                    .cloned()
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                let mut removed = removed;
                removed.sort_by(cmp_session_ref);
                for reference in removed {
                    self.remove_session(&reference, &mut out);
                }
                if self.tracks_origin_for_listing(origin) {
                    self.queue_listing(origin.clone());
                }
            }
            ManagedEvent::SessionStandingInputsChanged(changed) => {
                self.listing.take_catalog_event(origin, event);
                if self.tracks_origin_for_listing(origin) {
                    self.queue_listing(origin.clone());
                }
                if self.origin_sync.get(origin) == Some(&OriginSync::Live) {
                    let reference = SessionReference::new(origin.clone(), changed.session_id);
                    if let Some(summary) = self.listing.readable(&reference).cloned() {
                        self.evaluate_live_summary(
                            &reference, &summary, false, open_route, setting, now, &mut out,
                        );
                    }
                }
            }
            ManagedEvent::SessionWorkingChanged(changed) => {
                self.listing.take_catalog_event(origin, event);
                if self.tracks_origin_for_listing(origin) {
                    self.queue_listing(origin.clone());
                }
                if self.origin_sync.get(origin) == Some(&OriginSync::Live) {
                    let reference = SessionReference::new(origin.clone(), changed.session_id);
                    if let Some(summary) = self.listing.readable(&reference).cloned() {
                        self.evaluate_live_summary(
                            &reference, &summary, false, open_route, setting, now, &mut out,
                        );
                    }
                }
            }
            ManagedEvent::SessionMonitoringChanged(changed) => {
                self.listing.take_catalog_event(origin, event);
                if self.tracks_origin_for_listing(origin) {
                    self.queue_listing(origin.clone());
                }
                if self.origin_sync.get(origin) == Some(&OriginSync::Live) {
                    let reference = SessionReference::new(origin.clone(), changed.session_id);
                    if let Some(summary) = self.listing.readable(&reference).cloned() {
                        self.evaluate_live_summary(
                            &reference, &summary, false, open_route, setting, now, &mut out,
                        );
                    }
                }
            }
            ManagedEvent::SessionTitleChanged(retitled) => {
                self.listing.take_catalog_event(origin, event);
                let reference = SessionReference::new(origin.clone(), retitled.session_id);
                if let Some(tracked) = self.tracked.get_mut(&reference) {
                    tracked.title.clone_from(&retitled.title);
                }
                if self.tracks_origin_for_listing(origin) {
                    self.queue_listing(origin.clone());
                }
            }
            event if event.moves_the_session_catalog() => {
                self.listing.take_catalog_event(origin, event);
                if self.tracks_origin_for_listing(origin) {
                    self.queue_listing(origin.clone());
                }
            }
            _ => {}
        }
        out
    }

    /// Takes a `SessionsListed` reply for `SessionListSurface::Notifications`.
    pub(crate) fn take_sessions_listed(
        &mut self,
        request: &SessionListRequest,
        sessions: Vec<SessionListItem>,
        open_route: Option<&SessionReference>,
        setting: NotificationEvents,
        now: Instant,
    ) -> Vec<NotificationChange> {
        if request.surface() != SessionListSurface::Notifications || !self.listing.awaits(request) {
            return Vec::new();
        }
        let origin = request.outlook().clone();
        if self.origin_sync.get(&origin) == Some(&OriginSync::Reconciling) {
            self.listing.load_authoritative(request, sessions);
        } else {
            self.listing.load(request, sessions);
        }
        self.reconcile_origin_listing(&origin, open_route, setting, now)
    }

    /// Takes a failed `SessionListSurface::Notifications` listing reply.
    pub(crate) fn fail_listing(&mut self, request: &SessionListRequest, error: String) {
        if request.surface() == SessionListSurface::Notifications {
            self.listing.fail(request, error);
        }
    }

    /// Flushes any held outcome Notifications whose hold delay has elapsed at
    /// `now`.
    pub(crate) fn flush_held(
        &mut self,
        now: Instant,
        open_route: Option<&SessionReference>,
        setting: NotificationEvents,
    ) -> Vec<NotificationChange> {
        let mut due: Vec<(Instant, SessionReference)> = self
            .held
            .iter()
            .filter_map(|(reference, held)| {
                let due_at = held.due_at.filter(|due_at| *due_at <= now)?;
                Some((due_at, reference.clone()))
            })
            .collect();
        due.sort_by(|(left_due, left_ref), (right_due, right_ref)| {
            left_due
                .cmp(right_due)
                .then_with(|| cmp_session_ref(left_ref, right_ref))
        });

        let mut out = Vec::new();
        for (_, reference) in due {
            let Some(held) = self.held.remove(&reference) else {
                continue;
            };
            let Some(tracked) = self.tracked.get(&reference) else {
                continue;
            };
            let kind = held.kind.to_notification_kind();
            if !kind.allowed_by(setting) {
                continue;
            }
            if self.has_attention && open_route == Some(&reference) {
                continue;
            }
            if held.kind == HeldOutcomeKind::Finished && tracked.monitoring {
                continue;
            }
            if tracked.latest_turn.and_then(|turn| turn.settled_at) != Some(held.settled_at) {
                continue;
            }
            if tracked.viewed_at.is_some_and(|viewed| {
                viewed >= held.settled_at && Some(viewed) > held.viewed_baseline
            }) {
                continue;
            }
            // A Turn settling and its Session going idle are heard apart, so
            // a Session still Working here has either a Subagent at work or
            // the second yet to be heard. It waits for what tells them apart:
            // a listing, which holds both as of one moment, or the Session
            // going idle.
            if held.kind == HeldOutcomeKind::Finished && tracked.working {
                self.held.insert(
                    reference,
                    HeldOutcome {
                        due_at: None,
                        ..held
                    },
                );
                continue;
            }
            let call = NotificationCall {
                session: reference.clone(),
                title: tracked.title.clone(),
                workspace: tracked.workspace.clone(),
                kind,
            };
            self.standing.insert(
                reference,
                StandingNotification {
                    call: call.clone(),
                    settled_at: Some(held.settled_at),
                    viewed_baseline: tracked.viewed_at,
                },
            );
            out.push(NotificationChange::raise(call));
        }
        out
    }

    /// Reconciles standing Notifications and held outcomes against an updated
    /// `notifications.events` Setting: turning to `None` withdraws every
    /// standing Notification, and turning to `Attention` withdraws each
    /// `Finished`.
    pub(crate) fn reconcile_setting(
        &mut self,
        setting: NotificationEvents,
    ) -> Vec<NotificationChange> {
        self.held
            .retain(|_, held| held.kind.to_notification_kind().allowed_by(setting));
        let mut to_withdraw: Vec<SessionReference> = self
            .standing
            .iter()
            .filter(|(_, entry)| !entry.call.kind.allowed_by(setting))
            .map(|(reference, _)| reference.clone())
            .collect();
        to_withdraw.sort_by(cmp_session_ref);
        let mut out = Vec::new();
        for reference in to_withdraw {
            if self.standing.remove(&reference).is_some() {
                out.push(NotificationChange::Withdraw(reference));
            }
        }
        out
    }

    /// Reconciles paired Remote membership after a pushed `ManagedEvent::Remotes`:
    /// purges any Remote whose status became `Revoked` or incompatible, clears
    /// healed Remotes from `incompatible_origins`, and when holding all paired
    /// Remote catalogs, queues initial listings for newly gained or healed
    /// Remotes.
    pub(crate) fn reconcile_known_remotes(
        &mut self,
        remotes: &[Remote],
    ) -> Vec<NotificationChange> {
        let mut out = Vec::new();
        for remote in remotes {
            let origin = Outlook::Remote(remote.name.clone());
            match remote.status {
                RemoteStatus::Revoked => {
                    out.extend(self.purge_origin(&origin));
                }
                RemoteStatus::Behind | RemoteStatus::Ahead => {
                    if self.incompatible_origins.contains(&origin) {
                        out.extend(self.purge_origin(&origin));
                        self.incompatible_origins.insert(origin);
                    } else if self.hold_paired_remote_catalogs
                        && !self.origin_sync.contains_key(&origin)
                    {
                        self.origin_sync
                            .insert(origin.clone(), OriginSync::AwaitingInitial);
                        self.queue_listing(origin);
                    }
                }
                RemoteStatus::Available | RemoteStatus::Unavailable => {
                    self.incompatible_origins.remove(&origin);
                    if self.tracks_origin_for_listing(&origin)
                        && !self.origin_sync.contains_key(&origin)
                    {
                        self.origin_sync
                            .insert(origin.clone(), OriginSync::AwaitingInitial);
                        self.queue_listing(origin);
                    }
                }
            }
        }
        out
    }

    /// Marks `origin` as incompatible (`Behind` or `Ahead`) for this run,
    /// purging its cached catalog and standing Notifications without dropping
    /// the Pairing itself.
    pub(crate) fn mark_incompatible(&mut self, origin: &Outlook) -> Vec<NotificationChange> {
        let out = self.purge_origin(origin);
        self.incompatible_origins.insert(origin.clone());
        out
    }

    /// Purges every listing, baseline, held outcome, and standing Notification
    /// for a removed or failed Remote, withdrawing each standing Notification.
    pub(crate) fn purge_origin(&mut self, origin: &Outlook) -> Vec<NotificationChange> {
        self.incompatible_origins.remove(origin);
        self.unreachable.remove(origin);
        self.listing.remove_origin_catalog(origin);
        self.origin_sync.remove(origin);
        self.awaiting_dispatch.remove(origin);
        self.tracked
            .retain(|reference, _| reference.origin != *origin);
        self.held.retain(|reference, _| reference.origin != *origin);
        self.own_unfocused_views
            .retain(|reference, _| reference.origin != *origin);
        let mut to_withdraw: Vec<SessionReference> = self
            .standing
            .keys()
            .filter(|reference| reference.origin == *origin)
            .cloned()
            .collect();
        to_withdraw.sort_by(cmp_session_ref);
        let mut out = Vec::new();
        for reference in to_withdraw {
            if self.standing.remove(&reference).is_some() {
                out.push(NotificationChange::Withdraw(reference));
            }
        }
        // A call standing for a Subagent on `origin` can no longer open it:
        // it opens the top-level Session that speaks for it instead.
        let mut retargeted: Vec<NotificationCall> = Vec::new();
        for entry in self.standing.values_mut() {
            let session = entry.call.session.clone();
            if let NotificationKind::NeedsReader { target, .. } = &mut entry.call.kind
                && target.origin == *origin
            {
                *target = session;
                retargeted.push(entry.call.clone());
            }
        }
        retargeted.sort_by(|left, right| cmp_session_ref(&left.session, &right.session));
        out.extend(retargeted.into_iter().map(NotificationChange::raise));
        out
    }

    /// Atomically re-keys every catalog row, baseline, held outcome, and
    /// standing Notification when Remotes are renamed. For any standing
    /// Notification whose Origin moved, emits `Withdraw(old)` followed by
    /// `Raise(new)` so posters keyed by `SessionReference` stay in sync.
    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) -> Vec<NotificationChange> {
        if renames.is_empty() {
            return Vec::new();
        }
        let mut requeue: Vec<Outlook> = self
            .origin_sync
            .iter()
            .filter_map(|(origin, sync)| {
                let new_origin = renames.renamed_origin(origin)?;
                (self.hold_paired_remote_catalogs
                    && (*sync != OriginSync::Live
                        || self.awaiting_dispatch.contains_key(origin)
                        || self.listing.has_pending_request(origin)))
                .then_some(new_origin)
            })
            .collect();
        requeue.sort();
        requeue.dedup();

        self.listing.rename_origins(renames);
        renames.rekey_origin_map(&mut self.origin_sync);
        renames.rekey_origin_set(&mut self.incompatible_origins);
        renames.rekey_origin_set(&mut self.unreachable);
        renames.rekey_reference_map(&mut self.tracked);
        renames.rekey_reference_map(&mut self.held);
        renames.rekey_reference_map(&mut self.own_unfocused_views);
        self.awaiting_dispatch
            .retain(|origin, _| renames.renamed_origin(origin).is_none());
        for origin in requeue {
            self.queue_listing(origin);
        }

        let mut moved: Vec<(SessionReference, NotificationCall)> = Vec::new();
        let old_standing = std::mem::take(&mut self.standing);
        for (mut reference, mut entry) in old_standing {
            let old_reference = reference.clone();
            let changed = renames.apply_reference(&mut reference);
            if changed {
                entry.call.session = reference.clone();
                if let NotificationKind::NeedsReader { target, .. } = &mut entry.call.kind {
                    renames.apply_reference(target);
                }
                moved.push((old_reference, entry.call.clone()));
            }
            self.standing.insert(reference, entry);
        }
        moved.sort_by(|(left, _), (right, _)| cmp_session_ref(left, right));
        // Emit every withdrawal before any raise so a coalesced swap or chain
        // (e.g. `a <-> b` or `a -> c, b -> a`) never withdraws a newly raised
        // entry in a downstream poster keyed by `SessionReference`.
        let mut out = Vec::with_capacity(moved.len() * 2);
        for (old_reference, _) in &moved {
            out.push(NotificationChange::Withdraw(old_reference.clone()));
        }
        for (_, new_call) in moved {
            out.push(NotificationChange::raise(new_call));
        }
        out
    }

    fn tracks_origin_for_listing(&self, origin: &Outlook) -> bool {
        *origin == Outlook::Local
            || (self.hold_paired_remote_catalogs && self.access.on(origin).reads())
    }

    fn queue_listing(&mut self, origin: Outlook) {
        let request = self.listing.catch_up_origin(origin.clone());
        self.awaiting_dispatch.insert(origin, request);
    }

    fn consume_own_unfocused_view(&mut self, reference: &SessionReference) -> bool {
        let Some(count) = self.own_unfocused_views.get_mut(reference) else {
            return false;
        };
        if *count == 0 {
            self.own_unfocused_views.remove(reference);
            return false;
        }
        *count -= 1;
        if *count == 0 {
            self.own_unfocused_views.remove(reference);
        }
        true
    }

    fn withdraw_for_focused_session(
        &mut self,
        focused: &SessionReference,
    ) -> Vec<NotificationChange> {
        self.held.remove(focused);
        let mut to_withdraw: Vec<SessionReference> = self
            .standing
            .iter()
            .filter(|(_, entry)| entry.call.target() == focused)
            .map(|(reference, _)| reference.clone())
            .collect();
        to_withdraw.sort_by(cmp_session_ref);
        let mut out = Vec::new();
        for reference in to_withdraw {
            if self.standing.remove(&reference).is_some() {
                out.push(NotificationChange::Withdraw(reference));
            }
        }
        out
    }

    fn remove_session(&mut self, reference: &SessionReference, out: &mut Vec<NotificationChange>) {
        self.tracked.remove(reference);
        self.held.remove(reference);
        self.own_unfocused_views.remove(reference);
        if self.standing.remove(reference).is_some() {
            out.push(NotificationChange::Withdraw(reference.clone()));
        }
    }

    fn reconcile_origin_listing(
        &mut self,
        origin: &Outlook,
        open_route: Option<&SessionReference>,
        setting: NotificationEvents,
        now: Instant,
    ) -> Vec<NotificationChange> {
        let sync = self
            .origin_sync
            .get(origin)
            .copied()
            .unwrap_or(OriginSync::AwaitingInitial);
        let summaries: Vec<(SessionReference, SessionSummary)> = self
            .listing
            .sessions_for(origin)
            .iter()
            .filter_map(|listed| {
                let summary = listed.readable()?;
                if summary.session.is_subagent() {
                    return None;
                }
                Some((listed.reference().clone(), summary.clone()))
            })
            .collect();
        let present: HashSet<SessionReference> = summaries
            .iter()
            .map(|(reference, _)| reference.clone())
            .collect();

        let mut out = Vec::new();
        match sync {
            OriginSync::AwaitingInitial => {
                for (reference, summary) in summaries {
                    let owes = self.owed(&reference, &summary).is_some();
                    self.tracked
                        .insert(reference, TrackedSession::from_summary(&summary, owes));
                }
                self.origin_sync.insert(origin.clone(), OriginSync::Live);
            }
            OriginSync::Reconciling => {
                self.remove_missing_sessions(origin, &present, &mut out);
                let mut sorted = summaries;
                sorted.sort_by(|(left, _), (right, _)| cmp_session_ref(left, right));
                for (reference, summary) in sorted {
                    self.reconcile_after_outage_summary(
                        &reference, &summary, open_route, setting, &mut out,
                    );
                }
                self.origin_sync.insert(origin.clone(), OriginSync::Live);
            }
            OriginSync::Live => {
                self.remove_missing_sessions(origin, &present, &mut out);
                let mut sorted = summaries;
                sorted.sort_by(|(left, _), (right, _)| cmp_session_ref(left, right));
                for (reference, summary) in sorted {
                    self.evaluate_live_summary(
                        &reference, &summary, true, open_route, setting, now, &mut out,
                    );
                }
            }
        }
        out
    }

    fn remove_missing_sessions(
        &mut self,
        origin: &Outlook,
        present: &HashSet<SessionReference>,
        out: &mut Vec<NotificationChange>,
    ) {
        let mut missing: Vec<SessionReference> = self
            .tracked
            .keys()
            .chain(self.standing.keys())
            .chain(self.held.keys())
            .filter(|reference| reference.origin == *origin && !present.contains(*reference))
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        missing.sort_by(cmp_session_ref);
        for reference in missing {
            self.remove_session(&reference, out);
        }
    }

    fn reconcile_after_outage_summary(
        &mut self,
        reference: &SessionReference,
        summary: &SessionSummary,
        open_route: Option<&SessionReference>,
        setting: NotificationEvents,
        out: &mut Vec<NotificationChange>,
    ) {
        self.held.remove(reference);
        let prev = self.tracked.get(reference).cloned();
        let prev_owed = prev.as_ref().is_some_and(|p| p.owed_intervention);
        let intervention = self.owed(reference, summary);
        let owes_now = intervention.is_some();
        let viewed_at = summary.standing_inputs.viewed_at;

        let mut raised = false;
        if !prev_owed && let Some(owed) = intervention {
            let call = NotificationCall {
                session: reference.clone(),
                title: summary.title.clone(),
                workspace: summary.session.workspace.clone(),
                kind: owed.kind(),
            };
            if call.kind.allowed_by(setting)
                && !(self.has_attention && open_route == Some(call.target()))
            {
                self.standing.insert(
                    reference.clone(),
                    StandingNotification {
                        call: call.clone(),
                        settled_at: None,
                        viewed_baseline: viewed_at,
                    },
                );
                out.push(NotificationChange::raise(call));
                raised = true;
            }
        } else if prev_owed
            && !owes_now
            && self.standing.get(reference).is_some_and(|entry| {
                matches!(entry.call.kind, NotificationKind::NeedsReader { .. })
            })
        {
            self.standing.remove(reference);
            out.push(NotificationChange::Withdraw(reference.clone()));
        }

        if !raised && let Some(entry) = self.standing.get(reference) {
            let viewed = match &entry.call.kind {
                NotificationKind::Failed | NotificationKind::Finished => {
                    viewed_at.is_some_and(|viewed| {
                        entry
                            .settled_at
                            .is_some_and(|settled_at| viewed >= settled_at)
                            && Some(viewed) > entry.viewed_baseline
                    })
                }
                NotificationKind::NeedsReader { target, .. } => {
                    target == reference && viewed_at > entry.viewed_baseline
                }
            };
            if viewed {
                self.standing.remove(reference);
                out.push(NotificationChange::Withdraw(reference.clone()));
            }
        }

        self.tracked.insert(
            reference.clone(),
            TrackedSession::from_summary(summary, owes_now),
        );
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is an orthogonal input to one pure state transition"
    )]
    fn evaluate_live_summary(
        &mut self,
        reference: &SessionReference,
        summary: &SessionSummary,
        from_listing: bool,
        open_route: Option<&SessionReference>,
        setting: NotificationEvents,
        now: Instant,
        out: &mut Vec<NotificationChange>,
    ) {
        if summary.session.is_subagent() {
            return;
        }
        let prev = self.tracked.get(reference).cloned();
        let prev_owed = prev.as_ref().is_some_and(|p| p.owed_intervention);
        let prev_latest_turn = prev.as_ref().and_then(|p| p.latest_turn);
        let prev_viewed_at = prev.as_ref().and_then(|p| p.viewed_at);
        let prev_working = prev.as_ref().is_some_and(|p| p.working);

        let intervention = self.owed(reference, summary);
        let owes_now = intervention.is_some();
        let latest_turn = summary.standing_inputs.latest_turn;
        let viewed_at = summary.standing_inputs.viewed_at;
        let working = summary.session.working_since.is_some();
        let monitoring = summary.session.monitoring_since.is_some();

        // 1. Handle `viewed_at` advancing.
        let mut own_view_absorbed = false;
        if viewed_at > prev_viewed_at {
            if self.consume_own_unfocused_view(reference) {
                own_view_absorbed = true;
                if let Some(held) = self.held.get_mut(reference) {
                    held.viewed_baseline = viewed_at;
                }
                if let Some(entry) = self.standing.get_mut(reference) {
                    entry.viewed_baseline = viewed_at;
                }
            } else {
                if let Some(held) = self.held.get(reference)
                    && viewed_at.is_some_and(|viewed| {
                        viewed >= held.settled_at && Some(viewed) > held.viewed_baseline
                    })
                {
                    self.held.remove(reference);
                }
                if let Some(entry) = self.standing.get(reference) {
                    let withdrawn = match &entry.call.kind {
                        NotificationKind::Failed | NotificationKind::Finished => viewed_at
                            .is_some_and(|viewed| {
                                entry
                                    .settled_at
                                    .is_some_and(|settled_at| viewed >= settled_at)
                                    && Some(viewed) > entry.viewed_baseline
                            }),
                        NotificationKind::NeedsReader { target, .. } => {
                            target == reference && viewed_at > entry.viewed_baseline
                        }
                    };
                    if withdrawn {
                        self.standing.remove(reference);
                        out.push(NotificationChange::Withdraw(reference.clone()));
                    }
                }
            }
        }

        // 2. Cancel a held `Finished` if the Session is now Monitoring, began
        //    Working again, or an authoritative listing confirms this Turn
        //    left it Working or Monitoring.
        if let Some(held) = self.held.get(reference)
            && held.kind == HeldOutcomeKind::Finished
        {
            let same_settled_turn =
                latest_turn.and_then(|turn| turn.settled_at) == Some(held.settled_at);
            let cancel = monitoring
                || (!prev_working && working)
                || (from_listing && same_settled_turn && (working || monitoring));
            if cancel {
                self.held.remove(reference);
            }
        }
        //    One whose hold elapsed before the Session was heard to go idle
        //    is held afresh from now, since Monitoring is heard after that.
        if !working
            && let Some(held) = self.held.get_mut(reference)
            && held.due_at.is_none()
        {
            held.due_at = Some(now + self.outcome_hold_delay);
        }

        // 3. Evaluate `NeedsReader` transitions (called immediately).
        if !prev_owed && let Some(owed) = intervention {
            self.held.remove(reference);
            let call = NotificationCall {
                session: reference.clone(),
                title: summary.title.clone(),
                workspace: summary.session.workspace.clone(),
                kind: owed.kind(),
            };
            if call.kind.allowed_by(setting)
                && !(self.has_attention && open_route == Some(call.target()))
            {
                self.standing.insert(
                    reference.clone(),
                    StandingNotification {
                        call: call.clone(),
                        settled_at: None,
                        viewed_baseline: viewed_at,
                    },
                );
                out.push(NotificationChange::raise(call));
            }
        } else if prev_owed
            && !owes_now
            && self.standing.get(reference).is_some_and(|entry| {
                matches!(entry.call.kind, NotificationKind::NeedsReader { .. })
            })
        {
            self.standing.remove(reference);
            out.push(NotificationChange::Withdraw(reference.clone()));
        }

        // 4. Evaluate newly settled Turn outcomes (`Failed`, `Finished`).
        if let Some(latest) = latest_turn
            && let Some(settled_at) = latest.settled_at
            && prev_latest_turn != Some(latest)
        {
            self.held.remove(reference);
            let candidate = match latest.status {
                TurnStatus::Failed => Some(HeldOutcomeKind::Failed),
                TurnStatus::Completed => {
                    if monitoring || (from_listing && working) {
                        None
                    } else {
                        Some(HeldOutcomeKind::Finished)
                    }
                }
                TurnStatus::Interrupted | TurnStatus::Active | TurnStatus::Unknown => None,
            };
            if let Some(kind) = candidate {
                let notification_kind = kind.to_notification_kind();
                let allowed = notification_kind.allowed_by(setting);
                let suppressed_by_focus = self.has_attention && open_route == Some(reference);
                let already_viewed_by_other =
                    if viewed_at.is_some_and(|viewed| viewed >= settled_at) {
                        if own_view_absorbed {
                            false
                        } else {
                            !self.consume_own_unfocused_view(reference)
                        }
                    } else {
                        false
                    };
                if allowed && !suppressed_by_focus && !already_viewed_by_other {
                    self.held.insert(
                        reference.clone(),
                        HeldOutcome {
                            kind,
                            settled_at,
                            due_at: Some(now + self.outcome_hold_delay),
                            viewed_baseline: viewed_at,
                        },
                    );
                }
            }
        }

        // 5. Record updated baseline.
        self.tracked.insert(
            reference.clone(),
            TrackedSession::from_summary(summary, owes_now),
        );
    }
}

impl TrackedSession {
    /// The baseline `summary` gives, the tree it heads owing the reader as
    /// `owed_intervention` says.
    fn from_summary(summary: &SessionSummary, owed_intervention: bool) -> Self {
        let inputs = &summary.standing_inputs;
        Self {
            title: summary.title.clone(),
            workspace: summary.session.workspace.clone(),
            owed_intervention,
            latest_turn: inputs.latest_turn,
            viewed_at: inputs.viewed_at,
            working: summary.session.working_since.is_some(),
            monitoring: summary.session.monitoring_since.is_some(),
        }
    }
}

/// An Intervention a tree owes the reader, and the Session choosing its
/// Notification opens.
struct OwedIntervention {
    intervention: InterventionKind,
    target: SessionReference,
    by_subagent: bool,
}

impl OwedIntervention {
    fn kind(self) -> NotificationKind {
        NotificationKind::NeedsReader {
            intervention: self.intervention,
            target: self.target,
            by_subagent: self.by_subagent,
        }
    }
}

/// The first Intervention the tree headed by `heading` owes the reader, as
/// `inputs` say: its own, then each Subagent's. Answers the Session choosing
/// it opens — a Subagent's own where `pairings` reach it, and otherwise the
/// heading Session — and whether a Subagent owes it. What a Subagent on a
/// Remote in `unreachable` owes counts for nothing while that Remote does
/// not answer, nor anything on one that, as `access` says, does not let this
/// side answer it.
fn first_owed_intervention(
    heading: &SessionReference,
    inputs: &SessionStandingInputs,
    pairings: &Pairings,
    unreachable: &HashSet<Outlook>,
    access: &KnownAccess,
) -> Option<OwedIntervention> {
    let own = |intervention| OwedIntervention {
        intervention,
        target: heading.clone(),
        by_subagent: false,
    };
    let answerable = access.on(&heading.origin).operates();
    if answerable && !inputs.pending_approvals.is_empty() {
        return Some(own(InterventionKind::Approval));
    }
    if answerable && !inputs.pending_questionnaires.is_empty() {
        return Some(own(InterventionKind::Questionnaire));
    }
    for subagent in &inputs.subagent_interventions {
        let intervention = if !subagent.pending_approvals.is_empty() {
            InterventionKind::Approval
        } else if !subagent.pending_questionnaires.is_empty() {
            InterventionKind::Questionnaire
        } else {
            continue;
        };
        let target = match pairings.reach(Named::interventions(&heading.origin, subagent)) {
            Reach::Paired(lives_on) => {
                if (lives_on != heading.origin && unreachable.contains(&lives_on))
                    || !access.on(&lives_on).operates()
                {
                    continue;
                }
                SessionReference::new(lives_on, subagent.session_id)
            }
            Reach::NotPaired { .. } if !answerable => continue,
            Reach::NotPaired { .. } => heading.clone(),
        };
        return Some(OwedIntervention {
            intervention,
            target,
            by_subagent: true,
        });
    }
    None
}

fn cmp_session_ref(left: &SessionReference, right: &SessionReference) -> Ordering {
    left.origin
        .cmp(&right.origin)
        .then_with(|| left.session_id.as_uuid().cmp(&right.session_id.as_uuid()))
}
