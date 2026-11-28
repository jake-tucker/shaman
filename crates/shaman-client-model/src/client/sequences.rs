//! What a reader does to where the main view stands — opening a Session,
//! leaving for the Landing, turning the Outlook — and what they ask of the
//! open Session itself, compacting it or Moving it, each as one sequence
//! whose order the model keeps.

use std::path::PathBuf;

use shaman_protocol::{
    CompactSessionRequest, MoveDestination, MoveOutcome, MoveSessionRequest, Outlook,
    SessionReference,
};

use super::ClientModel;
use crate::{
    compaction::{CompactionRefusal, compaction_refusal_text},
    draft::DraftKey,
    entrance::ClientTransition,
    moves::move_pending_acknowledgement,
    submission::ProvisionalSession,
    text_binding::BoundAttachment,
};

/// The words the composer line gives a Worktree preparation the Landing's
/// intent was left behind by.
const INTENT_LEFT: &str = "Worktree preparation left in its previous context; draft retained";

/// What turning the Outlook came to.
#[derive(Debug, Default)]
pub(crate) struct Turned {
    pub(crate) released: Option<ProvisionalSession>,
    /// The Attachments the Landing's draft no longer binds, its labels
    /// standing as plain text, and those its history no longer binds.
    pub(crate) left_behind: (Vec<BoundAttachment>, Vec<BoundAttachment>),
}

impl ClientModel {
    /// Carries the main view into `target` at once, before anything of it has
    /// loaded: a claim standing is given up, and withdrawals owed in the
    /// Session left are forgotten.
    pub(crate) fn open_session(&mut self, target: SessionReference) -> Option<ProvisionalSession> {
        let released = self.abandon_provisional_session();
        self.submissions.forget_withdrawals();
        self.open_route(target);
        self.keys.close();
        self.clear_composer_line();
        released
    }

    /// Leaves the Session the main view had open, loading or hydrated, and
    /// any claim standing in its place; a refusal owed to the Landing is said
    /// as the Landing comes back into view, with the draft it hands back.
    /// Answers whether a Session was open, and the claim let go of.
    pub(crate) fn leave_session(&mut self) -> (bool, Option<ProvisionalSession>) {
        let released = self.abandon_provisional_session();
        self.submissions.forget_withdrawals();
        self.deliver_deferred_refusal();
        (self.leave_route(), released)
    }

    /// Opens the Landing with a cleared composer, carrying over whatever
    /// Agent was chosen for the Session being left.
    pub(crate) fn open_landing(&mut self) -> (bool, Option<ProvisionalSession>) {
        let inherited = self.agent_selection().cloned();
        let source = self.draft_in_view();
        self.drafts.draft_mut(source).clear();
        self.drafts.draft_mut(DraftKey::Landing).clear();
        self.clear_composer_line();
        self.keys.close();
        let (left, released) = self.leave_session();
        if left {
            self.selections.land_with(inherited);
            self.block_session_events();
        } else {
            self.unblock_session_events();
        }
        (left, released)
    }

    /// Turns the Client toward `outlook`: the Landing's Agent Selection is
    /// remembered for the Server turned from, the Session left, the Landing's
    /// Attachments — stored on the Server turned from — left behind as plain
    /// labels after the route is left, which may have handed the Landing back
    /// a Prompt written there, and what was asked there let go of.
    pub(crate) fn turn_outlook(&mut self, outlook: Outlook) -> Turned {
        self.selections.remember_landing_for(&self.outlook);
        self.turn_to(outlook);
        let (_, released) = self.leave_session();
        let left_behind = if self.drafts.holds(&DraftKey::Landing) {
            self.drafts
                .draft_mut(DraftKey::Landing)
                .leave_attachments_behind()
        } else {
            Default::default()
        };
        self.block_session_events();
        self.submissions.forget_in_flight();
        self.selections.resume_landing_for(&self.outlook);
        self.keys.close();
        self.clear_composer_line();
        Turned {
            released,
            left_behind,
        }
    }

    /// The Landing's Worktree intent was left behind by where the reader now
    /// works, so the Prompt waiting on its preparation is given back.
    pub(crate) fn leave_worktree_intent(&mut self) -> Option<ProvisionalSession> {
        let prompt_id = self.pending_prompt_id()?;
        self.fail_pending_submission(prompt_id, INTENT_LEFT.to_owned())
    }

    /// The Remote `origin` can no longer be worked in: what was about to be
    /// submitted there fails with `message`, and an open Session's draft
    /// comes home to the Landing. Answers the Session left and the claim let
    /// go of.
    pub(crate) fn leave_remote(
        &mut self,
        origin: &Outlook,
        message: &str,
    ) -> (Option<SessionReference>, Option<ProvisionalSession>) {
        let released = self
            .submission_pending_to(origin)
            .and_then(|prompt_id| self.fail_pending_submission(prompt_id, message.to_owned()));
        let left = self.open.reference().cloned();
        if let Some(reference) = &left {
            self.drafts.recover_session_to_landing(reference.clone());
            self.drop_view(reference);
        }
        (left, released)
    }

    /// The open Session a command acts on, or `None` with the command
    /// refused: `not_started` while the Session is still Provisional,
    /// `none_open` on the Landing.
    fn open_session_for(&mut self, not_started: &str, none_open: &str) -> Option<SessionReference> {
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
    /// Subagent's Session, and a Provider whose declared capability, as the
    /// Client hands it in with the Provider's name, says no. Everything
    /// else, the Session being idle above all, is the server's to judge.
    pub(crate) fn compact(
        &mut self,
        instructions: Option<String>,
        refusal: Option<CompactionRefusal>,
        provider: Option<&str>,
    ) -> ClientTransition {
        let Some(session) = self.open_session_for(
            "This session has not started yet, so there is nothing to compact",
            "Open a session to compact its context",
        ) else {
            return ClientTransition::Continue;
        };
        if self
            .open
            .snapshot()
            .is_some_and(|snapshot| snapshot.session.parent.is_some())
        {
            self.say("A subagent's context is compacted only when its provider chooses to");
            return ClientTransition::Continue;
        }
        if let Some(refusal) = refusal {
            self.say(compaction_refusal_text(refusal, provider));
            return ClientTransition::Continue;
        }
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
        let Some(session) = self.open_session_for(
            "This session has not started yet, so it has nowhere to move from",
            "Open a session to move it",
        ) else {
            return (ClientTransition::Continue, None);
        };
        if sidekicks {
            self.say(
                "A sidekick's session never moves: the sidekick workspace is what makes it one",
            );
            return (ClientTransition::Continue, None);
        }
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
            MoveOutcome::Pending { session } => session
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
}
