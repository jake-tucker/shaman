//! The Watches each Session's Agent left running in its Provider, from which
//! Monitoring is derived (ADR 0030), beside those the Server itself runs of
//! pull requests and workflow runs ([`super::server_watches`]), which nothing here starts,
//! stops or loses.
//!
//! A Watch starting or settling moves no Turn and writes no row: it is kept in
//! memory beside the Session it belongs to, and the Session's liveness is
//! re-derived across its ancestry whenever the table changes — and told to the
//! subscribers of its tree, whose entries say Monitoring too. Nothing here
//! outlives the process, because no Watch outlives the Provider process that
//! runs it.

use anyhow::anyhow;

use crate::protocol::{SessionId, SessionTimestamp, WatchKind, WatchSummary};
use crate::provider::ProviderWatchId;

use super::{
    SessionStore, SessionStoreState,
    followed_work::{WatchEnd, watch_started},
    projection::active_turn_id,
    subagent_reports::DelegatingSession,
};

/// One Watch still live in a Session.
#[derive(Debug)]
pub(super) struct LiveWatch {
    /// What the Watch is doing, in the words its Provider gave it: how the
    /// Working Indicator names what a Monitoring Session waits on, and read
    /// back when it settles, for the Watch Outcome that tells of it.
    pub(super) description: String,
    /// When the Server heard the Watch start, on the Session store's clock, so
    /// it orders against the Turn moments Monitoring is derived beside.
    pub(super) started_at: SessionTimestamp,
    /// The Sidekicks whose work left it running, each owed Sidekick Reports
    /// of what comes of it (CONTEXT.md: Sidekick Report).
    pub(super) sidekicks: WatchFollowers<SessionId>,
    /// The delegating Agents whose Delegations' work left it running in a
    /// brokered Subagent's Session, each owed Subagent Reports of what comes
    /// of it (CONTEXT.md: Subagent Report).
    pub(super) delegators: WatchFollowers<DelegatingSession>,
}

/// Those of one kind of recipient whose work left a Watch running, and so
/// follow it for the Reports its ending owes them.
#[derive(Debug)]
pub(super) struct WatchFollowers<R> {
    /// Each recipient whose work left it running.
    owners: Vec<R>,
    /// Those of them whose own stop or interrupt is stopping it, owed no
    /// telling that it ended.
    stopped_by: Vec<R>,
}

impl<R: Copy + PartialEq> WatchFollowers<R> {
    fn new(owners: Vec<R>) -> Self {
        Self {
            owners,
            stopped_by: Vec::new(),
        }
    }

    /// Each recipient whose work left the Watch running.
    pub(super) fn owners(&self) -> &[R] {
        &self.owners
    }

    /// Whether `recipient`'s work left the Watch running.
    pub(super) fn follows(&self, recipient: R) -> bool {
        self.owners.contains(&recipient)
    }

    /// Has `recipient`, whose work the Watch has since become, follow it.
    pub(super) fn adopt(&mut self, recipient: R) {
        if !self.follows(recipient) {
            self.owners.push(recipient);
        }
    }

    /// Those following the Watch whose own stop is stopping it.
    fn stopped_by(&self) -> &[R] {
        &self.stopped_by
    }

    /// Marks `recipient`, where it follows the Watch, as stopping it.
    fn stopping(&mut self, recipient: R) {
        if self.follows(recipient) && !self.stopped_by.contains(&recipient) {
            self.stopped_by.push(recipient);
        }
    }

    /// Takes up that `recipient` is not stopping the Watch after all.
    fn not_stopping(&mut self, recipient: R) {
        self.stopped_by.retain(|held| *held != recipient);
    }
}

impl SessionStore {
    /// The Watches live in the Session's subtree that run over the Provider
    /// actor its conversation rides, which is what interrupting that Session
    /// asks that actor's Provider to stop. A Watch belongs to the Session
    /// whose Agent started it, so the subtree — not just the Session — is
    /// what Monitoring and its interrupt both reach (ADR 0030). A Subagent
    /// below it with an actor of its own runs its Watches, and those of
    /// everything below it, over that actor instead, where this Provider
    /// connection cannot reach them.
    pub(crate) fn live_watches(&self, session_id: SessionId) -> Vec<ProviderWatchId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut watches = state
            .actor_subtree(session_id)
            .into_iter()
            .filter_map(|current| state.sessions.get(&current))
            .flat_map(|record| {
                record
                    .live()
                    .into_iter()
                    .flat_map(|live| live.watches.keys().cloned())
            })
            .collect::<Vec<_>>();
        watches.sort_unstable();
        watches
    }

    /// The Sessions an interrupt of `session_id` reaches when it stops
    /// Watches: the Session and every Session below it riding the same
    /// Provider actor, whose Watch Outcomes still held for a wake the stop
    /// beats are dropped with them.
    pub(crate) fn watch_stop_sessions(&self, session_id: SessionId) -> Vec<SessionId> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .actor_subtree(session_id)
    }

    /// Records a Watch the Session's Agent left running and re-derives the
    /// Session's liveness: once nothing in its tree is Working, the Watch
    /// keeps it Monitoring. A start repeating a live Watch's identity keeps
    /// the moment the first one was heard, so Monitoring never restarts under
    /// a reader.
    pub(crate) fn start_watch(
        &self,
        session_id: SessionId,
        watch_id: ProviderWatchId,
        description: String,
    ) -> anyhow::Result<()> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(session_id) {
            return Err(anyhow!("Session history must be hydrated before mutation"));
        }
        let started_at = state.next_timestamp();
        let record = state
            .sessions
            .get(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        if !record
            .live()
            .is_some_and(|live| live.watches.contains_key(&watch_id))
        {
            let active = active_turn_id(&record.snapshot)?;
            let watch = state.follow_started_watch(session_id, active, description, started_at);
            if let Some(record) = state.sessions.get_mut(&session_id) {
                record.live_mut().watches.insert(watch_id, watch);
            }
        }
        state.reconcile_liveness(&self.storage, session_id);
        state.announce_subagent_tree(session_id);
        Ok(())
    }

    /// Forgets a Watch that settled, however it ended — waking its Agent,
    /// where `woke_agent` — and re-derives the Session's liveness, answering
    /// with the Watch's description so its Watch Outcome can say which Watch
    /// it was. A Sidekick whose work left it running hears what its ending
    /// owes (CONTEXT.md: Sidekick Report). A Watch the Session never recorded
    /// — or one already forgotten — leaves everything as it was and has no
    /// description to give.
    pub(crate) fn settle_watch(
        &self,
        session_id: SessionId,
        watch_id: &ProviderWatchId,
        woke_agent: bool,
    ) -> Option<String> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let settled = state
            .sessions
            .get_mut(&session_id)?
            .live
            .as_deref_mut()?
            .watches
            .remove(watch_id)?;
        state.reconcile_liveness(&self.storage, session_id);
        state.announce_subagent_tree(session_id);
        let end = if woke_agent {
            WatchEnd::Woke
        } else {
            WatchEnd::Silent
        };
        state.follow_ended_watch(session_id, end, Some(&settled));
        Some(settled.description)
    }

    /// Forgets every Watch that ran over the Provider actor `owner` owns —
    /// its own and those of every Session below it riding that actor —
    /// because the connection they ran over is gone and none of them will
    /// ever report settling. Each is lost, which wakes nothing, so all that
    /// moves is the Monitoring they held up — and what a Sidekick whose work
    /// left one running is owed the telling of, as of a wake one already
    /// settled had yet to bring. A Subagent below with an actor of its own
    /// keeps its Watches: they run over another connection.
    pub(crate) fn lose_watches(&self, owner: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let riding = state.actor_subtree(owner);
        let watched = riding
            .iter()
            .copied()
            .filter(|current| {
                state.sessions.get(current).is_some_and(|record| {
                    record.live().is_some_and(|live| !live.watches.is_empty())
                })
            })
            .collect::<Vec<_>>();
        for current in watched {
            if let Some(record) = state.sessions.get_mut(&current)
                && let Some(live) = record.live.as_deref_mut()
            {
                live.watches.clear();
            }
            state.reconcile_liveness(&self.storage, current);
        }
        state.announce_subagent_tree(owner);
        for current in riding {
            state.follow_ended_watch(current, WatchEnd::Lost, None);
        }
    }

    /// Takes up that the Sidekick of `sidekick` is itself interrupting
    /// `session_id`, which stops the Watches of it and of every Session
    /// below it: of each its own work left running, it is owed no telling
    /// that it ended waking no one, having ended it. One that settles of
    /// itself first, waking its Agent, is the Sidekick's still.
    pub(crate) fn sidekick_stops_watches(&self, sidekick: SessionId, session_id: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        for current in state.subtree(session_id) {
            let Some(record) = state.sessions.get_mut(&current) else {
                continue;
            };
            let Some(live) = record.live.as_deref_mut() else {
                continue;
            };
            for watch in live.watches.values_mut() {
                watch.sidekicks.stopping(sidekick);
            }
        }
    }

    /// Takes up that `session_id` is being stopped — by the delegating Agent
    /// of `by`, where it is its `stop_subagent`, and otherwise by an
    /// interrupt — which stops the Watches of it and of every Session below
    /// it: a delegating Agent whose work left one running is owed no telling
    /// that it ended where the stop is its own: its `stop_subagent`, or an
    /// interrupt of its own Session or of one above it, which stops it too.
    /// One that settles of itself first, waking its Agent, is its still.
    pub(crate) fn delegators_stop_watches(&self, session_id: SessionId, by: Option<SessionId>) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let stopped = state.subtree(session_id);
        for current in &stopped {
            let Some(record) = state.sessions.get_mut(current) else {
                continue;
            };
            let Some(live) = record.live.as_deref_mut() else {
                continue;
            };
            for watch in live.watches.values_mut() {
                for delegating in watch.delegators.owners().to_vec() {
                    if stopped.contains(&delegating.0) || by == Some(delegating.0) {
                        watch.delegators.stopping(delegating);
                    }
                }
            }
        }
    }

    /// Takes up that the stop [`Self::delegators_stop_watches`] marked
    /// Watches for stopped none of them, having failed, so each delegating
    /// Agent is owed the telling of their ending still.
    pub(crate) fn delegators_stopped_no_watches(&self, session_id: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        for current in state.subtree(session_id) {
            let Some(record) = state.sessions.get_mut(&current) else {
                continue;
            };
            let Some(live) = record.live.as_deref_mut() else {
                continue;
            };
            for watch in live.watches.values_mut() {
                for delegating in watch.delegators.owners().to_vec() {
                    watch.delegators.not_stopping(delegating);
                }
            }
        }
    }

    /// Takes up that the interrupt [`Self::sidekick_stops_watches`] marked
    /// Watches for stopped none of them — it failed, or only withdrew a
    /// Prompt — so the Sidekick is owed the telling of their ending still.
    pub(crate) fn sidekick_stopped_no_watches(&self, sidekick: SessionId, session_id: SessionId) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        for current in state.subtree(session_id) {
            let Some(record) = state.sessions.get_mut(&current) else {
                continue;
            };
            let Some(live) = record.live.as_deref_mut() else {
                continue;
            };
            for watch in live.watches.values_mut() {
                watch.sidekicks.not_stopping(sidekick);
            }
        }
    }
}

impl SessionStoreState {
    /// The Watch whose Agent `session_id`'s just left running, doing
    /// `description` since `started_at` while its Turn `active` worked,
    /// followed by each recipient whose work left it running: Sidekicks and
    /// delegating Agents alike.
    fn follow_started_watch(
        &mut self,
        session_id: SessionId,
        active: Option<crate::protocol::TurnId>,
        description: String,
        started_at: SessionTimestamp,
    ) -> LiveWatch {
        let sidekicks = watch_started::<SessionId>(self, session_id, active, None);
        // The Delegation's Turn it started in is its delegating Agent's work
        // from its first moment, a commit having yet to tell of it.
        self.hold_delegations(session_id, &[]);
        let delegators = watch_started::<DelegatingSession>(self, session_id, active, None);
        LiveWatch {
            description,
            started_at,
            sidekicks: WatchFollowers::new(sidekicks),
            delegators: WatchFollowers::new(delegators),
        }
    }

    /// Follows the work recipients set going in `session_id` through a Watch
    /// of its ending as `end` — `settled`, where one settled, and a loss of
    /// every Watch there otherwise — which no commit tells of: telling each
    /// recipient whose Watches there have all ended, with no Continuation of
    /// its work to come of them, that nothing more is owed, but for those
    /// whose own stop was stopping it.
    fn follow_ended_watch(
        &mut self,
        session_id: SessionId,
        end: WatchEnd,
        settled: Option<&LiveWatch>,
    ) {
        let (sidekicks, delegators) = settled.map_or((&[][..], &[][..]), |watch| {
            (watch.sidekicks.stopped_by(), watch.delegators.stopped_by())
        });
        self.follow_sidekick_watch_end(session_id, end, sidekicks);
        self.follow_delegated_watch_end(session_id, end, delegators);
    }

    /// The Watches the Session's own Agent left running that are live,
    /// earliest first: none of those of the Sessions below it, nor any the
    /// Server runs, which no work of the Agent's left running and nobody
    /// awaiting that work awaits (ADR-0111).
    pub(super) fn own_watches(&self, session_id: SessionId) -> Vec<WatchSummary> {
        let mut watches = self
            .sessions
            .get(&session_id)
            .and_then(|record| record.live())
            .into_iter()
            .flat_map(|live| live.watches.values())
            .map(|watch| WatchSummary {
                description: watch.description.clone(),
                started_at: watch.started_at,
                kind: WatchKind::Provider,
                subagent: false,
            })
            .collect::<Vec<_>>();
        watches.sort_by(|left, right| {
            left.started_at
                .cmp(&right.started_at)
                .then_with(|| left.description.cmp(&right.description))
        });
        watches
    }

    /// What each Watch the work of the Sidekick of `sidekick` left running
    /// in `session_id` or a Session below it, live still, is doing, earliest
    /// first.
    pub(super) fn watches_left_by(
        &self,
        session_id: SessionId,
        sidekick: SessionId,
    ) -> Vec<String> {
        let mut watches = self
            .subtree(session_id)
            .into_iter()
            .filter_map(|current| self.sessions.get(&current))
            .filter_map(|record| record.live())
            .flat_map(|live| live.watches.values())
            .filter(|watch| watch.sidekicks.follows(sidekick))
            .collect::<Vec<_>>();
        watches.sort_by_key(|watch| watch.started_at);
        watches
            .into_iter()
            .map(|watch| watch.description.clone())
            .collect()
    }

    /// What a reader viewing the Session is told it waits on: every Watch
    /// holding anywhere in its subtree, those the Server runs among them,
    /// earliest first, the way Monitoring rolls up through the tree. Each says
    /// whether it is a Subagent's rather than the Session's own, which heads
    /// `subtree`.
    pub(super) fn subtree_watches(&self, subtree: &[SessionId]) -> Vec<WatchSummary> {
        let mut watches = subtree
            .iter()
            .enumerate()
            .filter_map(|(depth, current)| Some((depth > 0, self.sessions.get(current)?)))
            .flat_map(|(subagent, record)| {
                record
                    .live()
                    .into_iter()
                    .flat_map(|live| live.watches.values())
                    .map(|watch| WatchSummary {
                        description: watch.description.clone(),
                        started_at: watch.started_at,
                        kind: WatchKind::Provider,
                        subagent: false,
                    })
                    .chain(record.holding_server_watches())
                    .map(move |watch| WatchSummary { subagent, ..watch })
            })
            .collect::<Vec<_>>();
        watches.sort_by(|left, right| {
            left.started_at
                .cmp(&right.started_at)
                .then_with(|| left.description.cmp(&right.description))
        });
        watches
    }
}
