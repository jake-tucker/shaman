//! The open Session as it lands: the route the reader chose, the projection
//! a Client keeps of that Session's stream once it hydrates, and what each
//! event of the stream came to.

use std::{path::PathBuf, time::Instant};

use shaman_protocol::{
    ActivityStatus, Outlook, SessionChange, SessionId, SessionReference, SessionSnapshot,
    SessionUpdate, WorkspaceId, session_projection::apply_update,
};

use crate::events::SessionEvent;

mod revisions;
#[cfg(test)]
mod tests;

pub use revisions::EntryRevisions;

/// Client-side projection of one provider-neutral Session stream.
#[derive(Clone, Debug)]
pub struct SessionProjection {
    snapshot: SessionSnapshot,
    /// How far each entry has moved since the snapshot landed.
    revisions: EntryRevisions,
}

/// Why an update from a Session's stream could not land on the projection
/// held of it, in words a reader may be shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateRefused(String);

impl std::fmt::Display for UpdateRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for UpdateRefused {}

impl SessionProjection {
    pub(crate) fn new(snapshot: SessionSnapshot) -> Self {
        Self {
            snapshot,
            revisions: EntryRevisions::default(),
        }
    }

    pub fn snapshot(&self) -> &SessionSnapshot {
        &self.snapshot
    }

    /// How far each entry of the Transcript has moved since the snapshot
    /// landed.
    pub fn revisions(&self) -> &EntryRevisions {
        &self.revisions
    }

    pub fn session_id(&self) -> SessionId {
        self.snapshot.session.id
    }

    /// Applies the next update from the Session's stream. A snapshot read
    /// out of band, such as the one a submission reconciles against, may land
    /// ahead of the stream; the updates it already covers are passed over
    /// until the stream catches up to it. Answers whether the update landed.
    pub(crate) fn apply(&mut self, update: SessionUpdate) -> Result<bool, UpdateRefused> {
        if update.session_id != self.session_id() {
            return Err(UpdateRefused(
                "Session update targeted a different Session".to_owned(),
            ));
        }
        if update.revision <= self.snapshot.revision {
            return Ok(false);
        }
        apply_update(&mut self.snapshot, &update)
            .map_err(|error| UpdateRefused(format!("{error:#}")))?;
        self.revisions.take(&update.changes, update.revision);
        Ok(true)
    }
}

/// The Session the main view has open: the route the reader chose, and the
/// projection of that Session once its snapshot has landed.
#[derive(Clone, Debug, Default)]
pub struct OpenSession {
    /// The Session the main view has open, and `None` on the Landing.
    ///
    /// This is the route the reader chose rather than a question about what
    /// has loaded: opening a Session sets it on the frame they ask, and the
    /// projection below catches up when the snapshot lands. Every reading of
    /// *which* Session the reader is in comes from here — the Sidebar's open
    /// highlight, the composer the keys write into, and what the Sidebar's
    /// own Enter takes to be the Session already open.
    route: Option<SessionReference>,
    /// The Session the main view draws from, present only once the route has
    /// hydrated, with its origin-qualified reference. A route without one is
    /// a Session still loading, and everything a Session is read for stands
    /// down until the snapshot arrives rather than answering for the Session
    /// left behind.
    hydrated: Option<(SessionReference, SessionProjection)>,
    /// Whether what the Session's stream sends is passed over: from the
    /// moment the reader leaves a Session until the one they go to attaches,
    /// whatever the stream left behind sends would land on the wrong one.
    events_blocked: bool,
    /// Why the open route could not hydrate, if its newest attach failed.
    ///
    /// This is client presentation, not Session history: it never enters a
    /// snapshot, Activity, Turn, or protocol event. Keeping it beside the
    /// optimistic route lets that route retain its composer while the main
    /// content speaks the refusal in the Transcript's visual language.
    opening_error: Option<String>,
    /// Whether the route still on its way says so yet.
    loading: OpeningLoading,
    /// Whether the unhydrated open route is waiting for its Unreachable
    /// Remote to answer again, so it opens automatically once the Remote
    /// answers if the reader is still here.
    waiting_for_remote: bool,
}

/// Whether a Session the main view is carried into, and has not read yet,
/// says it is loading. It says nothing for a quiet time first, since one read
/// from a Server close by lands in milliseconds and a word flashed for that
/// long is only noise; the runtime's timer wakes a Client as the quiet time
/// ends ([`OpenSession::loading_deadline`]). Once the Session arrives, fails to
/// open, is left or its Server shuts down, there is nothing to say.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OpeningLoading {
    /// No Session is on its way.
    #[default]
    Quiet,
    /// One is, and says nothing until this moment.
    QuietUntil(Instant),
    /// One is, and has been for its quiet time: it says so.
    Said,
}

/// What one event from the open Session's stream came to.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionEventTaken {
    /// Whether it moved anything: an update the Session already holds, or
    /// any event while Session events are blocked, is passed over with all
    /// it would set off.
    pub landed: bool,
    /// The Session the event hydrated the main view with, where it was a
    /// snapshot, and whether that Session replaced another one there.
    pub hydrated: Option<Hydrated>,
    /// The root Session to report Viewed, where the event Settled one of its
    /// Turns or replaced it with a recovery snapshot.
    pub viewed: Option<SessionReference>,
    /// Whether the update passed over a change this build does not know,
    /// which says the Session's Server is newer than it (ADR-0078).
    pub passed_over_a_change: bool,
    /// The Workspace the open Session Moved out of, while its stream was down
    /// or as the update said.
    pub left_workspace: Option<WorkspaceId>,
    /// Where a Move that could not apply when its Turn settled was going,
    /// and why it could not.
    pub move_failed: Option<MoveFailure>,
    /// Where each Move the update settled, however it settled, was going.
    pub moves_settled_to: Vec<PathBuf>,
    /// Whether the Session's Agent Selection may have changed: a snapshot
    /// replaces it wholesale, and an update may say so.
    pub agent_selection_changed: bool,
    /// Whether a Turn began. A snapshot reports none: it carries a Session's
    /// Turns rather than the news of one starting.
    pub turn_began: bool,
}

/// A Move that could not apply when its Turn settled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MoveFailure {
    /// Where the Move was taking the Session.
    pub destination: PathBuf,
    /// Why it could not, in Shaman's words, where it said.
    pub error: Option<String>,
}

/// Why an attach of the route failed, as its Server answered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttachFailure {
    /// Why, in the words the reader is shown.
    pub error: String,
    /// Whether the Server said it holds no Session by that id.
    pub session_not_found: bool,
    /// Whether the Session's Remote could not be reached to answer the
    /// attach, so the route waits for that Remote to answer again instead of
    /// failing to open.
    pub remote_unreachable: bool,
}

impl AttachFailure {
    /// An attach that failed for `error`, where the Server did not say it
    /// holds no such Session and the failure was not an Unreachable Remote.
    pub fn other(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            session_not_found: false,
            remote_unreachable: false,
        }
    }

    /// An attach to a Remote's Session that failed because that Remote could
    /// not be reached.
    pub fn remote_unreachable(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            session_not_found: false,
            remote_unreachable: true,
        }
    }
}

/// What a Client shows in the main view while opening a Session of `remote`
/// that it does not hold and `remote` is Unreachable.
pub fn waiting_for_remote_text(remote: &str) -> String {
    format!("{remote} is unreachable. This session opens when it answers.")
}

/// A snapshot landed as the open Session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hydrated {
    pub reference: SessionReference,
    /// Whether another Session was the one hydrated before, which is what
    /// takes away whatever browsed that one.
    pub replaced_another: bool,
}

impl OpenSession {
    /// The route the main view has open, hydrated or not; `None` on the
    /// Landing.
    pub fn route(&self) -> Option<&SessionReference> {
        self.route.as_ref()
    }

    /// The open Session's projection, present only once its route hydrated.
    pub fn projection(&self) -> Option<&SessionProjection> {
        self.hydrated.as_ref().map(|(_, projection)| projection)
    }

    /// The hydrated Session's snapshot.
    pub fn snapshot(&self) -> Option<&SessionSnapshot> {
        self.projection().map(SessionProjection::snapshot)
    }

    /// The origin-qualified reference of the hydrated Session, and so `Some`
    /// exactly when [`Self::projection`] is.
    pub fn reference(&self) -> Option<&SessionReference> {
        self.hydrated.as_ref().map(|(reference, _)| reference)
    }

    /// Whether the Session the main view has open is still on its way: the
    /// reader has been carried into it and its snapshot has not landed.
    pub fn is_loading(&self) -> bool {
        self.route.is_some() && self.hydrated.is_none()
    }

    /// Why the open route could not hydrate, if its newest attach failed.
    pub fn opening_error(&self) -> Option<&str> {
        self.opening_error.as_deref()
    }

    /// The Unreachable Remote this unhydrated open route is waiting on to
    /// answer, if any.
    pub fn waiting_for_remote(&self) -> Option<&str> {
        (self.waiting_for_remote && self.hydrated.is_none())
            .then(|| self.route.as_ref()?.origin.remote_name())
            .flatten()
    }

    /// What the main view reads while this unhydrated open route waits for
    /// its Unreachable Remote to answer, if it is waiting on one.
    pub fn waiting_for_remote_message(&self) -> Option<String> {
        self.waiting_for_remote().map(waiting_for_remote_text)
    }

    /// Whether what the Session's stream sends is passed over for now, so a
    /// Client can tell before an event whether it will land at all.
    pub fn events_blocked(&self) -> bool {
        self.events_blocked
    }

    /// The Session already open, where opening it again would only uncover
    /// it rather than retry a failed attach: what every list that opens a
    /// Session leaves be.
    pub fn settled_route(&self) -> Option<&SessionReference> {
        self.route.as_ref().filter(|_| self.opening_error.is_none())
    }

    /// Carries the route into `target` at once, before anything of it has
    /// loaded. The projection the reader was reading is let go of rather than
    /// redrawn under a Session it is not, and what the stream left behind
    /// sends is passed over until the target attaches.
    /// When `remote_unreachable` is true on a Remote route, the route waits
    /// for that Remote to answer instead of showing Loading; otherwise it
    /// says it is loading from `loading_from` on, should it still be on its
    /// way then.
    pub(crate) fn open_route(
        &mut self,
        target: SessionReference,
        loading_from: Instant,
        remote_unreachable: bool,
    ) {
        let waiting = remote_unreachable && target.origin.remote_name().is_some();
        self.hydrated = None;
        self.route = Some(target);
        self.opening_error = None;
        self.events_blocked = true;
        self.waiting_for_remote = waiting;
        self.loading = if waiting {
            OpeningLoading::Quiet
        } else {
            OpeningLoading::QuietUntil(loading_from)
        };
    }

    /// Marks the unhydrated Remote route as waiting for its Unreachable
    /// Remote to answer, clearing any loading indicator or error.
    pub(crate) fn wait_for_remote(&mut self) {
        if self.hydrated.is_none()
            && self
                .route
                .as_ref()
                .is_some_and(|route| route.origin.remote_name().is_some())
        {
            self.waiting_for_remote = true;
            self.opening_error = None;
            self.loading = OpeningLoading::Quiet;
        }
    }

    /// If this unhydrated route was waiting on `origin`, resumes opening it
    /// now that `origin` answers again, returning the route to attach.
    pub(crate) fn resume_waiting_for_remote(
        &mut self,
        origin: &Outlook,
        loading_from: Instant,
    ) -> Option<SessionReference> {
        if !self.waiting_for_remote || self.hydrated.is_some() {
            return None;
        }
        let route = self
            .route
            .as_ref()
            .filter(|route| route.origin == *origin)?;
        self.waiting_for_remote = false;
        self.opening_error = None;
        self.loading = OpeningLoading::QuietUntil(loading_from);
        Some(route.clone())
    }

    /// Has the route whose attach failed on its way again, answering it to
    /// attach; `None` where none failed.
    pub(crate) fn retry_failed(&mut self, loading_from: Instant) -> Option<SessionReference> {
        if self.hydrated.is_some() || self.opening_error.take().is_none() {
            return None;
        }
        self.loading = OpeningLoading::QuietUntil(loading_from);
        self.route.clone()
    }

    /// Whether the route still on its way says so yet.
    pub fn loading(&self) -> OpeningLoading {
        self.loading
    }

    /// Whether the route says it is loading at `now`, on the clock of a
    /// Client that draws by its own: once its quiet time has ended, whether
    /// or not the runtime's timer has said so yet.
    pub fn says_loading_at(&self, now: Instant) -> bool {
        match self.loading {
            OpeningLoading::Quiet => false,
            OpeningLoading::QuietUntil(until) => now >= until,
            OpeningLoading::Said => true,
        }
    }

    /// When the route still quiet on its way is to say it is loading, which a
    /// Client wants the runtime to wake it at.
    pub fn loading_deadline(&self) -> Option<Instant> {
        match self.loading {
            OpeningLoading::QuietUntil(until) => Some(until),
            OpeningLoading::Quiet | OpeningLoading::Said => None,
        }
    }

    /// The quiet time may have ended at `now`, as the runtime's timer says:
    /// the route says it is loading where it has. A wake ahead of its time
    /// changes nothing.
    pub(crate) fn loading_delay_elapsed(&mut self, now: Instant) {
        if self.says_loading_at(now) && self.loading != OpeningLoading::Quiet {
            self.loading = OpeningLoading::Said;
        }
    }

    /// There is nothing on its way to say anything of.
    pub(crate) fn stop_loading(&mut self) {
        self.loading = OpeningLoading::Quiet;
    }

    /// Leaves the Session the main view had open, loading or hydrated, and
    /// answers whether there was one.
    pub(crate) fn leave_route(&mut self) -> bool {
        self.hydrated = None;
        self.opening_error = None;
        self.loading = OpeningLoading::Quiet;
        self.waiting_for_remote = false;
        self.route.take().is_some()
    }

    /// Passes over what the Session's stream sends until a Session attaches.
    pub(crate) fn block_events(&mut self) {
        self.events_blocked = true;
    }

    /// Takes what the Session's stream sends again, as a Session attaching
    /// does.
    pub(crate) fn unblock_events(&mut self) {
        self.events_blocked = false;
    }

    /// Keeps the route open while saying why it could not hydrate.
    pub(crate) fn fail_opening(&mut self, error: &str) {
        self.opening_error = Some(format!("Could not load session: {error}"));
        self.loading = OpeningLoading::Quiet;
        self.waiting_for_remote = false;
    }

    /// Takes `event` from the open Session's stream, which lives where its
    /// route says, or on the Server the Outlook `outlook` names where a
    /// Session arrives with no route of its own, and says what it came to.
    pub(crate) fn take_event(
        &mut self,
        outlook: &Outlook,
        event: SessionEvent,
    ) -> Result<SessionEventTaken, UpdateRefused> {
        if self.events_blocked {
            return Ok(SessionEventTaken::default());
        }
        let mut taken = SessionEventTaken {
            viewed: self.viewed_by(&event),
            ..SessionEventTaken::default()
        };
        match event {
            SessionEvent::Snapshot(snapshot) => {
                // A snapshot of the Session already open, standing somewhere
                // else than it did, Moved while its stream was down.
                taken.left_workspace = self
                    .snapshot()
                    .map(|open| &open.session)
                    .filter(|open| {
                        open.id == snapshot.session.id
                            && (open.workspace.id != snapshot.session.workspace.id
                                || open.execution_directory != snapshot.session.execution_directory)
                    })
                    .map(|open| open.workspace.id.clone());
                // The route says where the Session lives, which may be a
                // Server other than the one the Outlook is turned toward: a
                // remote Subagent opened from its parent's tree. A Session
                // arriving with no route of its own, as a claim's does, is
                // the Outlook's.
                let origin = self
                    .route
                    .as_ref()
                    .filter(|route| route.session_id == snapshot.session.id)
                    .map_or(outlook, |route| &route.origin);
                let reference = SessionReference::new(origin.clone(), snapshot.session.id);
                let replaced_another = self.projection().map(SessionProjection::session_id)
                    != Some(snapshot.session.id);
                self.route = Some(reference.clone());
                self.opening_error = None;
                self.loading = OpeningLoading::Quiet;
                self.waiting_for_remote = false;
                self.hydrated = Some((reference.clone(), SessionProjection::new(*snapshot)));
                taken.hydrated = Some(Hydrated {
                    reference,
                    replaced_another,
                });
                taken.agent_selection_changed = true;
            }
            SessionEvent::Updated(update) => {
                taken.passed_over_a_change = update.skips_a_change();
                let Some((_, projection)) = self.hydrated.as_mut() else {
                    return Err(UpdateRefused(
                        "Session update arrived before its snapshot".to_owned(),
                    ));
                };
                // The Workspace a Move leaves, read before the Move is taken.
                taken.left_workspace = update
                    .changes
                    .iter()
                    .any(|change| matches!(change, SessionChange::Moved { .. }))
                    .then(|| projection.snapshot().session.workspace.id.clone());
                for change in &update.changes {
                    match change {
                        SessionChange::MoveSettled {
                            status, to, error, ..
                        } => {
                            let destination = to.execution_directory.path.clone();
                            if *status == ActivityStatus::Failed && taken.move_failed.is_none() {
                                taken.move_failed = Some(MoveFailure {
                                    destination: destination.clone(),
                                    error: error.clone(),
                                });
                            }
                            taken.moves_settled_to.push(destination);
                        }
                        SessionChange::AgentSelectionChanged { .. } => {
                            taken.agent_selection_changed = true;
                        }
                        SessionChange::TurnAdded { .. } => taken.turn_began = true,
                        _ => {}
                    }
                }
                if !projection.apply(update)? {
                    return Ok(SessionEventTaken {
                        passed_over_a_change: taken.passed_over_a_change,
                        ..SessionEventTaken::default()
                    });
                }
            }
            SessionEvent::Refreshing => {
                // Keep the last rendered Session intact until the fresh
                // snapshot arrives; nothing new in the transcript landed yet.
                return Ok(SessionEventTaken::default());
            }
        }
        taken.landed = true;
        Ok(taken)
    }

    /// The root Session to report Viewed when this event Settles one of its
    /// Turns or replaces it with a recovery snapshot. A fresh snapshot closes
    /// the gap while the subscription was down; neither case applies while a
    /// Subagent is open.
    fn viewed_by(&self, event: &SessionEvent) -> Option<SessionReference> {
        let (reference, projection) = self.hydrated.as_ref()?;
        if projection.snapshot().session.is_subagent() {
            return None;
        }
        let viewed = match event {
            SessionEvent::Snapshot(_) => true,
            SessionEvent::Updated(update) => update.changes.iter().any(|change| match change {
                SessionChange::TurnAdded { turn } => turn.status.is_terminal(),
                SessionChange::TurnStatusChanged { status, .. } => status.is_terminal(),
                _ => false,
            }),
            SessionEvent::Refreshing => false,
        };
        viewed.then(|| reference.clone())
    }

    /// Re-keys the open route and hydrated projection in one atomic pass when
    /// Remotes are renamed, keeping the Session and its Transcript intact in
    /// place.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if let Some(route) = &mut self.route {
            renames.apply_reference(route);
        }
        if let Some((reference, _)) = &mut self.hydrated {
            renames.apply_reference(reference);
        }
    }
}
