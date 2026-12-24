//! Reports waiting for the Agent they are for (ADR 0035).
//!
//! A brokered Subagent's Report is built where a stretch of the work its
//! Delegation set going settles, or where the last Watch of that work ends
//! with nothing more to come (see
//! [`SessionStoreState::follow_delegated_work`]), and a Sidekick Report where
//! the Session it tells of settles a Turn or comes to owe an Intervention (see
//! [`SessionStoreState::follow_sidekick_reports`]). Each is held here, against
//! the Session whose Agent it is for, until Provider
//! orchestration hands it to that Agent's Provider: at once — steering a Turn
//! at work, or waking an idle Agent into a Continuation — or at the head of
//! the Session's next Turn when no Provider process is running to take it.
//! A due inactivity notice is revalidated on handoff and may reconnect
//! a resumable Provider, as the two cases below also open a connection. A
//! Report its Provider takes has its Agent working again, so a Session the
//! user had set aside is brought back once one is delivered — never while one
//! only waits.
//!
//! The note of a Move is a Report too, delivered as these are, but none of
//! this store's holding: it is owed by what is stored with the Session, so a
//! restart before the next Turn still owes it, and built as it is taken; it
//! heads only the input that begins a Turn, never a steer, ahead of any Report
//! beside it. It wakes nothing but the Agent that asked for the Move of its own
//! Session and ended its Turn for it (ADR 0059): that Agent is owed a
//! Continuation whose input the note is, and since the Move ended whatever
//! Provider connection could have taken it, this is a Report Shaman starts
//! a Provider to deliver.
//!
//! What a Session started from issues tells its Agent of them (ADR-0110) is
//! stored with the Session and owed as the note is, heads its first Turn after
//! any such note, and wakes nothing.
//!
//! What the Watches of a Session's pull requests found (ADR-0111) is stored
//! with them, and owed until a Provider has taken it. The Server runs those
//! Watches whatever Provider runs, so this is the other Report Shaman starts a
//! Provider to deliver.
//!
//! Nothing here reaches a Transcript but what such a Watch told, as a Watch
//! Outcome: a Report stands in none, and a Move is recorded by its own
//! Activity.

use anyhow::anyhow;
use tokio::sync::mpsc;

use crate::protocol::{AgentIdentity, SessionChange, SessionId, Turn, TurnId};
use crate::provider::{MoveNote, Report};

use super::{
    SessionRecord, SessionStore, SessionStoreState, projection::active_turn_id,
    pull_request_watches::watch_outcomes,
};
use crate::storage::StorageSink;

impl SessionStore {
    /// Asks to hear, by the Session it is for, of every Report that
    /// comes to wait in the store from here on, so the Report can be handed
    /// to that Session's Agent. Reports already waiting are not announced
    /// again: whatever begins that Session's next Turn takes them.
    pub(crate) fn announce_held_reports_to(&self, notices: mpsc::UnboundedSender<SessionId>) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .report_notices = Some(notices);
    }

    /// Takes every Report waiting for `session_id`, oldest first, for the
    /// Provider input about to carry them: the head of a Turn beginning, or a
    /// steer of the Turn at work.
    pub(crate) fn take_held_reports(&self, session_id: SessionId) -> Vec<Report> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut reports = state
            .sessions
            .get_mut(&session_id)
            .and_then(|record| record.live.as_deref_mut())
            .map(|live| live.held_reports.drain(..).collect::<Vec<_>>())
            .unwrap_or_default();
        reports.extend(state.take_notices(session_id, None));
        reports.extend(state.hand_over_watch_report(session_id));
        state.withhold_remote_words(session_id, reports)
    }

    /// Takes what the head of `session_id`'s next Turn carries ahead of its
    /// own input: the note of a Move its Agent is owed, first, so the Agent
    /// learns where it works before it acts on anything, then every Report
    /// waiting for it, oldest first.
    ///
    /// A Turn carrying the note is where the Agent learns of a Move it asked
    /// for, so the Continuation it was owed for that is owed no longer.
    pub(crate) fn take_turn_head(&self, session_id: SessionId) -> Vec<Report> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.take_move_continuation(session_id);
        let mut reports = state.take_turn_head(session_id);
        reports.extend(state.take_notices(session_id, None));
        reports
    }

    /// Puts `reports` — taken for input its Provider never took — back where
    /// they waited for `session_id`, ahead of any that came to wait since, so
    /// the next input that reaches the Agent carries them in the order they
    /// arrived. A Move's note among them is owed again, from where it said
    /// the Agent last worked.
    pub(crate) fn hold_reports_again(&self, session_id: SessionId, reports: Vec<Report>) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        for report in reports.into_iter().rev() {
            let Some(record) = state.sessions.get_mut(&session_id) else {
                return;
            };
            match report {
                Report::SubagentInactivity(notice) => {
                    state.retry_notice(session_id, notice.subagent)
                }
                Report::Move(note) => record.owe_move_note(note.from),
                Report::IssueContext(context) => record.owe_issue_context(context),
                Report::PullRequest(context) => record.owe_pull_request_context(context),
                // Owed all along, until a Provider had it.
                Report::PullRequestWatch(_) | Report::WorkflowWatch(_) => {
                    state.watch_report_refused(&self.storage, session_id);
                }
                report => record.live_mut().held_reports.push_front(report),
            }
        }
    }

    /// Takes up that `session_id`'s Provider has taken `reports` into
    /// `turn_id`, which records what server watches reported, and
    /// brings `session_id` back from being set aside — and every Session above
    /// it, since the one a tree is listed by is its top-level Session — now
    /// that its Provider has taken Reports for its Agent, which is working on
    /// them: waking into a Continuation, steered, or beginning its next Turn
    /// with them at its head (CONTEXT.md: Subagent Report). Brought
    /// back exactly as the user bringing it back would, so its last activity
    /// is now and auto-settle leaves it standing.
    pub(crate) fn reports_delivered(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        reports: &[Report],
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.clear_notice_only_on_other_input(session_id, reports);
        state.record_watch_outcomes(&self.storage, session_id, turn_id, reports);
        state.watch_report_taken(&self.storage, session_id);
        state.bring_back(&self.storage, session_id);
    }

    /// Takes up that a native Subagent's Provider has taken Reports for it,
    /// as [`Self::reports_delivered`] does, a Subagent watching no pull
    /// request to say anything of.
    pub(crate) fn subagent_reports_delivered(&self, session_id: SessionId) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .bring_back(&self.storage, session_id);
    }

    /// Begins the Continuation the Reports waiting for `session_id` wake its
    /// idle Agent into — run by `agent`, begun by neither a Prompt nor a
    /// Delegation — and takes those Reports as the whole of its input, headed
    /// by any Move's note the Agent is owed, in the one lock, so no Report
    /// can slip between the Turn and its input. The note alone begins one
    /// where the Agent is owed a Continuation for a Move it asked for, and
    /// says so. Nothing begins when neither waits, or when a Turn is already
    /// open in the Session: a Delegation's, opened ahead of its delivery,
    /// whose input takes them. Nor where the Session no longer works in
    /// `working_in`, the directory of the Provider connection about to take
    /// the Turn: an idle Session Moves at once, and this is read under the
    /// lock a Move applies under, so no Turn begins where the Session has left
    /// and a Move asked from here on waits for this one.
    pub(crate) fn begin_report_continuation(
        &self,
        session_id: SessionId,
        agent: AgentIdentity,
        working_in: &std::path::Path,
    ) -> anyhow::Result<ReportContinuation> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state
            .sessions
            .get(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        let nothing_waits = record
            .live()
            .is_none_or(|live| live.held_reports.is_empty())
            && !record.owes_watch_updates();
        let note_owed = record.moved_from.is_some();
        if active_turn_id(&record.snapshot)?.is_some() {
            return Ok(ReportContinuation::TurnOpen);
        }
        if record.snapshot.session.execution_directory.path != working_in {
            return Ok(ReportContinuation::WorksElsewhere);
        }
        // The note is what a Move's Continuation carries, so with none owed
        // there is nothing to begin one with.
        let continues = state.take_move_continuation(session_id) && note_owed;
        let notices = state.take_notices(session_id, None);
        if nothing_waits && !continues && notices.is_empty() {
            return Ok(ReportContinuation::NothingWaits);
        }
        let turn = Turn::unprompted(Some(agent));
        let turn_id = turn.id;
        state.commit(
            &self.storage,
            session_id,
            vec![SessionChange::TurnAdded { turn }],
        )?;
        let mut reports = state.take_turn_head(session_id);
        reports.extend(notices);
        if continues && let Some(Report::Move(note)) = reports.first_mut() {
            note.continues = true;
        }
        state.track_notice_only_continuation(session_id, turn_id, &reports);
        Ok(ReportContinuation::Began(turn_id, reports))
    }
}

/// What came of beginning the Continuation that Reports wake an idle Agent
/// into.
pub(crate) enum ReportContinuation {
    /// It is open, and these Reports are the whole of its input.
    Began(TurnId, Vec<Report>),
    /// None began, nothing waiting to begin one with.
    NothingWaits,
    /// None began: a Turn already open in the Session takes what waits.
    TurnOpen,
    /// The Session works elsewhere than the Provider connection that would
    /// take it was opened, having Moved since. Whatever waits still waits.
    WorksElsewhere,
}

// Saying the note is owed no longer reaches storage only where the Session's
// history is held, which it always is here: both functions below run while
// the Turn the note heads stands open — delivering a Prompt or opening a
// Delegation or Continuation commits that Turn first, and it settles only
// after an input its Provider refused is held again — so no tree holding it
// is evicted, and no Turn begins over a history still waiting in storage.
impl SessionRecord {
    /// Takes the head of this Session's next Turn: the note of a Move its
    /// Agent is owed, from where it last worked to where the Session stands
    /// now — owed no longer from here, in storage too with the Session's next
    /// save — and then every Report waiting for it.
    fn take_turn_head(&mut self) -> Vec<Report> {
        let note = self.moved_from.take().map(|from| {
            self.unsaved.note_summary();
            Report::from(MoveNote {
                from: *from,
                to: self.snapshot.session.execution_directory.clone(),
                continues: false,
            })
        });
        let issues = self.issue_context.take().map(|context| {
            self.unsaved.note_summary();
            Report::from(*context)
        });
        let pull_request = self.pull_request_context.take().map(|context| {
            self.unsaved.note_summary();
            Report::from(*context)
        });
        let held = self
            .live
            .as_deref_mut()
            .into_iter()
            .flat_map(|live| live.held_reports.drain(..));
        note.into_iter()
            .chain(issues)
            .chain(pull_request)
            .chain(held)
            .collect()
    }

    /// Owes this Session's Agent `context` at the head of its first Turn, and
    /// storage too, with the Session's next save.
    pub(super) fn owe_issue_context(&mut self, context: crate::provider::IssueContext) {
        self.issue_context = Some(Box::new(context));
        self.unsaved.note_summary();
    }

    /// Owes this Session's Agent `context` at the head of its first Turn, and
    /// storage too, with the Session's next save.
    pub(super) fn owe_pull_request_context(
        &mut self,
        context: crate::provider::PullRequestContext,
    ) {
        self.pull_request_context = Some(Box::new(context));
        self.unsaved.note_summary();
    }

    /// Owes this Session's Agent the note of a Move from `from`, where it
    /// last worked — unless it stands there again — and storage too, with
    /// the Session's next save.
    fn owe_move_note(&mut self, from: crate::protocol::ExecutionDirectory) {
        self.moved_from =
            (from != self.snapshot.session.execution_directory).then(|| Box::new(from));
        self.unsaved.note_summary();
    }
}

impl SessionStoreState {
    /// Brings `session_id` back from being set aside, and every Session above
    /// it.
    fn bring_back(&mut self, storage: &StorageSink, session_id: SessionId) {
        let lineage = self
            .ancestors(session_id)
            .map(|(session_id, _)| session_id)
            .collect::<Vec<_>>();
        for session_id in lineage {
            self.set_settled(storage, session_id, false);
        }
    }

    /// Records in `turn_id` what of `reports` Watches of pull requests told,
    /// so whoever reads the Turn meets what it was woken for first.
    fn record_watch_outcomes(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        turn_id: TurnId,
        reports: &[Report],
    ) {
        let outcomes = watch_outcomes(turn_id, reports);
        if !outcomes.is_empty()
            && let Err(error) = self.commit(storage, session_id, outcomes)
        {
            tracing::warn!(%session_id, "a Watch Outcome could not be recorded: {error:#}");
        }
    }

    /// Holds `report` for `recipient`'s Agent and says so to whoever asked to
    /// hear. Held, the Report leaves a Session the user set aside where it
    /// stands: nothing is working on it until a Provider takes it (see
    /// [`SessionStore::reports_delivered`]).
    pub(super) fn hold_report(&mut self, recipient: SessionId, report: impl Into<Report>) {
        let Some(record) = self.sessions.get_mut(&recipient) else {
            return;
        };
        record.live_mut().held_reports.push_back(report.into());
        if let Some(notices) = &self.report_notices
            && notices.send(recipient).is_err()
        {
            // Whoever asked has stopped listening, as a stopping server's
            // orchestrator does: the Report waits for the next Turn.
            self.report_notices = None;
        }
    }

    /// Takes the head of `session_id`'s next Turn: what its record has for it,
    /// as [`SessionRecord::take_turn_head`] does, and then what the Watches of
    /// its pull requests found, holding what its Agent is given of a Remote to
    /// any limit it is held to now.
    fn take_turn_head(&mut self, session_id: SessionId) -> Vec<Report> {
        let mut reports = self
            .sessions
            .get_mut(&session_id)
            .map(|record| record.take_turn_head())
            .unwrap_or_default();
        reports.extend(self.hand_over_watch_report(session_id));
        self.withhold_remote_words(session_id, reports)
    }
}
