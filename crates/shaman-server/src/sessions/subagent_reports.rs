//! Subagent Reports owed, and raised (CONTEXT.md: Subagent Report).
//!
//! A delegating Agent is owed Reports of the work its Delegation set going in
//! a brokered Subagent's Session until all of it has settled: the Turn the
//! Delegation began, reported as it settles, and — past that — the Watches
//! it left running, the Subagents it set working, the Move its Subagent's
//! Agent asked for, and every Continuation any of those wake, each reported
//! once as it settles and carrying the work on through what it leaves going
//! in its turn. The rule that follows it is written once, in
//! `followed_work`, beside the Sidekick Reports it was first written for;
//! here is what a delegating Agent's Reports add to it:
//!
//! - what sets work going: a Turn a Delegation began — a spawn or a resume —
//!   which is held as its delegating Agent's work from the first moment the
//!   store sees it working, or settling, so a Turn a restart settled is still
//!   reported;
//! - whose it is: the delegating Agent's own Session, the recipient, which
//!   is owed only what happens in its Subagent's own Session — a Subagent
//!   that Subagent delegated to in turn reports to it, not past it;
//! - and the words: a [`SubagentReport`] of each stretch that settles,
//!   saying whether it was a Continuation and what of the work it left
//!   running, and a [`SubagentWorkEnded`] where the last Watch of that
//!   work ends with nothing more to come of it — unless the delegating
//!   Agent's own stop or interrupt ended it.
//!
//! A stretch an interrupt of a Session above the Subagent stopped reports
//! nothing, the Agent that would hear of it having been interrupted too. A
//! Continuation of the work adds no row to the delegating Agent's Transcript:
//! the row records the stretch its Delegation began (see `brokered`).
//!
//! Nothing here is stored: like everything else held beside a Session, it is
//! lost when Shaman stops.

use crate::protocol::{Activity, SessionChange, SessionId, Turn, TurnId, TurnStatus};
use crate::provider::{
    LeftRunning, Report, SubagentReport, SubagentReportOutcome, SubagentStretch, SubagentWorkEnded,
};

use super::{
    SessionStore, SessionStoreState,
    brokered::{delegating_session, latest_agent_message, turn_failure},
    followed_work::{
        Followed, HeldWork, Recipient, WatchEnd, Work, WorkTree, is_continuation,
        let_go_of_moves_given_up, let_go_of_settled_branches, moving_for, owes_more,
        reports_woke_no_continuation, subagents_working_for, turn_began, turns_settled,
        watch_ended,
    },
    sidekick_reports::settled_turns,
};

/// A delegating Agent, by its own Session: who a Subagent Report is owed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct DelegatingSession(pub(super) SessionId);

/// What of the work delegating Agents set going in a brokered Subagent's
/// Session still runs there, as a Report of a stretch of it and the Broker's
/// reading of the Subagent alike tell it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct StillRunning {
    /// What each Watch of that work, live still, is doing, in its
    /// Provider's own words, earliest first.
    pub(crate) watches: Vec<String>,
    /// Each Subagent a stretch of that work set working that still works,
    /// by its own Session and the name its row gives it, in the order they
    /// were set working.
    pub(crate) subagents: Vec<(SessionId, String)>,
    /// Whether a stretch of it asked for a Move of the Subagent's own
    /// Session that is still to wake it into a Continuation.
    pub(crate) moving: bool,
    /// How many Delegations its delegating Agents queued behind the
    /// Subagent's work wait to begin, each a stretch of that work of its own.
    pub(crate) queued_delegations: usize,
}

impl From<StillRunning> for LeftRunning {
    fn from(running: StillRunning) -> Self {
        Self {
            watches: running.watches,
            subagents: running
                .subagents
                .into_iter()
                .map(|(_, name)| name)
                .collect(),
            moving: running.moving,
            queued_delegations: running.queued_delegations,
        }
    }
}

/// A delegating Agent is owed only its Subagent's own Session's work — a
/// Subagent that Subagent delegated to reports to it in turn — and the
/// Continuation a Move its Subagent asked for wakes it into, and is told
/// when the Subagents its work set working end with none to come of them.
impl Recipient for DelegatingSession {
    const FOLLOWS_BRANCH: bool = false;
    const OWED_MOVES: bool = true;
    const TOLD_SUBAGENTS_ENDED: bool = true;
}

impl WorkTree<DelegatingSession> for SessionStoreState {
    fn watches_live(&self, session_id: SessionId, delegating: DelegatingSession) -> Option<bool> {
        Some(self.sessions.get(&session_id).is_some_and(|record| {
            record.live().is_some_and(|live| {
                live.watches
                    .values()
                    .any(|watch| watch.delegators.follows(delegating))
            })
        }))
    }

    fn held(&self, session_id: SessionId) -> Option<&HeldWork<DelegatingSession>> {
        self.sessions
            .get(&session_id)
            .and_then(|record| record.live())
            .map(|live| &live.delegated_work)
    }

    fn held_mut(&mut self, session_id: SessionId) -> Option<&mut HeldWork<DelegatingSession>> {
        self.sessions
            .get_mut(&session_id)
            .map(|record| &mut record.live_mut().delegated_work)
    }

    /// A Peer's delegating Agent is held as long as this Server has been
    /// told of it, since what it is owed is told on the Peer's stream.
    fn recipient_held(&self, delegating: DelegatingSession) -> bool {
        self.sessions.contains_key(&delegating.0) || self.peer_delegator(delegating.0).is_some()
    }

    fn opened_by(&self, session_id: SessionId, turn: &Turn) -> Option<DelegatingSession> {
        delegating_session(&self.sessions.get(&session_id)?.snapshot, turn.id)
            .map(DelegatingSession)
    }
}

impl SessionStore {
    /// Takes up that the Reports held for `session_id`'s Agent woke it into
    /// no Continuation — a Turn already open there takes them, or nothing
    /// running will begin one before its next Turn — so what the Subagents
    /// a brokered Subagent delegated to had to say brings no Continuation of
    /// the work: each delegating Agent owed nothing more of it there is told
    /// so once, as it ended (CONTEXT.md: Subagent Report).
    pub(crate) fn reports_woke_no_continuation(&self, session_id: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let owed = reports_woke_no_continuation::<DelegatingSession>(&mut *state, session_id);
        state.hold_delegated_reports(owed, &[]);
    }
}

impl SessionStoreState {
    /// Holds each Turn of the brokered Subagent `session_id` a Delegation
    /// began — still working, or among `settling` — as the work of the
    /// Agent that sent it, where it is not held already: from the first
    /// moment the store sees it, whether that is its spawn's first commit, a
    /// Watch it started, or the repair a restart settled it with.
    pub(super) fn hold_delegations(&mut self, session_id: SessionId, settling: &[TurnId]) {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if !record.is_brokered_subagent() {
            return;
        }
        let delegated = record
            .snapshot
            .turns
            .iter()
            .filter(|turn| turn.status == TurnStatus::Active || settling.contains(&turn.id))
            .filter_map(|turn| {
                delegating_session(&record.snapshot, turn.id)
                    .map(|holder| Work::working(DelegatingSession(holder), turn.id))
            })
            .collect::<Vec<_>>();
        for work in delegated {
            record.live_mut().delegated_work.hold(work);
        }
    }

    /// Follows the work Delegations set going in `session_id` through a
    /// commit of `changes` there: the Turns it began and settled, reporting
    /// each owed one to its delegating Agent — those in `repaired`, which a
    /// restart settled, told with neither a duration nor an excerpt — and
    /// lets go of the branches beneath that have settled, wherever in the
    /// tree `session_id` stands. A Turn settling failed or stopped drops the
    /// Delegations queued behind it, which the Reports of its settling tell
    /// (see `queued_delegations`).
    pub(super) fn follow_delegated_work(
        &mut self,
        storage: &crate::storage::StorageSink,
        session_id: SessionId,
        changes: &[SessionChange],
        repaired: &[TurnId],
    ) {
        if self
            .sessions
            .get(&session_id)
            .is_some_and(|record| record.is_brokered_subagent())
        {
            let settling = settled_turns(changes, &[]);
            self.hold_delegations(session_id, &settling);
            self.drop_delegations_behind_settled(storage, session_id, &settling);
            let mut owed = Vec::new();
            for change in changes {
                if let SessionChange::TurnAdded { turn } = change {
                    owed.extend(turn_began::<DelegatingSession>(
                        self, session_id, turn.id, None,
                    ));
                }
            }
            owed.extend(turns_settled::<DelegatingSession>(
                self, session_id, &settling, None,
            ));
            owed.extend(let_go_of_moves_given_up::<DelegatingSession>(
                self, session_id,
            ));
            self.hold_delegated_reports(owed, repaired);
            // Whoever queued what a settling stretch dropped and is owed no
            // Report of that stretch is told of it in a Report of its own.
            if !settling.is_empty() {
                self.tell_dropped_delegations(session_id);
            }
        }
        let owed = let_go_of_settled_branches::<DelegatingSession>(self, session_id);
        self.hold_delegated_reports(owed, repaired);
    }

    /// Lets go of each Move a Turn of delegated work in `session_id` asked
    /// for that an interrupt has ended, telling no one: whoever stopped it
    /// is not answered with what it stopped.
    pub(super) fn let_go_of_moves_unheard(&mut self, session_id: SessionId) {
        let _ = let_go_of_moves_given_up::<DelegatingSession>(self, session_id);
    }

    /// Follows the work Delegations set going in `session_id` through a Move
    /// its Agent asked for that will not wake it after all — replaced,
    /// cancelled or failed, or its wake given up on — which no commit tells
    /// of: each delegating Agent owed nothing more there is told so.
    pub(super) fn follow_moves_given_up(&mut self, session_id: SessionId) {
        let owed = let_go_of_moves_given_up::<DelegatingSession>(self, session_id);
        self.hold_delegated_reports(owed, &[]);
    }

    /// Follows the work Delegations set going in `session_id` through a
    /// Watch of its ending as `end`, which no commit tells of: reporting to
    /// each delegating Agent whose Watches there have all ended, with no
    /// Continuation of its work to come of them, that nothing more is owed —
    /// but for those among `stopped_by`, whose own stop was stopping it.
    pub(super) fn follow_delegated_watch_end(
        &mut self,
        session_id: SessionId,
        end: WatchEnd,
        stopped_by: &[DelegatingSession],
    ) {
        let owed = watch_ended::<DelegatingSession>(self, session_id, end, stopped_by);
        self.hold_delegated_reports(owed, &[]);
    }

    /// The delegating Agents whose work in the brokered Subagent `subagent`
    /// the Agent of `reader` reads of through the Broker: its own, where it
    /// delegated any of the work there, and otherwise — as for an Agent
    /// reading a Subagent beneath one it delegated to — every delegating
    /// Agent's.
    pub(super) fn delegators_read_by(
        &self,
        subagent: SessionId,
        reader: SessionId,
    ) -> Vec<DelegatingSession> {
        let Some(record) = self.sessions.get(&subagent) else {
            return Vec::new();
        };
        let mut delegators = record
            .snapshot
            .turns
            .iter()
            .filter_map(|turn| self.opened_by(subagent, turn))
            .chain(
                record
                    .live()
                    .into_iter()
                    .flat_map(|live| live.delegated_work.owed().iter().map(|work| work.recipient)),
            )
            .chain(
                record
                    .live()
                    .into_iter()
                    .flat_map(|live| live.queued_delegations.callers().map(DelegatingSession)),
            )
            .collect::<Vec<_>>();
        let reader = DelegatingSession(reader);
        if delegators.contains(&reader) {
            return vec![reader];
        }
        delegators.sort_by_key(|delegating| delegating.0.as_uuid());
        delegators.dedup();
        delegators
    }

    /// Whether more is owed to any of `delegators` of the work they set
    /// going in the brokered Subagent `session_id`: a Turn of it working,
    /// anything it left going that may yet bring a Continuation, or a
    /// Delegation one of them queued that is yet to begin a stretch of its
    /// own.
    pub(super) fn owes_delegated_work(
        &self,
        session_id: SessionId,
        delegators: &[DelegatingSession],
    ) -> bool {
        owes_more(self, session_id, delegators)
            || self.sessions.get(&session_id).is_some_and(|record| {
                record
                    .live()
                    .is_some_and(|live| live.queued_delegations.queued_by(delegators) > 0)
            })
    }

    /// What of the work `delegators` set going in the brokered Subagent
    /// `subagent` still runs: what the Report of a stretch of it says it left
    /// running, and what the Broker reads of it.
    pub(super) fn still_running(
        &self,
        subagent: SessionId,
        delegators: &[DelegatingSession],
    ) -> StillRunning {
        let mut running = StillRunning::default();
        let Some(record) = self.sessions.get(&subagent) else {
            return running;
        };
        let Some(live) = record.live() else {
            return running;
        };
        let mut watches = live
            .watches
            .values()
            .filter(|watch| {
                watch
                    .delegators
                    .owners()
                    .iter()
                    .any(|owner| delegators.contains(owner))
            })
            .collect::<Vec<_>>();
        running.queued_delegations = live.queued_delegations.queued_by(delegators);
        watches.sort_by_key(|watch| watch.started_at);
        running.watches = watches
            .into_iter()
            .map(|watch| watch.description.clone())
            .collect();
        for delegating in delegators {
            for working in subagents_working_for(self, subagent, *delegating) {
                if !running.subagents.iter().any(|(held, _)| *held == working) {
                    running
                        .subagents
                        .push((working, self.subagent_name(subagent, working)));
                }
            }
            running.moving |= moving_for(self, subagent, *delegating);
        }
        running
    }

    /// Holds the Report each of `owed` is told in for its delegating Agent.
    fn hold_delegated_reports(
        &mut self,
        owed: Vec<Followed<DelegatingSession>>,
        repaired: &[TurnId],
    ) {
        for owed in owed {
            let (recipient, settled, report) = match owed {
                // The last child can settle during a check. A provider that
                // cannot take a steer will receive its result in another
                // continuation. Keep following that continuation upstream.
                Followed::Settled {
                    recipient,
                    session_id,
                    turn_id,
                } if self.is_notice_only_continuation(session_id, turn_id)
                    && self.sessions.get(&session_id).is_some_and(|record| {
                        record
                            .snapshot
                            .turns
                            .last()
                            .is_some_and(|t| t.id == turn_id && t.status == TurnStatus::Completed)
                            && record.live().is_some_and(|live| {
                                live.held_reports.iter().any(|r| {
                                    matches!(r, Report::Subagent(_) | Report::SubagentWorkEnded(_))
                                })
                            })
                    }) =>
                {
                    if let Some(record) = self.sessions.get_mut(&session_id) {
                        record
                            .live_mut()
                            .delegated_work
                            .hold(Work::awaiting_subagent_report(recipient));
                    }
                    continue;
                }
                Followed::Settled {
                    recipient,
                    session_id,
                    turn_id,
                } => (
                    recipient,
                    Some(turn_id),
                    self.settled_report(recipient, session_id, turn_id, repaired)
                        .map(|report| self.fold_dropped_delegations(session_id, recipient, report))
                        .map(Report::from),
                ),
                Followed::Ended {
                    recipient,
                    session_id,
                    ending,
                } => (
                    recipient,
                    None,
                    Some(Report::from(SubagentWorkEnded {
                        subagent: session_id,
                        name: self.subagent_name(recipient.0, session_id),
                        ending,
                        origin: None,
                    })),
                ),
            };
            if let Some(report) = report {
                self.hold_or_tell_report(recipient.0, settled, report);
            }
        }
    }

    /// The Subagent Report `delegating`'s Agent is owed now that the
    /// brokered Subagent `child`'s Turn `turn_id` — a stretch of the work it
    /// delegated — has settled: named as its rows name it, with the outcome
    /// the Turn settled with, how long it worked, what it failed with, the
    /// final Message it wrote there, whether it was a Continuation, and what
    /// of the work it left running. A stretch the user stopped on its own is
    /// reported as stopped; one an interrupt from above stopped reports
    /// nothing. A Turn a restart settled, among `repaired`, was timed by
    /// nothing and ended by nothing it said, so its Report carries neither a
    /// duration nor an excerpt (ADR 0029).
    fn settled_report(
        &self,
        delegating: DelegatingSession,
        child: SessionId,
        turn_id: TurnId,
        repaired: &[TurnId],
    ) -> Option<SubagentReport> {
        let snapshot = &self.sessions.get(&child)?.snapshot;
        let turn = snapshot.turns.iter().find(|turn| turn.id == turn_id)?;
        let outcome = match turn.status {
            TurnStatus::Active => return None,
            TurnStatus::Completed => SubagentReportOutcome::Completed,
            TurnStatus::Failed => SubagentReportOutcome::Failed,
            TurnStatus::Interrupted if self.stopped_by_ancestor(child, turn.id) => return None,
            TurnStatus::Interrupted => SubagentReportOutcome::Stopped,
            // A status only a newer Server knows says nothing settled.
            TurnStatus::Unknown => return None,
        };
        let running = self.still_running(child, &self.reporting_for(child, delegating));
        if turn.status == TurnStatus::Completed
            && self.is_notice_only_continuation(child, turn_id)
            && is_continuation(snapshot, turn)
            && !running.subagents.is_empty()
        {
            return None;
        }
        let (duration_ms, final_message) = if repaired.contains(&turn.id) {
            (None, None)
        } else {
            (
                turn.worked_ms(),
                latest_agent_message(snapshot, turn.id).map(|message| message.content.as_str()),
            )
        };
        Some(
            SubagentReport::new(
                child,
                self.subagent_name(delegating.0, child),
                outcome,
                duration_ms,
                final_message,
                turn_failure(snapshot, turn),
            )
            .left_working(
                if is_continuation(snapshot, turn) {
                    SubagentStretch::Continuation
                } else {
                    SubagentStretch::Delegated
                },
                running.into(),
            ),
        )
    }

    /// Whose work in `child` a Report to `delegating` tells of: its own; or,
    /// for a Peer's delegating Agent, the work of every Agent of that Peer
    /// delegating there, which that Peer follows as one (ADR-0095).
    fn reporting_for(
        &self,
        child: SessionId,
        delegating: DelegatingSession,
    ) -> Vec<DelegatingSession> {
        if self.peer_delegator(delegating.0).is_some() {
            self.delegators_read_by(child, child)
        } else {
            vec![delegating]
        }
    }

    /// The name `holder`'s rows give the Subagent `subagent`, as its spawn
    /// gave it: its latest row's, or — where `holder` holds none, as for a
    /// Subagent another Agent delegated to — its Session's Title.
    pub(super) fn subagent_name(&self, holder: SessionId, subagent: SessionId) -> String {
        self.sessions
            .get(&holder)
            .and_then(|record| {
                record
                    .snapshot
                    .activities
                    .iter()
                    .rev()
                    .find_map(|activity| match activity {
                        Activity::Subagent {
                            session_id, name, ..
                        } if *session_id == subagent => Some(name.clone()),
                        _ => None,
                    })
            })
            .or_else(|| {
                self.sessions
                    .get(&subagent)
                    .map(|record| record.snapshot.title.clone())
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use crate::ansi::NormalizedText;
    use crate::protocol::{
        ActivityId, AgentId, AgentIdentity, AgentSelection, CreateSessionRequest,
        ExecutionDirectory, InitialPrompt, ModelId, PromptId, ProviderId,
    };
    use crate::provider::{Report, SubagentStretch, SubagentWorkEnded, WorkEnding};
    use crate::sessions::{
        BrokeredSpawn, DeliveredTurnStatus, ProviderTurnOutcome, SessionStore, StoreOutcome,
        TrailingCommandOutput, session_moves::AgentMove,
    };
    use crate::storage::{StorageRepository, StorageWriter};

    fn codex() -> AgentSelection {
        AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-5.5"),
            options: Vec::new(),
        }
    }

    /// A store holding a top-level Session at work and the brokered
    /// Subagent it spawned, whose first Turn — its Delegation's — works and
    /// has asked to move its Session: the store's writer, the store, the
    /// Session and the Subagent's spawn.
    async fn moving_subagent() -> (
        StorageWriter,
        SessionStore,
        crate::protocol::SessionId,
        crate::sessions::brokered::SpawnedBrokeredSubagent,
        tempfile::TempDir,
        tempfile::TempDir,
    ) {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(data_dir.path()).await.unwrap();
        let (writer, storage) = StorageWriter::spawn(repository);
        let store = SessionStore::new(Default::default(), storage, Vec::new(), Default::default());
        let StoreOutcome::Created(caller) = store
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Plan the work".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .unwrap()
        else {
            panic!("a fresh Prompt creates a Session");
        };
        let caller_id = caller.session.id;
        store
            .deliver_prompt(
                caller_id,
                caller.prompts[0].id,
                None,
                DeliveredTurnStatus::Active,
            )
            .unwrap();
        let child = store
            .spawn_brokered_subagent(
                caller_id,
                BrokeredSpawn {
                    selection: codex(),
                    name: "Researcher".to_owned(),
                    description: "Survey the seams".to_owned(),
                    delegation: NormalizedText {
                        content: "Survey the seams.".to_owned(),
                        truncated: false,
                    },
                    location: None,
                },
            )
            .unwrap();
        store.state.lock().unwrap().agent_moves.insert(
            child.session_id,
            AgentMove::Asked {
                activity: ActivityId::new(),
                turn: Some(child.turn_id),
            },
        );
        (writer, store, caller_id, child, data_dir, workspace)
    }

    /// Settles `turn_id` of `child` as completed.
    fn completes(
        store: &SessionStore,
        child: crate::protocol::SessionId,
        turn_id: crate::protocol::TurnId,
    ) {
        store
            .finish_provider_turn(
                child,
                turn_id,
                ProviderTurnOutcome::Completed {
                    trailing_output: TrailingCommandOutput::new(),
                },
            )
            .unwrap();
    }

    /// A Turn of a brokered Subagent's that asked to move its Session says
    /// another Report follows, and the Continuation the Move wakes it into
    /// is reported as the same work.
    #[tokio::test]
    async fn the_report_of_a_turn_that_asked_to_move_promises_the_continuation_it_wakes() {
        let (writer, store, caller_id, child, _data, _workspace) = moving_subagent().await;

        completes(&store, child.session_id, child.turn_id);
        let reports = store.take_held_reports(caller_id);
        let [Report::Subagent(report)] = reports.as_slice() else {
            panic!("one Subagent Report: {reports:?}");
        };
        assert!(report.left_running.moving, "{report:?}");
        assert!(report.promises_another());
        assert!(
            store
                .read_brokered_subagent(caller_id, child.session_id)
                .unwrap()
                .owes_more,
            "the Continuation the Move wakes is owed"
        );

        store
            .state
            .lock()
            .unwrap()
            .agent_moves
            .insert(child.session_id, AgentMove::Continues);
        let continuation = store
            .begin_continuation(
                child.session_id,
                AgentIdentity {
                    agent: AgentId::new("codex-agent"),
                    selection: codex(),
                },
            )
            .unwrap();
        store
            .state
            .lock()
            .unwrap()
            .agent_moves
            .remove(&child.session_id);
        completes(&store, child.session_id, continuation);
        let reports = store.take_held_reports(caller_id);
        let [Report::Subagent(report)] = reports.as_slice() else {
            panic!("one Subagent Report: {reports:?}");
        };
        assert_eq!(report.stretch, SubagentStretch::Continuation);
        assert!(!report.promises_another(), "{report:?}");
        assert!(
            !store
                .read_brokered_subagent(caller_id, child.session_id)
                .unwrap()
                .owes_more
        );

        writer.shutdown().await.unwrap();
    }

    /// A Move whose wake cannot begin breaks the promise its Turn's Report
    /// made, so the delegating Agent is told once that nothing more is owed,
    /// and a wait answers.
    #[tokio::test]
    async fn a_move_whose_wake_cannot_begin_leaves_nothing_more_owed() {
        let (writer, store, caller_id, child, _data, _workspace) = moving_subagent().await;
        completes(&store, child.session_id, child.turn_id);
        let reports = store.take_held_reports(caller_id);
        assert!(
            matches!(reports.as_slice(), [Report::Subagent(report)] if report.left_running.moving),
            "{reports:?}"
        );

        store
            .state
            .lock()
            .unwrap()
            .agent_moves
            .insert(child.session_id, AgentMove::Continues);
        store.forgo_move_continuation(child.session_id);
        assert_eq!(
            store.take_held_reports(caller_id),
            [Report::from(SubagentWorkEnded {
                subagent: child.session_id,
                name: "Researcher".to_owned(),
                ending: WorkEnding::MoveWakesNoOne,
                origin: None,
            })]
        );
        assert!(
            !store
                .read_brokered_subagent(caller_id, child.session_id)
                .unwrap()
                .owes_more
        );

        writer.shutdown().await.unwrap();
    }
}
