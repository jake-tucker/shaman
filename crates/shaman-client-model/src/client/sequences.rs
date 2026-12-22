//! What a reader does to where the main view stands — opening a Session,
//! leaving for the Landing, moving the Landing to another Server — and what
//! they ask of the open Session itself, compacting it or Moving it, each as
//! one sequence whose order the model keeps.

use std::path::PathBuf;

use shaman_protocol::{
    CompactSessionRequest, MoveDestination, MoveOutcome, MoveSessionRequest, Origin,
    SessionReference, Workspace,
};

use super::{AvailabilityContext, ClientModel, CommandAvailability};
use crate::{
    commands::SemanticCommandId,
    destination::DestinationPurpose,
    draft::{DraftKey, LeftBehind},
    entrance::{Applied, ClientTransition},
    moves::move_pending_acknowledgement,
    submission::ProvisionalSession,
};

/// The words the composer line gives a Worktree preparation the Landing's
/// intent was left behind by.
const INTENT_LEFT: &str = "Worktree preparation left in its previous context; draft retained";

impl ClientModel {
    /// Carries the main view into `target` at once, at `now`, before anything
    /// of it has loaded: a claim standing is given up, and withdrawals owed in
    /// the Session left are forgotten.
    pub(crate) fn open_session(
        &mut self,
        target: SessionReference,
        now: std::time::Instant,
    ) -> Option<ProvisionalSession> {
        let prev_origin = self.open_origin().clone();
        self.set_session_refreshing(prev_origin, false);
        let released = self.abandon_provisional_session();
        self.submissions.forget_withdrawals();
        let draft = DraftKey::Session(target.clone());
        self.open_route(target, now);
        self.keys.close();
        self.clear_composer_line();
        self.submissions.say_owed_refusal(&draft);
        released
    }

    /// Leaves the Session the main view had open, loading or hydrated, and
    /// any claim standing in its place; a refusal owed to the Landing is said
    /// as the Landing comes back into view.
    /// Answers whether a Session was open, and the claim let go of.
    pub(crate) fn leave_session(&mut self) -> (bool, Option<ProvisionalSession>) {
        let prev_origin = self.open_origin().clone();
        self.set_session_refreshing(prev_origin, false);
        let released = self.abandon_provisional_session();
        self.submissions.forget_withdrawals();
        self.submissions.say_owed_refusal(&DraftKey::Landing);
        (self.leave_route(), released)
    }

    /// Returns to the Landing as it was left, its draft and the Agent it
    /// begins with among the rest. The Session left keeps its own draft; a
    /// command spelled in a composer is its Client's to take back out of it.
    pub(crate) fn open_landing(&mut self) -> (bool, Option<ProvisionalSession>) {
        self.clear_composer_line();
        self.keys.close();
        let (left, released) = self.leave_session();
        if left {
            self.block_session_events();
        } else {
            self.unblock_session_events();
        }
        if let Some(unsaid) = self.landing.unsaid.take() {
            self.say(unsaid);
        }
        (left, released)
    }

    /// Whether the Landing is what the main view stands on: no Session open,
    /// loading or claimed in its place.
    pub fn landing_is_shown(&self) -> bool {
        self.open.route().is_none() && self.provisional().is_none()
    }

    /// Moves the Landing to `origin`, as the reader chose, and shows it
    /// there: the Session open is left, as leaving one for the Landing leaves
    /// it.
    pub(crate) fn move_landing(&mut self, origin: Origin) -> Applied {
        let (_, released) = self.leave_session();
        self.block_session_events();
        let left_behind = self.stand_landing_on(origin);
        self.selections.forget_session_selections();
        self.keys.close();
        self.subagent_picker.close();
        self.aside_focus.clear();
        self.clear_composer_line();
        Applied {
            released,
            left_behind,
            ..Applied::default()
        }
    }

    /// Stands the Landing on `origin`, where it last stood there, touching
    /// nothing of a Session that may be open: its Agent Selection is
    /// remembered for the Server it leaves, its Worktree intent, the Approval
    /// Posture chosen there for the next Session and the Session a Prompt on
    /// its way was asking that Server for are let go of,
    /// the Attachments its draft binds, stored there, are left behind as plain
    /// labels, and whatever was open to choose where it stands closes.
    pub(crate) fn stand_landing_on(&mut self, origin: Origin) -> LeftBehind {
        self.selections.remember_landing_for(&self.landing_origin);
        self.submissions.forget_beginning();
        self.landing.unsaid = None;
        self.landing.take_new_worktree();
        // One permissive Session must not loosen those begun after a return.
        if origin != self.landing_origin {
            self.landing.clear_approval_posture(&self.landing_origin);
        }
        let left_behind = if self.drafts.holds(&DraftKey::Landing) {
            self.drafts
                .draft_mut(DraftKey::Landing)
                .leave_attachments_behind()
        } else {
            LeftBehind::default()
        };
        // Where it never stood there, that Server says where this is, or, not
        // letting this side ask, it stands nowhere.
        let directory = self
            .why_browsing_not_allowed(&origin)
            .is_none()
            .then(|| PathBuf::from("."));
        self.landing.stand_on(
            &origin,
            (Workspace::directory(PathBuf::from(".")), directory),
        );
        self.follow_landing_to(origin);
        // What was opened to choose where it stands lists the Server it left.
        let chose_there = |purpose: Option<&DestinationPurpose>| {
            purpose.is_some_and(|purpose| !purpose.is_move())
        };
        if chose_there(self.worktree_picker.purpose()) {
            self.worktree_picker.close();
        }
        if chose_there(self.directory_browser.purpose()) {
            self.directory_browser.close();
        }
        self.selections.resume_landing_for(&self.landing_origin);
        left_behind
    }

    /// The Landing's Worktree intent was left behind by where the reader now
    /// works, so the Prompt waiting on its preparation is given back.
    pub(crate) fn leave_worktree_intent(&mut self) -> Option<ProvisionalSession> {
        let prompt_id = self.beginning_prompt_id()?;
        self.fail_pending_submission(prompt_id, INTENT_LEFT.to_owned())
    }

    /// Hands the Landing the draft of the Session `reference`, which can be
    /// worked in no more. What it attached is stored on that Session's
    /// Server, so it is left behind as plain labels where the Landing stands
    /// on another.
    pub(crate) fn recover_draft_to_landing(&mut self, reference: &SessionReference) -> LeftBehind {
        let key = DraftKey::Session(reference.clone());
        let left_behind = if reference.origin != self.landing_origin && self.drafts.holds(&key) {
            self.drafts.draft_mut(key).leave_attachments_behind()
        } else {
            LeftBehind::default()
        };
        self.drafts.recover_session_to_landing(reference.clone());
        left_behind
    }

    /// The open Session a command acts on, or `None` with the command
    /// refused in the composer line: `not_started` while the Session is still Provisional,
    /// `none_open` on the Landing.
    pub fn open_session_for(
        &mut self,
        not_started: &str,
        none_open: &str,
    ) -> Option<SessionReference> {
        let session = self.open.reference().cloned();
        if session.is_none() {
            let refusal = if self.provisional().is_some() {
                not_started
            } else {
                none_open
            };
            self.say(refusal);
        }
        session
    }

    /// Asks the open Session's Provider to compact its context now, with
    /// `instructions` for the summary where the reader gave any. What the
    /// client already knows refuses it before anything is sent, each refusal
    /// explained where the reader looks for one: no Session open yet — the
    /// Landing, or a Provisional Session the server has yet to answer — a
    /// Subagent's Session, and a Provider whose capability, as its Origin's
    /// catalog declares it, says no to a Compaction with or without
    /// instructions. Everything else, the Session being idle above all, is
    /// the server's to judge.
    pub(crate) fn compact(&mut self, instructions: Option<String>) -> ClientTransition {
        if let CommandAvailability::Unavailable(reason) = self.command_availability(
            SemanticCommandId::SessionCompact,
            &AvailabilityContext::for_desktop(),
        ) {
            self.say(reason);
            return ClientTransition::Continue;
        }
        if let Some(reason) = self.compaction_refusal(instructions.is_some()) {
            self.say(reason);
            return ClientTransition::Continue;
        }
        let Some(session) = self.open.reference().cloned() else {
            return ClientTransition::Continue;
        };
        self.clear_composer_line();
        ClientTransition::CompactSession {
            session,
            request: CompactSessionRequest { instructions },
        }
    }

    /// Asks the open Session's Server to Move it to `path`, which that
    /// Server reads against where the Session works; where no path was
    /// typed, answers the Session a Client opens its Move picker on. A
    /// Sidekick's Session, which `sidekicks` says it is, never moves.
    pub(crate) fn move_open_session(
        &mut self,
        path: Option<PathBuf>,
        sidekicks: bool,
    ) -> (ClientTransition, Option<SessionReference>) {
        let context = AvailabilityContext {
            in_sidekick_workspace: sidekicks,
            ..AvailabilityContext::for_desktop()
        };
        if let CommandAvailability::Unavailable(reason) =
            self.command_availability(SemanticCommandId::SessionMove, &context)
        {
            self.say(reason);
            return (ClientTransition::Continue, None);
        }
        let Some(session) = self.open.reference().cloned() else {
            return (ClientTransition::Continue, None);
        };
        match path {
            Some(path) => (
                self.move_session(session, MoveDestination::Directory { path }),
                None,
            ),
            None => {
                self.clear_composer_line();
                (ClientTransition::Continue, Some(session))
            }
        }
    }

    /// Asks `session`'s Server to Move it to `destination`. Whatever it
    /// answers is said in the composer line, and reaches every Client viewing
    /// the Session on its own stream.
    pub(crate) fn move_session(
        &mut self,
        session: SessionReference,
        destination: MoveDestination,
    ) -> ClientTransition {
        self.clear_composer_line();
        self.moves.ask(session.clone());
        ClientTransition::MoveSession {
            session,
            request: MoveSessionRequest { destination },
        }
    }

    /// Whether this Client has asked `session`'s Server to Move it and not
    /// heard back.
    pub fn is_moving(&self, session: &SessionReference) -> bool {
        self.moves.contains(session)
    }

    /// Takes what a Session's Server made of a Move this Client asked of it,
    /// said beneath the composer of that Session if it is still the one open.
    pub(crate) fn take_move_outcome(&mut self, session: &SessionReference, outcome: MoveOutcome) {
        self.moves.answered(session);
        if self.open.reference() != Some(session) {
            return;
        }
        let acknowledged = match outcome {
            MoveOutcome::Moved { .. } => None,
            MoveOutcome::AlreadyThere { .. } => Some("The session already works there.".to_owned()),
            MoveOutcome::PendingCancelled { .. } => Some(
                "The pending move is cancelled, and the session stays where it works.".to_owned(),
            ),
            // The Session's stream may have heard this Move settle already,
            // whose answer is then old news.
            MoveOutcome::Pending { session, .. } => session
                .session
                .pending_move
                .filter(|pending| !self.move_has_settled(pending.activity_id))
                .map(|pending| move_pending_acknowledgement(&pending.destination.path)),
            MoveOutcome::Unknown => {
                Some("The move came to something this Shaman does not know.".to_owned())
            }
        };
        if acknowledged.is_some() {
            self.set_composer_line(acknowledged);
        }
    }

    /// A Session's Server refused a Move this Client asked of it, said
    /// beneath that Session's composer if it is still the one open.
    pub(crate) fn take_move_refusal(&mut self, session: &SessionReference, error: String) {
        self.moves.answered(session);
        if self.open.reference() == Some(session) {
            self.say(error);
        }
    }

    /// Whether the open Session's Transcript holds the Move `activity_id`
    /// settled.
    fn move_has_settled(&self, activity_id: shaman_protocol::ActivityId) -> bool {
        self.open.snapshot().is_some_and(|snapshot| {
            snapshot.activities.iter().any(|activity| {
                activity.id() == activity_id
                    && activity.status() != Some(shaman_protocol::ActivityStatus::Active)
            })
        })
    }

    /// An operation asked of the Session open as `asked_from` failed, which
    /// is said beneath its composer and no other's. A Watch stop that failed
    /// stopped nothing, so the gesture is offered again.
    pub(crate) fn take_operation_failure(
        &mut self,
        asked_from: Option<&SessionReference>,
        error: String,
    ) {
        if self.open.reference() != asked_from {
            return;
        }
        self.forget_watch_stop();
        self.say(error);
    }

    /// Cancelling `prompt_id` in `session` failed (for instance, the Prompt
    /// already started or its Remote could not be reached): drop only that
    /// prompt's awaited edit without touching the draft or any other awaited
    /// edit, and report the error beneath `session`'s composer if it is open.
    pub(crate) fn take_prompt_cancel_failure(
        &mut self,
        session: &SessionReference,
        prompt_id: shaman_protocol::PromptId,
        error: String,
    ) {
        self.submissions.forget_edit(session, prompt_id);
        if self.open.reference() == Some(session) {
            self.say(error);
        }
    }
}
